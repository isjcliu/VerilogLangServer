mod common;

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use common::{config_value, LspClient, TempDir};
use verilog_lang_server::position::LineIndex;
use verilog_lang_server::workspace::path_to_uri;

const CHILD_TEXT: &str = r#"// Child module docs
module child #(
    parameter int W = 8
) (
    input logic clk,
    input logic [W-1:0] d,
    output logic [W-1:0] q,
    input logic en
);
    // State signal
    logic state;
    // Module x signal
    logic x;
    integer i;
    wire en_used = en;
    // Function docs
    function automatic int calc(input int x);
        int local_tmp;
        begin
            local_tmp = x + 1;
            return local_tmp;
        end
    endfunction
    // Task docs
    task automatic drive(input int t);
        begin
            state = t;
        end
    endtask
    initial i = 0;
    initial drive(2);
    always_comb begin
        for (int i = 0; i < 4; i = i + 1) begin
            state = x;
        end
        state = calc(x);
    end
    assign q = d;
endmodule
"#;

const TOP_TEXT: &str = r#"`define WIDTH 8
`define SPECIAL a *b* <tag> `inner` + c
`include "defs.svh"
// Top module docs <b>*md*</b>
module top;
    localparam int COUNT = 4;
    localparam int Z = `WIDTH;
    localparam int EXTRA_VAL = `EXTRA;
    localparam int S = `SPECIAL;
    // Signal <tag> *star* `tick`
    logic clk;
    logic [7:0] d;
    logic [7:0] q;
    logic en;
    logic x;
    initial x = 0;
    child #(.W(8)) u_child (
        .clk(clk),
        .d(d),
        .q(q),
        .en(en)
    );
    child u_implicit (
        .clk(clk),
        .en,
        .*
    );
    always_comb begin
        x = x + 1;
    end
endmodule
"#;

const DEFS_TEXT: &str = "// Defs header\n`define EXTRA 4\n";

fn write_file(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn write_nav_config(path: &Path, navigation: bool) {
    let mut cfg = config_value(4, false, true, true, true, "auto");
    cfg["features"]["navigation"] = json!(navigation);
    fs::write(path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
}

fn find(text: &str, needle: &str) -> usize {
    text.find(needle)
        .unwrap_or_else(|| panic!("needle not found: {needle:?}"))
}

fn find_nth(text: &str, needle: &str, n: usize) -> usize {
    let mut start = 0usize;
    for i in 0..=n {
        let idx = text[start..]
            .find(needle)
            .unwrap_or_else(|| panic!("needle {needle:?} occurrence {n} not found"));
        if i == n {
            return start + idx;
        }
        start += idx + needle.len();
    }
    unreachable!()
}

fn after_anchor(text: &str, anchor: &str, token: &str) -> usize {
    let base = find(text, anchor);
    let rel = anchor
        .rfind(token)
        .unwrap_or_else(|| panic!("token {token:?} not in anchor {anchor:?}"));
    base + rel
}

fn pos_at(text: &str, offset: usize) -> Value {
    let p = LineIndex::new(text).byte_to_position(text, offset);
    json!({ "line": p.line, "character": p.character })
}

fn range_at(text: &str, start: usize, end: usize) -> Value {
    json!({ "start": pos_at(text, start), "end": pos_at(text, end) })
}

fn loc_at(uri: &str, text: &str, start: usize, end: usize) -> Value {
    json!({ "uri": uri, "range": range_at(text, start, end) })
}

fn loc_token(uri: &str, text: &str, offset: usize, token_len: usize) -> Value {
    loc_at(uri, text, offset, offset + token_len)
}

fn sort_locs(mut locs: Vec<Value>) -> Vec<Value> {
    locs.sort_by(|a, b| {
        let ka = (
            a["uri"].as_str().unwrap_or("").to_string(),
            a["range"]["start"]["line"].as_u64().unwrap_or(0),
            a["range"]["start"]["character"].as_u64().unwrap_or(0),
            a["range"]["end"]["line"].as_u64().unwrap_or(0),
            a["range"]["end"]["character"].as_u64().unwrap_or(0),
        );
        let kb = (
            b["uri"].as_str().unwrap_or("").to_string(),
            b["range"]["start"]["line"].as_u64().unwrap_or(0),
            b["range"]["start"]["character"].as_u64().unwrap_or(0),
            b["range"]["end"]["line"].as_u64().unwrap_or(0),
            b["range"]["end"]["character"].as_u64().unwrap_or(0),
        );
        ka.cmp(&kb)
    });
    locs
}

fn position_params(uri: &str, text: &str, offset: usize) -> Value {
    json!({
        "textDocument": { "uri": uri },
        "position": pos_at(text, offset)
    })
}

fn hover(client: &mut LspClient, uri: &str, text: &str, offset: usize) -> Value {
    let resp = client.request("textDocument/hover", position_params(uri, text, offset));
    assert!(resp.get("error").is_none(), "hover failed: {resp}");
    resp["result"].clone()
}

fn definition(client: &mut LspClient, uri: &str, text: &str, offset: usize) -> Vec<Value> {
    let resp = client.request(
        "textDocument/definition",
        position_params(uri, text, offset),
    );
    assert!(resp.get("error").is_none(), "definition failed: {resp}");
    resp["result"].as_array().cloned().unwrap_or_default()
}

fn references(
    client: &mut LspClient,
    uri: &str,
    text: &str,
    offset: usize,
    include_declaration: bool,
) -> Vec<Value> {
    let mut params = position_params(uri, text, offset);
    params["context"] = json!({ "includeDeclaration": include_declaration });
    let resp = client.request("textDocument/references", params);
    assert!(resp.get("error").is_none(), "references failed: {resp}");
    resp["result"].as_array().cloned().unwrap_or_default()
}

fn document_symbols(client: &mut LspClient, uri: &str) -> Vec<Value> {
    let resp = client.request(
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": uri } }),
    );
    assert!(resp.get("error").is_none(), "documentSymbol failed: {resp}");
    resp["result"].as_array().cloned().unwrap_or_default()
}

fn workspace_symbols(client: &mut LspClient, query: &str) -> Vec<Value> {
    let resp = client.request("workspace/symbol", json!({ "query": query }));
    assert!(resp.get("error").is_none(), "workspace/symbol failed: {resp}");
    resp["result"].as_array().cloned().unwrap_or_default()
}

fn hover_value(h: &Value) -> &str {
    h["contents"]["value"].as_str().unwrap_or("")
}

fn range_contains(outer: &Value, inner: &Value) -> bool {
    let ge = |a: &Value, b: &Value| -> bool {
        let al = a["line"].as_u64().unwrap();
        let bl = b["line"].as_u64().unwrap();
        (al, a["character"].as_u64().unwrap()) >= (bl, b["character"].as_u64().unwrap())
    };
    ge(&inner["start"], &outer["start"]) && ge(&outer["end"], &inner["end"])
}

fn assert_symbol_tree(symbols: &[Value]) {
    for sym in symbols {
        assert!(
            range_contains(&sym["range"], &sym["selectionRange"]),
            "range must contain selectionRange: {sym}"
        );
        if let Some(children) = sym["children"].as_array() {
            assert_symbol_tree(children);
            for child in children {
                assert!(
                    range_contains(&sym["range"], &child["range"]),
                    "parent range must contain child range: {sym} / {child}"
                );
            }
        }
    }
}

struct Sample {
    dir: TempDir,
    client: LspClient,
    top_uri: String,
    child_uri: String,
    defs_uri: String,
}

fn start_sample() -> Sample {
    let dir = TempDir::new("nav-sample");
    let ws = dir.join("ws");
    let top_path = ws.join("top.sv");
    let child_path = ws.join("child.sv");
    let defs_path = ws.join("defs.svh");
    write_file(&top_path, TOP_TEXT);
    write_file(&child_path, CHILD_TEXT);
    write_file(&defs_path, DEFS_TEXT);
    let config_path = dir.join("config.json");
    write_nav_config(&config_path, true);

    let top_uri = path_to_uri(&top_path).as_str().to_string();
    let child_uri = path_to_uri(&child_path).as_str().to_string();
    let defs_uri = path_to_uri(&defs_path).as_str().to_string();
    let root_uri = path_to_uri(&ws);

    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root_uri.as_str()), json!({}));
    client.open(&top_uri, "systemverilog", TOP_TEXT);
    client.open(&child_uri, "systemverilog", CHILD_TEXT);
    Sample {
        dir,
        client,
        top_uri,
        child_uri,
        defs_uri,
    }
}

#[test]
fn test_navigation_symbols_hover_definition_and_references_exact() {
    let Sample {
        dir: _dir,
        mut client,
        top_uri,
        child_uri,
        defs_uri,
    } = start_sample();
    client.take_notifications();

    // ---- documentSymbol nested structure, ranges, kinds ----
    let top_syms = document_symbols(&mut client, &top_uri);
    assert_symbol_tree(&top_syms);
    assert_eq!(top_syms.len(), 3, "WIDTH/SPECIAL defines + top module: {top_syms:?}");
    let top_names: Vec<&str> = top_syms
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(top_names, vec!["WIDTH", "SPECIAL", "top"]);
    let top_mod = top_syms
        .iter()
        .find(|s| s["name"] == "top")
        .expect("top module symbol");
    let top_children: Vec<&str> = top_mod["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    for expected in ["COUNT", "Z", "EXTRA_VAL", "S", "clk", "d", "q", "en", "x", "u_child", "u_implicit"] {
        assert!(
            top_children.contains(&expected),
            "missing child {expected} in {top_children:?}"
        );
    }
    assert_eq!(
        top_mod["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == "u_child")
            .unwrap()["kind"],
        19 // Object
    );

    let child_syms = document_symbols(&mut client, &child_uri);
    assert_symbol_tree(&child_syms);
    assert_eq!(child_syms.len(), 1);
    let child_mod = &child_syms[0];
    assert_eq!(child_mod["name"], "child");
    assert_eq!(child_mod["kind"], 2); // Module
    let child_children: Vec<&str> = child_mod["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    for expected in ["W", "clk", "d", "q", "en", "state", "x", "en_used", "calc", "drive", "i"] {
        assert!(
            child_children.contains(&expected),
            "missing child {expected} in {child_children:?}"
        );
    }

    // ---- workspace/symbol matching categories + case-insensitive substring ----
    let ws_child = workspace_symbols(&mut client, "CHILD");
    let ws_child_mod = ws_child
        .iter()
        .find(|s| s["name"] == "child" && s["kind"] == 2)
        .expect("workspace module symbol");
    assert_eq!(ws_child_mod["location"]["uri"], child_uri);
    let ws_calc = workspace_symbols(&mut client, "calc");
    assert!(ws_calc.iter().any(|s| {
        s["name"] == "calc"
            && s["kind"] == 12
            && s["location"]["uri"] == child_uri
            && s["containerName"] == "child"
    }));
    let ws_width = workspace_symbols(&mut client, "width");
    assert!(ws_width.iter().any(|s| {
        s["name"] == "WIDTH"
            && s["location"]["uri"] == top_uri
            && s["location"]["range"]
                == range_at(
                    TOP_TEXT,
                    after_anchor(TOP_TEXT, "`define WIDTH", "WIDTH"),
                    after_anchor(TOP_TEXT, "`define WIDTH", "WIDTH") + 5
                )
    }));
    let ws_en = workspace_symbols(&mut client, "en");
    assert!(ws_en.iter().any(|s| {
        s["name"] == "en"
            && s["location"]["uri"] == child_uri
            && s["location"]["range"] == range_at(
                CHILD_TEXT,
                after_anchor(CHILD_TEXT, "input logic en", "en"),
                after_anchor(CHILD_TEXT, "input logic en", "en") + 2
            )
    }));

    // ---- module hover/definition/references across files ----
    let top_mod_name = after_anchor(TOP_TEXT, "module top", "top");
    let child_mod_name = after_anchor(CHILD_TEXT, "module child", "child");
    let child_inst_1 = find(TOP_TEXT, "child #(");
    let child_inst_2 = find(TOP_TEXT, "child u_implicit");

    let h = hover(&mut client, &top_uri, TOP_TEXT, top_mod_name);
    assert_eq!(h["range"], range_at(TOP_TEXT, top_mod_name, top_mod_name + 3));
    assert!(hover_value(&h).contains("**module** `top`"));
    assert!(hover_value(&h).contains("Top module docs"));
    assert!(
        hover_value(&h).contains("&lt;b&gt;\\*md\\*&lt;/b&gt;"),
        "module doc should be markdown-escaped: {}",
        hover_value(&h)
    );

    let h = hover(&mut client, &top_uri, TOP_TEXT, child_inst_1);
    assert!(hover_value(&h).contains("**module** `child`"));
    assert!(hover_value(&h).contains("Child module docs"));

    assert_eq!(
        sort_locs(definition(&mut client, &top_uri, TOP_TEXT, child_inst_1)),
        vec![loc_at(&child_uri, CHILD_TEXT, child_mod_name, child_mod_name + 5)]
    );
    let module_refs_true = sort_locs(references(
        &mut client,
        &top_uri,
        TOP_TEXT,
        child_inst_1,
        true,
    ));
    let expected = sort_locs(vec![
        loc_at(&child_uri, CHILD_TEXT, child_mod_name, child_mod_name + 5),
        loc_token(&top_uri, TOP_TEXT, child_inst_1, 5),
        loc_token(&top_uri, TOP_TEXT, child_inst_2, 5),
    ]);
    assert_eq!(module_refs_true, expected);
    let module_refs_false = sort_locs(references(
        &mut client,
        &top_uri,
        TOP_TEXT,
        child_inst_2,
        false,
    ));
    assert_eq!(
        module_refs_false,
        sort_locs(vec![
            loc_token(&top_uri, TOP_TEXT, child_inst_1, 5),
            loc_token(&top_uri, TOP_TEXT, child_inst_2, 5),
        ])
    );

    // ---- macros across files, hover escaping, definition, references ----
    let width_decl = after_anchor(TOP_TEXT, "`define WIDTH", "WIDTH");
    let width_use = find(TOP_TEXT, "`WIDTH;");
    let h = hover(&mut client, &top_uri, TOP_TEXT, width_use + 2);
    assert!(hover_value(&h).contains("**macro** `WIDTH`"));
    assert!(hover_value(&h).contains("`define WIDTH 8"));
    assert_eq!(h["range"], range_at(TOP_TEXT, width_use, width_use + 6));
    assert_eq!(
        definition(&mut client, &top_uri, TOP_TEXT, width_use + 2),
        vec![loc_at(&top_uri, TOP_TEXT, width_decl, width_decl + 5)]
    );
    let width_refs = references(&mut client, &top_uri, TOP_TEXT, width_use + 2, true);
    assert_eq!(
        sort_locs(width_refs),
        sort_locs(vec![
            loc_at(&top_uri, TOP_TEXT, width_decl, width_decl + 5),
            loc_token(&top_uri, TOP_TEXT, width_use, 6),
        ])
    );
    let width_refs_no_decl = references(&mut client, &top_uri, TOP_TEXT, width_decl, false);
    assert_eq!(
        sort_locs(width_refs_no_decl),
        vec![loc_token(&top_uri, TOP_TEXT, width_use, 6)]
    );

    let extra_decl = after_anchor(DEFS_TEXT, "`define EXTRA", "EXTRA");
    let extra_use = find(TOP_TEXT, "`EXTRA;");
    assert_eq!(
        definition(&mut client, &top_uri, TOP_TEXT, extra_use + 2),
        vec![loc_at(&defs_uri, DEFS_TEXT, extra_decl, extra_decl + 5)]
    );
    let h = hover(&mut client, &top_uri, TOP_TEXT, extra_use + 2);
    assert!(hover_value(&h).contains("**macro** `EXTRA`"));
    assert!(hover_value(&h).contains("`define EXTRA 4"));
    let extra_refs = references(&mut client, &top_uri, TOP_TEXT, extra_use + 2, true);
    assert_eq!(
        sort_locs(extra_refs),
        sort_locs(vec![
            loc_at(&defs_uri, DEFS_TEXT, extra_decl, extra_decl + 5),
            loc_token(&top_uri, TOP_TEXT, extra_use, 6),
        ])
    );

    let h = hover(&mut client, &top_uri, TOP_TEXT, find(TOP_TEXT, "`SPECIAL;") + 2);
    assert!(hover_value(&h).contains("**macro** `SPECIAL`"));
    assert!(hover_value(&h).contains("a *b* <tag> `inner` + c"));

    // ---- include definition jumps to target (0,0) ----
    let inc_path = find(TOP_TEXT, "\"defs.svh\"") + 1;
    let defs_inc = definition(&mut client, &top_uri, TOP_TEXT, inc_path);
    assert_eq!(
        defs_inc,
        vec![json!({
            "uri": defs_uri,
            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } }
        })]
    );

    // ---- ports: declaration, body ref, named .P, implicit .P, parent actual ----
    let child_d_decl = after_anchor(CHILD_TEXT, "input logic [W-1:0] d", "d");
    let child_d_body = after_anchor(CHILD_TEXT, "assign q = d", "d");
    let named_d = find(TOP_TEXT, ".d(d)");
    let named_d_port = named_d + 1;
    let named_d_actual = named_d + 3;
    let top_d_decl = after_anchor(TOP_TEXT, "logic [7:0] d;", "d");

    // Hover named .d shows port signature.
    let h = hover(&mut client, &top_uri, TOP_TEXT, named_d_port);
    let hv = hover_value(&h);
    assert!(hv.contains("**port** `d`"), "{hv}");
    assert!(hv.contains("Direction: `input`"), "{hv}");
    assert!(hv.contains("Type: `logic`"), "{hv}");
    assert!(hv.contains("Width: `[W-1:0]`"), "{hv}");
    assert!(hv.contains("Module: `child`"), "{hv}");
    assert_eq!(
        h["range"],
        range_at(TOP_TEXT, named_d_port, named_d_port + 1)
    );

    // Definition from .d port connection and child body/declaration all target child d decl.
    for (uri, text, offset) in [
        (&top_uri, TOP_TEXT, named_d_port),
        (&child_uri, CHILD_TEXT, child_d_body),
        (&child_uri, CHILD_TEXT, child_d_decl),
    ] {
        assert_eq!(
            definition(&mut client, uri, text, offset),
            vec![loc_at(&child_uri, CHILD_TEXT, child_d_decl, child_d_decl + 1)],
            "definition for port d at offset {offset}"
        );
    }

    // Parent actual d binds to host signal d, not child port.
    assert_eq!(
        definition(&mut client, &top_uri, TOP_TEXT, named_d_actual),
        vec![loc_at(&top_uri, TOP_TEXT, top_d_decl, top_d_decl + 1)]
    );
    let h = hover(&mut client, &top_uri, TOP_TEXT, named_d_actual);
    assert!(hover_value(&h).contains("**signal** `d`"), "{}", hover_value(&h));

    // Port d references: decl + child body ref + named .d (no parent actual).
    let expected_d_refs = sort_locs(vec![
        loc_at(&child_uri, CHILD_TEXT, child_d_decl, child_d_decl + 1),
        loc_token(&child_uri, CHILD_TEXT, child_d_body, 1),
        loc_at(&top_uri, TOP_TEXT, named_d_port, named_d_port + 1),
    ]);
    let d_refs_true = sort_locs(references(
        &mut client,
        &top_uri,
        TOP_TEXT,
        named_d_port,
        true,
    ));
    assert_eq!(d_refs_true, expected_d_refs);
    let d_refs_false = references(&mut client, &top_uri, TOP_TEXT, named_d_port, false);
    assert_eq!(
        sort_locs(d_refs_false),
        sort_locs(vec![
            loc_token(&child_uri, CHILD_TEXT, child_d_body, 1),
            loc_at(&top_uri, TOP_TEXT, named_d_port, named_d_port + 1),
        ])
    );
    // Same set when triggered from child port declaration (bidirectional).
    assert_eq!(
        sort_locs(references(
            &mut client,
            &child_uri,
            CHILD_TEXT,
            child_d_decl,
            true
        )),
        expected_d_refs
    );
    // Parent host d refs: decl + actual only.
    let host_d_refs = references(&mut client, &top_uri, TOP_TEXT, top_d_decl, true);
    assert_eq!(
        sort_locs(host_d_refs),
        sort_locs(vec![
            loc_at(&top_uri, TOP_TEXT, top_d_decl, top_d_decl + 1),
            loc_at(&top_uri, TOP_TEXT, named_d_actual, named_d_actual + 1),
        ])
    );

    // Host clk references include declaration + both named actual clk tokens.
    let top_clk_decl = after_anchor(TOP_TEXT, "logic clk;", "clk");
    let named_clk_1 = find(TOP_TEXT, ".clk(clk)");
    let named_clk_2 = find_nth(TOP_TEXT, ".clk(clk)", 1);
    let clk_refs_true = references(&mut client, &top_uri, TOP_TEXT, top_clk_decl, true);
    assert_eq!(
        sort_locs(clk_refs_true),
        sort_locs(vec![
            loc_token(&top_uri, TOP_TEXT, top_clk_decl, 3),
            loc_token(&top_uri, TOP_TEXT, named_clk_1 + 5, 3),
            loc_token(&top_uri, TOP_TEXT, named_clk_2 + 5, 3),
        ])
    );
    let clk_port_decl = after_anchor(CHILD_TEXT, "input logic clk", "clk");
    let clk_port_refs = references(&mut client, &child_uri, CHILD_TEXT, clk_port_decl, true);
    assert_eq!(
        sort_locs(clk_port_refs),
        sort_locs(vec![
            loc_token(&child_uri, CHILD_TEXT, clk_port_decl, 3),
            loc_token(&top_uri, TOP_TEXT, named_clk_1 + 1, 3),
            loc_token(&top_uri, TOP_TEXT, named_clk_2 + 1, 3),
        ])
    );

    // Port en: named .en(en) + implicit .en + child body use + parent actual host ref.
    let child_en_decl = after_anchor(CHILD_TEXT, "input logic en", "en");
    let child_en_use = after_anchor(CHILD_TEXT, "wire en_used = en;", "en;");
    let named_en = find(TOP_TEXT, ".en(en)");
    let named_en_port = named_en + 1;
    let named_en_actual = named_en + 4;
    let implicit_en = find(TOP_TEXT, ".en,") + 1;
    let top_en_decl = after_anchor(TOP_TEXT, "logic en;", "en");

    assert_eq!(
        definition(&mut client, &top_uri, TOP_TEXT, named_en_port),
        vec![loc_at(&child_uri, CHILD_TEXT, child_en_decl, child_en_decl + 2)]
    );
    assert_eq!(
        definition(&mut client, &top_uri, TOP_TEXT, implicit_en),
        vec![loc_at(&child_uri, CHILD_TEXT, child_en_decl, child_en_decl + 2)]
    );
    assert_eq!(
        definition(&mut client, &top_uri, TOP_TEXT, named_en_actual),
        vec![loc_at(&top_uri, TOP_TEXT, top_en_decl, top_en_decl + 2)]
    );
    let expected_en_port_refs = sort_locs(vec![
        loc_at(&child_uri, CHILD_TEXT, child_en_decl, child_en_decl + 2),
        loc_token(&child_uri, CHILD_TEXT, child_en_use, 2),
        loc_at(&top_uri, TOP_TEXT, named_en_port, named_en_port + 2),
        loc_at(&top_uri, TOP_TEXT, implicit_en, implicit_en + 2),
    ]);
    assert_eq!(
        sort_locs(references(
            &mut client,
            &top_uri,
            TOP_TEXT,
            implicit_en,
            true
        )),
        expected_en_port_refs
    );
    let host_en_refs = references(&mut client, &top_uri, TOP_TEXT, top_en_decl, true);
    assert_eq!(
        sort_locs(host_en_refs),
        sort_locs(vec![
            loc_at(&top_uri, TOP_TEXT, top_en_decl, top_en_decl + 2),
            loc_at(&top_uri, TOP_TEXT, named_en_actual, named_en_actual + 2),
            loc_at(&top_uri, TOP_TEXT, implicit_en, implicit_en + 2),
        ])
    );
    let h = hover(&mut client, &top_uri, TOP_TEXT, implicit_en);
    assert!(hover_value(&h).contains("**port** `en`"), "{}", hover_value(&h));

    // ---- parameter W definition/references ----
    let param_w_decl = after_anchor(CHILD_TEXT, "parameter int W = 8", "W");
    let w_width_d = after_anchor(CHILD_TEXT, "input logic [W-1:0] d", "W");
    let w_width_q = after_anchor(CHILD_TEXT, "output logic [W-1:0] q", "W");
    assert_eq!(
        definition(&mut client, &child_uri, CHILD_TEXT, w_width_d),
        vec![loc_at(&child_uri, CHILD_TEXT, param_w_decl, param_w_decl + 1)]
    );
    let w_refs = references(&mut client, &child_uri, CHILD_TEXT, param_w_decl, true);
    assert_eq!(
        sort_locs(w_refs),
        sort_locs(vec![
            loc_at(&child_uri, CHILD_TEXT, param_w_decl, param_w_decl + 1),
            loc_token(&child_uri, CHILD_TEXT, w_width_d, 1),
            loc_token(&child_uri, CHILD_TEXT, w_width_q, 1),
        ])
    );
    let h = hover(&mut client, &child_uri, CHILD_TEXT, param_w_decl);
    assert!(hover_value(&h).contains("**parameter** `W`"), "{}", hover_value(&h));

    // ---- signal state hover with doc comment, definition, references ----
    let state_decl = after_anchor(CHILD_TEXT, "logic state;", "state");
    let state_uses = [
        after_anchor(CHILD_TEXT, "state = t;", "state"),
        after_anchor(CHILD_TEXT, "state = x;", "state"),
        after_anchor(CHILD_TEXT, "state = calc(x);", "state"),
    ];
    let h = hover(&mut client, &child_uri, CHILD_TEXT, state_decl);
    let hv = hover_value(&h);
    assert!(hv.contains("**signal** `state`"), "{hv}");
    assert!(hv.contains("module `child`"), "{hv}");
    assert!(hv.contains("State signal"), "{hv}");
    assert_eq!(
        h["range"],
        range_at(CHILD_TEXT, state_decl, state_decl + 5)
    );
    assert_eq!(
        definition(&mut client, &child_uri, CHILD_TEXT, state_uses[0]),
        vec![loc_at(&child_uri, CHILD_TEXT, state_decl, state_decl + 5)]
    );
    let mut expected_state_refs = vec![loc_at(
        &child_uri,
        CHILD_TEXT,
        state_decl,
        state_decl + 5,
    )];
    for u in state_uses {
        expected_state_refs.push(loc_token(&child_uri, CHILD_TEXT, u, 5));
    }
    let expected_state_refs = sort_locs(expected_state_refs);
    assert_eq!(
        sort_locs(references(
            &mut client,
            &child_uri,
            CHILD_TEXT,
            state_decl,
            true
        )),
        expected_state_refs
    );
    assert_eq!(
        sort_locs(references(
            &mut client,
            &child_uri,
            CHILD_TEXT,
            state_decl,
            false
        )),
        {
            let mut v: Vec<Value> = expected_state_refs
                .iter()
                .filter(|l| l["range"] != range_at(CHILD_TEXT, state_decl, state_decl + 5))
                .cloned()
                .collect();
            v = sort_locs(v);
            v
        }
    );

    // ---- markdown escaping in signal doc comment ----
    let top_clk_decl = after_anchor(TOP_TEXT, "logic clk;", "clk");
    let h = hover(&mut client, &top_uri, TOP_TEXT, top_clk_decl);
    let hv = hover_value(&h);
    assert!(hv.contains("&lt;tag&gt;"), "{hv}");
    assert!(hv.contains("\\*star\\*"), "{hv}");
    assert!(hv.contains("\\`tick\\`"), "{hv}");

    // ---- function & task hover/references include_declaration true/false ----
    let calc_decl = after_anchor(CHILD_TEXT, "function automatic int calc", "calc");
    let calc_call = find(CHILD_TEXT, "calc(x)");
    let drive_decl = after_anchor(CHILD_TEXT, "task automatic drive", "drive");
    let drive_call = find(CHILD_TEXT, "drive(2)");

    let h = hover(&mut client, &child_uri, CHILD_TEXT, calc_call + 1);
    let hv = hover_value(&h);
    assert!(hv.contains("**function** `calc`"), "{hv}");
    assert!(hv.contains("function automatic int calc(input int x);"), "{hv}");
    assert!(hv.contains("Function docs"), "{hv}");
    assert_eq!(h["range"], range_at(CHILD_TEXT, calc_call, calc_call + 4));
    assert_eq!(
        definition(&mut client, &child_uri, CHILD_TEXT, calc_call + 1),
        vec![loc_at(&child_uri, CHILD_TEXT, calc_decl, calc_decl + 4)]
    );
    let calc_refs_true = references(&mut client, &child_uri, CHILD_TEXT, calc_call + 1, true);
    assert_eq!(
        sort_locs(calc_refs_true),
        sort_locs(vec![
            loc_at(&child_uri, CHILD_TEXT, calc_decl, calc_decl + 4),
            loc_token(&child_uri, CHILD_TEXT, calc_call, 4),
        ])
    );
    let calc_refs_false = references(&mut client, &child_uri, CHILD_TEXT, calc_call + 1, false);
    assert_eq!(
        sort_locs(calc_refs_false),
        vec![loc_token(&child_uri, CHILD_TEXT, calc_call, 4)]
    );

    let h = hover(&mut client, &child_uri, CHILD_TEXT, drive_call + 1);
    let hv = hover_value(&h);
    assert!(hv.contains("**task** `drive`"), "{hv}");
    assert!(hv.contains("task automatic drive(input int t);"), "{hv}");
    assert!(hv.contains("Task docs"), "{hv}");
    let drive_refs_true = references(&mut client, &child_uri, CHILD_TEXT, drive_decl + 1, true);
    assert_eq!(
        sort_locs(drive_refs_true),
        sort_locs(vec![
            loc_at(&child_uri, CHILD_TEXT, drive_decl, drive_decl + 5),
            loc_token(&child_uri, CHILD_TEXT, drive_call, 5),
        ])
    );
    assert_eq!(
        sort_locs(references(
            &mut client,
            &child_uri,
            CHILD_TEXT,
            drive_decl + 1,
            false
        )),
        vec![loc_token(&child_uri, CHILD_TEXT, drive_call, 5)]
    );

    // ---- local shadowing: function arg x, local_tmp, for-loop i ----
    let module_x_decl = after_anchor(CHILD_TEXT, "logic x;", "x");
    let module_x_state = after_anchor(CHILD_TEXT, "state = x;", "x");
    let module_x_arg = after_anchor(CHILD_TEXT, "state = calc(x);", "x");
    let func_x_decl = after_anchor(CHILD_TEXT, "calc(input int x)", "x");
    let func_x_use = after_anchor(CHILD_TEXT, "local_tmp = x + 1;", "x");

    let module_x_refs = references(&mut client, &child_uri, CHILD_TEXT, module_x_decl, true);
    assert_eq!(
        sort_locs(module_x_refs),
        sort_locs(vec![
            loc_at(&child_uri, CHILD_TEXT, module_x_decl, module_x_decl + 1),
            loc_token(&child_uri, CHILD_TEXT, module_x_state, 1),
            loc_token(&child_uri, CHILD_TEXT, module_x_arg, 1),
        ]),
        "module x refs must exclude shadowed function arg x"
    );
    let func_x_refs = references(&mut client, &child_uri, CHILD_TEXT, func_x_decl, true);
    assert_eq!(
        sort_locs(func_x_refs),
        sort_locs(vec![
            loc_at(&child_uri, CHILD_TEXT, func_x_decl, func_x_decl + 1),
            loc_token(&child_uri, CHILD_TEXT, func_x_use, 1),
        ])
    );
    assert_eq!(
        definition(&mut client, &child_uri, CHILD_TEXT, func_x_use),
        vec![loc_at(&child_uri, CHILD_TEXT, func_x_decl, func_x_decl + 1)]
    );
    let h = hover(&mut client, &child_uri, CHILD_TEXT, func_x_use);
    assert!(hover_value(&h).contains("**local** `x`"), "{}", hover_value(&h));

    let local_tmp_decl = after_anchor(CHILD_TEXT, "int local_tmp;", "local_tmp");
    let local_tmp_use1 = after_anchor(CHILD_TEXT, "local_tmp = x + 1;", "local_tmp");
    let local_tmp_use2 = after_anchor(CHILD_TEXT, "return local_tmp;", "local_tmp");
    assert_eq!(
        sort_locs(references(
            &mut client,
            &child_uri,
            CHILD_TEXT,
            local_tmp_decl,
            true
        )),
        sort_locs(vec![
            loc_at(&child_uri, CHILD_TEXT, local_tmp_decl, local_tmp_decl + 9),
            loc_token(&child_uri, CHILD_TEXT, local_tmp_use1, 9),
            loc_token(&child_uri, CHILD_TEXT, local_tmp_use2, 9),
        ])
    );
    assert_eq!(
        definition(&mut client, &child_uri, CHILD_TEXT, local_tmp_use2),
        vec![loc_at(&child_uri, CHILD_TEXT, local_tmp_decl, local_tmp_decl + 9)]
    );

    let module_i_decl = after_anchor(CHILD_TEXT, "integer i;", "i");
    let module_i_use = find(CHILD_TEXT, "initial i = 0;") + "initial ".len();
    let module_i_refs = references(&mut client, &child_uri, CHILD_TEXT, module_i_decl, true);
    assert_eq!(
        sort_locs(module_i_refs),
        sort_locs(vec![
            loc_at(&child_uri, CHILD_TEXT, module_i_decl, module_i_decl + 1),
            loc_token(&child_uri, CHILD_TEXT, module_i_use, 1),
        ]),
        "module i refs must exclude for-loop shadowed i"
    );
    let loop_i_decl = after_anchor(CHILD_TEXT, "for (int i = 0", "i");
    let loop_i_cond = after_anchor(CHILD_TEXT, "i < 4", "i");
    let loop_i_step = find(CHILD_TEXT, "i = i + 1");
    let loop_i_refs = references(&mut client, &child_uri, CHILD_TEXT, loop_i_decl, true);
    assert_eq!(
        sort_locs(loop_i_refs),
        sort_locs(vec![
            loc_token(&child_uri, CHILD_TEXT, loop_i_decl, 1),
            loc_token(&child_uri, CHILD_TEXT, loop_i_cond, 1),
            loc_token(&child_uri, CHILD_TEXT, loop_i_step, 1),
            loc_token(&child_uri, CHILD_TEXT, loop_i_step + 4, 1),
        ]),
        "for-loop local i refs must stay in loop scope"
    );

    // ---- task argument t refs ----
    let t_decl = after_anchor(CHILD_TEXT, "drive(input int t)", "t");
    let t_use = after_anchor(CHILD_TEXT, "state = t;", "t");
    assert_eq!(
        sort_locs(references(&mut client, &child_uri, CHILD_TEXT, t_decl, true)),
        sort_locs(vec![
            loc_token(&child_uri, CHILD_TEXT, t_decl, 1),
            loc_token(&child_uri, CHILD_TEXT, t_use, 1),
        ])
    );

    // ---- non-symbol positions: comment, keyword, whitespace, wildcard ----
    let comment_pos = find(TOP_TEXT, "// Top module docs") + 5;
    let keyword_pos = find(TOP_TEXT, "module top");
    let whitespace_pos = find(TOP_TEXT, "module top;\n") + "module top;\n".len();
    let wildcard_pos = find(TOP_TEXT, ".*") + 1;
    for (uri, text, offset) in [
        (&top_uri, TOP_TEXT, comment_pos),
        (&top_uri, TOP_TEXT, keyword_pos),
        (&top_uri, TOP_TEXT, whitespace_pos),
        (&top_uri, TOP_TEXT, wildcard_pos),
    ] {
        assert!(
            hover(&mut client, uri, text, offset).is_null(),
            "hover should be null at offset {offset}"
        );
        assert!(
            definition(&mut client, uri, text, offset).is_empty(),
            "definition should be empty at offset {offset}"
        );
        assert!(
            references(&mut client, uri, text, offset, true).is_empty(),
            "references should be empty at offset {offset}"
        );
    }

    client.shutdown();
}

#[test]
fn test_navigation_ambiguous_modules_and_unknown_submodule_fallback() {
    let dir = TempDir::new("nav-ambiguous");
    let config_path = dir.join("config.json");
    write_nav_config(&config_path, true);
    let root = dir.join("ws");
    fs::create_dir_all(&root).unwrap();
    let root_uri = path_to_uri(&root);

    let a_uri = path_to_uri(&root.join("a.sv")).as_str().to_string();
    let b_uri = path_to_uri(&root.join("b.sv")).as_str().to_string();
    let top_uri = path_to_uri(&root.join("top.sv")).as_str().to_string();
    let a_text = "module dupmod(input logic p);\n    logic q;\n    assign q = p;\nendmodule\n";
    let b_text = "module dupmod(input logic p);\n    logic r;\n    assign r = p;\nendmodule\n";
    let top_text = "module top;\n    logic p;\n    logic foo;\n    assign p = 1'b0;\n    dupmod u_dup(.p(p));\n    unknown_mod u_unknown(.foo(foo));\nendmodule\n";

    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root_uri.as_str()), json!({}));
    client.open(&a_uri, "systemverilog", a_text);
    client.open(&b_uri, "systemverilog", b_text);
    client.open(&top_uri, "systemverilog", top_text);
    client.take_notifications();

    let a_p_decl = after_anchor(a_text, "input logic p", "p");
    let b_p_decl = after_anchor(b_text, "input logic p", "p");
    let a_p_use = after_anchor(a_text, "assign q = p", "p");
    let b_p_use = after_anchor(b_text, "assign r = p", "p");
    let named_p = find(top_text, ".p(p)");
    let named_p_port = named_p + 1;
    let named_p_actual = named_p + 3;
    let top_p_decl = after_anchor(top_text, "logic p;", "p");

    // Definition on ambiguous .p port returns both matching module port declarations.
    assert_eq!(
        sort_locs(definition(&mut client, &top_uri, top_text, named_p_port)),
        sort_locs(vec![
            loc_at(&a_uri, a_text, a_p_decl, a_p_decl + 1),
            loc_at(&b_uri, b_text, b_p_decl, b_p_decl + 1),
        ])
    );
    // Parent actual still resolves to host p.
    assert_eq!(
        definition(&mut client, &top_uri, top_text, named_p_actual),
        vec![loc_at(&top_uri, top_text, top_p_decl, top_p_decl + 1)]
    );
    // Hover on ambiguous .p lists both candidates.
    let h = hover(&mut client, &top_uri, top_text, named_p_port);
    let hv = hover_value(&h);
    assert!(hv.contains("ambiguous"), "{hv}");
    assert!(hv.contains("dupmod"), "{hv}");
    assert!(hv.contains("a.sv") || hv.contains(&a_uri), "{hv}");

    // References from ambiguous connection entry: all candidate decls + named refs.
    let conn_refs_true = references(&mut client, &top_uri, top_text, named_p_port, true);
    assert_eq!(
        sort_locs(conn_refs_true),
        sort_locs(vec![
            loc_at(&a_uri, a_text, a_p_decl, a_p_decl + 1),
            loc_at(&b_uri, b_text, b_p_decl, b_p_decl + 1),
            loc_at(&top_uri, top_text, named_p_port, named_p_port + 1),
        ])
    );
    let conn_refs_false = references(&mut client, &top_uri, top_text, named_p_port, false);
    assert_eq!(
        sort_locs(conn_refs_false),
        vec![loc_at(&top_uri, top_text, named_p_port, named_p_port + 1)]
    );

    // References/internal entry from specific module A: A decl + internal refs + named refs only.
    let a_refs_true = references(&mut client, &a_uri, a_text, a_p_decl, true);
    assert_eq!(
        sort_locs(a_refs_true),
        sort_locs(vec![
            loc_at(&a_uri, a_text, a_p_decl, a_p_decl + 1),
            loc_token(&a_uri, a_text, a_p_use, 1),
            loc_at(&top_uri, top_text, named_p_port, named_p_port + 1),
        ])
    );
    let a_refs_false = references(&mut client, &a_uri, a_text, a_p_decl, false);
    assert_eq!(
        sort_locs(a_refs_false),
        sort_locs(vec![
            loc_token(&a_uri, a_text, a_p_use, 1),
            loc_at(&top_uri, top_text, named_p_port, named_p_port + 1),
        ])
    );
    let _ = b_p_use;

    // Unknown submodule: .foo fallback jumps to host signal foo declaration.
    let foo_decl = after_anchor(top_text, "logic foo;", "foo");
    let unknown_port = find(top_text, ".foo(foo)");
    let h = hover(&mut client, &top_uri, top_text, unknown_port + 1);
    assert!(hover_value(&h).contains("**signal** `foo`"), "{}", hover_value(&h));
    assert_eq!(
        definition(&mut client, &top_uri, top_text, unknown_port + 1),
        vec![loc_at(&top_uri, top_text, foo_decl, foo_decl + 3)]
    );

    // Wildcard .* has no identifier target.
    let wildcard_text = "module w;\n    logic p;\n    dupmod u(.p(p), .*);\nendmodule\n";
    let w_uri = path_to_uri(&root.join("w.sv")).as_str().to_string();
    client.open(&w_uri, "systemverilog", wildcard_text);
    let star = find(wildcard_text, ".*") + 1;
    assert!(hover(&mut client, &w_uri, wildcard_text, star).is_null());
    assert!(definition(&mut client, &w_uri, wildcard_text, star).is_empty());
    assert!(references(&mut client, &w_uri, wildcard_text, star, true).is_empty());

    client.shutdown();
}

#[test]
fn test_workspace_symbol_cap_200_sorted() {
    let dir = TempDir::new("nav-cap");
    let config_path = dir.join("config.json");
    write_nav_config(&config_path, true);
    let mut client = LspClient::spawn(&config_path);
    client.initialize(json!({}));

    let mut text = String::new();
    for i in 0..201 {
        text.push_str(&format!("module cap_{i:03}; endmodule\n"));
    }
    let uri = "file:///workspace/cap.sv";
    client.open(uri, "systemverilog", &text);
    client.take_notifications();

    let syms = workspace_symbols(&mut client, "cap_");
    assert_eq!(syms.len(), 200);
    let names: Vec<&str> = syms.iter().map(|s| s["name"].as_str().unwrap()).collect();
    let expected: Vec<String> = (0..200).map(|i| format!("cap_{i:03}")).collect();
    let expected_refs: Vec<&str> = expected.iter().map(|s| s.as_str()).collect();
    assert_eq!(names, expected_refs, "sorted by location then truncated to 200");
    assert!(syms.iter().all(|s| s["location"]["uri"] == uri));

    client.shutdown();
}

#[test]
fn test_navigation_capabilities_hot_switch_and_position_errors() {
    let dir = TempDir::new("nav-switch");
    let config_path = dir.join("config.json");
    write_nav_config(&config_path, false);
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
    assert!(init.get("error").is_none(), "initialize failed: {init}");
    let caps = &init["result"]["capabilities"];
    assert_eq!(caps["positionEncoding"], "utf-16");
    assert_eq!(caps["textDocumentSync"], 1);
    assert!(caps["semanticTokensProvider"].is_object());
    assert!(caps["completionProvider"].is_object());
    assert_eq!(caps["documentFormattingProvider"], true);
    // All five navigation providers are advertised regardless of feature toggle.
    assert_eq!(caps["documentSymbolProvider"], true);
    assert_eq!(caps["workspaceSymbolProvider"], true);
    assert_eq!(caps["hoverProvider"], true);
    assert_eq!(caps["definitionProvider"], true);
    assert_eq!(caps["referencesProvider"], true);
    client.notify("initialized", json!({}));

    let text = "module m;\n  // 😀 note\n  logic a;\n  assign a = 1'b0;\nendmodule\n";
    let uri = "file:///workspace/switch.sv";
    let a_decl = after_anchor(text, "logic a;", "a");
    let a_use = after_anchor(text, "assign a = 1'b0", "a");
    client.open(uri, "systemverilog", text);
    client.take_notifications();

    // Initially navigation=false: disabled handlers return []/None even for
    // unopened docs or out-of-range positions.
    assert!(document_symbols(&mut client, uri).is_empty());
    assert!(workspace_symbols(&mut client, "m").is_empty());
    assert!(hover(&mut client, uri, text, a_decl).is_null());
    assert!(definition(&mut client, uri, text, a_decl).is_empty());
    assert!(references(&mut client, uri, text, a_decl, true).is_empty());
    let resp = client.request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": "file:///workspace/unopened.sv" },
            "position": { "line": 99, "character": 0 }
        }),
    );
    assert!(resp.get("error").is_none());
    assert!(resp["result"].is_null());

    // Hot-enable navigation in the same process.
    write_nav_config(&config_path, true);
    let syms = document_symbols(&mut client, uri);
    assert_eq!(syms.len(), 1);
    assert_eq!(syms[0]["name"], "m");
    let ws = workspace_symbols(&mut client, "m");
    assert!(ws.iter().any(|s| s["name"] == "m"));
    let h = hover(&mut client, uri, text, a_decl);
    assert!(hover_value(&h).contains("**signal** `a`"));
    assert_eq!(
        definition(&mut client, uri, text, a_decl),
        vec![loc_at(uri, text, a_decl, a_decl + 1)]
    );
    let refs = references(&mut client, uri, text, a_decl, true);
    assert_eq!(
        sort_locs(refs),
        sort_locs(vec![
            loc_at(uri, text, a_decl, a_decl + 1),
            loc_token(uri, text, a_use, 1),
        ])
    );
    // Session did not restart / document is still open.
    let valid_hover = hover(&mut client, uri, text, a_decl);
    assert!(!valid_hover.is_null());

    // Invalid UTF-16 positions on open docs return -32602 and server survives.
    let surrogate_mid_line = 1u32;
    // "  // 😀 note": emoji starts at UTF-16 character 5 and spans 5..7.
    let surrogate_mid_char = 6u32;
    for (line, character) in [
        (99u32, 0u32),
        (0, 999),
        (surrogate_mid_line, surrogate_mid_char),
    ] {
        for method in [
            "textDocument/hover",
            "textDocument/definition",
            "textDocument/references",
        ] {
            let mut params = json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character }
            });
            if method == "textDocument/references" {
                params["context"] = json!({ "includeDeclaration": true });
            }
            let resp = client.request(method, params);
            assert_eq!(
                resp["error"]["code"], -32602,
                "{method} at {line}:{character} must be InvalidParams: {resp}"
            );
        }
    }
    // Unopened document + invalid position returns empty/None rather than error.
    let resp = client.request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": "file:///workspace/unopened.sv" },
            "position": { "line": 999, "character": 999 }
        }),
    );
    assert!(resp.get("error").is_none(), "{resp}");
    assert!(resp["result"].is_null());
    let resp = client.request(
        "textDocument/definition",
        json!({
            "textDocument": { "uri": "file:///workspace/unopened.sv" },
            "position": { "line": 999, "character": 999 }
        }),
    );
    assert!(resp.get("error").is_none(), "{resp}");
    assert_eq!(resp["result"], json!([]));
    assert!(document_symbols(&mut client, "file:///workspace/unopened.sv").is_empty());

    // Hot-disable again: 5 providers still advertised, requests return empty/None.
    write_nav_config(&config_path, false);
    assert!(document_symbols(&mut client, uri).is_empty());
    assert!(workspace_symbols(&mut client, "m").is_empty());
    assert!(hover(&mut client, uri, text, a_decl).is_null());
    assert!(definition(&mut client, uri, text, a_decl).is_empty());
    assert!(references(&mut client, uri, text, a_decl, true).is_empty());

    client.shutdown();
}

#[test]
fn test_windows_uri_alias_maps_to_single_open_document() {
    if !cfg!(windows) {
        return;
    }
    let dir = TempDir::new("nav-alias");
    let config_path = dir.join("config.json");
    write_nav_config(&config_path, true);
    let file_path = dir.join("alias.sv");
    fs::write(&file_path, "module alias_old;\nendmodule\n").unwrap();
    let canonical = path_to_uri(&file_path).as_str().to_string();
    let rest = canonical
        .strip_prefix("file:///c:/")
        .expect("windows canonical file URI")
        .to_string();
    let alias = format!("file:///C%3A/{rest}");
    assert_ne!(alias, canonical);

    let mut client = LspClient::spawn(&config_path);
    client.initialize(json!({}));
    client.open(
        &canonical,
        "systemverilog",
        "module alias_old;\nendmodule\n",
    );
    let initial = document_symbols(&mut client, &canonical);
    assert_eq!(initial[0]["name"], "alias_old");
    client.take_notifications();

    // didChange via drive-case/percent-encoded alias updates the same document.
    let updated = "module alias_new;\nendmodule\n";
    client.change(&alias, 2, updated);
    let resp = client.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": canonical } }),
    );
    assert!(resp.get("error").is_none());
    let notes: Vec<Value> = client
        .take_notifications()
        .into_iter()
        .filter(|m| m["method"] == "textDocument/publishDiagnostics")
        .collect();
    assert_eq!(notes.len(), 1, "alias change publishes one canonical update: {notes:?}");
    assert_eq!(notes[0]["params"]["uri"], canonical);
    assert_eq!(notes[0]["params"]["version"], 2);
    assert_eq!(document_symbols(&mut client, &canonical)[0]["name"], "alias_new");

    // Workspace symbols see only the updated alias document (no duplicate old symbol).
    let syms = workspace_symbols(&mut client, "alias_");
    let names: Vec<&str> = syms.iter().filter_map(|s| s["name"].as_str()).collect();
    assert_eq!(names, vec!["alias_new"]);
    assert_eq!(syms[0]["location"]["uri"], canonical);

    // didClose via alias removes the canonical document completely.
    client.close(&alias);
    let resp = client.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": canonical } }),
    );
    assert!(resp.get("error").is_none());
    let notes: Vec<Value> = client
        .take_notifications()
        .into_iter()
        .filter(|m| m["method"] == "textDocument/publishDiagnostics")
        .collect();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["params"]["uri"], canonical);
    assert!(notes[0]["params"]["version"].is_null());
    assert!(document_symbols(&mut client, &canonical).is_empty());
    assert!(workspace_symbols(&mut client, "alias_").is_empty());

    client.shutdown();
}

#[test]
fn test_filelist_hot_switch_removes_old_and_adds_new_symbols() {
    let dir = TempDir::new("nav-filelist-switch");
    let ws = dir.join("ws");
    let outside = dir.join("outside");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let src_a = outside.join("alpha.sv");
    let src_b = outside.join("beta.sv");
    write_file(&src_a, "module filelist_alpha; endmodule\n");
    write_file(&src_b, "module filelist_beta; endmodule\n");
    write_file(&ws.join("a.f"), "../outside/alpha.sv\n");
    write_file(&ws.join("b.f"), "../outside/beta.sv\n");

    let config_path = dir.join("config.json");
    let write_cfg = |filelist: &str| {
        let mut cfg = config_value(4, false, true, true, true, "auto");
        cfg["workspace"]["filelist"] = json!(filelist);
        fs::write(&config_path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
    };
    write_cfg("a.f");
    let root_uri = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_root(Some(root_uri.as_str()), json!({}));

    let syms_a = workspace_symbols(&mut client, "filelist_");
    let names_a: Vec<&str> = syms_a
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert_eq!(names_a, vec!["filelist_alpha"], "initial filelist A symbols");

    // Switch persisted config to filelist B; next navigation query rebuilds index.
    write_cfg("b.f");
    let syms_b = workspace_symbols(&mut client, "filelist_");
    let names_b: Vec<&str> = syms_b
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert_eq!(names_b, vec!["filelist_beta"], "old A symbol must disappear");
    assert!(
        !names_b.contains(&"filelist_alpha"),
        "alpha must be removed after switching filelists"
    );
    let uri_b = path_to_uri(&src_b).as_str().to_string();
    assert_eq!(syms_b[0]["location"]["uri"], uri_b);

    client.shutdown();
}
