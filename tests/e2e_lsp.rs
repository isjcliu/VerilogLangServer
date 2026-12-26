use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

static NEXT_CONFIG_ID: AtomicU64 = AtomicU64::new(0);

struct LspClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    config_path: PathBuf,
    notifications: Vec<Value>,
}

impl LspClient {
    fn spawn() -> Self {
        let bin = env!("CARGO_BIN_EXE_verilog-lang-server");
        // Isolate each child process from the host's real persisted config.
        let config_path = std::env::temp_dir().join(format!(
            "vls-e2e-lsp-{}-{}.json",
            std::process::id(),
            NEXT_CONFIG_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&config_path);
        let mut child = Command::new(bin)
            .arg("--config")
            .arg(&config_path)
            .env("VERILOG_LS_CONFIG", &config_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn verilog-lang-server");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
            config_path,
            notifications: Vec::new(),
        }
    }

    fn send_raw(&mut self, msg: &Value) {
        let body = serde_json::to_string(msg).unwrap();
        let frame = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        self.stdin.write_all(frame.as_bytes()).unwrap();
        self.stdin.flush().unwrap();
    }

    fn send_request(&mut self, method: &str, params: Value) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send_raw(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
        id
    }

    fn send_notification(&mut self, method: &str, params: Value) {
        self.send_raw(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }));
    }

    fn read_message(&mut self) -> Value {
        let mut content_length: Option<usize> = None;
        loop {
            let mut line = String::new();
            let n = self.stdout.read_line(&mut line).unwrap();
            assert!(n > 0, "unexpected EOF reading LSP headers");
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
                content_length = Some(rest.trim().parse().unwrap());
            }
        }
        let len = content_length.expect("missing Content-Length header");
        let mut buf = vec![0u8; len];
        self.stdout.read_exact(&mut buf).unwrap();
        serde_json::from_slice(&buf).unwrap()
    }

    fn read_response(&mut self) -> Value {
        loop {
            let message = self.read_message();
            if message.get("id").is_some() && message.get("method").is_none() {
                return message;
            }
            if message.get("id").is_none() && message.get("method").is_some() {
                // Preserve server notifications (e.g. publishDiagnostics) so
                // tests can verify uri/version/clear payloads after a barrier.
                self.notifications.push(message);
                continue;
            }
            panic!("unexpected LSP message while waiting for response: {message}");
        }
    }

    fn take_notifications(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.notifications)
    }

    fn wait_exit(mut self) -> i32 {
        drop(self.stdin);
        let status = self.child.wait().unwrap();
        let _ = std::fs::remove_file(&self.config_path);
        status.code().unwrap_or(-1)
    }
}

#[test]
fn test_e2e_lsp_lifecycle_and_features() {
    let mut client = LspClient::spawn();

    // 1. Initialize with custom formatting options (indentWidth = 2)
    let id = client.send_request(
        "initialize",
        json!({
            "processId": null,
            "rootUri": null,
            "capabilities": {},
            "initializationOptions": {
                "format": {
                    "indentWidth": 2,
                    "useTabs": false
                }
            }
        }),
    );
    let init_resp = client.read_response();
    assert_eq!(init_resp["id"], id);
    let caps = &init_resp["result"]["capabilities"];
    assert_eq!(caps["positionEncoding"], "utf-16");
    assert_eq!(caps["textDocumentSync"], 1);
    assert!(caps["semanticTokensProvider"].is_object());
    assert!(caps["completionProvider"].is_object());
    assert_eq!(caps["documentFormattingProvider"], true);

    client.send_notification("initialized", json!({}));

    // 2. Open two documents: one Verilog, one SystemVerilog
    let uri_v = "file:///workspace/counter.v";
    let uri_sv = "file:///workspace/counter.sv";

    client.send_notification(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri_v,
                "languageId": "verilog",
                "version": 1,
                "text": "module c;\nlogic x;\nendmodule\n"
            }
        }),
    );
    client.send_notification(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri_sv,
                "languageId": "systemverilog",
                "version": 1,
                "text": "module c;\nlogic x;\nendmodule\n"
            }
        }),
    );

    // 3. Semantic tokens: Verilog sees 2 keywords (module, endmodule); SV sees 3 (+ logic)
    let id = client.send_request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": uri_v } }),
    );
    let resp_v = client.read_response();
    assert_eq!(resp_v["id"], id);
    assert_eq!(resp_v["result"]["data"].as_array().unwrap().len(), 2 * 5);

    // Both didOpen notifications were queued before this request's response.
    let notes = client.take_notifications();
    let publish: Vec<&Value> = notes
        .iter()
        .filter(|n| n["method"] == "textDocument/publishDiagnostics")
        .collect();
    assert_eq!(publish.len(), 2, "expected one publish per opened doc: {notes:?}");
    for expected_uri in [uri_v, uri_sv] {
        let notif = publish
            .iter()
            .find(|n| n["params"]["uri"].as_str() == Some(expected_uri))
            .unwrap_or_else(|| panic!("missing publishDiagnostics for {expected_uri}: {notes:?}"));
        assert_eq!(notif["params"]["version"], 1);
        let diags = notif["params"]["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 2, "x should be undriven+unused: {notif}");
        let codes: Vec<&str> = diags
            .iter()
            .filter_map(|d| d["code"].as_str())
            .collect();
        assert_eq!(codes, vec!["VLS003", "VLS004"], "diagnostics: {notif}");
        for d in diags {
            assert_eq!(d["source"], "verilog-lang-server");
            assert_eq!(d["severity"], 2);
            assert_eq!(d["range"]["start"], json!({ "line": 1, "character": 6 }));
            assert_eq!(d["range"]["end"], json!({ "line": 1, "character": 7 }));
        }
    }

    let id = client.send_request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": uri_sv } }),
    );
    let resp_sv = client.read_response();
    assert_eq!(resp_sv["id"], id);
    assert_eq!(resp_sv["result"]["data"].as_array().unwrap().len(), 3 * 5);

    // 4. Unsaved edit (version 2) + stale edit (version 1 ignored)
    client.send_notification(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": uri_sv, "version": 2 },
            "contentChanges": [{ "text": "module c;\nalways\nendmodule\n" }]
        }),
    );
    client.send_notification(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": uri_sv, "version": 1 },
            "contentChanges": [{ "text": "stale content that must be ignored" }]
        }),
    );

    // 5. Mid-word completion `alw|ays` on line 1 col 3
    let id = client.send_request(
        "textDocument/completion",
        json!({
            "textDocument": { "uri": uri_sv },
            "position": { "line": 1, "character": 3 }
        }),
    );
    let comp_resp = client.read_response();
    assert_eq!(comp_resp["id"], id);
    // Only the valid didChange (version 2) publishes diagnostics; the stale
    // version 1 edit produces no notification at all.
    let notes = client.take_notifications();
    assert_eq!(notes.len(), 1, "stale didChange must not notify: {notes:?}");
    let notif = &notes[0];
    assert_eq!(notif["method"], "textDocument/publishDiagnostics");
    assert_eq!(notif["params"]["uri"].as_str(), Some(uri_sv));
    assert_eq!(notif["params"]["version"], 2);
    assert_eq!(notif["params"]["diagnostics"], json!([]));
    let items = comp_resp["result"].as_array().unwrap();
    let labels: Vec<&str> = items.iter().map(|i| i["label"].as_str().unwrap()).collect();
    assert_eq!(
        labels,
        vec!["always", "always_comb", "always_ff", "always_latch"]
    );
    // Replace range covers full word (0..6)
    assert_eq!(items[0]["textEdit"]["range"]["start"]["character"], 0);
    assert_eq!(items[0]["textEdit"]["range"]["end"]["character"], 6);

    // 6. Invalid position rejected with InvalidParams error, server stays alive
    let id = client.send_request(
        "textDocument/completion",
        json!({
            "textDocument": { "uri": uri_sv },
            "position": { "line": 99, "character": 0 }
        }),
    );
    let err_resp = client.read_response();
    assert_eq!(err_resp["id"], id);
    assert_eq!(err_resp["error"]["code"], -32602); // InvalidParams

    // 7. Formatting with initializationOptions indentWidth = 2 overriding request tabSize = 4
    let id = client.send_request(
        "textDocument/formatting",
        json!({
            "textDocument": { "uri": uri_v },
            "options": { "tabSize": 4, "insertSpaces": true }
        }),
    );
    let fmt_resp = client.read_response();
    assert_eq!(fmt_resp["id"], id);
    let edits = fmt_resp["result"].as_array().unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0]["newText"], "module c;\n  logic x;\nendmodule\n");

    // 8. Close document -> subsequent requests return empty
    client.send_notification(
        "textDocument/didClose",
        json!({ "textDocument": { "uri": uri_v } }),
    );
    let id = client.send_request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": uri_v } }),
    );
    let closed_st = client.read_response();
    assert_eq!(closed_st["id"], id);
    assert!(closed_st["result"]["data"].as_array().unwrap().is_empty());
    // didClose pushes a clear notification with version None and [].
    let notes = client.take_notifications();
    assert_eq!(notes.len(), 1, "didClose must publish clear: {notes:?}");
    let notif = &notes[0];
    assert_eq!(notif["method"], "textDocument/publishDiagnostics");
    assert_eq!(notif["params"]["uri"].as_str(), Some(uri_v));
    assert!(
        notif["params"]
            .get("version")
            .map_or(true, |v| v.is_null()),
        "didClose version must be None/null: {notif}"
    );
    assert_eq!(notif["params"]["diagnostics"], json!([]));

    let id = client.send_request(
        "textDocument/completion",
        json!({
            "textDocument": { "uri": uri_v },
            "position": { "line": 0, "character": 0 }
        }),
    );
    let closed_comp = client.read_response();
    assert_eq!(closed_comp["id"], id);
    assert!(closed_comp["result"].as_array().unwrap().is_empty());

    let id = client.send_request(
        "textDocument/formatting",
        json!({
            "textDocument": { "uri": uri_v },
            "options": { "tabSize": 4, "insertSpaces": true }
        }),
    );
    let closed_fmt = client.read_response();
    assert_eq!(closed_fmt["id"], id);
    assert!(closed_fmt["result"].as_array().unwrap().is_empty());
    assert!(
        client.take_notifications().is_empty(),
        "closed-doc requests/edits must not emit further diagnostics"
    );

    // 9. Clean shutdown + exit -> exit code 0
    let id = client.send_request("shutdown", Value::Null);
    let shut_resp = client.read_response();
    assert_eq!(shut_resp["id"], id);
    assert!(shut_resp["result"].is_null());

    client.send_notification("exit", Value::Null);
    assert_eq!(client.wait_exit(), 0);
}
