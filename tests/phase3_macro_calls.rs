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

fn apply_workspace_edit(text: &str, edit: &Value) -> String {
    let changes = edit["changes"].as_object().expect("changes object");
    let mut edits = Vec::new();
    for (_uri, list) in changes {
        for e in list.as_array().unwrap() {
            let li = LineIndex::new(text);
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
            edits.push((s, t, e["newText"].as_str().unwrap().to_string()));
        }
    }
    edits.sort_by_key(|e| core::cmp::Reverse(e.0));
    let mut out = text.to_string();
    for (s, t, rep) in edits {
        out.replace_range(s..t, &rep);
    }
    out
}

fn barrier_notes(client: &mut LspClient) -> Vec<Value> {
    let resp = client.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": "file:///__macro_barrier__.sv" } }),
    );
    assert!(resp.get("error").is_none(), "barrier failed: {resp}");
    client
        .take_notifications()
        .into_iter()
        .filter(|m| m["method"] == "textDocument/publishDiagnostics")
        .collect()
}

fn diag_codes(notes: &[Value], uri: &str) -> Vec<String> {
    let mut out = Vec::new();
    for n in notes {
        if n["params"]["uri"].as_str() == Some(uri) {
            if let Some(arr) = n["params"]["diagnostics"].as_array() {
                for d in arr {
                    if let Some(c) = d["code"].as_str() {
                        out.push(c.to_string());
                    }
                }
            }
        }
    }
    out
}

fn build_doc(call_shape: &str, input_port: bool) -> (String, usize, usize, usize, String, String) {
    let (header, decl_line, decl_anchor) = if input_port {
        ("module top(input a, output y);\n", "", "input a")
    } else {
        ("module top(output y);\n", "  wire a;\n", "wire a")
    };
    let (assign_block, arg_anchor) = match call_shape {
        "inline" => ("  assign y = `ID(a);\n", "`ID(a)"),
        "zero" => ("  assign y =\n`ID(a);\n", "`ID(a)"),
        "indent" => ("  assign y =\n  `ID(a);\n", "`ID(a)"),
        "multiline" => ("  assign y =\n  `ID(\n    a\n  );\n", "`ID(\n    a\n  )"),
        _ => unreachable!(),
    };
    let text = format!("`define ID(x) x\n{header}{decl_line}{assign_block}endmodule\n");
    let decl_off = text.find(decl_anchor).unwrap()
        + decl_anchor.rfind('a').unwrap();
    let call_off = text.find(arg_anchor).unwrap()
        + arg_anchor.rfind('a').unwrap();
    let define_off = text.find("`define ID").unwrap() + "`define ".len();

    // Expected text after renaming the argument `a` -> `next_a`.
    let arg_expected = if input_port {
        text.replacen("input a", "input next_a", 1)
    } else {
        text.replacen("wire a", "wire next_a", 1)
    };
    let arg_expected = match call_shape {
        "inline" | "zero" | "indent" => {
            arg_expected.replacen("`ID(a)", "`ID(next_a)", 1)
        }
        "multiline" => arg_expected.replacen("`ID(\n    a\n  )", "`ID(\n    next_a\n  )", 1),
        _ => unreachable!(),
    };

    // Expected text after renaming macro ID -> NEW_ID (argument stays `a`).
    let macro_expected = text
        .replacen("`define ID(x)", "`define NEW_ID(x)", 1)
        .replacen("`ID(", "`NEW_ID(", 1);

    (text, decl_off, call_off, define_off, arg_expected, macro_expected)
}

#[test]
fn test_macro_call_line_shapes_equivalent_for_args_macro_refs_and_vls004() {
    let dir = TempDir::new("p3-macro-call-shapes");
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

    for input_port in [false, true] {
        for shape in ["inline", "zero", "indent", "multiline"] {
            let (text, decl_off, call_off, define_off, arg_expected, macro_expected) =
                build_doc(shape, input_port);
            let label = format!("{}_{}", if input_port { "input" } else { "wire" }, shape);
            let uri = format!("file:///workspace/{label}.sv");
            client.open(&uri, "systemverilog", &text);
            let notes = barrier_notes(&mut client);
            let codes = diag_codes(&notes, &uri);
            assert!(
                !codes.iter().any(|c| c == "VLS004"),
                "{label}: macro arg must be read (no VLS004): {codes:?}"
            );

            // No VLS004 deletion action for the declaration.
            let actions = client.request(
                "textDocument/codeAction",
                json!({
                    "textDocument": { "uri": uri },
                    "range": { "start": pos_at(&text, decl_off), "end": pos_at(&text, decl_off + 1) },
                    "context": { "diagnostics": [], "only": ["quickfix"] }
                }),
            );
            assert!(actions.get("error").is_none(), "{actions}");
            let titles: Vec<&str> = actions["result"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|a| a["title"].as_str())
                .collect();
            assert!(
                !titles.iter().any(|t| t.starts_with("Remove unused signal")),
                "{label}: must not offer VLS004 delete: {titles:?}"
            );

            // References on declaration include the macro argument (and declaration).
            let refs = client.request(
                "textDocument/references",
                json!({
                    "textDocument": { "uri": uri },
                    "position": pos_at(&text, decl_off),
                    "context": { "includeDeclaration": true }
                }),
            );
            assert!(refs.get("error").is_none(), "{refs}");
            let locs = refs["result"].as_array().unwrap();
            let has_decl = locs.iter().any(|l| {
                l["uri"] == uri
                    && l["range"] == json!({
                        "start": pos_at(&text, decl_off),
                        "end": pos_at(&text, decl_off + 1)
                    })
            });
            let has_arg = locs.iter().any(|l| {
                l["uri"] == uri
                    && l["range"] == json!({
                        "start": pos_at(&text, call_off),
                        "end": pos_at(&text, call_off + 1)
                    })
            });
            assert!(has_decl && has_arg, "{label}: references {locs:?}");

            // Definition/hover on the macro-call argument match declaration binding.
            let def_resp = client.request(
                "textDocument/definition",
                json!({
                    "textDocument": { "uri": uri },
                    "position": pos_at(&text, call_off)
                }),
            );
            assert!(def_resp.get("error").is_none(), "{label}: {def_resp}");
            let defs = def_resp["result"].as_array().unwrap();
            assert!(
                defs.iter().any(|l| {
                    l["uri"] == uri
                        && l["range"] == json!({
                            "start": pos_at(&text, decl_off),
                            "end": pos_at(&text, decl_off + 1)
                        })
                }),
                "{label}: definition on macro arg should hit declaration: {defs:?}"
            );
            let hover_resp = client.request(
                "textDocument/hover",
                json!({
                    "textDocument": { "uri": uri },
                    "position": pos_at(&text, call_off)
                }),
            );
            assert!(hover_resp.get("error").is_none(), "{label}: {hover_resp}");
            assert!(!hover_resp["result"].is_null(), "{label}: hover on macro arg must work");

            // Macro name definition/hover work identically for line-start forms.
            let macro_call_off = text.find("`ID(").unwrap() + 1;
            let macro_def = client.request(
                "textDocument/definition",
                json!({
                    "textDocument": { "uri": uri },
                    "position": pos_at(&text, macro_call_off)
                }),
            );
            assert!(macro_def.get("error").is_none(), "{label}: {macro_def}");
            assert!(
                macro_def["result"].as_array().unwrap().iter().any(|l| {
                    l["range"] == json!({
                        "start": pos_at(&text, define_off),
                        "end": pos_at(&text, define_off + 2)
                    })
                }),
                "{label}: macro definition should hit `ID`: {macro_def}"
            );
            let macro_hover = client.request(
                "textDocument/hover",
                json!({
                    "textDocument": { "uri": uri },
                    "position": pos_at(&text, macro_call_off)
                }),
            );
            assert!(
                macro_hover["result"]["contents"]["value"]
                    .as_str()
                    .unwrap_or("")
                    .contains("**macro** `ID`"),
                "{label}: macro hover: {macro_hover}"
            );

            // Rename argument `a` -> `next_a` updates declaration and macro argument.
            let resp = client.request(
                "textDocument/rename",
                json!({
                    "textDocument": { "uri": uri },
                    "position": pos_at(&text, decl_off),
                    "newName": "next_a"
                }),
            );
            assert!(resp.get("error").is_none(), "{label} arg rename failed: {resp}");
            let applied_arg = apply_workspace_edit(&text, &resp["result"]);
            assert_eq!(applied_arg, arg_expected, "{label}: arg rename full text");

            // Rename macro ID -> NEW_ID updates declaration + call, preserving args/backtick.
            let resp = client.request(
                "textDocument/rename",
                json!({
                    "textDocument": { "uri": uri },
                    "position": pos_at(&text, define_off),
                    "newName": "NEW_ID"
                }),
            );
            assert!(resp.get("error").is_none(), "{label} macro rename failed: {resp}");
            let applied_macro = apply_workspace_edit(&text, &resp["result"]);
            assert_eq!(applied_macro, macro_expected, "{label}: macro rename full text");
            client.close(&uri);
            barrier_notes(&mut client);
        }
    }

    // Positive control: an actually unreferenced single-line declaration is removable.
    let dead_uri = "file:///workspace/dead_positive.sv";
    let dead_text = "module dead_top;\n  wire unused_sig;\nendmodule\n";
    client.open(dead_uri, "systemverilog", dead_text);
    let off = dead_text.find("unused_sig").unwrap();
    let actions = client.request(
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": dead_uri },
            "range": { "start": pos_at(dead_text, off), "end": pos_at(dead_text, off + 1) },
            "context": { "diagnostics": [], "only": ["quickfix"] }
        }),
    );
    let remove = actions["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["title"] == "Remove unused signal 'unused_sig'")
        .expect("unused single-line declaration must still be removable");
    assert_eq!(
        apply_workspace_edit(dead_text, &json!({"changes": remove["edit"]["changes"]})),
        "module dead_top;\nendmodule\n"
    );

    client.shutdown();
}
