mod common;

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use common::{config_value, LspClient, TempDir};
use verilog_lang_server::workspace::path_to_uri;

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

fn barrier(client: &mut LspClient) -> Vec<Value> {
    let resp = client.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": "file:///__diag_barrier__.sv" } }),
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

fn assert_uri_version(note: &Value, uri: &str, version: i64) {
    assert_eq!(note["params"]["uri"], uri, "uri mismatch: {note}");
    assert_eq!(note["params"]["version"], version, "version mismatch: {note}");
}

fn write_config(path: &Path, navigation: bool, include_paths: &[&str]) {
    let mut cfg = config_value(4, false, true, true, true, "auto");
    cfg["features"]["navigation"] = json!(navigation);
    cfg["workspace"]["includePaths"] = json!(include_paths);
    cfg["workspace"]["filelist"] = json!("");
    fs::write(path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
}

#[test]
fn test_cross_file_module_signature_refresh_lifecycle_and_stale_unrelated() {
    let dir = TempDir::new("diag-cross-file");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("config.json");
    write_config(&config_path, false, &[]);

    let child_path = ws.join("child.sv");
    let candidate = "`ifdef USE_X\nmodule child(input logic a, input logic b);\nendmodule\n`endif\n";
    fs::write(&child_path, candidate).unwrap();

    let child_uri = path_to_uri(&child_path).as_str().to_string();
    let parent_uri = path_to_uri(&ws.join("top.sv")).as_str().to_string();
    let other_uri = path_to_uri(&ws.join("other.sv")).as_str().to_string();

    let root_uri = path_to_uri(&ws);
    let mut lsp = LspClient::spawn(&config_path);
    lsp.initialize_with_root(Some(root_uri.as_str()), json!({}));

    let parent_text =
        "module top;\n  logic sig;\n  assign sig = 1'b0;\n  child u(.a(sig));\nendmodule\n";
    let other_text = "module other;\n  logic z;\nendmodule\n";

    // Open unrelated doc first; its only expected publish is its own didOpen.
    lsp.open(&other_uri, "systemverilog", other_text);
    let notes = barrier(&mut lsp);
    assert_eq!(notes.len(), 1, "expected one open publish: {notes:?}");
    assert_uri_version(&notes[0], &other_uri, 1);

    // Parent opens while disk child is conditional => unknown module, no VLS005.
    lsp.open(&parent_uri, "systemverilog", parent_text);
    let notes = barrier(&mut lsp);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "parent open publish: {notes:?}");
    assert_uri_version(parent_notes[0], &parent_uri, 1);
    assert!(codes(&parent_notes[0]["params"]["diagnostics"]).is_empty());
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // Open child ordinary with ports a,b => unique trusted signature => parent missing b.
    let child_v1 = "module child(input logic a, input logic b);\nendmodule\n";
    lsp.open(&child_uri, "systemverilog", child_v1);
    let notes = barrier(&mut lsp);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "parent refresh on child open: {notes:?}");
    assert_uri_version(parent_notes[0], &parent_uri, 1);
    assert_eq!(codes(&parent_notes[0]["params"]["diagnostics"]), vec!["VLS005"]);
    assert!(publishes_for(&notes, &other_uri).is_empty());
    let child_notes = publishes_for(&notes, &child_uri);
    assert_eq!(child_notes.len(), 1, "child own open publish: {notes:?}");
    assert_uri_version(child_notes[0], &child_uri, 1);

    // Stale didChange is completely ignored: no index change, no notifications.
    lsp.change(
        &child_uri,
        0,
        "module child(input logic a);\nendmodule\n",
    );
    let notes = barrier(&mut lsp);
    assert!(notes.is_empty(), "stale didChange must not publish: {notes:?}");

    // Remove port b => parent refresh clears VLS005.
    let child_v2 = "module child(input logic a);\nendmodule\n";
    lsp.change(&child_uri, 2, child_v2);
    let notes = barrier(&mut lsp);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "parent refresh on signature change: {notes:?}");
    assert_uri_version(parent_notes[0], &parent_uri, 1);
    assert!(codes(&parent_notes[0]["params"]["diagnostics"]).is_empty());
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // Duplicate module name => conservative; parent refreshed with empty diagnostics.
    let dup_uri = path_to_uri(&ws.join("dup.sv")).as_str().to_string();
    lsp.open(&dup_uri, "systemverilog", child_v2);
    let notes = barrier(&mut lsp);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "parent refresh on duplicate: {notes:?}");
    assert_uri_version(parent_notes[0], &parent_uri, 1);
    assert!(codes(&parent_notes[0]["params"]["diagnostics"]).is_empty());
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // Closing duplicate restores unique availability => parent receives refresh.
    lsp.close(&dup_uri);
    let notes = barrier(&mut lsp);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "parent refresh on duplicate close: {notes:?}");
    assert!(codes(&parent_notes[0]["params"]["diagnostics"]).is_empty());
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // Unique signature gains port b => parent gets VLS005.
    let child_v3 = "module child(input logic a, input logic b);\nendmodule\n";
    lsp.change(&child_uri, 3, child_v3);
    let notes = barrier(&mut lsp);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "parent refresh on port add: {notes:?}");
    assert_eq!(codes(&parent_notes[0]["params"]["diagnostics"]), vec!["VLS005"]);
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // Conditional child definition => conservative; parent refreshed to empty.
    let conditional_child =
        "`ifdef USE_X\nmodule child(input logic a, input logic b);\nendmodule\n`endif\n";
    lsp.change(&child_uri, 4, conditional_child);
    let notes = barrier(&mut lsp);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "parent refresh on conditional child: {notes:?}");
    assert!(codes(&parent_notes[0]["params"]["diagnostics"]).is_empty());
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // Rewrite disk child to an ordinary a,b module and trigger workspace config
    // hot reload while the open conditional child still overrides it.
    fs::write(&child_path, child_v1).unwrap();
    write_config(&config_path, false, &["rtl_inc"]);
    lsp.change(&parent_uri, 2, parent_text);
    let notes = barrier(&mut lsp);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "parent own didChange publish: {notes:?}");
    assert_uri_version(parent_notes[0], &parent_uri, 2);
    assert!(codes(&parent_notes[0]["params"]["diagnostics"]).is_empty());
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // Closing child removes the in-memory override and restores the newly
    // rebuilt disk index (ordinary a,b) => parent VLS005 returns at version 2.
    lsp.close(&child_uri);
    let notes = barrier(&mut lsp);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "parent refresh on close restore disk: {notes:?}");
    assert_uri_version(parent_notes[0], &parent_uri, 2);
    assert_eq!(codes(&parent_notes[0]["params"]["diagnostics"]), vec!["VLS005"]);
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // No extra notifications for unrelated doc across the whole lifecycle
    // (it was opened once and never instantiated child/top).
    lsp.shutdown();
}

#[test]
fn test_diagnostics_flag_off_pushes_empty_on_cross_file_refresh() {
    let dir = TempDir::new("diag-cross-off");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("config.json");
    let mut cfg = config_value(4, false, true, true, true, "auto");
    cfg["features"]["diagnostics"] = json!(false);
    fs::write(&config_path, serde_json::to_vec(&cfg).unwrap()).unwrap();

    let child_path = ws.join("child.sv");
    let child_uri = path_to_uri(&child_path).as_str().to_string();
    let parent_uri = path_to_uri(&ws.join("top.sv")).as_str().to_string();
    let root_uri = path_to_uri(&ws);
    let mut lsp = LspClient::spawn(&config_path);
    lsp.initialize_with_root(Some(root_uri.as_str()), json!({}));

    let parent = "module top;\n  logic sig;\n  assign sig = 1'b0;\n  child u(.a(sig));\nendmodule\n";
    lsp.open(&parent_uri, "systemverilog", parent);
    let notes = barrier(&mut lsp);
    assert!(notes.iter().all(|n| n["params"]["diagnostics"] == json!([])));

    lsp.open(
        &child_uri,
        "systemverilog",
        "module child(input logic a, input logic b);\nendmodule\n",
    );
    let notes = barrier(&mut lsp);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "parent still refreshed when disabled: {notes:?}");
    assert_eq!(parent_notes[0]["params"]["diagnostics"], json!([]));
    lsp.close(&child_uri);
    let notes = barrier(&mut lsp);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "parent refreshed on child close: {notes:?}");
    assert_eq!(parent_notes[0]["params"]["diagnostics"], json!([]));
    lsp.shutdown();
}
