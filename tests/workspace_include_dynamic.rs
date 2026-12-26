mod common;

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use common::{config_value, LspClient, TempDir};
use verilog_lang_server::workspace::path_to_uri;

fn write_file(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn write_include_config(path: &Path, include_paths: &[String]) {
    let mut cfg = config_value(4, false, true, true, true, "auto");
    cfg["workspace"]["includePaths"] = json!(include_paths);
    cfg["workspace"]["filelist"] = json!("");
    fs::write(path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
}

fn barrier_notes(client: &mut LspClient) -> Vec<Value> {
    let resp = client.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": "file:///__include_barrier__.sv" } }),
    );
    assert!(resp.get("error").is_none(), "barrier failed: {resp}");
    client
        .take_notifications()
        .into_iter()
        .filter(|m| m["method"] == "textDocument/publishDiagnostics")
        .collect()
}

fn publishes_for<'a>(notes: &'a [Value], uri: &str) -> Vec<&'a Value> {
    notes
        .iter()
        .filter(|m| m["params"]["uri"].as_str() == Some(uri))
        .collect()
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

fn workspace_symbols(client: &mut LspClient, query: &str) -> Vec<Value> {
    let resp = client.request("workspace/symbol", json!({ "query": query }));
    assert!(resp.get("error").is_none(), "workspace/symbol failed: {resp}");
    resp["result"].as_array().cloned().unwrap_or_default()
}

fn definition(client: &mut LspClient, uri: &str, line: u32, character: u32) -> Vec<Value> {
    let resp = client.request(
        "textDocument/definition",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character }
        }),
    );
    assert!(resp.get("error").is_none(), "definition failed: {resp}");
    resp["result"].as_array().cloned().unwrap_or_default()
}

#[test]
fn test_stdio_open_untracked_doc_include_macro_symbol_and_definition() {
    let dir = TempDir::new("inc-open-no-root");
    let config_path = dir.join("config.json");
    fs::write(
        &config_path,
        serde_json::to_vec(&config_value(4, false, true, true, true, "auto")).unwrap(),
    )
    .unwrap();
    let extra_path = dir.join("extra.svh");
    write_file(&extra_path, "`define OUTSIDE 7\n");
    let extra_uri = path_to_uri(&extra_path).as_str().to_string();
    let top_path = dir.join("top.sv"); // intentionally not written to disk
    let top_uri = path_to_uri(&top_path).as_str().to_string();
    let top_text = "`include \"extra.svh\"\nmodule top; localparam int X = `OUTSIDE; endmodule\n";

    let mut client = LspClient::spawn(&config_path);
    client.initialize(json!({}));
    client.open(&top_uri, "systemverilog", top_text);
    barrier_notes(&mut client);

    let symbols = workspace_symbols(&mut client, "OUTSIDE");
    assert!(
        symbols.iter().any(|s| {
            s["name"] == "OUTSIDE"
                && s["location"]["uri"] == extra_uri
                && s["location"]["range"] == json!({
                    "start": { "line": 0, "character": 8 },
                    "end": { "line": 0, "character": 15 }
                })
        }),
        "macro from memory-doc include must be in workspace symbols: {symbols:?}"
    );

    let use_offset = top_text.find("`OUTSIDE").unwrap() + 2;
    let pos = verilog_lang_server::position::LineIndex::new(top_text)
        .byte_to_position(top_text, use_offset);
    let defs = definition(&mut client, &top_uri, pos.line, pos.character);
    assert_eq!(
        defs,
        vec![json!({
            "uri": extra_uri,
            "range": {
                "start": { "line": 0, "character": 8 },
                "end": { "line": 0, "character": 15 }
            }
        })]
    );

    // Removing the include from memory drops the header and its macro again.
    client.change(&top_uri, 2, "module top; endmodule\n");
    barrier_notes(&mut client);
    assert!(workspace_symbols(&mut client, "OUTSIDE").is_empty());

    client.shutdown();
}

#[test]
fn test_stdio_external_include_paths_lifecycle_fallback_shared_and_hot_config() {
    let dir = TempDir::new("inc-open-lifecycle");
    let ws = dir.join("ws");
    let ext = dir.join("ext");
    let ext2 = dir.join("ext2");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("config.json");
    let ext_key = verilog_lang_server::workspace::path_key(&ext);
    write_include_config(&config_path, &[ext_key.clone()]);

    write_file(
        &ext.join("inc_a.svh"),
        "`define MACRO_A 1\n`define SHARED 10\nmodule mod_a(input logic a);\nendmodule\nmodule sig_mod(input logic a);\nendmodule\n",
    );
    write_file(
        &ext.join("inc_b.svh"),
        "`define MACRO_B 2\n`define SHARED 20\nmodule mod_b(input logic b);\nendmodule\nmodule sig_mod(input logic a, input logic b);\nendmodule\n",
    );
    write_file(
        &ext2.join("inc_c.svh"),
        "`define MACRO_C 3\nmodule mod_c(input logic c);\nendmodule\n",
    );

    let fallback_disk = "`include \"inc_a.svh\"\nmodule fallback;\n  logic s;\n  assign s = 1'b0;\n  sig_mod u(.a(s));\n  localparam int MA = `MACRO_A;\nendmodule\n";
    let fallback_path = ws.join("fallback.sv");
    write_file(&fallback_path, fallback_disk);
    let fallback_uri = path_to_uri(&fallback_path).as_str().to_string();
    let caller_uri = path_to_uri(&ws.join("caller.sv")).as_str().to_string();
    let caller_text = "module caller;\n  logic s;\n  assign s = 1'b0;\n  sig_mod u(.a(s));\nendmodule\n";
    let user1_uri = path_to_uri(&ws.join("user1.sv")).as_str().to_string();
    let user2_uri = path_to_uri(&ws.join("user2.sv")).as_str().to_string();

    let root_uri = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root_uri.as_str()), json!({}));

    // Disk base source includes inc_a via external includePaths at initialize.
    assert!(workspace_symbols(&mut client, "mod_a")
        .iter()
        .any(|s| s["name"] == "mod_a"));
    let inc_a_macro = workspace_symbols(&mut client, "MACRO_A");
    assert!(inc_a_macro.iter().any(|s| s["name"] == "MACRO_A"));
    assert!(workspace_symbols(&mut client, "mod_b").is_empty());
    assert!(workspace_symbols(&mut client, "MACRO_B").is_empty());

    // Open caller: inc_a's sig_mod(a) connects cleanly.
    client.open(&caller_uri, "systemverilog", caller_text);
    let notes = barrier_notes(&mut client);
    let caller_notes = publishes_for(&notes, &caller_uri);
    assert_eq!(caller_notes.len(), 1, "caller open publish: {notes:?}");
    assert!(codes(&caller_notes[0]["params"]["diagnostics"]).is_empty());

    // Open fallback with memory text including inc_b instead of disk inc_a.
    let fallback_b = "`include \"inc_b.svh\"\nmodule fallback;\n  logic s;\n  assign s = 1'b0;\n  sig_mod u(.a(s));\n  localparam int MB = `MACRO_B;\nendmodule\n";
    client.open(&fallback_uri, "systemverilog", fallback_b);
    let notes = barrier_notes(&mut client);

    // Old header symbol/macro gone; new header symbol/macro present.
    assert!(workspace_symbols(&mut client, "mod_a").is_empty());
    assert!(workspace_symbols(&mut client, "MACRO_A").is_empty());
    let mod_b_syms = workspace_symbols(&mut client, "mod_b");
    assert!(mod_b_syms.iter().any(|s| {
        s["name"] == "mod_b"
            && s["location"]["uri"]
                == path_to_uri(&ext.join("inc_b.svh")).as_str().to_string()
    }));
    assert_eq!(workspace_symbols(&mut client, "MACRO_B").len(), 1);

    // Macro definition from memory include resolves to inc_b.svh (0,8)-(0,15).
    let mb_offset = fallback_b.find("`MACRO_B").unwrap() + 2;
    let mb_pos = verilog_lang_server::position::LineIndex::new(fallback_b)
        .byte_to_position(fallback_b, mb_offset);
    let mb_defs = definition(&mut client, &fallback_uri, mb_pos.line, mb_pos.character);
    assert_eq!(
        mb_defs,
        vec![json!({
            "uri": path_to_uri(&ext.join("inc_b.svh")).as_str().to_string(),
            "range": {
                "start": { "line": 0, "character": 8 },
                "end": { "line": 0, "character": 15 }
            }
        })]
    );

    // Affected open caller receives VLS005 because signature changed to (a,b).
    let caller_notes = publishes_for(&notes, &caller_uri);
    assert_eq!(caller_notes.len(), 1, "caller refresh on inc_b: {notes:?}");
    assert_eq!(
        codes(&caller_notes[0]["params"]["diagnostics"]),
        vec!["VLS005"]
    );

    // Remove the include entirely: inc_b disappears and caller becomes conservative clear.
    let fallback_none = "module fallback;\n  logic s;\n  assign s = 1'b0;\n  sig_mod u(.a(s));\nendmodule\n";
    client.change(&fallback_uri, 2, fallback_none);
    let notes = barrier_notes(&mut client);
    assert!(workspace_symbols(&mut client, "mod_b").is_empty());
    assert!(workspace_symbols(&mut client, "MACRO_B").is_empty());
    let caller_notes = publishes_for(&notes, &caller_uri);
    assert_eq!(caller_notes.len(), 1, "caller refresh on include removal: {notes:?}");
    assert!(codes(&caller_notes[0]["params"]["diagnostics"]).is_empty());

    // didClose removes the in-memory override and falls back to disk inc_a text.
    client.close(&fallback_uri);
    let notes = barrier_notes(&mut client);
    assert!(workspace_symbols(&mut client, "mod_a")
        .iter()
        .any(|s| s["name"] == "mod_a"));
    assert!(workspace_symbols(&mut client, "MACRO_A")
        .iter()
        .any(|s| s["name"] == "MACRO_A"));
    assert!(workspace_symbols(&mut client, "mod_b").is_empty());
    assert!(workspace_symbols(&mut client, "MACRO_B").is_empty());
    let caller_notes = publishes_for(&notes, &caller_uri);
    assert_eq!(caller_notes.len(), 1, "caller refresh on close fallback: {notes:?}");
    assert!(codes(&caller_notes[0]["params"]["diagnostics"]).is_empty());
    let fallback_clear = publishes_for(&notes, &fallback_uri);
    assert_eq!(fallback_clear.len(), 1);
    assert!(fallback_clear[0]["params"]["version"].is_null());

    // Shared header: two open docs include inc_b; removing one include keeps inc_b.
    let user_text = "`include \"inc_b.svh\"\nmodule user;\n  localparam int M = `MACRO_B;\nendmodule\n";
    let user1_a = user_text.replace("module user;", "module user1;");
    let user2_a = user_text.replace("module user;", "module user2;");
    client.open(&user1_uri, "systemverilog", &user1_a);
    let _ = barrier_notes(&mut client);
    assert!(workspace_symbols(&mut client, "mod_b")
        .iter()
        .any(|s| s["name"] == "mod_b"));
    client.open(&user2_uri, "systemverilog", &user2_a);
    let _ = barrier_notes(&mut client);

    client.change(&user1_uri, 2, "module user1; endmodule\n");
    let _ = barrier_notes(&mut client);
    assert!(
        workspace_symbols(&mut client, "mod_b")
            .iter()
            .any(|s| s["name"] == "mod_b"),
        "inc_b must stay while user2 still includes it"
    );
    assert_eq!(workspace_symbols(&mut client, "MACRO_B").len(), 1);

    client.change(&user2_uri, 2, "module user2; endmodule\n");
    let _ = barrier_notes(&mut client);
    assert!(workspace_symbols(&mut client, "mod_b").is_empty());
    assert!(workspace_symbols(&mut client, "MACRO_B").is_empty());

    // Config hot reload updates include closure even for already-open docs.
    let user3_uri = path_to_uri(&ws.join("user3.sv")).as_str().to_string();
    client.open(
        &user3_uri,
        "systemverilog",
        "`include \"inc_c.svh\"\nmodule user3; endmodule\n",
    );
    let _ = barrier_notes(&mut client);
    assert!(workspace_symbols(&mut client, "mod_c").is_empty());
    write_include_config(
        &config_path,
        &[verilog_lang_server::workspace::path_key(&ext2)],
    );
    let mod_c = workspace_symbols(&mut client, "mod_c");
    assert!(
        mod_c.iter().any(|s| {
            s["name"] == "mod_c"
                && s["location"]["uri"]
                    == path_to_uri(&ext2.join("inc_c.svh")).as_str().to_string()
        }),
        "new includePaths must be used for open-doc closure after config hot reload: {mod_c:?}"
    );
    assert!(workspace_symbols(&mut client, "mod_a").is_empty());

    client.shutdown();
}
