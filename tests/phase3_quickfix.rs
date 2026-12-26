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

fn code_actions(
    client: &mut LspClient,
    uri: &str,
    text: &str,
    start: usize,
    end: usize,
    only: Option<Vec<&str>>,
) -> Vec<Value> {
    let mut context = json!({ "diagnostics": [] });
    if let Some(only) = only {
        context["only"] = json!(only);
    }
    let resp = client.request(
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": uri },
            "range": {
                "start": pos_at(text, start),
                "end": pos_at(text, end)
            },
            "context": context
        }),
    );
    assert!(resp.get("error").is_none(), "codeAction failed: {resp}");
    resp["result"].as_array().cloned().unwrap_or_default()
}

fn titles(actions: &[Value]) -> Vec<String> {
    actions
        .iter()
        .map(|a| a["title"].as_str().unwrap_or("").to_string())
        .collect()
}

fn action<'a>(actions: &'a [Value], title: &str) -> &'a Value {
    actions
        .iter()
        .find(|a| a["title"] == title)
        .unwrap_or_else(|| panic!("action {title:?} missing in {:?}", titles(actions)))
}

fn apply_action(text: &str, action: &Value) -> String {
    let changes = action["edit"]["changes"].as_object().unwrap();
    let edits = changes.values().next().unwrap().as_array().unwrap();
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
    for (s, t, rep) in spans {
        out.replace_range(s..t, &rep);
    }
    out
}

#[test]
fn test_quickfix_vls005_reuse_new_decl_and_rejections() {
    let dir = TempDir::new("p3-qf-vls005");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("cfg.json");
    write_file(
        &config_path,
        &serde_json::to_string(&config_value(4, false, true, true, true, "auto")).unwrap(),
    );
    let root = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root.as_str()), json!({}));

    // Positive: reuse existing 8-bit host v, create missing output p.
    let uri = "file:///workspace/qf1.sv";
    let text = "module sub(input logic a, output logic [7:0] p, input logic [7:0] v);\n  assign p = {8{a}};\nendmodule\nmodule top(input logic a);\n  logic [7:0] v;\n  assign v = 8'h0;\n  sub u(.a(a));\nendmodule\n";
    client.open(uri, "systemverilog", text);
    let inst_off = text.find("sub u(").unwrap() + 4;
    let actions = code_actions(&mut client, uri, text, inst_off, inst_off, Some(vec!["source", "quickfix"]));
    let act = action(&actions, "Add missing port connection(s) for 'u'");
    let applied = apply_action(text, act);
    assert_eq!(
        applied,
        "module sub(input logic a, output logic [7:0] p, input logic [7:0] v);\n  assign p = {8{a}};\nendmodule\nmodule top(input logic a);\n  logic [7:0] v;\n  assign v = 8'h0;\n  logic [7:0] p;\n  sub u(.a(a), .p(p), .v(v));\nendmodule\n"
    );
    // only source filters out quickfix.
    assert!(code_actions(&mut client, uri, text, inst_off, inst_off, Some(vec!["source"])).is_empty());
    client.close(uri);

    // Reuse existing input port without new declaration.
    let reuse_uri = "file:///workspace/qf_reuse.sv";
    let reuse_text = "module sub(input logic a, input logic v);\nendmodule\nmodule host(input logic a, input logic v);\n  sub u(.a(a));\nendmodule\n";
    client.open(reuse_uri, "systemverilog", reuse_text);
    let inst = reuse_text.find("sub u(").unwrap() + 4;
    let actions = code_actions(&mut client, reuse_uri, reuse_text, inst, inst, None);
    let act = action(&actions, "Add missing port connection(s) for 'u'");
    assert_eq!(
        apply_action(reuse_text, act),
        "module sub(input logic a, input logic v);\nendmodule\nmodule host(input logic a, input logic v);\n  sub u(.a(a), .v(v));\nendmodule\n"
    );
    client.close(reuse_uri);

    // CRLF + trailing line comment + multiline connections.
    let crlf_uri = "file:///workspace/qf_crlf.sv";
    let crlf_text = "module sub(input logic a, output logic [7:0] p, input logic [7:0] v);\r\nendmodule\r\nmodule top;\r\n  logic a;\r\n  logic [7:0] v;\r\n  assign a = 1'b0;\r\n  assign v = 8'h0;\r\n  sub u(.a(a), // keep\r\n        .v(v)\r\n  );\r\nendmodule\r\n";
    client.open(crlf_uri, "systemverilog", crlf_text);
    let inst = crlf_text.find("sub u(").unwrap() + 4;
    let actions = code_actions(&mut client, crlf_uri, crlf_text, inst, inst, None);
    let act = action(&actions, "Add missing port connection(s) for 'u'");
    assert_eq!(
        apply_action(crlf_text, act),
        "module sub(input logic a, output logic [7:0] p, input logic [7:0] v);\r\nendmodule\r\nmodule top;\r\n  logic a;\r\n  logic [7:0] v;\r\n  assign a = 1'b0;\r\n  assign v = 8'h0;\r\n  logic [7:0] p;\r\n  sub u(.a(a), // keep\r\n        .v(v),\r\n        .p(p)\r\n  );\r\nendmodule\r\n"
    );
    client.close(crlf_uri);

    // Rejections: width mismatch, driven host, same-line module, .p() explicit empty, positional, parameter, inout.
    let bad_uri = "file:///workspace/qf_bad.sv";
    let bad_text = "module s1(input logic a, output logic [7:0] p); endmodule\nmodule s2(input logic a, output logic p); endmodule\nmodule bad_width;\n  logic a; logic p;\n  assign a = 1'b0;\n  s1 u_bad_width(.a(a));\nendmodule\nmodule bad_drive;\n  logic a; logic [7:0] p;\n  assign a = 1'b0; assign p = 8'h0;\n  s1 u_bad_drive(.a(a));\nendmodule\nmodule single_line(input logic a); s1 u_inline(.a(a)); endmodule\nmodule explicit_empty(input logic a);\n  s1 u_empty(.a(a), .p());\nendmodule\nmodule positional(input logic a);\n  s1 u_pos(a);\nendmodule\nmodule param_host(input logic a);\n  parameter int p = 1;\n  s1 u_param(.a(a));\nendmodule\nmodule inout_case(input logic a);\n  s2 u_io(.a(a));\nendmodule\n";
    // s2 port p is output logic scalar; host no p so would be valid; make explicit reject case separately below.
    client.open(bad_uri, "systemverilog", bad_text);
    for inst in ["u_bad_width", "u_bad_drive", "u_inline", "u_empty", "u_pos", "u_param"] {
        let off = bad_text.find(inst).unwrap();
        let actions = code_actions(&mut client, bad_uri, bad_text, off, off, None);
        assert!(
            actions.iter().all(|a| !a["title"].as_str().unwrap_or("").contains(inst)),
            "unsafe instance {inst} must not offer fix: {:?}",
            titles(&actions)
        );
    }
    // inout/ref port directions rejected.
    let io_uri = "file:///workspace/qf_io.sv";
    let io_text = "module s3(input logic a, inout logic p); endmodule\nmodule io_top(input logic a);\n  logic p;\n  s3 u_io(.a(a));\nendmodule\n";
    client.open(io_uri, "systemverilog", io_text);
    let off = io_text.find("u_io").unwrap();
    let actions = code_actions(&mut client, io_uri, io_text, off, off, None);
    assert!(actions.iter().all(|a| !a["title"].as_str().unwrap_or("").contains("u_io")));

    // Range filtering: two instances on separate lines; nonempty range isolates one.
    let rng_uri = "file:///workspace/qf_range.sv";
    let rng_text = "module s4(input logic a, output logic p); endmodule\nmodule rt(input logic a);\n  logic p;\n  s4 u_one(.a(a));\n  s4 u_two(.a(a));\nendmodule\n";
    client.open(rng_uri, "systemverilog", rng_text);
    let one = rng_text.find("u_one").unwrap();
    let two = rng_text.find("u_two").unwrap();
    let a1 = code_actions(&mut client, rng_uri, rng_text, one, one + 5, None);
    assert_eq!(titles(&a1), vec!["Add missing port connection(s) for 'u_one'"]);
    let a2 = code_actions(&mut client, rng_uri, rng_text, two, two + 5, None);
    assert_eq!(titles(&a2), vec!["Add missing port connection(s) for 'u_two'"]);
    // Empty cursor at diagnostic end boundary also matches.
    let boundary = code_actions(&mut client, rng_uri, rng_text, one + 5, one + 5, None);
    assert_eq!(titles(&boundary), vec!["Add missing port connection(s) for 'u_one'"]);
    // Reverse range -> -32602.
    let resp = client.request(
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": rng_uri },
            "range": { "start": pos_at(rng_text, one + 5), "end": pos_at(rng_text, one) },
            "context": { "diagnostics": [], "only": ["quickfix"] }
        }),
    );
    assert_eq!(resp["error"]["code"], -32602);
    // Invalid UTF-16 midpoint -> -32602 and server survives.
    let surrogate = "module top; /* 😀 */ endmodule\n";
    let sur_uri = "file:///workspace/qf_sur.sv";
    client.open(sur_uri, "systemverilog", surrogate);
    let resp = client.request(
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": sur_uri },
            "range": {
                "start": { "line": 0, "character": 16 },
                "end": { "line": 0, "character": 16 }
            },
            "context": { "diagnostics": [], "only": ["quickfix"] }
        }),
    );
    // Emoji starts after "module top; /* " (15 UTF-16 units), midpoint is 16.
    assert_eq!(resp["error"]["code"], -32602);
    assert!(!code_actions(&mut client, rng_uri, rng_text, one, one, None).is_empty());

    client.shutdown();
}

#[test]
fn test_quickfix_vls003_and_vls004_positive_and_rejections() {
    let dir = TempDir::new("p3-qf-34");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("cfg.json");
    write_file(
        &config_path,
        &serde_json::to_string(&config_value(4, false, true, true, true, "auto")).unwrap(),
    );
    let root = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root.as_str()), json!({}));

    // SV VLS003 wire/logic both get default zero; VLS004 isolated dead signal removed.
    let uri = "file:///workspace/v34.sv";
    let text = "module qf;\n  wire w;\n  logic l;\n  wire dead;\nendmodule\n";
    client.open(uri, "systemverilog", text);
    let w_off = text.find("wire w;").unwrap() + 5;
    let acts = code_actions(&mut client, uri, text, w_off, w_off, Some(vec!["quickfix"]));
    let act = action(&acts, "Add default zero driver for 'w'");
    assert_eq!(
        apply_action(text, act),
        "module qf;\n  wire w;\n  assign w = '0;\n  logic l;\n  wire dead;\nendmodule\n"
    );
    let l_off = text.find("logic l;").unwrap() + 6;
    let acts = code_actions(&mut client, uri, text, l_off, l_off, None);
    let act = action(&acts, "Add default zero driver for 'l'");
    assert_eq!(
        apply_action(text, act),
        "module qf;\n  wire w;\n  logic l;\n  assign l = '0;\n  wire dead;\nendmodule\n"
    );
    let dead_off = text.find("wire dead;").unwrap() + 5;
    let acts = code_actions(&mut client, uri, text, dead_off, dead_off, None);
    let remove = action(&acts, "Remove unused signal 'dead'");
    assert_eq!(
        apply_action(text, remove),
        "module qf;\n  wire w;\n  logic l;\nendmodule\n"
    );

    // VLS004 rejects comma siblings, driven, initialized and same-line declarations.
    let reject_uri = "file:///workspace/v4_reject.sv";
    let reject_text = "module r;\n  logic d1, d2;\n  wire driven;\n  assign driven = 1'b0;\n  logic init = 1'b0;\nendmodule\n";
    client.open(reject_uri, "systemverilog", reject_text);
    let d1 = reject_text.find("d1, d2").unwrap();
    let acts = code_actions(&mut client, reject_uri, reject_text, d1, d1, None);
    assert!(
        acts.iter().all(|a| !a["title"].as_str().unwrap_or("").starts_with("Remove unused")),
        "comma sibling declaration must not be removable: {:?}",
        titles(&acts)
    );
    let inline_uri = "file:///workspace/v4_inline.sv";
    let inline = "module m; wire dead; endmodule\n";
    client.open(inline_uri, "systemverilog", inline);
    let off = inline.find("dead").unwrap();
    let acts = code_actions(&mut client, inline_uri, inline, off, off, None);
    assert!(
        acts.iter().all(|a| !a["title"].as_str().unwrap_or("").starts_with("Remove unused")),
        "inline module/endmodule declaration must not be removable: {:?}",
        titles(&acts)
    );

    // Verilog VLS003: wire gets 1'b0; reg rejected.
    let v_uri = "file:///workspace/v3.v";
    let v_text = "module v;\n  wire good;\n  reg bad;\nendmodule\n";
    client.open(v_uri, "verilog", v_text);
    let good_off = v_text.find("wire good;").unwrap() + 5;
    let acts = code_actions(&mut client, v_uri, v_text, good_off, good_off, None);
    let act = action(&acts, "Add default zero driver for 'good'");
    assert_eq!(
        apply_action(v_text, act),
        "module v;\n  wire good;\n  assign good = 1'b0;\n  reg bad;\nendmodule\n"
    );
    let bad_off = v_text.find("reg bad;").unwrap() + 4;
    let acts = code_actions(&mut client, v_uri, v_text, bad_off, bad_off, None);
    assert!(
        acts.iter().all(|a| a["title"] != "Add default zero driver for 'bad'"),
        "Verilog reg must not get zero-drive quickfix: {:?}",
        titles(&acts)
    );

    // Same-line endmodule after the declaration semicolon rejects VLS003.
    let inline3_uri = "file:///workspace/v3_inline.sv";
    let inline3 = "module x; wire z; endmodule\n";
    client.open(inline3_uri, "systemverilog", inline3);
    let off = inline3.find("z;").unwrap();
    let acts = code_actions(&mut client, inline3_uri, inline3, off, off, None);
    assert!(
        acts.iter().all(|a| a["title"] != "Add default zero driver for 'z'"),
        "declaration sharing line with endmodule must be rejected: {:?}",
        titles(&acts)
    );

    // Declaration followed by a tail // comment is allowed for VLS003.
    let tail_uri = "file:///workspace/v3_tail.sv";
    let tail = "module t;\n  wire w; // keep\nendmodule\n";
    client.open(tail_uri, "systemverilog", tail);
    let off = tail.find("wire w;").unwrap() + 5;
    let acts = code_actions(&mut client, tail_uri, tail, off, off, None);
    let act = action(&acts, "Add default zero driver for 'w'");
    assert_eq!(
        apply_action(tail, act),
        "module t;\n  wire w; // keep\n  assign w = '0;\nendmodule\n"
    );

    client.shutdown();
}

#[test]
fn test_quickfix_eof_without_trailing_newline_no_panic() {
    let dir = TempDir::new("p3-qf-eof");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("cfg.json");
    write_file(
        &config_path,
        &serde_json::to_string(&config_value(4, false, true, true, true, "auto")).unwrap(),
    );
    let root = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root.as_str()), json!({}));

    // VLS003 EOF no newline: Verilog wire -> prepend newline, exact assignment, no panic.
    let uri = "file:///workspace/qeof.v";
    let text = "module qeof;\n  wire w;";
    let off = text.find("wire w;").unwrap() + 5;
    client.open(uri, "verilog", text);
    let acts = code_actions(&mut client, uri, text, off, off + 1, None);
    let act = action(&acts, "Add default zero driver for 'w'");
    assert_eq!(
        apply_action(text, act),
        "module qeof;\n  wire w;\n  assign w = 1'b0;"
    );

    // SV logic EOF no newline -> '0 and no panic.
    let sv_uri = "file:///workspace/qeof_sv.sv";
    let sv_text = "module qeof_sv;\n  logic l;";
    let sv_off = sv_text.find("logic l;").unwrap() + 6;
    client.open(sv_uri, "systemverilog", sv_text);
    let acts = code_actions(&mut client, sv_uri, sv_text, sv_off, sv_off + 1, None);
    let act = action(&acts, "Add default zero driver for 'l'");
    assert_eq!(
        apply_action(sv_text, act),
        "module qeof_sv;\n  logic l;\n  assign l = '0;"
    );

    // VLS004 EOF no newline wire: remove full declaration line safely.
    let uri4 = "file:///workspace/qeof4.v";
    let text4 = "module qeof4;\n  wire w;";
    let off4 = text4.find("wire w;").unwrap() + 5;
    client.open(uri4, "verilog", text4);
    let acts = code_actions(&mut client, uri4, text4, off4, off4 + 1, None);
    let remove = action(&acts, "Remove unused signal 'w'");
    assert_eq!(apply_action(text4, remove), "module qeof4;\n");

    // VLS004 EOF no newline reg (Verilog): also safe removal without truncating `;`.
    let uri4r = "file:///workspace/qeof4r.v";
    let text4r = "module qeof4r;\n  reg r;";
    let off4r = text4r.find("reg r;").unwrap() + 4;
    client.open(uri4r, "verilog", text4r);
    let acts = code_actions(&mut client, uri4r, text4r, off4r, off4r + 1, None);
    let remove_r = action(&acts, "Remove unused signal 'r'");
    assert_eq!(apply_action(text4r, remove_r), "module qeof4r;\n");
    // No Verilog reg zero-drive action exists.
    assert!(acts.iter().all(|a| a["title"] != "Add default zero driver for 'r'"));

    // Service remains alive after EOF scenarios.
    assert!(!code_actions(&mut client, uri, text, off, off, None).is_empty());
    client.shutdown();
}

#[test]
fn test_quickfix_vls004_rejects_cross_line_comment_lf_and_crlf() {
    let dir = TempDir::new("p3-qf-comment-boundary");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("cfg.json");
    write_file(
        &config_path,
        &serde_json::to_string(&config_value(4, false, true, true, true, "auto")).unwrap(),
    );
    let root = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root.as_str()), json!({}));

    for (label, eol) in [("lf", "\n"), ("crlf", "\r\n")] {
        let uri = format!("file:///workspace/comment_{label}.sv");
        let text = format!(
            "module top_{label};{eol}wire dead; /* note{eol}still comment */{eol}wire good;{eol}endmodule{eol}"
        );
        let dead_off = text.find("dead;").unwrap();
        let good_off = text.find("good;").unwrap();
        client.open(&uri, "systemverilog", &text);
        // dead shares its line with the start of a multi-line block comment:
        // neither VLS004 removal nor VLS003 zero-drive (block comment not //) is safe.
        let dead_actions = code_actions(&mut client, &uri, &text, dead_off, dead_off, None);
        assert!(
            dead_actions.is_empty(),
            "{label}: dead with cross-line block comment must return []: {:?}",
            titles(&dead_actions)
        );
        let good_actions = code_actions(&mut client, &uri, &text, good_off, good_off, None);
        let remove = action(&good_actions, "Remove unused signal 'good'");
        assert_eq!(
            apply_action(&text, remove),
            format!("module top_{label};{eol}wire dead; /* note{eol}still comment */{eol}endmodule{eol}"),
            "{label}: deleting isolated good must preserve the multi-line comment verbatim"
        );
    }
    client.shutdown();
}

#[test]
fn test_quickfix_vls005_implicit_width_types_and_vls003_unpacked_array() {
    let dir = TempDir::new("p3-qf-width-array");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("cfg.json");
    write_file(
        &config_path,
        &serde_json::to_string(&config_value(4, false, true, true, true, "auto")).unwrap(),
    );
    let root = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root.as_str()), json!({}));

    // 1. Child port `input int p` is implicitly 32-bit: reject new declaration.
    let uri1 = "file:///workspace/w_int_new.sv";
    let text1 = "module sub(input a, input int p); endmodule\nmodule top(input a);\n  sub u(.a(a));\nendmodule\n";
    client.open(uri1, "systemverilog", text1);
    let inst = text1.find("sub u(").unwrap() + 4;
    assert!(code_actions(&mut client, uri1, text1, inst, inst, None).is_empty());

    // 2. Child scalar port `input p` + existing host `int p;`: reject reuse.
    let uri2 = "file:///workspace/w_int_reuse.sv";
    let text2 = "module sub2(input a, input p); endmodule\nmodule top2(input a);\n  int p;\n  sub2 u(.a(a));\nendmodule\n";
    client.open(uri2, "systemverilog", text2);
    let inst2 = text2.find("sub2 u(").unwrap() + 5;
    assert!(code_actions(&mut client, uri2, text2, inst2, inst2, None).is_empty());

    // 3. Multi-gap instance where one missing port is `int`: reject whole aggregate.
    let uri3 = "file:///workspace/w_int_multi.sv";
    let text3 = "module sub3(input a, input int i, input logic q); endmodule\nmodule top3(input a);\n  sub3 u(.a(a));\nendmodule\n";
    client.open(uri3, "systemverilog", text3);
    let inst3 = text3.find("sub3 u(").unwrap() + 5;
    assert!(
        code_actions(&mut client, uri3, text3, inst3, inst3, None).is_empty(),
        "unsafe int gap must cancel entire aggregate action"
    );

    // 4. Custom type port is also conservatively unknown width.
    let uri4 = "file:///workspace/w_custom_new.sv";
    let text4 = "module sub4(input a, input my_type p); endmodule\nmodule top4(input a);\n  sub4 u(.a(a));\nendmodule\n";
    client.open(uri4, "systemverilog", text4);
    let inst4 = text4.find("sub4 u(").unwrap() + 5;
    assert!(code_actions(&mut client, uri4, text4, inst4, inst4, None).is_empty());

    // 5. VLS003 must reject unpacked array declarations.
    let uri_arr = "file:///workspace/v3_array.sv";
    let arr_text = "module top_arr;\nwire [3:0] arr [0:2];\nendmodule\n";
    client.open(uri_arr, "systemverilog", arr_text);
    let arr_off = arr_text.find("arr [0:2]").unwrap();
    let acts = code_actions(&mut client, uri_arr, arr_text, arr_off, arr_off, None);
    assert!(
        acts.iter()
            .all(|a| a["title"] != "Add default zero driver for 'arr'"),
        "unpacked array must not get VLS003 assignment: {:?}",
        titles(&acts)
    );

    // 6. Positive controls: plain scalar wire reuse and same-width [7:0] vector new declaration work.
    let uri_ok = "file:///workspace/w_ok.sv";
    let ok_text = "module ok_scalar(input a, input p); endmodule\nmodule ok_vec(input a, input [7:0] p); endmodule\nmodule ok_top(input a);\n  logic p;\n  ok_scalar u_s(.a(a));\nendmodule\nmodule ok_vec_top(input a);\n  ok_vec u_v(.a(a));\nendmodule\n";
    client.open(uri_ok, "systemverilog", ok_text);
    let us = ok_text.find("ok_scalar u_s").unwrap() + "ok_scalar ".len();
    let acts_s = code_actions(&mut client, uri_ok, ok_text, us, us, None);
    let act_s = action(&acts_s, "Add missing port connection(s) for 'u_s'");
    assert_eq!(
        apply_action(ok_text, act_s),
        "module ok_scalar(input a, input p); endmodule\nmodule ok_vec(input a, input [7:0] p); endmodule\nmodule ok_top(input a);\n  logic p;\n  ok_scalar u_s(.a(a), .p(p));\nendmodule\nmodule ok_vec_top(input a);\n  ok_vec u_v(.a(a));\nendmodule\n"
    );
    let uv = ok_text.find("ok_vec u_v").unwrap() + "ok_vec ".len();
    let acts_v = code_actions(&mut client, uri_ok, ok_text, uv, uv, None);
    let act_v = action(&acts_v, "Add missing port connection(s) for 'u_v'");
    assert_eq!(
        apply_action(ok_text, act_v),
        "module ok_scalar(input a, input p); endmodule\nmodule ok_vec(input a, input [7:0] p); endmodule\nmodule ok_top(input a);\n  logic p;\n  ok_scalar u_s(.a(a));\nendmodule\nmodule ok_vec_top(input a);\n  logic [7:0] p;\n  ok_vec u_v(.a(a), .p(p));\nendmodule\n"
    );

    client.shutdown();
}

#[test]
fn test_quickfix_vls004_rejects_multiline_declarations_and_keeps_single_line() {
    let dir = TempDir::new("p3-qf-multiline-decl");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("cfg.json");
    write_file(
        &config_path,
        &serde_json::to_string(&config_value(4, false, true, true, true, "auto")).unwrap(),
    );
    let root = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root.as_str()), json!({}));

    let cases = [
        ("type_break", "module m_type;\nwire\n[7:0] dead;\nendmodule\n", "dead;"),
        ("dim_break", "module m_dim;\nwire [7:0]\ndead;\nendmodule\n", "dead;"),
        ("comma_break", "module m_comma;\nwire a,\ndead;\nendmodule\n", "dead;"),
        ("semi_break", "module m_semi;\nwire dead\n;\nendmodule\n", "dead\n"),
    ];
    for (label, text, needle) in cases {
        let uri = format!("file:///workspace/{label}.sv");
        client.open(&uri, "systemverilog", text);
        let off = text.find(needle).unwrap();
        let acts = code_actions(&mut client, &uri, text, off, off, None);
        assert!(
            acts.iter()
                .all(|a| !a["title"].as_str().unwrap_or("").starts_with("Remove unused signal")),
            "{label}: multiline declaration must not offer Remove action: {:?}",
            titles(&acts)
        );
    }

    // Single-line declaration still gets deletion and exact resulting text.
    let ok_uri = "file:///workspace/single_line.sv";
    let ok_text = "module m_ok;\nwire [7:0] dead;\nendmodule\n";
    client.open(ok_uri, "systemverilog", ok_text);
    let off = ok_text.find("dead;").unwrap();
    let acts = code_actions(&mut client, ok_uri, ok_text, off, off, None);
    let remove = action(&acts, "Remove unused signal 'dead'");
    assert_eq!(
        apply_action(ok_text, remove),
        "module m_ok;\nendmodule\n"
    );

    client.shutdown();
}

#[test]
fn test_quickfix_vls005_composite_wire_types_and_wire_vector_positive() {
    let dir = TempDir::new("p3-qf-composite-wire");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("cfg.json");
    write_file(
        &config_path,
        &serde_json::to_string(&config_value(4, false, true, true, true, "auto")).unwrap(),
    );
    let root = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root.as_str()), json!({}));

    // Child port `input wire integer p`: new declaration must be rejected.
    let u1 = "file:///workspace/wire_integer_new.sv";
    let t1 = "module swi(input a, input wire integer p); endmodule\nmodule twi(input a);\n  swi u(.a(a));\nendmodule\n";
    client.open(u1, "systemverilog", t1);
    let off = t1.find("swi u(").unwrap() + 4;
    assert!(
        code_actions(&mut client, u1, t1, off, off, None).is_empty(),
        "input wire integer port must reject VLS005 new declaration"
    );

    // Child scalar port `input p` + host existing `wire integer p;`: reuse rejected.
    let u2 = "file:///workspace/wire_integer_reuse.sv";
    let t2 = "module sri(input a, input p); endmodule\nmodule tri(input a);\n  wire integer p;\n  sri u(.a(a));\nendmodule\n";
    client.open(u2, "systemverilog", t2);
    let off = t2.find("sri u(").unwrap() + 4;
    assert!(
        code_actions(&mut client, u2, t2, off, off, None).is_empty(),
        "host wire integer must reject VLS005 reuse"
    );

    // Single plain wire child port + host wire signal: reuse positive.
    let u3 = "file:///workspace/wire_plain_ok.sv";
    let t3 = "module swp(input a, input wire p); endmodule\nmodule twp(input a);\n  wire p;\n  swp u(.a(a));\nendmodule\n";
    client.open(u3, "systemverilog", t3);
    let off = t3.find("swp u(").unwrap() + 4;
    let acts = code_actions(&mut client, u3, t3, off, off, None);
    let act = action(&acts, "Add missing port connection(s) for 'u'");
    assert_eq!(
        apply_action(t3, act),
        "module swp(input a, input wire p); endmodule\nmodule twp(input a);\n  wire p;\n  swp u(.a(a), .p(p));\nendmodule\n"
    );

    // Explicit equal packed vector [7:0] + host wire [7:0]: reuse positive.
    let u4 = "file:///workspace/wire_vec_ok.sv";
    let t4 = "module swv(input a, input wire [7:0] p); endmodule\nmodule twv(input a);\n  wire [7:0] p;\n  swv u(.a(a));\nendmodule\n";
    client.open(u4, "systemverilog", t4);
    let off = t4.find("swv u(").unwrap() + 4;
    let acts = code_actions(&mut client, u4, t4, off, off, None);
    let act = action(&acts, "Add missing port connection(s) for 'u'");
    assert_eq!(
        apply_action(t4, act),
        "module swv(input a, input wire [7:0] p); endmodule\nmodule twv(input a);\n  wire [7:0] p;\n  swv u(.a(a), .p(p));\nendmodule\n"
    );

    client.shutdown();
}
