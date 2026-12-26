mod common;

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use common::{config_value, LspClient, TempDir};
use verilog_lang_server::position::LineIndex;
use verilog_lang_server::workspace::path_to_uri;

fn write_file(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn pos_at(text: &str, offset: usize) -> Value {
    let p = LineIndex::new(text).byte_to_position(text, offset);
    json!({ "line": p.line, "character": p.character })
}

fn prepare(client: &mut LspClient, uri: &str, text: &str, offset: usize) -> Value {
    let resp = client.request(
        "textDocument/prepareRename",
        json!({
            "textDocument": { "uri": uri },
            "position": pos_at(text, offset)
        }),
    );
    assert!(
        resp.get("error").is_none(),
        "prepareRename failed unexpectedly: {resp}"
    );
    resp["result"].clone()
}

fn rename_raw(
    client: &mut LspClient,
    uri: &str,
    text: &str,
    offset: usize,
    new_name: &str,
) -> Value {
    client.request(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": uri },
            "position": pos_at(text, offset),
            "newName": new_name
        }),
    )
}

fn apply_workspace_edit(
    texts: &HashMap<String, String>,
    edit: &Value,
) -> HashMap<String, String> {
    let mut out = texts.clone();
    let changes = edit["changes"].as_object().expect("changes object");
    for (uri, edits) in changes {
        let text = texts.get(uri).unwrap_or_else(|| panic!("missing text for {uri}"));
        let li = LineIndex::new(text);
        let mut spans: Vec<(usize, usize, String)> = edits
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                let s = li
                    .position_to_byte(
                        text,
                        lsp_types::Position::new(
                            e["range"]["start"]["line"].as_u64().unwrap() as u32,
                            e["range"]["start"]["character"].as_u64().unwrap() as u32,
                        ),
                    )
                    .unwrap();
                let t = li
                    .position_to_byte(
                        text,
                        lsp_types::Position::new(
                            e["range"]["end"]["line"].as_u64().unwrap() as u32,
                            e["range"]["end"]["character"].as_u64().unwrap() as u32,
                        ),
                    )
                    .unwrap();
                (s, t, e["newText"].as_str().unwrap().to_string())
            })
            .collect();
        spans.sort_by_key(|s| core::cmp::Reverse(s.0));
        let mut new_text = text.clone();
        for (s, t, rep) in spans {
            new_text.replace_range(s..t, &rep);
        }
        out.insert(uri.clone(), new_text);
    }
    out
}

fn start_root(dir: &TempDir) -> (PathBuf, LspClient) {
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("config.json");
    write_file(
        &config_path,
        &serde_json::to_string(&config_value(4, false, true, true, true, "auto")).unwrap(),
    );
    let root = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root.as_str()), json!({}));
    (ws, client)
}

use std::path::PathBuf;

#[test]
fn test_rename_capabilities_and_refactor_hot_switch() {
    let dir = TempDir::new("p3-rename-switch");
    let (ws, client) = start_root(&dir);
    let _ = ws;
    // We cannot inspect initialize result via helper; open a fresh client for capabilities.
    drop(client);
    let config_path = dir.join("cfg.json");
    let mut cfg = config_value(4, false, true, true, true, "auto");
    cfg["features"]["refactor"] = json!(false);
    write_file(&config_path, &serde_json::to_string(&cfg).unwrap());
    let mut client = LspClient::spawn(&config_path);
    let init = client.request(
        "initialize",
        json!({
            "processId": null,
            "rootUri": null,
            "capabilities": {},
            "initializationOptions": {}
        }),
    );
    let caps = &init["result"]["capabilities"];
    assert_eq!(caps["renameProvider"]["prepareProvider"], true);
    assert_eq!(caps["codeActionProvider"]["codeActionKinds"], json!(["quickfix"]));
    assert_eq!(caps["completionProvider"]["triggerCharacters"], json!(["`", "."]));
    client.notify("initialized", json!({}));

    let uri = "file:///workspace/switch.sv";
    let text = "module m;\n  logic a;\n  assign a = 1'b0;\nendmodule\n";
    let a = text.find("logic a;").unwrap() + 6;
    client.open(uri, "systemverilog", text);
    assert!(prepare(&mut client, uri, text, a).is_null());
    assert!(rename_raw(&mut client, uri, text, a, "b")["result"].is_null());
    let actions = client.request(
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": uri },
            "range": { "start": pos_at(text, a), "end": pos_at(text, a) },
            "context": { "diagnostics": [], "only": ["quickfix"] }
        }),
    );
    assert_eq!(actions["result"], json!([]));

    // Hot enable refactor in the same process.
    cfg["features"]["refactor"] = json!(true);
    write_file(&config_path, &serde_json::to_string(&cfg).unwrap());
    let prep = prepare(&mut client, uri, text, a);
    assert_eq!(prep["range"], json!({"start": pos_at(text, a), "end": pos_at(text, a + 1)}));
    assert_eq!(prep["placeholder"], "a");
    let resp = rename_raw(&mut client, uri, text, a, "b");
    assert!(resp.get("error").is_none(), "{resp}");
    assert!(resp["result"]["changes"][uri].is_array());

    // Hot disable again.
    cfg["features"]["refactor"] = json!(false);
    write_file(&config_path, &serde_json::to_string(&cfg).unwrap());
    assert!(prepare(&mut client, uri, text, a).is_null());
    assert!(rename_raw(&mut client, uri, text, a, "b")["result"].is_null());
    client.shutdown();
}

#[test]
fn test_rename_cross_file_module_port_macro_and_comma_instances() {
    let dir = TempDir::new("p3-rename-cross");
    let (ws, mut client) = start_root(&dir);
    let sub_path = ws.join("sub.sv");
    let top_path = ws.join("top.sv");
    let sub_text = "module sub #(parameter int W = 8) (\n  input logic [W-1:0] a,\n  output logic [W-1:0] y\n);\n  assign y = a;\nendmodule\n";
    let top_text = "`define OLD_MACRO 1\nmodule top;\n  logic [7:0] sig;\n  logic [7:0] w;\n  logic [7:0] z;\n  assign sig = 8'h0;\n  sub #(.W(8)) u1(.a(sig), .y(w)), u2(.a(sig), .y(z));\n  localparam int M = `OLD_MACRO;\nendmodule\n";
    write_file(&sub_path, sub_text);
    write_file(&top_path, top_text);
    let sub_uri = path_to_uri(&sub_path).as_str().to_string();
    let top_uri = path_to_uri(&top_path).as_str().to_string();
    client.open(&sub_uri, "systemverilog", sub_text);
    client.open(&top_uri, "systemverilog", top_text);

    // prepare module name & rename across both files.
    let mod_off = sub_text.find("module sub").unwrap() + 7;
    let prep = prepare(&mut client, &sub_uri, sub_text, mod_off);
    assert_eq!(prep["placeholder"], "sub");
    assert_eq!(prep["range"]["start"], pos_at(sub_text, mod_off));
    let resp = rename_raw(&mut client, &sub_uri, sub_text, mod_off, "next_mod");
    assert!(resp.get("error").is_none(), "{resp}");
    let mut texts = HashMap::new();
    texts.insert(sub_uri.clone(), sub_text.to_string());
    texts.insert(top_uri.clone(), top_text.to_string());
    let edited = apply_workspace_edit(&texts, &resp["result"]);
    assert!(edited[&sub_uri].contains("module next_mod"));
    assert!(edited[&top_uri].contains("next_mod #(.W(8)) u1"));
    assert_eq!(
        edited[&top_uri].matches("next_mod").count(),
        1,
        "comma instance type appears once"
    );

    // Port rename on comma multi-instance: both u1 and u2 connections edited.
    let p2 = top_text.rfind(".a(sig)").unwrap() + 1;
    let prep = prepare(&mut client, &top_uri, top_text, p2);
    assert_eq!(prep["placeholder"], "a");
    let resp = rename_raw(&mut client, &top_uri, top_text, p2, "next_p");
    assert!(resp.get("error").is_none(), "{resp}");
    let edited2 = apply_workspace_edit(&texts, &resp["result"]);
    assert!(edited2[&sub_uri].contains("input logic [W-1:0] next_p"));
    assert!(edited2[&sub_uri].contains("assign y = next_p;"));
    assert_eq!(edited2[&top_uri].matches(".next_p(sig)").count(), 2);
    assert!(!edited2[&top_uri].contains(".a(sig)"));

    // Macro rename preserves backtick and updates declaration/use.
    let macro_use = top_text.find("`OLD_MACRO").unwrap() + 2;
    let prep = prepare(&mut client, &top_uri, top_text, macro_use);
    assert_eq!(prep["placeholder"], "OLD_MACRO");
    assert_eq!(
        prep["range"]["start"],
        pos_at(top_text, top_text.find("`OLD_MACRO").unwrap() + 1)
    );
    let resp = rename_raw(&mut client, &top_uri, top_text, macro_use, "next_macro");
    assert!(resp.get("error").is_none(), "{resp}");
    let edited3 = apply_workspace_edit(&texts, &resp["result"]);
    assert!(edited3[&top_uri].contains("`define next_macro 1"));
    assert!(edited3[&top_uri].contains("= `next_macro;"));

    // Parameter rename rejected because instantiations use #(...).
    let w_off = sub_text.find("parameter int W").unwrap() + "parameter int ".len();
    assert!(prepare(&mut client, &sub_uri, sub_text, w_off).is_null());
    let resp = rename_raw(&mut client, &sub_uri, sub_text, w_off, "next_w");
    assert_eq!(resp["error"]["code"], -32602);

    // Same-name rename returns empty WorkspaceEdit.
    let sig_off = top_text.find("logic [7:0] sig").unwrap() + "logic [7:0] ".len();
    let resp = rename_raw(&mut client, &top_uri, top_text, sig_off, "sig");
    assert!(resp.get("error").is_none(), "{resp}");
    assert_eq!(resp["result"]["changes"], json!({}));

    // Invalid identifier and keyword rejected.
    for bad in ["1bad", "has space", "logic", ""] {
        let resp = rename_raw(&mut client, &top_uri, top_text, sig_off, bad);
        assert_eq!(resp["error"]["code"], -32602, "bad name {bad:?}: {resp}");
    }

    client.shutdown();
}

#[test]
fn test_rename_implicit_port_and_host_signal_expansion() {
    let dir = TempDir::new("p3-rename-implicit");
    let (ws, mut client) = start_root(&dir);
    let sub_path = ws.join("sub.sv");
    let top_path = ws.join("top.sv");
    let sub_text = "module sub(input logic p, input logic q);\nendmodule\n";
    let top_text = "module top;\n  logic p;\n  logic q;\n  sub u(.p, .q);\nendmodule\n";
    write_file(&sub_path, sub_text);
    write_file(&top_path, top_text);
    let sub_uri = path_to_uri(&sub_path).as_str().to_string();
    let top_uri = path_to_uri(&top_path).as_str().to_string();
    client.open(&sub_uri, "systemverilog", sub_text);
    client.open(&top_uri, "systemverilog", top_text);
    let mut texts = HashMap::new();
    texts.insert(sub_uri.clone(), sub_text.to_string());
    texts.insert(top_uri.clone(), top_text.to_string());

    // Rename child port p -> next_p: implicit `.p` expands to `.next_p(p)`.
    let port_off = sub_text.find("logic p").unwrap() + "logic ".len();
    let resp = rename_raw(&mut client, &sub_uri, sub_text, port_off, "next_p");
    assert!(resp.get("error").is_none(), "{resp}");
    let edited = apply_workspace_edit(&texts, &resp["result"]);
    assert_eq!(
        edited[&top_uri],
        "module top;\n  logic p;\n  logic q;\n  sub u(.next_p(p), .q);\nendmodule\n"
    );
    assert!(edited[&sub_uri].contains("input logic next_p"));

    // Rename host signal p -> next_sig: implicit `.p` expands to `.p(next_sig)`.
    let sig_off = top_text.find("logic p;").unwrap() + "logic ".len();
    let resp = rename_raw(&mut client, &top_uri, top_text, sig_off, "next_sig");
    assert!(resp.get("error").is_none(), "{resp}");
    let edited2 = apply_workspace_edit(&texts, &resp["result"]);
    assert_eq!(
        edited2[&top_uri],
        "module top;\n  logic next_sig;\n  logic q;\n  sub u(.p(next_sig), .q);\nendmodule\n"
    );
    client.shutdown();
}

#[test]
fn test_rename_rejects_wildcard_override_conflicts_and_conditional_modules() {
    let dir = TempDir::new("p3-rename-reject");
    let (ws, mut client) = start_root(&dir);
    let wild_path = ws.join("wild.sv");
    let wild_text = "module wmod(input logic p, input logic q);\nendmodule\nmodule wtop;\n  logic p;\n  logic q;\n  wmod u(.*);\nendmodule\n";
    write_file(&wild_path, wild_text);
    let wild_uri = path_to_uri(&wild_path).as_str().to_string();
    client.open(&wild_uri, "systemverilog", wild_text);
    // wildcard `.*`: module-level signal rename rejected and prepare null.
    let p_off = wild_text.find("logic p;").unwrap() + 6;
    assert!(prepare(&mut client, &wild_uri, wild_text, p_off).is_null());
    let resp = rename_raw(&mut client, &wild_uri, wild_text, p_off, "next_sig");
    assert_eq!(resp["error"]["code"], -32602);

    // Host actual inside #(...) override is conservatively rejected.
    let ovr_path = ws.join("ovr.sv");
    let ovr_text = "module subp #(parameter int W = 1) (input logic a);\nendmodule\nmodule otop;\n  parameter int P = 2;\n  logic a;\n  subp #(.W(P)) u(.a(a));\nendmodule\n";
    write_file(&ovr_path, ovr_text);
    let ovr_uri = path_to_uri(&ovr_path).as_str().to_string();
    client.open(&ovr_uri, "systemverilog", ovr_text);
    let host_off = ovr_text.find("parameter int P").unwrap() + "parameter int ".len();
    assert!(prepare(&mut client, &ovr_uri, ovr_text, host_off).is_null());
    let resp = rename_raw(&mut client, &ovr_uri, ovr_text, host_off, "next_sig");
    assert_eq!(resp["error"]["code"], -32602);

    // Same-scope duplicate and outer->inner capture rejections.
    let scope_path = ws.join("scope.sv");
    let scope_text = "module sm;\n  logic a;\n  logic b;\n  logic c;\n  function automatic int f(input int x);\n    int y;\n    begin\n      y = a + b + x;\n    end\n  endfunction\n  assign a = 1'b0;\n  assign b = 1'b0;\n  assign c = 1'b0;\nendmodule\n";
    write_file(&scope_path, scope_text);
    let scope_uri = path_to_uri(&scope_path).as_str().to_string();
    client.open(&scope_uri, "systemverilog", scope_text);
    // same scope existing b is rejected at rename time (prepare only checks target).
    let a_off = scope_text.find("logic a;").unwrap() + 6;
    assert!(prepare(&mut client, &scope_uri, scope_text, a_off).is_object());
    let resp = rename_raw(&mut client, &scope_uri, scope_text, a_off, "b");
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
    // outer a -> y captured by inner local y declared in function scope
    let resp = rename_raw(&mut client, &scope_uri, scope_text, a_off, "y");
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
    // local x -> b captures outer b reference inside function? b not referenced inside; x->b: b referenced inside function -> reject
    let x_off = scope_text.find("input int x").unwrap() + "input int ".len();
    let resp = rename_raw(&mut client, &scope_uri, scope_text, x_off, "b");
    assert_eq!(resp["error"]["code"], -32602, "{resp}");

    // Conditional module and duplicate module rejections.
    let cond_path = ws.join("cond.sv");
    let cond_text = "`ifdef X\nmodule cmod; endmodule\n`endif\n";
    write_file(&cond_path, cond_text);
    let cond_uri = path_to_uri(&cond_path).as_str().to_string();
    client.open(&cond_uri, "systemverilog", cond_text);
    let cmod_off = cond_text.find("module cmod").unwrap() + 7;
    assert!(prepare(&mut client, &cond_uri, cond_text, cmod_off).is_null());
    let resp = rename_raw(&mut client, &cond_uri, cond_text, cmod_off, "next_mod");
    assert_eq!(resp["error"]["code"], -32602);

    let dup1_path = ws.join("dup1.sv");
    let dup2_path = ws.join("dup2.sv");
    let dup1 = "module dmod; endmodule\n";
    let dup2 = "module dmod; endmodule\n";
    write_file(&dup1_path, dup1);
    write_file(&dup2_path, dup2);
    let dup1_uri = path_to_uri(&dup1_path).as_str().to_string();
    let dup2_uri = path_to_uri(&dup2_path).as_str().to_string();
    client.open(&dup1_uri, "systemverilog", dup1);
    client.open(&dup2_uri, "systemverilog", dup2);
    let dmod_off = dup1.find("module dmod").unwrap() + 7;
    assert!(prepare(&mut client, &dup1_uri, dup1, dmod_off).is_null());

    // Cross-file dialect keyword validation: module in .v renamed to `logic` while caller in .sv.
    let dv_path = ws.join("dialect.v");
    let dsv_path = ws.join("dialect.sv");
    let dv_text = "module dmodv; endmodule\n";
    let dsv_text = "module caller; dmodv u(); endmodule\n";
    write_file(&dv_path, dv_text);
    write_file(&dsv_path, dsv_text);
    let dv_uri = path_to_uri(&dv_path).as_str().to_string();
    let dsv_uri = path_to_uri(&dsv_path).as_str().to_string();
    client.open(&dv_uri, "verilog", dv_text);
    client.open(&dsv_uri, "systemverilog", dsv_text);
    let dmv_off = dv_text.find("module dmodv").unwrap() + 7;
    let resp = rename_raw(&mut client, &dv_uri, dv_text, dmv_off, "logic");
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
    // non-symbol positions prepare null.
    let comment_pos = wild_text.find("//").unwrap_or(0);
    let _ = comment_pos;
    let kw_pos = wild_text.find("module wtop").unwrap();
    assert!(prepare(&mut client, &wild_uri, wild_text, kw_pos).is_null());

    // Invalid positions return -32602 and server survives.
    let resp = client.request(
        "textDocument/prepareRename",
        json!({
            "textDocument": { "uri": wild_uri },
            "position": { "line": 99, "character": 0 }
        }),
    );
    assert_eq!(resp["error"]["code"], -32602);
    assert!(prepare(&mut client, &wild_uri, wild_text, wild_text.find("logic q;").unwrap() + 6).is_null());
    client.shutdown();
}

#[test]
fn test_rename_param_function_duplicate_macro_and_wildcard_caller() {
    let dir = TempDir::new("p3-rename-extra");
    let (ws, mut client) = start_root(&dir);
    let mod_path = ws.join("mod_extra.sv");
    let top_path = ws.join("top_extra.sv");
    let mod_text = "module mod_extra #(parameter int W = 8) (input logic [W-1:0] a);\n  function automatic int f(input int x);\n    return x + 1;\n  endfunction\n  task automatic t(input int x);\n    begin\n    end\n  endtask\n  logic y;\n  assign y = f(1);\nendmodule\n";
    let top_text = "module top_extra;\n  logic [7:0] s;\n  mod_extra u(.a(s));\nendmodule\n";
    write_file(&mod_path, mod_text);
    write_file(&top_path, top_text);
    let mod_uri = path_to_uri(&mod_path).as_str().to_string();
    let top_uri = path_to_uri(&top_path).as_str().to_string();
    client.open(&mod_uri, "systemverilog", mod_text);
    client.open(&top_uri, "systemverilog", top_text);
    let mut texts = HashMap::new();
    texts.insert(mod_uri.clone(), mod_text.to_string());
    texts.insert(top_uri.clone(), top_text.to_string());

    // Parameter rename allowed when no # override exists.
    let w_off = mod_text.find("parameter int W").unwrap() + "parameter int ".len();
    assert!(prepare(&mut client, &mod_uri, mod_text, w_off).is_object());
    let resp = rename_raw(&mut client, &mod_uri, mod_text, w_off, "next_param");
    assert!(resp.get("error").is_none(), "{resp}");
    let edited = apply_workspace_edit(&texts, &resp["result"]);
    assert!(edited[&mod_uri].contains("parameter int next_param"));
    assert!(edited[&mod_uri].contains("input logic [next_param-1:0] a"));

    // Function and task renames edit declarations and call sites.
    let f_off = mod_text.find("int f(").unwrap() + 4;
    let resp = rename_raw(&mut client, &mod_uri, mod_text, f_off, "next_fn");
    assert!(resp.get("error").is_none(), "{resp}");
    let edited2 = apply_workspace_edit(&texts, &resp["result"]);
    assert!(edited2[&mod_uri].contains("function automatic int next_fn"));
    assert!(edited2[&mod_uri].contains("assign y = next_fn(1);"));
    let t_off = mod_text.find("t(input int x)").unwrap();
    let resp = rename_raw(&mut client, &mod_uri, mod_text, t_off, "next_task");
    assert!(resp.get("error").is_none(), "{resp}");
    let edited3 = apply_workspace_edit(&texts, &resp["result"]);
    assert!(edited3[&mod_uri].contains("task automatic next_task"));

    // Duplicate macro definitions reject prepare/rename.
    let m1 = "`define DUP 1\nmodule ma; endmodule\n";
    let m2 = "`define DUP 2\nmodule mb; endmodule\n";
    let m1_uri = path_to_uri(&ws.join("m1.sv")).as_str().to_string();
    let m2_uri = path_to_uri(&ws.join("m2.sv")).as_str().to_string();
    client.open(&m1_uri, "systemverilog", m1);
    client.open(&m2_uri, "systemverilog", m2);
    let dup_off = m1.find("DUP").unwrap();
    assert!(prepare(&mut client, &m1_uri, m1, dup_off).is_null());
    let resp = rename_raw(&mut client, &m1_uri, m1, dup_off, "next_macro");
    assert_eq!(resp["error"]["code"], -32602);

    // Port rename rejected when any caller instantiates with wildcard .*.
    let wsub = "module wsub(input logic p); endmodule\n";
    let wtop = "module wtop;\n  logic p;\n  wsub u(.*);\nendmodule\n";
    let wsub_uri = path_to_uri(&ws.join("wsub.sv")).as_str().to_string();
    let wtop_uri = path_to_uri(&ws.join("wtop.sv")).as_str().to_string();
    client.open(&wsub_uri, "systemverilog", wsub);
    client.open(&wtop_uri, "systemverilog", wtop);
    let p_off = wsub.find("logic p").unwrap() + "logic ".len();
    assert!(prepare(&mut client, &wsub_uri, wsub, p_off).is_null());
    let resp = rename_raw(&mut client, &wsub_uri, wsub, p_off, "next_p");
    assert_eq!(resp["error"]["code"], -32602);

    client.shutdown();
}

#[test]
fn test_rename_portconn_three_files_includes_submodule_implicit_host() {
    let dir = TempDir::new("p3-rename-3file");
    let (ws, mut client) = start_root(&dir);
    let deep_text = "module deep_leaf(input logic old_p, output logic z);\n  assign z = old_p;\nendmodule\n";
    let mid_text = "module mid(input logic old_p, output logic z);\n  deep_leaf dl(.old_p, .z(z));\nendmodule\n";
    let top_text = "module top_imp(input logic s, output logic z);\n  mid m0(.old_p(s), .z(z));\nendmodule\n";
    for (name, text) in [("deep_leaf.sv", deep_text), ("mid.sv", mid_text), ("top_imp.sv", top_text)] {
        write_file(&ws.join(name), text);
    }
    let deep_uri = path_to_uri(&ws.join("deep_leaf.sv")).as_str().to_string();
    let mid_uri = path_to_uri(&ws.join("mid.sv")).as_str().to_string();
    let top_uri = path_to_uri(&ws.join("top_imp.sv")).as_str().to_string();
    client.open(&deep_uri, "systemverilog", deep_text);
    client.open(&mid_uri, "systemverilog", mid_text);
    client.open(&top_uri, "systemverilog", top_text);
    let mut texts = HashMap::new();
    texts.insert(deep_uri.clone(), deep_text.to_string());
    texts.insert(mid_uri.clone(), mid_text.to_string());
    texts.insert(top_uri.clone(), top_text.to_string());

    // Initiate from caller PortConn `.old_p(s)` in top_imp.sv.
    let top_port = top_text.find(".old_p(s)").unwrap() + 1;
    assert_eq!(prepare(&mut client, &top_uri, top_text, top_port)["placeholder"], "old_p");
    let resp = rename_raw(&mut client, &top_uri, top_text, top_port, "next_p");
    assert!(resp.get("error").is_none(), "{resp}");
    let edited_topconn = apply_workspace_edit(&texts, &resp["result"]);
    assert_eq!(edited_topconn[&deep_uri], deep_text, "deep_leaf untouched");
    assert_eq!(
        edited_topconn[&mid_uri],
        "module mid(input logic next_p, output logic z);\n  deep_leaf dl(.old_p(next_p), .z(z));\nendmodule\n"
    );
    assert_eq!(
        edited_topconn[&top_uri],
        "module top_imp(input logic s, output logic z);\n  mid m0(.next_p(s), .z(z));\nendmodule\n"
    );

    // Initiate from Port declaration in mid.sv: must produce the same edits.
    let mid_port = mid_text.find("logic old_p").unwrap() + "logic ".len();
    assert_eq!(prepare(&mut client, &mid_uri, mid_text, mid_port)["placeholder"], "old_p");
    let resp2 = rename_raw(&mut client, &mid_uri, mid_text, mid_port, "next_p");
    assert!(resp2.get("error").is_none(), "{resp2}");
    let edited_port = apply_workspace_edit(&texts, &resp2["result"]);
    assert_eq!(edited_port, edited_topconn, "PortConn and Port entries must produce equivalent safe edits");

    // Apply edited mid/top and verify bindings have no dangling old_p port reference.
    client.change(&mid_uri, 2, &edited_port[&mid_uri]);
    client.change(&top_uri, 2, &edited_port[&top_uri]);
    let _ = client.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": "file:///__rename_barrier__.sv" } }),
    );
    client.take_notifications();
    let new_top_text = &edited_port[&top_uri];
    let new_mid_text = &edited_port[&mid_uri];
    let new_top_port = new_top_text.find(".next_p(s)").unwrap() + 1;
    let defs = client.request(
        "textDocument/definition",
        json!({
            "textDocument": { "uri": top_uri },
            "position": pos_at(new_top_text, new_top_port)
        }),
    );
    assert!(defs.get("error").is_none(), "{defs}");
    assert_eq!(
        defs["result"][0]["uri"], mid_uri,
        "top renamed port must bind to mid's next_p declaration: {defs}"
    );
    let mid_host_use = new_mid_text.find(".old_p(next_p)").unwrap() + ".old_p(".len();
    let defs_mid = client.request(
        "textDocument/definition",
        json!({
            "textDocument": { "uri": mid_uri },
            "position": pos_at(new_mid_text, mid_host_use)
        }),
    );
    assert!(defs_mid.get("error").is_none(), "{defs_mid}");
    assert_eq!(
        defs_mid["result"][0]["uri"], mid_uri,
        "expanded .old_p(next_p) host actual must bind to mid next_p port: {defs_mid}"
    );
    client.shutdown();
}

#[test]
fn test_rename_conflicts_and_captures_rejected_without_edits() {
    let dir = TempDir::new("p3-rename-conflicts");
    let (ws, mut client) = start_root(&dir);
    let mut cases: Vec<(&str, String, &str, &str)> = Vec::new();
    cases.push((
        "dup_port.sv",
        "module mp(input logic old_p, output logic next_p);\n  assign next_p = old_p;\nendmodule\n".to_string(),
        "input logic old_p",
        "next_p",
    ));
    cases.push((
        "port_sig.sv",
        "module ps(input logic old_p, output logic y);\n  logic next_p;\n  assign y = old_p & next_p;\n  assign next_p = 1'b0;\nendmodule\n".to_string(),
        "input logic old_p",
        "next_p",
    ));
    cases.push((
        "port_capture.sv",
        "module cp(input logic old_p, output logic y);\n  always_comb begin\n    logic next_p;\n    next_p = 1'b0;\n    y = old_p & next_p;\n  end\nendmodule\n".to_string(),
        "input logic old_p",
        "next_p",
    ));
    let mut opened: Vec<(String, String, String)> = Vec::new();
    for (fname, text, anchor, new_name) in &cases {
        let path = ws.join(fname);
        write_file(&path, text);
        let uri = path_to_uri(&path).as_str().to_string();
        client.open(&uri, "systemverilog", text);
        let off = text.find(anchor).unwrap() + anchor.rfind("old_p").unwrap();
        let resp = rename_raw(&mut client, &uri, text, off, new_name);
        assert_eq!(
            resp["error"]["code"], -32602,
            "{fname} must be rejected with InvalidParams, no edit: {resp}"
        );
        assert!(resp.get("result").is_none() || resp["result"].is_null());
        opened.push((uri, text.clone(), new_name.to_string()));
    }
    let _ = opened;

    // Duplicate module target name collision.
    let mod_path = ws.join("mod_collide.sv");
    let mod_text = "module m_a; endmodule\nmodule m_b; endmodule\n";
    write_file(&mod_path, mod_text);
    let mod_uri = path_to_uri(&mod_path).as_str().to_string();
    client.open(&mod_uri, "systemverilog", mod_text);
    let m_a = mod_text.find("module m_a").unwrap() + 7;
    let resp = rename_raw(&mut client, &mod_uri, mod_text, m_a, "m_b");
    assert_eq!(resp["error"]["code"], -32602, "{resp}");

    // Duplicate macro target name collision.
    let mac_path = ws.join("mac_collide.sv");
    let mac_text = "`define MAC_A 1\n`define MAC_B 2\nmodule mm; endmodule\n";
    write_file(&mac_path, mac_text);
    let mac_uri = path_to_uri(&mac_path).as_str().to_string();
    client.open(&mac_uri, "systemverilog", mac_text);
    let mac_a = mac_text.find("MAC_A").unwrap();
    let resp = rename_raw(&mut client, &mac_uri, mac_text, mac_a, "MAC_B");
    assert_eq!(resp["error"]["code"], -32602, "{resp}");

    // Conditional-compilation caller rejects port rename (also prepare null).
    let csub = "module csub(input logic p); endmodule\n";
    let ctop_cond = "module ctop;\n  logic s;\n`ifdef EN\n  csub u(.p(s));\n`endif\nendmodule\n";
    let csub_path = ws.join("csub.sv");
    let ctop_path = ws.join("ctop.sv");
    write_file(&csub_path, csub);
    write_file(&ctop_path, ctop_cond);
    let csub_uri = path_to_uri(&csub_path).as_str().to_string();
    let ctop_uri = path_to_uri(&ctop_path).as_str().to_string();
    client.open(&csub_uri, "systemverilog", csub);
    client.open(&ctop_uri, "systemverilog", ctop_cond);
    let p_off = csub.find("logic p").unwrap() + "logic ".len();
    assert!(prepare(&mut client, &csub_uri, csub, p_off).is_null());
    let resp = rename_raw(&mut client, &csub_uri, csub, p_off, "next_p");
    assert_eq!(resp["error"]["code"], -32602, "{resp}");

    // Also a conditional module caller.
    let cmod = "`ifdef EN\nmodule ctop2;\n  logic s;\n  csub2 u(.p(s));\nendmodule\n`endif\n";
    let csub2 = "module csub2(input logic p); endmodule\n";
    let cmod_path = ws.join("cmod.sv");
    let csub2_path = ws.join("csub2.sv");
    write_file(&cmod_path, cmod);
    write_file(&csub2_path, csub2);
    let cmod_uri = path_to_uri(&cmod_path).as_str().to_string();
    let csub2_uri = path_to_uri(&csub2_path).as_str().to_string();
    client.open(&cmod_uri, "systemverilog", cmod);
    client.open(&csub2_uri, "systemverilog", csub2);
    let p2_off = csub2.find("logic p").unwrap() + "logic ".len();
    assert!(prepare(&mut client, &csub2_uri, csub2, p2_off).is_null());
    let resp = rename_raw(&mut client, &csub2_uri, csub2, p2_off, "next_p");
    assert_eq!(resp["error"]["code"], -32602, "{resp}");

    client.shutdown();
}

#[test]
fn test_rename_macro_updates_nested_define_body_and_cross_file_inline_use() {
    let dir = TempDir::new("p3-rename-macro-body");
    let (ws, mut client) = start_root(&dir);
    let a_text = "`define OLD 1\n`define USE `OLD\nmodule mac_a; endmodule\n";
    let b_text = "module mac_b;\n  localparam int X = `USE;\n  localparam int Y = `OLD;\nendmodule\n";
    let a_path = ws.join("mac_a.sv");
    let b_path = ws.join("mac_b.sv");
    write_file(&a_path, a_text);
    write_file(&b_path, b_text);
    let a_uri = path_to_uri(&a_path).as_str().to_string();
    let b_uri = path_to_uri(&b_path).as_str().to_string();
    client.open(&a_uri, "systemverilog", a_text);
    client.open(&b_uri, "systemverilog", b_text);
    let mut texts = HashMap::new();
    texts.insert(a_uri.clone(), a_text.to_string());
    texts.insert(b_uri.clone(), b_text.to_string());

    let old_off = a_text.find("OLD").unwrap();
    let prep = prepare(&mut client, &a_uri, a_text, old_off);
    assert_eq!(prep["placeholder"], "OLD");
    let resp = rename_raw(&mut client, &a_uri, a_text, old_off, "NEXT");
    assert!(resp.get("error").is_none(), "{resp}");
    let edited = apply_workspace_edit(&texts, &resp["result"]);
    assert_eq!(
        edited[&a_uri],
        "`define NEXT 1\n`define USE `NEXT\nmodule mac_a; endmodule\n"
    );
    assert_eq!(
        edited[&b_uri],
        "module mac_b;\n  localparam int X = `USE;\n  localparam int Y = `NEXT;\nendmodule\n"
    );
    // All edits lie within macro identifier ranges (leading backticks preserved).
    let changes = resp["result"]["changes"].as_object().unwrap();
    assert_eq!(
        changes[&a_uri].as_array().unwrap().len(),
        2,
        "declaration + nested define body"
    );
    assert_eq!(
        changes[&b_uri].as_array().unwrap().len(),
        1,
        "cross-file inline use only"
    );
    client.shutdown();
}

#[test]
fn test_rename_macro_rejects_conditional_undef_and_token_paste_directives() {
    let dir = TempDir::new("p3-rename-macro-cond");
    let (ws, mut client) = start_root(&dir);
    let a_text = "`define OLD 1\n`ifdef OLD\nmodule mc; endmodule\n`endif\n";
    let a_path = ws.join("mac_cond.sv");
    write_file(&a_path, a_text);
    let a_uri = path_to_uri(&a_path).as_str().to_string();
    client.open(&a_uri, "systemverilog", a_text);
    let old_off = a_text.find("OLD").unwrap();
    assert!(prepare(&mut client, &a_uri, a_text, old_off).is_null());
    let resp = rename_raw(&mut client, &a_uri, a_text, old_off, "NEXT");
    assert_eq!(resp["error"]["code"], -32602, "{resp}");

    // `undef OLD` also rejects.
    let undef_text = "`define OLD 1\n`undef OLD\nmodule mu; endmodule\n";
    let u_path = ws.join("mac_undef.sv");
    write_file(&u_path, undef_text);
    let u_uri = path_to_uri(&u_path).as_str().to_string();
    client.close(&a_uri);
    client.open(&u_uri, "systemverilog", undef_text);
    let old_off = undef_text.find("OLD").unwrap();
    assert!(prepare(&mut client, &u_uri, undef_text, old_off).is_null());
    let resp = rename_raw(&mut client, &u_uri, undef_text, old_off, "NEXT");
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
    client.close(&u_uri);

    // Token pasting involving target macro rejects conservatively.
    let paste_text = "`define PX 1\n`define PASTE a``PX\nmodule mp; endmodule\n";
    let p_path = ws.join("mac_paste.sv");
    write_file(&p_path, paste_text);
    let p_uri = path_to_uri(&p_path).as_str().to_string();
    client.open(&p_uri, "systemverilog", paste_text);
    let px_off = paste_text.find("PX").unwrap();
    assert!(prepare(&mut client, &p_uri, paste_text, px_off).is_null());
    let resp = rename_raw(&mut client, &p_uri, paste_text, px_off, "NEXT");
    assert_eq!(resp["error"]["code"], -32602, "{resp}");

    client.shutdown();
}

#[test]
fn test_rename_macro_updates_line_start_indented_and_multiline_calls() {
    let dir = TempDir::new("p3-rename-macro-lines");
    let (ws, mut client) = start_root(&dir);
    let text = "`define OLD 1\nmodule top(output y);\nassign y =\n  `OLD;\n`OLD;\n  `OLD + `OLD;\n  `OLD(1, 2);\nendmodule\n";
    let path = ws.join("macro_lines.sv");
    write_file(&path, text);
    let uri = path_to_uri(&path).as_str().to_string();
    client.open(&uri, "systemverilog", text);
    let mut texts = HashMap::new();
    texts.insert(uri.clone(), text.to_string());

    let old_off = text.find("OLD").unwrap();
    assert_eq!(prepare(&mut client, &uri, text, old_off)["placeholder"], "OLD");
    let resp = rename_raw(&mut client, &uri, text, old_off, "NEXT");
    assert!(resp.get("error").is_none(), "{resp}");
    let edited = apply_workspace_edit(&texts, &resp["result"]);
    assert_eq!(
        edited[&uri],
        "`define NEXT 1\nmodule top(output y);\nassign y =\n  `NEXT;\n`NEXT;\n  `NEXT + `NEXT;\n  `NEXT(1, 2);\nendmodule\n"
    );
    // Declaration + 5 call sites all preserve the leading backtick.
    let edits = resp["result"]["changes"][&uri].as_array().unwrap();
    assert_eq!(edits.len(), 6, "expected declaration + 5 macro calls: {edits:?}");

    // Renaming a macro named like a compiler directive must not rewrite the
    // directive keyword itself.
    let kw_text = "`define include 1\nmodule mk;\n`include \"defs.svh\"\n  localparam int X = `include;\nendmodule\n";
    let kw_path = ws.join("macro_kw.sv");
    write_file(&kw_path, kw_text);
    let kw_uri = path_to_uri(&kw_path).as_str().to_string();
    client.open(&kw_uri, "systemverilog", kw_text);
    let mut kw_texts = HashMap::new();
    kw_texts.insert(kw_uri.clone(), kw_text.to_string());
    let kw_decl = kw_text.find("include").unwrap();
    let resp = rename_raw(&mut client, &kw_uri, kw_text, kw_decl, "NEW_KW");
    assert!(resp.get("error").is_none(), "{resp}");
    let applied = apply_workspace_edit(&kw_texts, &resp["result"]);
    assert_eq!(
        applied[&kw_uri],
        "`define NEW_KW 1\nmodule mk;\n`include \"defs.svh\"\n  localparam int X = `NEW_KW;\nendmodule\n",
        "compiler directive `include must remain unchanged"
    );
    client.shutdown();
}

#[test]
fn test_rename_macro_new_name_conflicts_and_reserved_directives_rejected() {
    let dir = TempDir::new("p3-rename-macro-new-conflict");
    let (ws, mut client) = start_root(&dir);
    let a_text = "`define OLD 1\n`define TAKEN 2\n`define BODY `BODYM\n`define PASTE a``PASTEM\n`ifdef IFD\nmodule m_ifd; endmodule\n`endif\n`ifndef IFND\nmodule m_ifnd; endmodule\n`endif\n`ifdef ELS_BASE\n`elsif ELS\nmodule m_els; endmodule\n`endif\n`undef UND\nmodule conflict_top(output y);\n  assign y = `CALL_MAC;\n  assign y =\n    `OLD;\nendmodule\n";
    let b_text = "`define B_TAKEN 3\n`ifdef XFILE\nmodule mx; endmodule\n`endif\nmodule cross_b(output z);\n  assign z = `YFILE;\nendmodule\n";
    let a_path = ws.join("conflict_a.sv");
    let b_path = ws.join("conflict_b.sv");
    write_file(&a_path, a_text);
    write_file(&b_path, b_text);
    let a_uri = path_to_uri(&a_path).as_str().to_string();
    let b_uri = path_to_uri(&b_path).as_str().to_string();
    client.open(&a_uri, "systemverilog", a_text);
    client.open(&b_uri, "systemverilog", b_text);
    let old_decl = a_text.find("OLD").unwrap();

    for bad in [
        "IFD", "IFND", "ELS", "UND", "CALL_MAC", "TAKEN", "BODYM", "PASTEM",
        "XFILE", "YFILE", "B_TAKEN",
        "ifdef", "ifndef", "include", "define", "undef", "protect", "accelerate",
    ] {
        let resp = rename_raw(&mut client, &a_uri, a_text, old_decl, bad);
        assert_eq!(
            resp["error"]["code"], -32602,
            "new macro name {bad:?} must be rejected with InvalidParams, zero edit: {resp}"
        );
        assert!(
            resp.get("result").is_none() || resp["result"].is_null(),
            "rejected rename must carry no WorkspaceEdit: {resp}"
        );
    }

    // Safe new name OTHER is accepted; condition directives stay untouched.
    let resp = rename_raw(&mut client, &a_uri, a_text, old_decl, "OTHER");
    assert!(resp.get("error").is_none(), "{resp}");
    let mut texts = HashMap::new();
    texts.insert(a_uri.clone(), a_text.to_string());
    texts.insert(b_uri.clone(), b_text.to_string());
    let edited = apply_workspace_edit(&texts, &resp["result"]);
    assert_eq!(
        edited[&a_uri],
        "`define OTHER 1\n`define TAKEN 2\n`define BODY `BODYM\n`define PASTE a``PASTEM\n`ifdef IFD\nmodule m_ifd; endmodule\n`endif\n`ifndef IFND\nmodule m_ifnd; endmodule\n`endif\n`ifdef ELS_BASE\n`elsif ELS\nmodule m_els; endmodule\n`endif\n`undef UND\nmodule conflict_top(output y);\n  assign y = `CALL_MAC;\n  assign y =\n    `OTHER;\nendmodule\n"
    );
    assert_eq!(edited[&b_uri], b_text, "cross-file document must be unchanged");
    client.shutdown();
}
