mod common;

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use common::{config_value, LspClient, TempDir};
use verilog_lang_server::position::LineIndex;
use verilog_lang_server::workspace::{path_key, path_to_uri};

fn write_file(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn write_config(path: &Path, mode: &str, include_paths: &[String], filelist: &str) {
    let mut cfg = config_value(4, false, true, true, true, mode);
    cfg["workspace"]["includePaths"] = json!(include_paths);
    cfg["workspace"]["filelist"] = json!(filelist);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
}

fn barrier_notes(client: &mut LspClient) -> Vec<Value> {
    let resp = client.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": "file:///__refit_barrier__.sv" } }),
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

fn symbol_names(client: &mut LspClient, query: &str) -> Vec<String> {
    workspace_symbols(client, query)
        .into_iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect()
}

fn document_symbols(client: &mut LspClient, uri: &str) -> Vec<Value> {
    let resp = client.request(
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": uri } }),
    );
    assert!(resp.get("error").is_none(), "documentSymbol failed: {resp}");
    resp["result"].as_array().cloned().unwrap_or_default()
}

fn all_symbol_names(symbols: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for sym in symbols {
        if let Some(name) = sym["name"].as_str() {
            out.push(name.to_string());
        }
        if let Some(children) = sym["children"].as_array() {
            out.extend(all_symbol_names(children));
        }
    }
    out
}

fn pos_at(text: &str, offset: usize) -> Value {
    let p = LineIndex::new(text).byte_to_position(text, offset);
    json!({ "line": p.line, "character": p.character })
}

fn definition(
    client: &mut LspClient,
    uri: &str,
    text: &str,
    offset: usize,
) -> Vec<Value> {
    let resp = client.request(
        "textDocument/definition",
        json!({
            "textDocument": { "uri": uri },
            "position": pos_at(text, offset),
        }),
    );
    assert!(resp.get("error").is_none(), "definition failed: {resp}");
    resp["result"].as_array().cloned().unwrap_or_default()
}

fn hover(client: &mut LspClient, uri: &str, text: &str, offset: usize) -> Value {
    let resp = client.request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": uri },
            "position": pos_at(text, offset),
        }),
    );
    assert!(resp.get("error").is_none(), "hover failed: {resp}");
    resp["result"].clone()
}

fn completion_labels(
    client: &mut LspClient,
    uri: &str,
    line: u32,
    character: u32,
) -> Vec<String> {
    let resp = client.request(
        "textDocument/completion",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character },
        }),
    );
    assert!(resp.get("error").is_none(), "completion failed: {resp}");
    resp["result"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item["label"].as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn code_actions(
    client: &mut LspClient,
    uri: &str,
    text: &str,
    start: usize,
    end: usize,
) -> Vec<Value> {
    let resp = client.request(
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": uri },
            "range": { "start": pos_at(text, start), "end": pos_at(text, end) },
            "context": { "diagnostics": [], "only": ["quickfix"] }
        }),
    );
    assert!(resp.get("error").is_none(), "codeAction failed: {resp}");
    resp["result"].as_array().cloned().unwrap_or_default()
}

fn ext_uri(path: &Path) -> String {
    path_to_uri(path).as_str().to_string()
}

#[test]
fn test_refit_dynamic_external_include_create_rewrite_delete_shadow_and_nested() {
    let dir = TempDir::new("refit-dyn-live");
    let ws = dir.join("ws");
    let ext = dir.join("ext");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&ext).unwrap();
    let config_path = dir.join("config.json");
    write_config(&config_path, "auto", &[path_key(&ext)], "");

    let header = ext.join("missing.svh");
    let top_path = ws.join("top.sv");
    let top_uri = ext_uri(&top_path);
    let top_text = "`include \"missing.svh\"\nmodule top;\n  localparam int X = `MISS;\n  mod_a u();\nendmodule\n";

    let root_uri = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root_uri.as_str()), json!({}));
    client.open(&top_uri, "systemverilog", top_text);
    let _ = barrier_notes(&mut client);

    assert!(symbol_names(&mut client, "mod_a").is_empty());
    let miss_offset = top_text.find("`MISS").unwrap() + 2;
    assert!(definition(&mut client, &top_uri, top_text, miss_offset).is_empty());

    // External header appears without any LSP notification.
    write_file(
        &header,
        "`define MISS 1\nmodule mod_a(input logic a);\nendmodule\n",
    );
    let names = symbol_names(&mut client, "mod_a");
    assert_eq!(names, vec!["mod_a"], "missing header must appear live");
    let header_uri = ext_uri(&header);
    assert_eq!(
        definition(&mut client, &top_uri, top_text, miss_offset),
        vec![json!({
            "uri": header_uri,
            "range": {
                "start": { "line": 0, "character": 8 },
                "end": { "line": 0, "character": 12 }
            }
        })]
    );

    // External header content rewrite is observed live.
    write_file(
        &header,
        "`define MISS 2\nmodule mod_b(input logic a);\nendmodule\n",
    );
    assert!(symbol_names(&mut client, "mod_a").is_empty());
    assert_eq!(symbol_names(&mut client, "mod_b"), vec!["mod_b"]);

    // External header deletion is observed live.
    fs::remove_file(&header).unwrap();
    assert!(symbol_names(&mut client, "mod_b").is_empty());
    assert!(definition(&mut client, &top_uri, top_text, miss_offset).is_empty());

    // Restore a lower-priority header, then shadow it by a higher-priority
    // same-name file in the current document directory.
    write_file(&ext.join("shadow.svh"), "module shadow_low; endmodule\n");
    let sub = ws.join("sub");
    let shadow_top = sub.join("shadow_top.sv");
    let shadow_uri = ext_uri(&shadow_top);
    let shadow_text = "`include \"shadow.svh\"\nmodule shadow_top; endmodule\n";
    client.open(&shadow_uri, "systemverilog", shadow_text);
    let _ = barrier_notes(&mut client);
    assert!(symbol_names(&mut client, "shadow_low")
        .iter()
        .any(|n| n == "shadow_low"));
    write_file(&sub.join("shadow.svh"), "module shadow_high; endmodule\n");
    assert!(symbol_names(&mut client, "shadow_low").is_empty());
    assert_eq!(
        symbol_names(&mut client, "shadow_high"),
        vec!["shadow_high"]
    );
    fs::remove_file(sub.join("shadow.svh")).unwrap();
    assert!(symbol_names(&mut client, "shadow_high").is_empty());
    assert!(symbol_names(&mut client, "shadow_low")
        .iter()
        .any(|n| n == "shadow_low"));

    // Nested dependency changes: external outer -> inner -> leaf.
    let outer = ext.join("outer.svh");
    let inner = ext.join("inner.svh");
    let leaf = ext.join("leaf.svh");
    write_file(
        &outer,
        "`include \"inner.svh\"\nmodule outer_mod; endmodule\n",
    );
    write_file(&inner, "module inner_old; endmodule\n");
    let nested_top = ws.join("nested_top.sv");
    let nested_uri = ext_uri(&nested_top);
    let nested_text = "`include \"outer.svh\"\nmodule nested_top; endmodule\n";
    client.open(&nested_uri, "systemverilog", nested_text);
    let _ = barrier_notes(&mut client);
    assert!(symbol_names(&mut client, "outer_mod")
        .iter()
        .any(|n| n == "outer_mod"));
    assert_eq!(symbol_names(&mut client, "inner_old"), vec!["inner_old"]);

    write_file(
        &inner,
        "`include \"leaf.svh\"\nmodule inner_new; endmodule\n",
    );
    assert!(symbol_names(&mut client, "inner_old").is_empty());
    assert_eq!(symbol_names(&mut client, "inner_new"), vec!["inner_new"]);
    assert!(symbol_names(&mut client, "leaf_new").is_empty());

    write_file(&leaf, "module leaf_new; endmodule\n");
    assert_eq!(symbol_names(&mut client, "leaf_new"), vec!["leaf_new"]);

    write_file(&leaf, "module leaf_changed; endmodule\n");
    assert!(symbol_names(&mut client, "leaf_new").is_empty());
    assert_eq!(
        symbol_names(&mut client, "leaf_changed"),
        vec!["leaf_changed"]
    );

    fs::remove_file(&leaf).unwrap();
    assert!(symbol_names(&mut client, "leaf_changed").is_empty());
    assert_eq!(symbol_names(&mut client, "inner_new"), vec!["inner_new"]);

    client.shutdown();
}

#[test]
fn test_refit_dynamic_include_shared_cyclic_and_close_fallback() {
    let dir = TempDir::new("refit-dyn-shared");
    let ws = dir.join("ws");
    let ext = dir.join("ext");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&ext).unwrap();
    let config_path = dir.join("config.json");
    write_config(&config_path, "auto", &[path_key(&ext)], "");

    write_file(&ext.join("shared.svh"), "module shared_mod; endmodule\n");
    write_file(&ext.join("loop1.svh"), "`include \"loop2.svh\"\nmodule loop1_mod; endmodule\n");
    write_file(&ext.join("loop2.svh"), "`include \"loop1.svh\"\nmodule loop2_mod; endmodule\n");
    write_file(&ext.join("inc_a.svh"), "module ext_disk_a; endmodule\n");
    write_file(&ext.join("inc_b.svh"), "module ext_mem_b; endmodule\n");

    let fallback_path = ws.join("fallback.sv");
    let fallback_disk = "`include \"inc_a.svh\"\nmodule fallback; endmodule\n";
    write_file(&fallback_path, fallback_disk);
    let fallback_uri = ext_uri(&fallback_path);

    let root_uri = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root_uri.as_str()), json!({}));

    // Shared header stays while any open doc still references it.
    let user1_uri = ext_uri(&ws.join("user1.sv"));
    let user2_uri = ext_uri(&ws.join("user2.sv"));
    let user_text = "`include \"shared.svh\"\nmodule user; endmodule\n";
    client.open(&user1_uri, "systemverilog", &user_text.replace("user;", "user1;"));
    let _ = barrier_notes(&mut client);
    client.open(&user2_uri, "systemverilog", &user_text.replace("user;", "user2;"));
    let _ = barrier_notes(&mut client);
    assert_eq!(symbol_names(&mut client, "shared_mod"), vec!["shared_mod"]);

    client.change(&user1_uri, 2, "module user1; endmodule\n");
    let _ = barrier_notes(&mut client);
    assert_eq!(
        symbol_names(&mut client, "shared_mod"),
        vec!["shared_mod"],
        "shared header must stay while user2 still includes it"
    );
    client.change(&user2_uri, 2, "module user2; endmodule\n");
    let _ = barrier_notes(&mut client);
    assert!(symbol_names(&mut client, "shared_mod").is_empty());

    // Cyclic includes terminate and each header is indexed once.
    let loop_uri = ext_uri(&ws.join("loop_top.sv"));
    client.open(
        &loop_uri,
        "systemverilog",
        "`include \"loop1.svh\"\nmodule loop_top; endmodule\n",
    );
    let _ = barrier_notes(&mut client);
    assert_eq!(symbol_names(&mut client, "loop1_mod"), vec!["loop1_mod"]);
    assert_eq!(symbol_names(&mut client, "loop2_mod"), vec!["loop2_mod"]);

    // Open override with another header; closing restores the frozen disk text.
    client.open(
        &fallback_uri,
        "systemverilog",
        "`include \"inc_b.svh\"\nmodule fallback; endmodule\n",
    );
    let _ = barrier_notes(&mut client);
    assert_eq!(symbol_names(&mut client, "ext_mem_b"), vec!["ext_mem_b"]);
    assert!(symbol_names(&mut client, "ext_disk_a").is_empty());

    client.close(&fallback_uri);
    let notes = barrier_notes(&mut client);
    assert_eq!(symbol_names(&mut client, "ext_disk_a"), vec!["ext_disk_a"]);
    assert!(symbol_names(&mut client, "ext_mem_b").is_empty());
    let closed = publishes_for(&notes, &fallback_uri);
    assert_eq!(closed.len(), 1);
    assert!(closed[0]["params"]["version"].is_null());
    assert_eq!(closed[0]["params"]["diagnostics"], json!([]));

    client.shutdown();
}

#[test]
fn test_refit_document_lifecycle_equal_versions_reopen_language_id_utf16_and_close() {
    let dir = TempDir::new("refit-doc-life");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("config.json");
    write_config(&config_path, "auto", &[], "");

    let doc_path = ws.join("doc.sv");
    let doc_uri = ext_uri(&doc_path);
    let text_v1 = "module doc;\n  logic undriven_sig;\nendmodule\n";
    let text_v2 = "module doc_renamed;\nendmodule\n";

    let root_uri = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root_uri.as_str()), json!({}));

    client.open(&doc_uri, "systemverilog", text_v1);
    let notes = barrier_notes(&mut client);
    let open_note = publishes_for(&notes, &doc_uri);
    assert_eq!(open_note.len(), 1);
    assert_eq!(open_note[0]["params"]["version"], 1);
    assert!(!codes(&open_note[0]["params"]["diagnostics"]).is_empty());

    // Equal-version replacement is accepted and takes effect immediately.
    client.change(&doc_uri, 1, text_v2);
    let notes = barrier_notes(&mut client);
    let changed = publishes_for(&notes, &doc_uri);
    assert_eq!(changed.len(), 1, "equal version change must publish: {notes:?}");
    assert_eq!(changed[0]["params"]["version"], 1);
    assert!(codes(&changed[0]["params"]["diagnostics"]).is_empty());
    assert_eq!(symbol_names(&mut client, "doc_renamed"), vec!["doc_renamed"]);
    assert!(symbol_names(&mut client, "module doc;").is_empty());
    assert!(workspace_symbols(&mut client, "doc")
        .iter()
        .all(|s| s["name"] != "doc"));

    // Older version is silently ignored: no publish and no state change.
    client.change(&doc_uri, 0, "module stale_doc;\n  logic x;\nendmodule\n");
    let notes = barrier_notes(&mut client);
    assert!(notes.is_empty(), "stale change must not publish: {notes:?}");
    assert!(symbol_names(&mut client, "stale_doc").is_empty());
    assert_eq!(symbol_names(&mut client, "doc_renamed"), vec!["doc_renamed"]);

    // Reopen the same key with the same client version replaces content.
    client.open(&doc_uri, "systemverilog", "module reopened;\nendmodule\n");
    let notes = barrier_notes(&mut client);
    let reopened = publishes_for(&notes, &doc_uri);
    assert_eq!(reopened.len(), 1);
    assert_eq!(reopened[0]["params"]["version"], 1);
    assert_eq!(symbol_names(&mut client, "reopened"), vec!["reopened"]);
    assert!(symbol_names(&mut client, "doc_renamed").is_empty());

    // Reopen same key/version with a different languageId changes dialect.
    let dialect_text = "module lang_doc;\n  class lang_sig;\nendmodule\n";
    client.open(&doc_uri, "systemverilog", dialect_text);
    let _ = barrier_notes(&mut client);
    let sv_names = all_symbol_names(&document_symbols(&mut client, &doc_uri));
    assert!(
        !sv_names.iter().any(|n| n == "lang_sig"),
        "SV names: {sv_names:?}"
    );

    client.open(&doc_uri, "verilog", dialect_text);
    let notes = barrier_notes(&mut client);
    let reopened = publishes_for(&notes, &doc_uri);
    assert_eq!(
        reopened.len(),
        1,
        "languageId change must republish: {notes:?}"
    );
    let v_names = all_symbol_names(&document_symbols(&mut client, &doc_uri));
    assert!(
        v_names.iter().any(|n| n == "lang_sig"),
        "Verilog names: {v_names:?}"
    );

    // UTF-16 positions after non-BMP characters use the cached line index.
    let utf16_text = "module utf16_doc;\n  /*中文😀*/ logic utf_sig;\n  assign /*😀*/ utf_sig = 1'b0;\n  localparam int X = /*😀*/ utf_sig;\nendmodule\n";
    let utf16_uri = ext_uri(&ws.join("utf16.sv"));
    client.open(&utf16_uri, "systemverilog", &utf16_text);
    let _ = barrier_notes(&mut client);
    let decl_pos = utf16_text.find("utf_sig").unwrap();
    let decl = utf16_text.find("logic utf_sig;").unwrap() + "logic ".len();
    assert_eq!(decl_pos, decl);
    // Hover directly on the declaration identifier after emoji/CJK text.
    let hov = hover(&mut client, &utf16_uri, &utf16_text, decl);
    assert!(!hov.is_null(), "hover at UTF-16 position failed: {hov}");
    // Definition from a use preceded by a non-BMP emoji on the same line.
    let use_sig = utf16_text.rfind("utf_sig").unwrap();
    let defs = definition(&mut client, &utf16_uri, &utf16_text, use_sig);
    assert_eq!(defs.len(), 1, "definition at UTF-16 position: {defs:?}");
    assert_eq!(defs[0]["uri"].as_str(), Some(utf16_uri.as_str()));

    // didClose clears diagnostics with version null.
    let bad_uri = ext_uri(&ws.join("bad_close.sv"));
    client.open(
        &bad_uri,
        "systemverilog",
        "module bad_close;\n  logic bad_sig;\nendmodule\n",
    );
    let notes = barrier_notes(&mut client);
    let bad_note = publishes_for(&notes, &bad_uri);
    assert_eq!(bad_note.len(), 1);
    assert!(!codes(&bad_note[0]["params"]["diagnostics"]).is_empty());

    client.close(&bad_uri);
    let notes = barrier_notes(&mut client);
    let closed = publishes_for(&notes, &bad_uri);
    assert_eq!(closed.len(), 1);
    assert!(closed[0]["params"]["version"].is_null());
    assert_eq!(closed[0]["params"]["diagnostics"], json!([]));

    client.shutdown();
}

#[test]
fn test_refit_dialect_hot_switch_completion_nav_codeaction_and_edit_diagnostics() {
    let dir = TempDir::new("refit-dialect");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("config.json");
    write_config(&config_path, "auto", &[], "");

    let root_uri = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root_uri.as_str()), json!({}));

    // Completion and dialect-sensitive navigation document.
    let kw_uri = ext_uri(&ws.join("kw.sv"));
    let kw_text = "module m;\n  logic x;\nendmodule\n";
    client.open(&kw_uri, "systemverilog", kw_text);
    let _ = barrier_notes(&mut client);
    assert!(completion_labels(&mut client, &kw_uri, 1, 3)
        .iter()
        .any(|l| l == "logic"));

    let dialect_text = "module dm;\n  class dm_sig;\n  logic unused_sig;\nendmodule\n";
    let dialect_uri = ext_uri(&ws.join("dm.sv"));
    client.open(&dialect_uri, "systemverilog", dialect_text);
    let _ = barrier_notes(&mut client);

    let auto_names = all_symbol_names(&document_symbols(&mut client, &dialect_uri));
    assert!(
        !auto_names.iter().any(|n| n == "dm_sig"),
        "unexpected SV symbols: {auto_names:?}"
    );
    // Code action quickfix for the undriven/unread signal works in auto mode.
    let unused = dialect_text.find("unused_sig").unwrap();
    assert!(!code_actions(&mut client, &dialect_uri, dialect_text, unused, unused + 10).is_empty());

    // Switch to forced verilog: no doc edit, caches must invalidate immediately.
    write_config(&config_path, "verilog", &[], "");
    let verilog_names = all_symbol_names(&document_symbols(&mut client, &dialect_uri));
    assert!(
        verilog_names.iter().any(|n| n == "dm_sig"),
        "verilog names: {verilog_names:?}"
    );
    assert!(!completion_labels(&mut client, &kw_uri, 1, 3)
        .iter()
        .any(|l| l == "logic"));
    assert!(!code_actions(&mut client, &dialect_uri, dialect_text, unused, unused + 10).is_empty());

    // Switch to forced systemverilog on a Verilog-tagged document.
    let v_uri = ext_uri(&ws.join("tagged.v"));
    client.open(&v_uri, "verilog", kw_text);
    let _ = barrier_notes(&mut client);
    assert!(!completion_labels(&mut client, &v_uri, 1, 3)
        .iter()
        .any(|l| l == "logic"));
    write_config(&config_path, "systemverilog", &[], "");
    assert!(completion_labels(&mut client, &v_uri, 1, 3)
        .iter()
        .any(|l| l == "logic"));
    let sv_names = all_symbol_names(&document_symbols(&mut client, &dialect_uri));
    assert!(
        !sv_names.iter().any(|n| n == "dm_sig"),
        "forced SV names: {sv_names:?}"
    );

    // Switch back to auto (bidirectional) and verify navigation/completion/code actions.
    write_config(&config_path, "auto", &[], "");
    assert!(completion_labels(&mut client, &kw_uri, 1, 3)
        .iter()
        .any(|l| l == "logic"));
    let auto_names_again = all_symbol_names(&document_symbols(&mut client, &dialect_uri));
    assert!(
        !auto_names_again.iter().any(|n| n == "dm_sig"),
        "auto names: {auto_names_again:?}"
    );
    assert!(!code_actions(&mut client, &dialect_uri, dialect_text, unused, unused + 10).is_empty());

    // Switch to verilog, then edit: diagnostics must reflect the new dialect.
    write_config(&config_path, "verilog", &[], "");
    let edited_v = "module dm;\n  class dm_sig;\n  logic unused_sig;\n  logic another_unused;\nendmodule\n";
    client.change(&dialect_uri, 2, edited_v);
    let notes = barrier_notes(&mut client);
    let dm_notes = publishes_for(&notes, &dialect_uri);
    assert_eq!(dm_notes.len(), 1);
    let v_codes = codes(&dm_notes[0]["params"]["diagnostics"]);
    assert!(!v_codes.is_empty(), "verilog edit diagnostics: {v_codes:?}");

    // Switch to systemverilog and edit again: the edited notification must use SV.
    write_config(&config_path, "systemverilog", &[], "");
    client.change(&dialect_uri, 3, edited_v);
    let notes = barrier_notes(&mut client);
    let dm_notes = publishes_for(&notes, &dialect_uri);
    assert_eq!(dm_notes.len(), 1);
    let sv_codes = codes(&dm_notes[0]["params"]["diagnostics"]);
    assert_ne!(
        sv_codes.len(),
        v_codes.len(),
        "dialect must change diagnostic outcome: v={v_codes:?} sv={sv_codes:?}"
    );

    // Switching dialect alone (with a navigation request in between) must not
    // push unrequested diagnostics, and must not swallow the next edit's diff.
    let child_uri = ext_uri(&ws.join("child.sv"));
    let parent_uri = ext_uri(&ws.join("top.sv"));
    let other_uri = ext_uri(&ws.join("other.sv"));
    write_file(&ws.join("child.sv"), "module child(input logic a);\nendmodule\n");
    let parent_text = "module top;\n  logic sig;\n  assign sig = 1'b0;\n  child u(.a(sig));\nendmodule\n";
    client.open(&parent_uri, "systemverilog", parent_text);
    let _ = barrier_notes(&mut client);
    client.open(&other_uri, "systemverilog", "module other;\n  logic z;\n  assign z = 1'b0;\n  wire w = z;\nendmodule\n");
    let _ = barrier_notes(&mut client);
    client.open(&child_uri, "systemverilog", "module child(input logic a, input logic b);\nendmodule\n");
    let notes = barrier_notes(&mut client);
    assert_eq!(
        codes(&publishes_for(&notes, &parent_uri)[0]["params"]["diagnostics"]),
        vec!["VLS005"]
    );

    write_config(&config_path, "verilog", &[], "");
    // Request reactive paths while switching dialect; no diagnostics pushed.
    let _ = hover(&mut client, &parent_uri, parent_text, parent_text.find("child").unwrap());
    let _ = workspace_symbols(&mut client, "child");
    let notes = barrier_notes(&mut client);
    assert!(notes.is_empty(), "dialect switch must not push diagnostics: {notes:?}");
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // Next edit under the new dialect still triggers the cross-file diff refresh.
    client.change(
        &child_uri,
        2,
        "module child(input logic a);\nendmodule\n",
    );
    let notes = barrier_notes(&mut client);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "parent refresh after dialect+edit: {notes:?}");
    assert!(codes(&parent_notes[0]["params"]["diagnostics"]).is_empty());
    assert!(publishes_for(&notes, &other_uri).is_empty());

    client.shutdown();
}

#[test]
fn test_refit_workspace_config_change_rebuilds_disk_index_and_drops_caches() {
    let dir = TempDir::new("refit-ws-config");
    let ws = dir.join("ws");
    let ext1 = dir.join("ext1");
    let ext2 = dir.join("ext2");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&ext1).unwrap();
    fs::create_dir_all(&ext2).unwrap();
    let config_path = dir.join("config.json");
    write_config(&config_path, "auto", &[path_key(&ext1)], "");

    let disk_file = ws.join("disk_mod.sv");
    write_file(&disk_file, "module disk_v1; endmodule\n");
    write_file(&ext1.join("h.svh"), "module header_ext1; endmodule\n");
    write_file(&ext2.join("h.svh"), "module header_ext2; endmodule\n");
    write_file(&ext1.join("prio.svh"), "module prio_ext1; endmodule\n");
    write_file(&ext2.join("prio.svh"), "module prio_ext2; endmodule\n");

    let root_uri = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root_uri.as_str()), json!({}));

    assert_eq!(symbol_names(&mut client, "disk_v1"), vec!["disk_v1"]);
    assert!(symbol_names(&mut client, "disk_v2").is_empty());

    // Disk snapshot is frozen without a workspace config change.
    write_file(&disk_file, "module disk_v2; endmodule\n");
    assert_eq!(symbol_names(&mut client, "disk_v1"), vec!["disk_v1"]);
    assert!(symbol_names(&mut client, "disk_v2").is_empty());

    // Changing includePaths (even for the same disk file key) rebuilds the
    // index, rereads disk, and discards old disk parse caches.
    write_config(&config_path, "auto", &[path_key(&ext2)], "");
    assert!(symbol_names(&mut client, "disk_v1").is_empty());
    assert_eq!(symbol_names(&mut client, "disk_v2"), vec!["disk_v2"]);

    let top_uri = ext_uri(&ws.join("top.sv"));
    let top_text = "`include \"h.svh\"\n`include \"prio.svh\"\nmodule top; endmodule\n";
    client.open(&top_uri, "systemverilog", top_text);
    let _ = barrier_notes(&mut client);
    assert_eq!(symbol_names(&mut client, "header_ext2"), vec!["header_ext2"]);
    assert!(symbol_names(&mut client, "header_ext1").is_empty());
    assert_eq!(symbol_names(&mut client, "prio_ext2"), vec!["prio_ext2"]);
    assert!(symbol_names(&mut client, "prio_ext1").is_empty());

    // Swapping includePaths order changes include resolution priority without
    // any document edit, and must be detected as a workspace config change.
    write_config(
        &config_path,
        "auto",
        &[path_key(&ext1), path_key(&ext2)],
        "",
    );
    assert_eq!(symbol_names(&mut client, "header_ext1"), vec!["header_ext1"]);
    assert!(symbol_names(&mut client, "header_ext2").is_empty());
    assert_eq!(symbol_names(&mut client, "prio_ext1"), vec!["prio_ext1"]);
    assert!(symbol_names(&mut client, "prio_ext2").is_empty());

    // Switching filelist path rebuilds and re-reads filelist sources.
    write_file(&ws.join("files1.f"), "../outside_old.sv\n");
    write_file(&dir.join("outside_old.sv"), "module old_fl_mod; endmodule\n");
    write_file(&ws.join("files2.f"), "../outside_new.sv\n");
    write_file(&dir.join("outside_new.sv"), "module new_fl_mod; endmodule\n");
    let ws_cfg = dir.join("ws_cfg.json");
    write_config(&ws_cfg, "auto", &[], "files1.f");
    let mut fresh = LspClient::spawn(&ws_cfg);
    fresh.initialize_with_root(Some(root_uri.as_str()), json!({}));
    assert_eq!(symbol_names(&mut fresh, "old_fl_mod"), vec!["old_fl_mod"]);
    assert!(symbol_names(&mut fresh, "new_fl_mod").is_empty());

    // Same filelist path rewritten in place is frozen (no auto-watch).
    write_file(&ws.join("files1.f"), "../outside_new.sv\n");
    assert_eq!(symbol_names(&mut fresh, "old_fl_mod"), vec!["old_fl_mod"]);
    assert!(symbol_names(&mut fresh, "new_fl_mod").is_empty());

    // Changing the configured filelist path does rebuild and reread.
    write_config(&ws_cfg, "auto", &[], "files2.f");
    assert!(symbol_names(&mut fresh, "old_fl_mod").is_empty());
    assert_eq!(symbol_names(&mut fresh, "new_fl_mod"), vec!["new_fl_mod"]);

    fresh.shutdown();
    client.shutdown();
}

#[test]
fn test_refit_incremental_module_table_cross_file_updates_and_no_extra_pushes() {
    let dir = TempDir::new("refit-table");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("config.json");
    write_config(&config_path, "auto", &[], "");

    write_file(&ws.join("child.sv"), "module child(input logic p);\nendmodule\n");
    let root_uri = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root_uri.as_str()), json!({}));

    let parent_uri = ext_uri(&ws.join("parent.sv"));
    let parent_text = "module parent;\n  logic s;\n  assign s = 1'b0;\n  child u(.p(s));\nendmodule\n";
    let other_uri = ext_uri(&ws.join("other.sv"));
    let other_text = "module other;\n  logic z;\n  assign z = 1'b0;\n  wire w = z;\nendmodule\n";
    let child_uri = ext_uri(&ws.join("child.sv"));
    let dup_uri = ext_uri(&ws.join("dup.sv"));

    client.open(&other_uri, "systemverilog", other_text);
    let _ = barrier_notes(&mut client);
    client.open(&parent_uri, "systemverilog", parent_text);
    let notes = barrier_notes(&mut client);
    assert!(codes(&publishes_for(&notes, &parent_uri)[0]["params"]["diagnostics"]).is_empty());

    // Open child override adds port q => parent VLS005.
    let child_v1 = "module child(input logic p, output logic q);\nendmodule\n";
    client.open(&child_uri, "systemverilog", child_v1);
    let notes = barrier_notes(&mut client);
    assert_eq!(
        codes(&publishes_for(&notes, &parent_uri)[0]["params"]["diagnostics"]),
        vec!["VLS005"]
    );
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // Port rename p -> r must propagate to parent.
    let child_renamed = "module child(input logic r, output logic q);\nendmodule\n";
    client.change(&child_uri, 2, child_renamed);
    let notes = barrier_notes(&mut client);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "port rename refresh: {notes:?}");
    assert!(!codes(&parent_notes[0]["params"]["diagnostics"]).is_empty());
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // Direction change must propagate even though port names/count stay equal.
    let child_direction = "module child(output logic r, output logic q);\nendmodule\n";
    client.change(&child_uri, 3, child_direction);
    let notes = barrier_notes(&mut client);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "direction change refresh: {notes:?}");
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // Duplicate definition appears => conservative duplicate status.
    client.open(
        &dup_uri,
        "systemverilog",
        "module child(input logic z);\nendmodule\n",
    );
    let notes = barrier_notes(&mut client);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "duplicate appear refresh: {notes:?}");
    assert!(codes(&parent_notes[0]["params"]["diagnostics"]).is_empty());
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // Duplicate disappears on close => unique memory override restored.
    client.close(&dup_uri);
    let notes = barrier_notes(&mut client);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "duplicate close refresh: {notes:?}");
    assert!(!codes(&parent_notes[0]["params"]["diagnostics"]).is_empty());
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // Position-only move keeps semantic signature unchanged: no parent push.
    let child_moved = "\n\n\nmodule child(output logic r, output logic q);\nendmodule\n";
    client.change(&child_uri, 4, child_moved);
    let notes = barrier_notes(&mut client);
    let child_notes = publishes_for(&notes, &child_uri);
    assert_eq!(child_notes.len(), 1, "moved child publishes own change: {notes:?}");
    assert!(
        publishes_for(&notes, &parent_uri).is_empty(),
        "position-only move must not push parent: {notes:?}"
    );
    assert!(publishes_for(&notes, &other_uri).is_empty());

    // Closing child restores disk text signature (only p) => parent clean.
    client.close(&child_uri);
    let notes = barrier_notes(&mut client);
    let parent_notes = publishes_for(&notes, &parent_uri);
    assert_eq!(parent_notes.len(), 1, "close restore refresh: {notes:?}");
    assert!(codes(&parent_notes[0]["params"]["diagnostics"]).is_empty());
    let child_closed = publishes_for(&notes, &child_uri);
    assert_eq!(child_closed.len(), 1);
    assert!(child_closed[0]["params"]["version"].is_null());
    assert!(publishes_for(&notes, &other_uri).is_empty());

    client.shutdown();
}
