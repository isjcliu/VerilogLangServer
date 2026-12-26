mod common;

use std::collections::BTreeMap;
use std::fs;

use lsp_types::{Location, Range};
use serde_json::{json, Value};

use common::{config_value, LspClient, TempDir};
use verilog_lang_server::config::{DialectMode, WorkspaceSettings};
use verilog_lang_server::dialect::Dialect;
use verilog_lang_server::navigation::{
    definition, hover, references, NavWorkspace,
};
use verilog_lang_server::position::LineIndex;
use verilog_lang_server::workspace::{
    key_to_uri, path_key, path_to_uri, WorkspaceIndex,
};

const LITERAL_DOC: &str = "`include \"extra.svh\"\nmodule top;\n  logic hFF;\n  logic _000;\n  logic _000e3;\n  logic e3;\n  logic _5e;\n  logic FF;\n  logic a;\n  logic y;\n  assign a = 1'b0;\n  assign y = 8'hFF + 1_000 + 1_000e3 + 1.2_5e+2 + 8'h\x0cFF + `OUTSIDE + my_type'(a);\nendmodule\n";

const REAL_EXPR_DOC: &str = "`include \"extra.svh\"\nmodule top;\n  logic hFF;\n  logic _000;\n  logic a;\n  logic y;\n  assign hFF = 1'b0;\n  assign _000 = 1'b0;\n  assign a = 1'b0;\n  assign y = hFF + _000;\nendmodule\n";

const LITERALS: &[&str] = &[
    "8'hFF",
    "1_000",
    "1_000e3",
    "1.2_5e+2",
    "8'h\x0cFF",
];

fn range_at(text: &str, start: usize, end: usize) -> Range {
    let li = LineIndex::new(text);
    Range::new(
        li.byte_to_position(text, start),
        li.byte_to_position(text, end),
    )
}

fn loc_at(uri: &str, text: &str, start: usize, end: usize) -> Location {
    Location {
        uri: uri.parse().unwrap(),
        range: range_at(text, start, end),
    }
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

fn declaration_names() -> [&'static str; 6] {
    ["hFF", "_000", "_000e3", "e3", "_5e", "FF"]
}

fn decl_offset(text: &str, name: &str) -> usize {
    let anchor = format!("logic {name};");
    text.find(&anchor)
        .unwrap_or_else(|| panic!("declaration {anchor:?} not found"))
        + "logic ".len()
}

#[test]
fn test_unit_numeric_literal_fragments_are_not_symbols_and_real_refs_work() {
    let dir = TempDir::new("nav-num-unit");
    let extra_path = dir.join("extra.svh");
    fs::write(&extra_path, "`define OUTSIDE 7\n").unwrap();
    let extra_uri = key_to_uri(&path_key(&extra_path));
    let top_key = path_key(&dir.join("top.sv")); // not on disk
    let idx = WorkspaceIndex::empty(Vec::new(), WorkspaceSettings::default());
    let mut open = BTreeMap::new();
    open.insert(
        top_key.clone(),
        (LITERAL_DOC.to_string(), Dialect::SystemVerilog),
    );
    let ws = NavWorkspace::build(&idx, &open, DialectMode::Auto);

    // Every byte inside each numeric literal is non-symbol across all nav queries.
    for lit in LITERALS {
        let base = LITERAL_DOC
            .find(lit)
            .unwrap_or_else(|| panic!("literal {lit:?} missing"));
        for inner in 0..lit.len() {
            let off = base + inner;
            assert!(
                hover(&ws, &top_key, off).is_none(),
                "hover at {lit:?}[{inner}] must be None"
            );
            assert!(
                definition(&ws, &top_key, off).is_empty(),
                "definition at {lit:?}[{inner}] must be empty"
            );
            assert!(
                references(&ws, &top_key, off, true).is_empty(),
                "references at {lit:?}[{inner}] must be empty"
            );
        }
    }

    // Declarations named like literal fragments must not collect pseudo refs.
    for name in declaration_names() {
        let decl = decl_offset(LITERAL_DOC, name);
        let expected_decl = loc_at(
            key_to_uri(&top_key).as_str(),
            LITERAL_DOC,
            decl,
            decl + name.len(),
        );
        let with_decl = references(&ws, &top_key, decl, true);
        assert_eq!(
            with_decl,
            vec![expected_decl.clone()],
            "declaration references for {name} must exclude numeric fragments"
        );
        assert!(
            references(&ws, &top_key, decl, false).is_empty(),
            "references without declaration for {name} must be empty"
        );
    }

    // Macro from the memory-doc include still works.
    let macro_use = LITERAL_DOC.find("`OUTSIDE").unwrap() + 2;
    assert!(hover(&ws, &top_key, macro_use).is_some());
    assert_eq!(
        definition(&ws, &top_key, macro_use),
        vec![loc_at(extra_uri.as_str(), "`define OUTSIDE 7\n", 8, 15)]
    );

    // SystemVerilog cast `my_type'(a)`: the cast type is not a symbol, but the
    // argument `a` resolves normally.
    let cast = LITERAL_DOC.find("my_type'(a)").unwrap();
    assert!(definition(&ws, &top_key, cast + 2).is_empty());
    let cast_arg = cast + "my_type'(".len();
    let a_decl = decl_offset(LITERAL_DOC, "a");
    assert_eq!(
        definition(&ws, &top_key, cast_arg),
        vec![loc_at(
            key_to_uri(&top_key).as_str(),
            LITERAL_DOC,
            a_decl,
            a_decl + 1
        )]
    );
    let a_refs = references(&ws, &top_key, a_decl, true);
    assert!(a_refs.contains(&loc_at(
        key_to_uri(&top_key).as_str(),
        LITERAL_DOC,
        cast_arg,
        cast_arg + 1
    )));

    // Control: real `hFF + _000` resolution and declaration references.
    let mut open2 = BTreeMap::new();
    open2.insert(
        top_key.clone(),
        (REAL_EXPR_DOC.to_string(), Dialect::SystemVerilog),
    );
    let ws2 = NavWorkspace::build(&idx, &open2, DialectMode::Auto);
    let uri = key_to_uri(&top_key);
    let hff_decl = find_nth(REAL_EXPR_DOC, "hFF", 0);
    let hff_assign = find_nth(REAL_EXPR_DOC, "hFF", 1);
    let hff_expr = find_nth(REAL_EXPR_DOC, "hFF", 2);
    assert_eq!(
        definition(&ws2, &top_key, hff_expr),
        vec![loc_at(uri.as_str(), REAL_EXPR_DOC, hff_decl, hff_decl + 3)]
    );
    assert_eq!(
        references(&ws2, &top_key, hff_decl, true),
        vec![
            loc_at(uri.as_str(), REAL_EXPR_DOC, hff_decl, hff_decl + 3),
            loc_at(uri.as_str(), REAL_EXPR_DOC, hff_assign, hff_assign + 3),
            loc_at(uri.as_str(), REAL_EXPR_DOC, hff_expr, hff_expr + 3),
        ]
    );
    assert_eq!(
        references(&ws2, &top_key, hff_decl, false),
        vec![
            loc_at(uri.as_str(), REAL_EXPR_DOC, hff_assign, hff_assign + 3),
            loc_at(uri.as_str(), REAL_EXPR_DOC, hff_expr, hff_expr + 3),
        ]
    );

    let u_decl = find_nth(REAL_EXPR_DOC, "_000", 0);
    let u_assign = find_nth(REAL_EXPR_DOC, "_000", 1);
    let u_expr = find_nth(REAL_EXPR_DOC, "_000", 2);
    assert_eq!(
        definition(&ws2, &top_key, u_expr),
        vec![loc_at(uri.as_str(), REAL_EXPR_DOC, u_decl, u_decl + 4)]
    );
    assert_eq!(
        references(&ws2, &top_key, u_decl, true),
        vec![
            loc_at(uri.as_str(), REAL_EXPR_DOC, u_decl, u_decl + 4),
            loc_at(uri.as_str(), REAL_EXPR_DOC, u_assign, u_assign + 4),
            loc_at(uri.as_str(), REAL_EXPR_DOC, u_expr, u_expr + 4),
        ]
    );
}

fn pos_at(text: &str, offset: usize) -> Value {
    let p = LineIndex::new(text).byte_to_position(text, offset);
    json!({ "line": p.line, "character": p.character })
}

fn e2e_position(client: &mut LspClient, method: &str, uri: &str, text: &str, offset: usize) -> Value {
    let mut params = json!({
        "textDocument": { "uri": uri },
        "position": pos_at(text, offset)
    });
    if method == "textDocument/references" {
        params["context"] = json!({ "includeDeclaration": true });
    }
    let resp = client.request(method, params);
    assert!(resp.get("error").is_none(), "{method} failed: {resp}");
    resp["result"].clone()
}

#[test]
fn test_stdio_numeric_literals_cast_and_macro() {
    let dir = TempDir::new("nav-num-stdio");
    let config_path = dir.join("config.json");
    fs::write(
        &config_path,
        serde_json::to_vec(&config_value(4, false, true, true, true, "auto")).unwrap(),
    )
    .unwrap();
    let extra_path = dir.join("extra.svh");
    fs::write(&extra_path, "`define OUTSIDE 7\n").unwrap();
    let extra_uri = path_to_uri(&extra_path).as_str().to_string();
    let top_path = dir.join("top.sv");
    let top_uri = path_to_uri(&top_path).as_str().to_string();

    let mut client = LspClient::spawn(&config_path);
    client.initialize(json!({}));
    client.open(&top_uri, "systemverilog", LITERAL_DOC);
    let _ = client.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": "file:///__num_barrier__.sv" } }),
    );
    client.take_notifications();

    // Every internal literal position returns None/[]/[] over real stdio LSP.
    for lit in LITERALS {
        let base = LITERAL_DOC.find(lit).unwrap();
        for inner in 0..lit.len() {
            let off = base + inner;
            assert!(
                e2e_position(&mut client, "textDocument/hover", &top_uri, LITERAL_DOC, off).is_null(),
                "stdio hover {lit:?}[{inner}] must be null"
            );
            assert_eq!(
                e2e_position(
                    &mut client,
                    "textDocument/definition",
                    &top_uri,
                    LITERAL_DOC,
                    off
                ),
                json!([]),
                "stdio definition {lit:?}[{inner}] must be empty"
            );
            assert_eq!(
                e2e_position(
                    &mut client,
                    "textDocument/references",
                    &top_uri,
                    LITERAL_DOC,
                    off
                ),
                json!([]),
                "stdio references {lit:?}[{inner}] must be empty"
            );
        }
    }

    // Declaration reverse references exclude pseudo literal fragments.
    for name in declaration_names() {
        let decl = decl_offset(LITERAL_DOC, name);
        let refs = e2e_position(
            &mut client,
            "textDocument/references",
            &top_uri,
            LITERAL_DOC,
            decl,
        );
        assert_eq!(
            refs.as_array().unwrap().len(),
            1,
            "stdio declaration refs for {name} must only contain declaration: {refs}"
        );
        assert_eq!(
            refs[0]["range"],
            json!({
                "start": pos_at(LITERAL_DOC, decl),
                "end": pos_at(LITERAL_DOC, decl + name.len())
            })
        );
    }

    // Macro definition across included header.
    let macro_use = LITERAL_DOC.find("`OUTSIDE").unwrap() + 2;
    let defs = e2e_position(
        &mut client,
        "textDocument/definition",
        &top_uri,
        LITERAL_DOC,
        macro_use,
    );
    assert_eq!(
        defs,
        json!([{
            "uri": extra_uri,
            "range": {
                "start": { "line": 0, "character": 8 },
                "end": { "line": 0, "character": 15 }
            }
        }])
    );

    // SV cast: `a` inside `my_type'(a)` jumps to `a` declaration.
    let cast_arg = LITERAL_DOC.find("my_type'(a)").unwrap() + "my_type'(".len();
    let a_decl = decl_offset(LITERAL_DOC, "a");
    let cast_def = e2e_position(
        &mut client,
        "textDocument/definition",
        &top_uri,
        LITERAL_DOC,
        cast_arg,
    );
    assert_eq!(
        cast_def,
        json!([{
            "uri": top_uri,
            "range": {
                "start": pos_at(LITERAL_DOC, a_decl),
                "end": pos_at(LITERAL_DOC, a_decl + 1)
            }
        }])
    );

    // Change expression to real hFF + _000: jumps and reverse refs hit precisely.
    client.change(&top_uri, 2, REAL_EXPR_DOC);
    let _ = client.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": "file:///__num_barrier__.sv" } }),
    );
    client.take_notifications();

    for name in ["hFF", "_000"] {
        let decl = find_nth(REAL_EXPR_DOC, name, 0);
        let assign = find_nth(REAL_EXPR_DOC, name, 1);
        let expr = find_nth(REAL_EXPR_DOC, name, 2);
        assert_eq!(
            e2e_position(
                &mut client,
                "textDocument/definition",
                &top_uri,
                REAL_EXPR_DOC,
                expr
            ),
            json!([{
                "uri": top_uri,
                "range": {
                    "start": pos_at(REAL_EXPR_DOC, decl),
                    "end": pos_at(REAL_EXPR_DOC, decl + name.len())
                }
            }])
        );
        assert_eq!(
            e2e_position(
                &mut client,
                "textDocument/references",
                &top_uri,
                REAL_EXPR_DOC,
                decl
            ),
            json!([
                {
                    "uri": top_uri,
                    "range": {
                        "start": pos_at(REAL_EXPR_DOC, decl),
                        "end": pos_at(REAL_EXPR_DOC, decl + name.len())
                    }
                },
                {
                    "uri": top_uri,
                    "range": {
                        "start": pos_at(REAL_EXPR_DOC, assign),
                        "end": pos_at(REAL_EXPR_DOC, assign + name.len())
                    }
                },
                {
                    "uri": top_uri,
                    "range": {
                        "start": pos_at(REAL_EXPR_DOC, expr),
                        "end": pos_at(REAL_EXPR_DOC, expr + name.len())
                    }
                }
            ])
        );
    }

    client.shutdown();
}
