mod common;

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

fn completions(client: &mut LspClient, uri: &str, text: &str, offset: usize) -> Vec<Value> {
    let resp = client.request(
        "textDocument/completion",
        json!({
            "textDocument": { "uri": uri },
            "position": pos_at(text, offset)
        }),
    );
    assert!(resp.get("error").is_none(), "completion failed: {resp}");
    match &resp["result"] {
        Value::Array(items) => items.clone(),
        Value::Object(obj) => obj
            .get("items")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn labels(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .map(|i| i["label"].as_str().unwrap_or("").to_string())
        .collect()
}

fn item<'a>(items: &'a [Value], label: &str) -> &'a Value {
    items
        .iter()
        .find(|i| i["label"] == label)
        .unwrap_or_else(|| panic!("completion item {label} missing in {:?}", labels(items)))
}

fn apply_completion_item(text: &str, item: &Value) -> (String, (usize, usize)) {
    let edit = &item["textEdit"];
    let li = LineIndex::new(text);
    let start = li
        .position_to_byte(
            text,
            lsp_types::Position::new(
                edit["range"]["start"]["line"].as_u64().unwrap() as u32,
                edit["range"]["start"]["character"].as_u64().unwrap() as u32,
            ),
        )
        .unwrap();
    let end = li
        .position_to_byte(
            text,
            lsp_types::Position::new(
                edit["range"]["end"]["line"].as_u64().unwrap() as u32,
                edit["range"]["end"]["character"].as_u64().unwrap() as u32,
            ),
        )
        .unwrap();
    let new_text = edit["newText"].as_str().unwrap();
    let mut out = String::new();
    out.push_str(&text[..start]);
    out.push_str(new_text);
    out.push_str(&text[end..]);
    (out, (start, end))
}

fn apply_text_edits(text: &str, edits: &[Value]) -> String {
    let li = LineIndex::new(text);
    let mut spans: Vec<(usize, usize, String)> = edits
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
    let mut out = text.to_string();
    for (s, e, rep) in spans {
        out.replace_range(s..e, &rep);
    }
    out
}

#[test]
fn test_context_completion_ports_macros_symbols_and_templates() {
    let dir = TempDir::new("p3-completion");
    let ws = dir.join("ws");
    write_file(
        &ws.join("sub.sv"),
        "module sub(input logic a, input logic p, input logic q);\nendmodule\n",
    );
    write_file(&ws.join("empty_mod.sv"), "module empty_mod;\nendmodule\n");
    let config_path = dir.join("config.json");
    write_file(
        &config_path,
        &serde_json::to_string(&config_value(4, false, true, true, true, "auto")).unwrap(),
    );
    let root_uri = path_to_uri(&ws);

    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_params(json!({
        "processId": null,
        "rootUri": root_uri.as_str(),
        "workspaceFolders": [{ "uri": root_uri.as_str(), "name": "ws" }],
        "capabilities": {},
        "initializationOptions": { "format": { "indentWidth": 6, "useTabs": true } }
    }));
    client.notify("initialized", json!({}));

    // ---- unclosed instance named-port completion, excluding connected slots ----
    let port_uri = "file:///workspace/ports.sv";
    let port_text = "module top;\n  logic x;\n  sub u0 (.a(x), .\nendmodule\n";
    client.open(port_uri, "systemverilog", port_text);
    let dot_pos = port_text.find(".a(x), .").unwrap() + ".a(x), .".len();
    let items = completions(&mut client, port_uri, port_text, dot_pos);
    let port_labels = labels(&items);
    assert_eq!(port_labels, vec!["p", "q"], "exclude connected a, keep p/q");
    assert_eq!(item(&items, "p")["kind"], 5); // Field
    let (applied, _) = apply_completion_item(port_text, item(&items, "p"));
    assert_eq!(
        &applied[dot_pos..dot_pos + 2],
        "p\n",
        "inserting after '.' must not duplicate dot: {applied:?}"
    );

    // Current editing slot is not excluded even when prefix matches.
    let port_text2 = "module top;\n  logic x;\n  sub u0 (.a(x), .p\nendmodule\n";
    client.change(port_uri, 2, port_text2);
    let p_pos = port_text2.find(".p\n").unwrap() + 2;
    let items = completions(&mut client, port_uri, port_text2, p_pos);
    assert_eq!(labels(&items), vec!["p"]);

    // #(...) parameter overrides are not port connection lists.
    let param_text = "module top;\n  sub #(.W|) u0(.a(x));\nendmodule\n";
    let w_pos = param_text.find("W|").unwrap() + 1;
    let param_clean = param_text.replace('|', "");
    let w_pos_clean = param_clean.find(".W").unwrap() + 2;
    let _ = w_pos;
    client.change(port_uri, 3, &param_clean);
    assert!(completions(&mut client, port_uri, &param_clean, w_pos_clean).is_empty());

    // Nested member access `.a(obj.fi|)` is not a top-level port slot.
    let member = "module top;\n  sub u0(.a(obj.fi));\nendmodule\n";
    let fi_pos = member.find("fi)").unwrap() + 2;
    client.change(port_uri, 4, member);
    assert!(completions(&mut client, port_uri, member, fi_pos).is_empty());

    // ---- mid-line macro completion replaces only the fragment after backtick ----
    let macro_uri = "file:///workspace/macros.sv";
    let macro_text = "`define ALPHA 1\n`define ALPHA_TWO 2\n`define BETA 3\nmodule m;\n  logic x;\n  assign x = `AL\nendmodule\n";
    client.open(macro_uri, "systemverilog", macro_text);
    let macro_pos = macro_text.find("`AL\n").unwrap() + 3;
    let items = completions(&mut client, macro_uri, macro_text, macro_pos);
    assert_eq!(labels(&items), vec!["ALPHA", "ALPHA_TWO"]);
    assert_eq!(item(&items, "ALPHA")["kind"], 21); // Constant
    let (applied, (rs, re)) = apply_completion_item(macro_text, item(&items, "ALPHA"));
    assert_eq!(rs, macro_text.find("`AL").unwrap() + 1);
    assert_eq!(re, macro_pos);
    assert_eq!(
        applied,
        macro_text.replacen("`AL\n", "`ALPHA\n", 1),
        "backtick must be preserved and only fragment replaced"
    );

    // Protected contexts return [].
    for (text, needle) in [
        ("// mod", "mod"),
        ("/* mod */", "mod"),
        ("logic x; assign x = \"mod\";", "mod"),
        ("`def", "def"),
        ("\\mod", "mod"),
        ("$mod", "mod"),
        ("assign x = 8'hFF;", "hFF"),
    ] {
        let uri = "file:///workspace/protected.sv";
        client.change(macro_uri, 4, text);
        let _ = uri;
        let off = text.find(needle).unwrap() + needle.len();
        assert!(
            completions(&mut client, macro_uri, text, off).is_empty(),
            "protected context should suppress completion: {text:?}"
        );
    }

    // ---- module symbols, local shadowing, keywords and sorting/dedup ----
    let symbol_text = "module m;\n  parameter int P = 1;\n  logic sig;\n  logic [7:0] bus;\n  function automatic int fn(input int arg);\n    int loc;\n    logic sig;\n    begin\n      \n      return sig + lo\n    end\n  endfunction\nendmodule\n";
    let symbol_uri = "file:///workspace/symbols.sv";
    client.open(symbol_uri, "systemverilog", symbol_text);
    let empty_pos = symbol_text.find("\n      \n").unwrap() + 8;
    let syms = completions(&mut client, symbol_uri, symbol_text, empty_pos);
    let sym_labels = labels(&syms);
    assert!(sym_labels.contains(&"loc".to_string()), "{sym_labels:?}");
    assert!(sym_labels.contains(&"logic".to_string()), "{sym_labels:?}");
    assert!(
        sym_labels.iter().filter(|l| *l == "sig").count() == 1,
        "local sig must shadow module sig: {sym_labels:?}"
    );
    // 'lo' prefix means only loc matches symbols; keywords filtered by 'lo' (logic).
    assert!(sym_labels.contains(&"loc".to_string()));
    assert_eq!(item(&syms, "loc")["kind"], 6); // Variable
    let sort_texts: Vec<&str> = syms
        .iter()
        .filter_map(|i| i["sortText"].as_str())
        .collect();
    assert!(
        sort_texts.windows(2).all(|w| w[0] <= w[1]),
        "sort_text must be ordered: {sort_texts:?}"
    );

    // ---- module item templates: space indent LF, existing semicolon ----
    let tpl_text = "module top;\n  su\nendmodule\n";
    let tpl_uri = "file:///workspace/tpl.sv";
    client.open(tpl_uri, "systemverilog", tpl_text);
    let su_pos = tpl_text.find("su\n").unwrap() + 2;
    let items = completions(&mut client, tpl_uri, tpl_text, su_pos);
    let sub = item(&items, "sub");
    assert_eq!(sub["kind"], 9); // Module
    let (applied, _) = apply_completion_item(tpl_text, sub);
    assert_eq!(
        applied,
        "module top;\n  sub u_sub (\n      .a(a),\n      .p(p),\n      .q(q)\n  );\nendmodule\n"
    );

    // Existing semicolon is preserved (no double `;;`).
    let semi_text = "module top;\n  su;\nendmodule\n";
    client.change(tpl_uri, 2, semi_text);
    let su_pos = semi_text.find("su;").unwrap() + 2;
    let items = completions(&mut client, tpl_uri, semi_text, su_pos);
    let (applied, _) = apply_completion_item(semi_text, item(&items, "sub"));
    assert_eq!(
        applied,
        "module top;\n  sub u_sub (\n      .a(a),\n      .p(p),\n      .q(q)\n  );\nendmodule\n"
    );
    // Empty-port module template.
    let empty_text = "module top;\n  em\nendmodule\n";
    client.change(tpl_uri, 3, empty_text);
    let em_pos = empty_text.find("em\n").unwrap() + 2;
    let items = completions(&mut client, tpl_uri, empty_text, em_pos);
    let (applied, _) = apply_completion_item(empty_text, item(&items, "empty_mod"));
    assert_eq!(applied, "module top;\n  empty_mod u_empty_mod ();\nendmodule\n");

    // Excluded inside always/begin process blocks.
    let proc_text = "module top;\n  always_comb begin\n    su\n  end\nendmodule\n";
    client.change(tpl_uri, 4, proc_text);
    let su_pos = proc_text.find("    su").unwrap() + 6;
    let items = completions(&mut client, tpl_uri, proc_text, su_pos);
    assert!(!labels(&items).contains(&"sub".to_string()));
    assert!(!labels(&items).contains(&"empty_mod".to_string()));

    // Excluded in declaration statement middle.
    let decl_mid = "module top;\n  assign su\nendmodule\n";
    client.change(tpl_uri, 5, decl_mid);
    let su_pos = decl_mid.find("su\n").unwrap() + 2;
    let items = completions(&mut client, tpl_uri, decl_mid, su_pos);
    assert!(!labels(&items).contains(&"sub".to_string()));

    // ---- Tab + CRLF + persisted format priority over init options ----
    let mut cfg = config_value(4, false, true, true, true, "auto");
    cfg["format"]["indentWidth"] = json!(2);
    cfg["format"]["useTabs"] = json!(true);
    write_file(&config_path, &serde_json::to_string(&cfg).unwrap());
    let crlf_text = "module top;\r\n\tsu\r\nendmodule\r\n";
    let crlf_uri = "file:///workspace/tpl_crlf.sv";
    client.open(crlf_uri, "systemverilog", crlf_text);
    let su_pos = crlf_text.find("su\r\n").unwrap() + 2;
    let items = completions(&mut client, crlf_uri, crlf_text, su_pos);
    let (applied, _) = apply_completion_item(crlf_text, item(&items, "sub"));
    assert_eq!(
        applied,
        "module top;\r\n\tsub u_sub (\r\n\t\t.a(a),\r\n\t\t.p(p),\r\n\t\t.q(q)\r\n\t);\r\nendmodule\r\n"
    );

    // ---- invalid UTF-16 position returns -32602 and server survives ----
    let resp = client.request(
        "textDocument/completion",
        json!({
            "textDocument": { "uri": crlf_uri },
            "position": { "line": 99, "character": 0 }
        }),
    );
    assert_eq!(resp["error"]["code"], -32602);
    assert!(!completions(&mut client, crlf_uri, crlf_text, su_pos).is_empty());

    client.shutdown();
}

#[test]
fn test_completion_format_fallback_and_duplicate_module_rejection() {
    // Default 4 spaces when no persisted/init format; duplicate module rejected
    // for both port completion and module templates.
    let dir = TempDir::new("p3-completion-defaults");
    let ws = dir.join("ws");
    write_file(&ws.join("a.sv"), "module dup(input logic a, input logic b);\nendmodule\n");
    write_file(&ws.join("b.sv"), "module dup(input logic a);\nendmodule\n");
    write_file(&ws.join("uniq.sv"), "module uniq(input logic x);\nendmodule\n");
    let config_path = dir.join("config.json");
    write_file(
        &config_path,
        &serde_json::to_string(&config_value(4, false, true, true, true, "auto")).unwrap(),
    );
    let root = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_params(json!({
        "processId": null,
        "rootUri": root.as_str(),
        "workspaceFolders": [{ "uri": root.as_str(), "name": "ws" }],
        "capabilities": {},
        "initializationOptions": {}
    }));
    client.notify("initialized", json!({}));

    let uri = "file:///workspace/t.sv";
    let text = "module top;\n  du\nendmodule\n";
    client.open(uri, "systemverilog", text);
    let pos = text.find("du\n").unwrap() + 2;
    let items = completions(&mut client, uri, text, pos);
    assert!(!labels(&items).contains(&"dup".to_string()), "duplicate module must not complete");
    let text2 = "module top;\n  un\nendmodule\n";
    client.change(uri, 2, text2);
    let pos2 = text2.find("un\n").unwrap() + 2;
    let items = completions(&mut client, uri, text2, pos2);
    let (applied, _) = apply_completion_item(text2, item(&items, "uniq"));
    // Default formatting: 4 spaces step, 0 base.
    assert_eq!(
        applied,
        "module top;\n  uniq u_uniq (\n      .x(x)\n  );\nendmodule\n"
    );
    let _ = apply_text_edits;

    // Duplicate module port completion returns [].
    let port_text = "module top;\n  dup u0(.a\nendmodule\n";
    let port_uri = "file:///workspace/port_dup.sv";
    client.open(port_uri, "systemverilog", port_text);
    let dot_pos = port_text.find(".a").unwrap() + 2;
    assert!(completions(&mut client, port_uri, port_text, dot_pos).is_empty());

    client.shutdown();
    let _ = item;
}

#[test]
fn test_completion_templates_after_endfunction_endtask_endgenerate_and_inside_negative() {
    let dir = TempDir::new("p3-completion-subprogram-items");
    let ws = dir.join("ws");
    write_file(&ws.join("subunit.sv"), "module subunit;\nendmodule\n");
    let config_path = dir.join("config.json");
    write_file(
        &config_path,
        &serde_json::to_string(&config_value(4, false, true, true, true, "auto")).unwrap(),
    );
    let root = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_params(json!({
        "processId": null,
        "rootUri": root.as_str(),
        "workspaceFolders": [{ "uri": root.as_str(), "name": "ws" }],
        "capabilities": {},
        "initializationOptions": {}
    }));
    client.notify("initialized", json!({}));

    // After endfunction.
    let uri = "file:///workspace/after_func.sv";
    let text = "module top;\n  function int f(); return 1; endfunction\n  subu\nendmodule\n";
    client.open(uri, "systemverilog", text);
    let pos = text.find("subu\n").unwrap() + 4;
    let items = completions(&mut client, uri, text, pos);
    let sub = item(&items, "subunit");
    assert_eq!(sub["kind"], 9); // Module
    let (applied, _) = apply_completion_item(text, sub);
    assert_eq!(
        applied,
        "module top;\n  function int f(); return 1; endfunction\n  subunit u_subunit ();\nendmodule\n"
    );

    // After endtask.
    let uri_task = "file:///workspace/after_task.sv";
    let task_text = "module top;\n  task automatic t(); begin end endtask\n  subu\nendmodule\n";
    client.open(uri_task, "systemverilog", task_text);
    let pos_task = task_text.find("subu\n").unwrap() + 4;
    let items_task = completions(&mut client, uri_task, task_text, pos_task);
    let sub_task = item(&items_task, "subunit");
    let (applied_task, _) = apply_completion_item(task_text, sub_task);
    assert_eq!(
        applied_task,
        "module top;\n  task automatic t(); begin end endtask\n  subunit u_subunit ();\nendmodule\n"
    );

    // After endgenerate (also part of allowed item boundary list).
    let uri_gen = "file:///workspace/after_gen.sv";
    let gen_text = "module top;\n  generate\n  endgenerate\n  subu\nendmodule\n";
    client.open(uri_gen, "systemverilog", gen_text);
    let pos_gen = gen_text.find("subu\n").unwrap() + 4;
    let items_gen = completions(&mut client, uri_gen, gen_text, pos_gen);
    let sub_gen = item(&items_gen, "subunit");
    let (applied_gen, _) = apply_completion_item(gen_text, sub_gen);
    assert_eq!(
        applied_gen,
        "module top;\n  generate\n  endgenerate\n  subunit u_subunit ();\nendmodule\n"
    );

    // Inside function and task bodies templates remain excluded.
    let neg_uri = "file:///workspace/inside_subprogram.sv";
    let neg_text = "module top;\n  function int f();\n    subu\n  endfunction\n  task automatic t();\n    subu\n  endtask\nendmodule\n";
    client.open(neg_uri, "systemverilog", neg_text);
    let first = neg_text.find("subu\n").unwrap() + 4;
    let second = neg_text[first..].find("subu\n").unwrap() + first + 4;
    for pos in [first, second] {
        let items = completions(&mut client, neg_uri, neg_text, pos);
        assert!(
            !labels(&items).contains(&"subunit".to_string()),
            "subprogram body must not offer module template at {pos}: {:?}",
            labels(&items)
        );
    }

    client.shutdown();
}

#[test]
fn test_completion_templates_after_labeled_endfunction_endtask_and_negative() {
    let dir = TempDir::new("p3-completion-labeled-end");
    let ws = dir.join("ws");
    write_file(&ws.join("subunit.sv"), "module subunit;\nendmodule\n");
    let config_path = dir.join("config.json");
    write_file(
        &config_path,
        &serde_json::to_string(&config_value(4, false, true, true, true, "auto")).unwrap(),
    );
    let root = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_params(json!({
        "processId": null,
        "rootUri": root.as_str(),
        "workspaceFolders": [{ "uri": root.as_str(), "name": "ws" }],
        "capabilities": {},
        "initializationOptions": {}
    }));
    client.notify("initialized", json!({}));

    let func_uri = "file:///workspace/labeled_func.sv";
    let func_text = "module top;\n  function int f(); return 1; endfunction : f\n  subu\nendmodule\n";
    client.open(func_uri, "systemverilog", func_text);
    let pos = func_text.find("subu\n").unwrap() + 4;
    let items = completions(&mut client, func_uri, func_text, pos);
    let sub = item(&items, "subunit");
    assert_eq!(sub["kind"], 9);
    let (applied, _) = apply_completion_item(func_text, sub);
    assert_eq!(
        applied,
        "module top;\n  function int f(); return 1; endfunction : f\n  subunit u_subunit ();\nendmodule\n"
    );

    let task_uri = "file:///workspace/labeled_task.sv";
    let task_text = "module top;\n  task automatic t(); begin end endtask : t\n  subu\nendmodule\n";
    client.open(task_uri, "systemverilog", task_text);
    let pos_task = task_text.find("subu\n").unwrap() + 4;
    let items_task = completions(&mut client, task_uri, task_text, pos_task);
    let sub_task = item(&items_task, "subunit");
    let (applied_task, _) = apply_completion_item(task_text, sub_task);
    assert_eq!(
        applied_task,
        "module top;\n  task automatic t(); begin end endtask : t\n  subunit u_subunit ();\nendmodule\n"
    );

    // Inside labeled subprogram bodies, templates remain excluded.
    let neg_uri = "file:///workspace/labeled_inside.sv";
    let neg_text = "module top;\n  function int f();\n    subu\n  endfunction : f\n  task automatic t();\n    subu\n  endtask : t\nendmodule\n";
    client.open(neg_uri, "systemverilog", neg_text);
    let first = neg_text.find("subu\n").unwrap() + 4;
    let second = neg_text[first..].find("subu\n").unwrap() + first + 4;
    for pos in [first, second] {
        let items = completions(&mut client, neg_uri, neg_text, pos);
        assert!(
            !labels(&items).contains(&"subunit".to_string()),
            "labeled subprogram body must not offer template at {pos}: {:?}",
            labels(&items)
        );
    }

    client.shutdown();
}
