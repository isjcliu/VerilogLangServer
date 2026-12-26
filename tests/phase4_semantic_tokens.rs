mod common;

use std::fs;

use lsp_types::Position;
use serde_json::json;

use common::{LspClient, TempDir};
use verilog_lang_server::dialect::Dialect;
use verilog_lang_server::position::LineIndex;
use verilog_lang_server::semantic_tokens::{
    legend, semantic_tokens_full, semantic_tokens_full_enhanced,
};

const SAMPLE: &str = concat!(
    "`define WIDTH 8\n",
    "`define ADD(x, y) ((x)+(y)) // `FAKE_COMMENT\n",
    "`define SHOW(x) $display(\"MACRO `FAKE_STRING\", x) /* `FAKE_BLOCK */\n",
    "typedef logic [7:0] byte_t;\n",
    "interface bus_if(input logic clk);\n",
    "  logic req;\n",
    "endinterface\n",
    "package my_pkg;\n",
    "  localparam int PKG_P = 3;\n",
    "endpackage\n",
    "module child #(parameter int P = 1)(\n",
    "  input logic in_sig,\n",
    "  output logic out_sig\n",
    ");\n",
    "  assign out_sig = in_sig;\n",
    "endmodule\n",
    "module top #(parameter int MODE = 1)(\n",
    "  input logic clk,\n",
    "  input byte_t data_in,\n",
    "  output logic q\n",
    ");\n",
    "  wire internal;\n",
    "  logic [7:0] count;\n",
    "  logic hFF;\n",
    "  /* 😀 */ wire emoji_sig;\n",
    "  child #(.P(2)) u_child (\n",
    "    .in_sig(data_in),\n",
    "    .out_sig(q)\n",
    "  );\n",
    "  function automatic logic calc(input logic data_in, input int p);\n",
    "    logic tmp;\n",
    "    tmp = data_in + p + MODE + internal;\n",
    "    return tmp;\n",
    "  endfunction\n",
    "  assign q = calc(data_in, 1);\n",
    "  always_comb begin\n",
    "    count = `WIDTH;\n",
    "    `ADD(data_in, internal)\n",
    "    unknown_ident = 8'hFF;\n",
    "  end\n",
    "endmodule\n",
);

fn decode(text: &str, dialect: Dialect, enhanced: bool) -> Vec<(u32, u32, u32, u32, String)> {
    let st = if enhanced {
        semantic_tokens_full_enhanced(text, dialect)
    } else {
        semantic_tokens_full(text, dialect)
    };
    let index = LineIndex::new(text);
    let mut line = 0u32;
    let mut col = 0u32;
    let mut out = Vec::new();
    for tok in st.data {
        assert_eq!(tok.token_modifiers_bitset, 0);
        if tok.delta_line > 0 {
            line += tok.delta_line;
            col = tok.delta_start;
        } else {
            col += tok.delta_start;
        }
        let s = index
            .position_to_byte(text, Position::new(line, col))
            .expect("valid token start");
        let e = index
            .position_to_byte(text, Position::new(line, col + tok.length))
            .expect("valid token end");
        out.push((
            line,
            col,
            tok.length,
            tok.token_type,
            text[s..e].to_string(),
        ));
    }
    out
}

#[test]
fn test_enhanced_semantic_tokens_full_exact_matrix() {
    let toks = decode(SAMPLE, Dialect::SystemVerilog, true);
    let expected = vec![
        (0, 8, 5, 5, "WIDTH"),
        (1, 8, 3, 5, "ADD"),
        (2, 8, 4, 5, "SHOW"),
        (3, 0, 7, 0, "typedef"),
        (3, 8, 5, 1, "logic"),
        (3, 20, 6, 1, "byte_t"),
        (4, 0, 9, 0, "interface"),
        (4, 10, 6, 7, "bus_if"),
        (4, 17, 5, 0, "input"),
        (4, 23, 5, 1, "logic"),
        (4, 29, 3, 4, "clk"),
        (5, 2, 5, 1, "logic"),
        (5, 8, 3, 3, "req"),
        (6, 0, 12, 0, "endinterface"),
        (7, 0, 7, 0, "package"),
        (7, 8, 6, 7, "my_pkg"),
        (8, 2, 10, 0, "localparam"),
        (8, 13, 3, 1, "int"),
        (8, 17, 5, 2, "PKG_P"),
        (9, 0, 10, 0, "endpackage"),
        (10, 0, 6, 0, "module"),
        (10, 7, 5, 7, "child"),
        (10, 15, 9, 0, "parameter"),
        (10, 25, 3, 1, "int"),
        (10, 29, 1, 2, "P"),
        (11, 2, 5, 0, "input"),
        (11, 8, 5, 1, "logic"),
        (11, 14, 6, 4, "in_sig"),
        (12, 2, 6, 0, "output"),
        (12, 9, 5, 1, "logic"),
        (12, 15, 7, 4, "out_sig"),
        (14, 2, 6, 0, "assign"),
        (14, 9, 7, 4, "out_sig"),
        (14, 19, 6, 4, "in_sig"),
        (15, 0, 9, 0, "endmodule"),
        (16, 0, 6, 0, "module"),
        (16, 7, 3, 7, "top"),
        (16, 13, 9, 0, "parameter"),
        (16, 23, 3, 1, "int"),
        (16, 27, 4, 2, "MODE"),
        (17, 2, 5, 0, "input"),
        (17, 8, 5, 1, "logic"),
        (17, 14, 3, 4, "clk"),
        (18, 2, 5, 0, "input"),
        (18, 8, 6, 1, "byte_t"),
        (18, 15, 7, 4, "data_in"),
        (19, 2, 6, 0, "output"),
        (19, 9, 5, 1, "logic"),
        (19, 15, 1, 4, "q"),
        (21, 2, 4, 1, "wire"),
        (21, 7, 8, 3, "internal"),
        (22, 2, 5, 1, "logic"),
        (22, 14, 5, 3, "count"),
        (23, 2, 5, 1, "logic"),
        (23, 8, 3, 3, "hFF"),
        (24, 11, 4, 1, "wire"),
        (24, 16, 9, 3, "emoji_sig"),
        (25, 2, 5, 7, "child"),
        (26, 5, 6, 4, "in_sig"),
        (26, 12, 7, 4, "data_in"),
        (27, 5, 7, 4, "out_sig"),
        (27, 13, 1, 4, "q"),
        (29, 2, 8, 0, "function"),
        (29, 11, 9, 0, "automatic"),
        (29, 21, 5, 1, "logic"),
        (29, 27, 4, 6, "calc"),
        (29, 32, 5, 0, "input"),
        (29, 38, 5, 1, "logic"),
        (29, 44, 7, 3, "data_in"),
        (29, 53, 5, 0, "input"),
        (29, 59, 3, 1, "int"),
        (29, 63, 1, 3, "p"),
        (30, 4, 5, 1, "logic"),
        (30, 10, 3, 3, "tmp"),
        (31, 4, 3, 3, "tmp"),
        (31, 10, 7, 3, "data_in"),
        (31, 20, 1, 3, "p"),
        (31, 24, 4, 2, "MODE"),
        (31, 31, 8, 3, "internal"),
        (32, 4, 6, 0, "return"),
        (32, 11, 3, 3, "tmp"),
        (33, 2, 11, 0, "endfunction"),
        (34, 2, 6, 0, "assign"),
        (34, 9, 1, 4, "q"),
        (34, 13, 4, 6, "calc"),
        (34, 18, 7, 4, "data_in"),
        (35, 2, 11, 0, "always_comb"),
        (35, 14, 5, 0, "begin"),
        (36, 4, 5, 3, "count"),
        (36, 13, 5, 5, "WIDTH"),
        (37, 5, 3, 5, "ADD"),
        (37, 9, 7, 4, "data_in"),
        (37, 18, 8, 3, "internal"),
        (39, 2, 3, 0, "end"),
        (40, 0, 9, 0, "endmodule"),
    ];
    let actual: Vec<(u32, u32, u32, u32, &str)> = toks
        .iter()
        .map(|t| (t.0, t.1, t.2, t.3, t.4.as_str()))
        .collect();
    assert_eq!(actual, expected);
    // Strictly ascending (line, utf16_col) and non-overlapping.
    for pair in toks.windows(2) {
        let (l1, c1, len1, _, _) = &pair[0];
        let (l2, c2, _, _, _) = &pair[1];
        assert!(
            *l2 > *l1 || (*l2 == *l1 && *c2 >= *c1 + *len1),
            "tokens not strictly ordered/non-overlapping: {:?} then {:?}",
            pair[0],
            pair[1]
        );
    }
}

#[test]
fn test_nested_macro_comments_strings_and_system_functions() {
    let src = concat!(
        "`define INNER(x) x\n",
        "`define WRAP(x) `INNER(x) // `FAKE_LINE\n",
        "`define MULTI(x) /* `FAKE_BLOCK */ $display(\"`FAKE_STR\", x) \\\n",
        "  `INNER(x)\n",
        "module m;\n",
        "  initial $display(\"x\", $clog2(8));\n",
        "  assign y = `WRAP(`INNER(y));\n",
        "endmodule\n",
    );
    let toks = decode(src, Dialect::SystemVerilog, true);
    let macros: Vec<_> = toks
        .iter()
        .filter(|t| t.3 == 5)
        .map(|t| (t.0, t.1, t.4.as_str()))
        .collect();
    assert_eq!(
        macros,
        vec![
            (0, 8, "INNER"),
            (1, 8, "WRAP"),
            (1, 17, "INNER"),
            (2, 8, "MULTI"),
            (3, 3, "INNER"),
            (6, 14, "WRAP"),
            (6, 20, "INNER"),
        ]
    );
    assert!(!toks.iter().any(|t| t.4.contains("FAKE")), "{toks:?}");
    let functions: Vec<_> = toks
        .iter()
        .filter(|t| t.3 == 6)
        .map(|t| (t.0, t.1, t.4.as_str()))
        .collect();
    assert!(
        functions.contains(&(5, 10, "$display")),
        "system call must include $: {functions:?}"
    );
    assert!(
        functions.contains(&(5, 24, "$clog2")),
        "system function must include $: {functions:?}"
    );
}

#[test]
fn test_scope_isolation_shadowing_named_port_sides_and_verilog_logic() {
    let src = concat!(
        "module child #(parameter P = 1)(input p, output q);\n",
        "endmodule\n",
        "module a #(parameter P = 2)(input clk, output q);\n",
        "  wire internal;\n",
        "  function automatic logic f(input logic P, input int local_p);\n",
        "    logic local_v;\n",
        "    local_v = P + local_p + internal;\n",
        "    return local_v;\n",
        "  endfunction\n",
        "  assign q = f(P, internal);\n",
        "  child #(.P(P)) u (.p(internal), .q(q));\n",
        "endmodule\n",
        "module b;\n",
        "  wire clk;\n",
        "  wire internal;\n",
        "endmodule\n",
    );
    let toks = decode(src, Dialect::SystemVerilog, true);
    // Function formal P shadows module parameter P inside the procedure body,
    // while the call argument P outside resolves to the module parameter.
    let find = |line: u32, col: u32| {
        toks.iter()
            .find(|t| t.0 == line && t.1 == col)
            .unwrap_or_else(|| panic!("missing token at {line}:{col} in {toks:?}"))
    };
    assert_eq!(find(4, 41).4, "P");
    assert_eq!(find(4, 41).3, 3, "formal P declaration shadows module parameter");
    assert_eq!(find(6, 14).3, 3, "formal P reference inside body");
    assert_eq!(find(9, 15).3, 2, "call arg P outside procedure is parameter");
    // `#(.P(P))` parameter override: `.P` after dot is omitted (not a named
    // port property), while the inner argument P stays host PARAMETER.
    assert!(
        !toks.iter().any(|t| t.0 == 10 && t.1 == 11),
        "parameter override .P must be omitted: {toks:?}"
    );
    assert_eq!(find(10, 13).4, "P");
    assert_eq!(find(10, 13).3, 2);
    // .p side property; internal expression variable.
    assert_eq!(find(10, 23).4, "internal");
    assert_eq!(find(10, 23).3, 3);
    // Module b isolation: clk/internal are variables, not ports from module a.
    assert_eq!(find(13, 7).3, 3);
    assert_eq!(find(14, 7).3, 3);
    // Unknown identifiers are omitted.
    assert!(!toks.iter().any(|t| t.4 == "unknown_ident"));

    // Verilog mode: logic is not a builtin type keyword.
    let v = decode("module m;\n  logic x;\nendmodule\n", Dialect::Verilog, true);
    assert!(
        !v.iter().any(|t| t.4 == "logic" && t.3 == 1),
        "logic must not be TYPE in Verilog mode: {v:?}"
    );

    // Multiple instances in one declaration keep instance-port context for
    // every subsequent named connection list.
    let multi = decode(
        "module m(input logic a, input logic b);\n  child u1(.p(a)), u2(.q(b));\nendmodule\n",
        Dialect::SystemVerilog,
        true,
    );
    assert!(
        multi.iter().any(|t| t.4 == "p" && t.3 == 4),
        "p must be PROPERTY: {multi:?}"
    );
    assert!(
        multi.iter().any(|t| t.4 == "q" && t.3 == 4),
        "second instance q must be PROPERTY: {multi:?}"
    );
}

#[test]
fn test_semantic_legend_and_lsp_toggle_contract() {
    let names: Vec<String> = legend()
        .token_types
        .iter()
        .map(|t| t.as_str().to_string())
        .collect();
    assert_eq!(
        names,
        vec![
            "keyword", "type", "parameter", "variable", "property", "macro", "function",
            "class"
        ]
    );
    assert!(legend().token_modifiers.is_empty());

    let dir = TempDir::new("phase4-sem");
    let config_path = dir.join("config.json");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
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
    assert!(init.get("error").is_none(), "{init}");
    assert_eq!(
        init["result"]["capabilities"]["semanticTokensProvider"]["legend"]["tokenTypes"],
        json!([
            "keyword", "type", "parameter", "variable", "property", "macro", "function", "class"
        ])
    );
    client.notify("initialized", json!({}));
    let uri = "file:///workspace/sample.sv";
    let src = "module m;\n  wire a;\n  assign a = 1;\nendmodule\n";
    client.open(uri, "systemverilog", src);

    // Default enhanced=false => legacy keyword-only tokens.
    let legacy = client.semantic_tokens_data(uri);
    assert!(legacy.len() % 5 == 0);
    let decoded_legacy = decode(src, Dialect::SystemVerilog, false);
    assert_eq!(decoded_legacy.iter().map(|t| t.3).collect::<Vec<_>>(), vec![0; 4]);

    // semanticTokens=false suppresses even when enhanced=true.
    fs::write(
        &config_path,
        r#"{ "features": { "semanticTokens": false, "semanticTokensEnhanced": true } }"#,
    )
    .unwrap();
    assert!(client.semantic_tokens_data(uri).is_empty());

    // semanticTokens=true + enhanced=true => fine-grained tokens.
    fs::write(
        &config_path,
        r#"{ "features": { "semanticTokens": true, "semanticTokensEnhanced": true } }"#,
    )
    .unwrap();
    let enhanced = client.semantic_tokens_data(uri);
    assert!(enhanced.len() > legacy.len(), "enhanced should add tokens");

    // Hot switch back to enhanced=false -> keyword-only again.
    fs::write(
        &config_path,
        r#"{ "features": { "semanticTokens": true, "semanticTokensEnhanced": false } }"#,
    )
    .unwrap();
    let back = client.semantic_tokens_data(uri);
    assert_eq!(back, legacy);
    client.shutdown();
}

const LSP_MATRIX: &str = concat!(
    "`define WIDTH 8\n",
    "`define INNER(x) `OUTER(x) // `FAKE_LINE\n",
    "`define MULTI(x) /* `FAKE_BLOCK */ `OUTER(x) $display(\"`FAKE_STR\", x)\n",
    "typedef logic [7:0] byte_t;\n",
    "interface bus_if(input logic clk);\n",
    "  logic req;\n",
    "endinterface\n",
    "package my_pkg;\n",
    "  localparam int PKG_P = 3;\n",
    "endpackage\n",
    "module child #(parameter int P = 1)(input logic in, output logic out);\n",
    "endmodule\n",
    "module top #(parameter int MODE = 1)(\n",
    "  input logic clk,\n",
    "  input logic a,\n",
    "  input byte_t data\n",
    ");\n",
    "  wire q;\n",
    "  wire hFF;\n",
    "  logic [7:0] count;\n",
    "  child #(.WIDTH(8)) u(.p(a));\n",
    "  initial obj.unknown(a);\n",
    "  initial $display(\"%d\", 1);\n",
    "  function automatic logic calc(input logic a, input int p);\n",
    "    logic tmp;\n",
    "    tmp = a + p + MODE;\n",
    "    return tmp;\n",
    "  endfunction\n",
    "  assign q = calc(a, 1);\n",
    "  /* 😀 */ wire emoji_sig;\n",
    "  `INNER(data)\n",
    "  assign count = 8'hFF + hFF;\n",
    "endmodule\n",
    "module other;\n",
    "  wire clk;\n",
    "  wire a;\n",
    "endmodule\n",
);

fn decode_raw_semantic_data(
    text: &str,
    data: &[serde_json::Value],
) -> Vec<(u32, u32, u32, u32, u32, String)> {
    assert_eq!(data.len() % 5, 0, "raw semantic data must be 5-tuples");
    let index = LineIndex::new(text);
    let mut line = 0u32;
    let mut col = 0u32;
    let mut out = Vec::new();
    for chunk in data.chunks(5) {
        let delta_line = chunk[0].as_u64().unwrap() as u32;
        let delta_start = chunk[1].as_u64().unwrap() as u32;
        let length = chunk[2].as_u64().unwrap() as u32;
        let token_type = chunk[3].as_u64().unwrap() as u32;
        let modifiers = chunk[4].as_u64().unwrap() as u32;
        if delta_line > 0 {
            line += delta_line;
            col = delta_start;
        } else {
            col += delta_start;
        }
        let start = index
            .position_to_byte(text, Position::new(line, col))
            .expect("valid raw semantic token start");
        let end = index
            .position_to_byte(text, Position::new(line, col + length))
            .expect("valid raw semantic token end");
        out.push((
            line,
            col,
            length,
            token_type,
            modifiers,
            text[start..end].to_string(),
        ));
    }
    out
}

#[test]
fn test_enhanced_semantic_tokens_real_stdio_complete_five_tuples() {
    let dir = TempDir::new("phase4-sem-stdio-full");
    let config_path = dir.join("config.json");
    fs::write(
        &config_path,
        r#"{ "features": { "semanticTokens": true, "semanticTokensEnhanced": true } }"#,
    )
    .unwrap();
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_params(json!({
        "processId": null,
        "rootUri": null,
        "capabilities": {},
        "initializationOptions": {}
    }));
    let uri = "file:///workspace/lsp_matrix.sv";
    client.open(uri, "systemverilog", LSP_MATRIX);
    let resp = client.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": uri } }),
    );
    assert!(resp.get("error").is_none(), "{resp}");
    let data = resp["result"]["data"]
        .as_array()
        .unwrap_or_else(|| panic!("missing raw result.data: {resp}"));
    let decoded = decode_raw_semantic_data(LSP_MATRIX, data);
    let expected: Vec<(u32, u32, u32, u32, u32, &str)> = vec![
        (0, 8, 5, 5, 0, "WIDTH"),
        (1, 8, 5, 5, 0, "INNER"),
        (1, 18, 5, 5, 0, "OUTER"),
        (2, 8, 5, 5, 0, "MULTI"),
        (2, 36, 5, 5, 0, "OUTER"),
        (3, 0, 7, 0, 0, "typedef"),
        (3, 8, 5, 1, 0, "logic"),
        (3, 20, 6, 1, 0, "byte_t"),
        (4, 0, 9, 0, 0, "interface"),
        (4, 10, 6, 7, 0, "bus_if"),
        (4, 17, 5, 0, 0, "input"),
        (4, 23, 5, 1, 0, "logic"),
        (4, 29, 3, 4, 0, "clk"),
        (5, 2, 5, 1, 0, "logic"),
        (5, 8, 3, 3, 0, "req"),
        (6, 0, 12, 0, 0, "endinterface"),
        (7, 0, 7, 0, 0, "package"),
        (7, 8, 6, 7, 0, "my_pkg"),
        (8, 2, 10, 0, 0, "localparam"),
        (8, 13, 3, 1, 0, "int"),
        (8, 17, 5, 2, 0, "PKG_P"),
        (9, 0, 10, 0, 0, "endpackage"),
        (10, 0, 6, 0, 0, "module"),
        (10, 7, 5, 7, 0, "child"),
        (10, 15, 9, 0, 0, "parameter"),
        (10, 25, 3, 1, 0, "int"),
        (10, 29, 1, 2, 0, "P"),
        (10, 36, 5, 0, 0, "input"),
        (10, 42, 5, 1, 0, "logic"),
        (10, 48, 2, 4, 0, "in"),
        (10, 52, 6, 0, 0, "output"),
        (10, 59, 5, 1, 0, "logic"),
        (10, 65, 3, 4, 0, "out"),
        (11, 0, 9, 0, 0, "endmodule"),
        (12, 0, 6, 0, 0, "module"),
        (12, 7, 3, 7, 0, "top"),
        (12, 13, 9, 0, 0, "parameter"),
        (12, 23, 3, 1, 0, "int"),
        (12, 27, 4, 2, 0, "MODE"),
        (13, 2, 5, 0, 0, "input"),
        (13, 8, 5, 1, 0, "logic"),
        (13, 14, 3, 4, 0, "clk"),
        (14, 2, 5, 0, 0, "input"),
        (14, 8, 5, 1, 0, "logic"),
        (14, 14, 1, 4, 0, "a"),
        (15, 2, 5, 0, 0, "input"),
        (15, 8, 6, 1, 0, "byte_t"),
        (15, 15, 4, 4, 0, "data"),
        (17, 2, 4, 1, 0, "wire"),
        (17, 7, 1, 3, 0, "q"),
        (18, 2, 4, 1, 0, "wire"),
        (18, 7, 3, 3, 0, "hFF"),
        (19, 2, 5, 1, 0, "logic"),
        (19, 14, 5, 3, 0, "count"),
        (20, 2, 5, 7, 0, "child"),
        (20, 24, 1, 4, 0, "p"),
        (20, 26, 1, 4, 0, "a"),
        (21, 2, 7, 0, 0, "initial"),
        (21, 22, 1, 4, 0, "a"),
        (22, 2, 7, 0, 0, "initial"),
        (22, 10, 8, 6, 0, "$display"),
        (23, 2, 8, 0, 0, "function"),
        (23, 11, 9, 0, 0, "automatic"),
        (23, 21, 5, 1, 0, "logic"),
        (23, 27, 4, 6, 0, "calc"),
        (23, 32, 5, 0, 0, "input"),
        (23, 38, 5, 1, 0, "logic"),
        (23, 44, 1, 3, 0, "a"),
        (23, 47, 5, 0, 0, "input"),
        (23, 53, 3, 1, 0, "int"),
        (23, 57, 1, 3, 0, "p"),
        (24, 4, 5, 1, 0, "logic"),
        (24, 10, 3, 3, 0, "tmp"),
        (25, 4, 3, 3, 0, "tmp"),
        (25, 10, 1, 3, 0, "a"),
        (25, 14, 1, 3, 0, "p"),
        (25, 18, 4, 2, 0, "MODE"),
        (26, 4, 6, 0, 0, "return"),
        (26, 11, 3, 3, 0, "tmp"),
        (27, 2, 11, 0, 0, "endfunction"),
        (28, 2, 6, 0, 0, "assign"),
        (28, 9, 1, 3, 0, "q"),
        (28, 13, 4, 6, 0, "calc"),
        (28, 18, 1, 4, 0, "a"),
        (29, 11, 4, 1, 0, "wire"),
        (29, 16, 9, 3, 0, "emoji_sig"),
        (30, 3, 5, 5, 0, "INNER"),
        (30, 9, 4, 4, 0, "data"),
        (31, 2, 6, 0, 0, "assign"),
        (31, 9, 5, 3, 0, "count"),
        (31, 25, 3, 3, 0, "hFF"),
        (32, 0, 9, 0, 0, "endmodule"),
        (33, 0, 6, 0, 0, "module"),
        (33, 7, 5, 7, 0, "other"),
        (34, 2, 4, 1, 0, "wire"),
        (34, 7, 3, 3, 0, "clk"),
        (35, 2, 4, 1, 0, "wire"),
        (35, 7, 1, 3, 0, "a"),
        (36, 0, 9, 0, 0, "endmodule"),
    ];
    assert_eq!(decoded.len(), expected.len(), "token count");
    let decoded_five: Vec<(u32, u32, u32, u32, u32)> = decoded
        .iter()
        .map(|t| (t.0, t.1, t.2, t.3, t.4))
        .collect();
    let expected_five: Vec<(u32, u32, u32, u32, u32)> = expected
        .iter()
        .map(|t| (t.0, t.1, t.2, t.3, t.4))
        .collect();
    assert_eq!(decoded_five, expected_five);
    let decoded_text: Vec<&str> = decoded.iter().map(|t| t.5.as_str()).collect();
    let expected_text: Vec<&str> = expected.iter().map(|t| t.5).collect();
    assert_eq!(decoded_text, expected_text);
    assert!(decoded.iter().all(|t| t.4 == 0), "all modifiers bitsets zero");
    assert!(!decoded.iter().any(|t| t.0 == 20 && (t.5 == "WIDTH" || t.5 == "u")),
        "parameter override WIDTH/instance u leaked: {decoded:?}");
    assert!(
        !decoded
            .iter()
            .any(|t| t.0 == 21 && (t.5 == "obj" || t.5 == "unknown")),
        "member access leaked: {decoded:?}"
    );
    assert!(
        !decoded.iter().any(|t| t.5.contains("FAKE")),
        "macro comment/string fake tokens leaked: {decoded:?}"
    );
    client.shutdown();
}
