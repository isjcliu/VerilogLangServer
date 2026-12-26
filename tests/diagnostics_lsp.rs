mod common;

use serde_json::{json, Value};

use common::{
    config_value_with_diagnostics, get_token, put_config, GuiProcess, LspClient, TempDir,
};

fn flush_notifications(client: &mut LspClient) -> Vec<Value> {
    // A normal request acts as an ordering barrier: any notification emitted
    // before it is queued while waiting for this response.
    let resp = client.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": "file:///workspace/__barrier__.sv" } }),
    );
    assert!(resp.get("error").is_none(), "barrier request failed: {resp}");
    client
        .take_notifications()
        .into_iter()
        .filter(|msg| msg["method"] == "textDocument/publishDiagnostics")
        .collect()
}

fn assert_publish(notif: &Value, uri: &str, version: Option<i64>) -> Value {
    assert_eq!(
        notif["method"], "textDocument/publishDiagnostics",
        "not a publishDiagnostics notification: {notif}"
    );
    let params = &notif["params"];
    assert_eq!(params["uri"], uri, "uri mismatch: {notif}");
    match version {
        Some(v) => assert_eq!(params["version"], v, "version mismatch: {notif}"),
        None => assert!(
            params.get("version").map_or(true, |v| v.is_null()),
            "expected absent/null version for didClose: {notif}"
        ),
    }
    params["diagnostics"].clone()
}

fn codes(diagnostics: &Value) -> Vec<String> {
    diagnostics
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|d| d["code"].as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn test_publish_diagnostics_lifecycle_versions_config_toggle_and_close() {
    let dir = TempDir::new("diag-lsp");
    let config_path = dir.join("config.json");
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;
    let token = get_token(port);

    let mut lsp = LspClient::spawn(&config_path);
    lsp.initialize(json!({
        "format": { "indentWidth": 4, "useTabs": false }
    }));

    let uri = "file:///workspace/diag.sv";
    let bad = "module top;\nbegin\nendmodule\n";
    let good = "module top;\nendmodule\n";

    // 1. didOpen pushes diagnostics with uri, version 1 and precise VLS001 range.
    lsp.open(uri, "systemverilog", bad);
    let notes = flush_notifications(&mut lsp);
    assert_eq!(notes.len(), 1, "expected one publish on didOpen: {notes:?}");
    let diagnostics = assert_publish(&notes[0], uri, Some(1));
    assert_eq!(codes(&diagnostics), vec!["VLS001"]);
    let first = &diagnostics[0];
    assert_eq!(first["source"], "verilog-lang-server");
    assert_eq!(first["severity"], 1); // Error
    assert_eq!(first["range"]["start"], json!({ "line": 2, "character": 0 }));
    assert_eq!(first["range"]["end"], json!({ "line": 2, "character": 9 }));

    // 2. Equal-version didChange is valid and pushes cleared diagnostics.
    lsp.change(uri, 1, good);
    let notes = flush_notifications(&mut lsp);
    assert_eq!(notes.len(), 1, "equal-version change must publish: {notes:?}");
    let diagnostics = assert_publish(&notes[0], uri, Some(1));
    assert_eq!(diagnostics, json!([]));

    // 3. Newer version update pushes new diagnostics.
    lsp.change(uri, 2, bad);
    let notes = flush_notifications(&mut lsp);
    assert_eq!(notes.len(), 1, "newer version change must publish: {notes:?}");
    let diagnostics = assert_publish(&notes[0], uri, Some(2));
    assert_eq!(codes(&diagnostics), vec!["VLS001"]);

    // 4. Stale didChange (version < current) is ignored with NO notification.
    lsp.change(uri, 1, good);
    let resp = lsp.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": uri } }),
    );
    assert!(resp.get("error").is_none(), "barrier after stale failed: {resp}");
    let stale_notes = lsp.take_notifications();
    assert!(
        stale_notes
            .iter()
            .all(|m| m["method"] != "textDocument/publishDiagnostics"),
        "stale didChange must not publish diagnostics: {stale_notes:?}"
    );

    // 5. Disable diagnostics through the GUI; next valid didChange pushes [].
    let disabled = config_value_with_diagnostics(4, false, true, true, true, false, "auto");
    let saved = put_config(port, &token, &disabled);
    assert_eq!(saved.status, 200, "{}", saved.text());
    assert_eq!(saved.json()["config"]["features"]["diagnostics"], false);

    let warn_text = "module top;\nwire lonely;\nendmodule\n";
    lsp.change(uri, 3, warn_text);
    let notes = flush_notifications(&mut lsp);
    assert_eq!(notes.len(), 1, "disabled didChange still publishes []: {notes:?}");
    let diagnostics = assert_publish(&notes[0], uri, Some(3));
    assert_eq!(diagnostics, json!([]));

    // didOpen while disabled also pushes an empty diagnostics array.
    let uri_off = "file:///workspace/off.sv";
    lsp.open(uri_off, "systemverilog", warn_text);
    let notes = flush_notifications(&mut lsp);
    assert_eq!(notes.len(), 1, "disabled didOpen publishes []: {notes:?}");
    let diagnostics = assert_publish(&notes[0], uri_off, Some(1));
    assert_eq!(diagnostics, json!([]));

    // 6. Re-enable diagnostics via GUI; next valid didChange reports immediately.
    let enabled = config_value_with_diagnostics(4, false, true, true, true, true, "auto");
    let saved = put_config(port, &token, &enabled);
    assert_eq!(saved.status, 200, "{}", saved.text());
    assert_eq!(saved.json()["config"]["features"]["diagnostics"], true);

    let warn_text2 = "module off2;\nwire lonely2;\nendmodule\n";
    lsp.change(uri_off, 2, warn_text2);
    let notes = flush_notifications(&mut lsp);
    assert_eq!(notes.len(), 1, "re-enabled didChange must publish: {notes:?}");
    let diagnostics = assert_publish(&notes[0], uri_off, Some(2));
    let codes_after = codes(&diagnostics);
    assert_eq!(codes_after.len(), 2, "diagnostics: {diagnostics}");
    assert!(codes_after.iter().any(|c| c == "VLS003"));
    assert!(codes_after.iter().any(|c| c == "VLS004"));
    assert!(diagnostics[0]["range"]["start"]["line"] == 1);

    // Re-open path also emits diagnostics immediately when enabled.
    let uri_on = "file:///workspace/on.v";
    lsp.open(uri_on, "verilog", "module on;\nwire only_here;\nendmodule\n");
    let notes = flush_notifications(&mut lsp);
    assert_eq!(notes.len(), 1, "enabled didOpen must publish: {notes:?}");
    let diagnostics = assert_publish(&notes[0], uri_on, Some(1));
    assert_eq!(codes(&diagnostics).len(), 2);

    // 7. didClose clears diagnostics with version None and empty array.
    lsp.close(uri_on);
    let notes = flush_notifications(&mut lsp);
    assert_eq!(notes.len(), 1, "didClose must publish clear: {notes:?}");
    let diagnostics = assert_publish(&notes[0], uri_on, None);
    assert_eq!(diagnostics, json!([]));

    // Stale didChange after close is ignored (no publish).
    lsp.change(uri_on, 2, "module on;\nendmodule\n");
    let resp = lsp.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": uri_on } }),
    );
    assert!(resp.get("error").is_none());
    assert!(
        lsp.take_notifications().is_empty(),
        "change for closed document should not publish"
    );

    lsp.shutdown();
}
