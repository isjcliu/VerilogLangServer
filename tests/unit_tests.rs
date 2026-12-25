use std::collections::HashSet;

use lsp_types::{CompletionItemKind, CompletionTextEdit, FormattingOptions, Position};
use serde_json::json;

use verilog_lang_server::completion::{complete, CompletionError};
use verilog_lang_server::config::{FormatConfig, InitFormatOptions};
use verilog_lang_server::dialect::Dialect;
use verilog_lang_server::formatter::{format_document, format_text};
use verilog_lang_server::keywords::{
    is_keyword, keywords_for, SYSTEMVERILOG_2017_KEYWORDS, VERILOG_2005_KEYWORDS,
};
use verilog_lang_server::lexer::{lex, TokenKind};
use verilog_lang_server::position::LineIndex;
use verilog_lang_server::semantic_tokens::{semantic_tokens_full, TOKEN_TYPE_KEYWORD};

fn decode_semantic_tokens(text: &str, dialect: Dialect) -> Vec<(u32, u32, u32, String)> {
    let st = semantic_tokens_full(text, dialect);
    let line_index = LineIndex::new(text);
    let mut line = 0u32;
    let mut col = 0u32;
    let mut out = Vec::new();
    for tok in st.data {
        assert_eq!(tok.token_type, TOKEN_TYPE_KEYWORD);
        assert_eq!(tok.token_modifiers_bitset, 0);
        if tok.delta_line > 0 {
            line += tok.delta_line;
            col = tok.delta_start;
        } else {
            col += tok.delta_start;
        }
        let start = line_index
            .position_to_byte(text, Position::new(line, col))
            .expect("valid start");
        let end = line_index
            .position_to_byte(text, Position::new(line, col + tok.length))
            .expect("valid end");
        out.push((line, col, tok.length, text[start..end].to_string()));
    }
    out
}

#[test]
fn test_dialect_detection() {
    assert_eq!(Dialect::detect("verilog", "file:///a.sv"), Dialect::Verilog);
    assert_eq!(
        Dialect::detect("systemverilog", "file:///a.v"),
        Dialect::SystemVerilog
    );
    assert_eq!(Dialect::detect("unknown", "file:///a.v"), Dialect::Verilog);
    assert_eq!(Dialect::detect("unknown", "file:///a.vh"), Dialect::Verilog);
    assert_eq!(
        Dialect::detect("unknown", "file:///a.sv"),
        Dialect::SystemVerilog
    );
    assert_eq!(
        Dialect::detect("unknown", "file:///a.svh"),
        Dialect::SystemVerilog
    );
    assert_eq!(
        Dialect::detect("plaintext", "file:///readme.txt"),
        Dialect::SystemVerilog
    );
}

#[test]
fn test_keyword_tables_sorted_unique_and_standard_counts() {
    // IEEE 1364-2005 Annex B: 124 keywords
    assert_eq!(VERILOG_2005_KEYWORDS.len(), 124);
    // IEEE 1800-2017 Table B.1: 248 keywords
    assert_eq!(SYSTEMVERILOG_2017_KEYWORDS.len(), 248);

    for table in [VERILOG_2005_KEYWORDS, SYSTEMVERILOG_2017_KEYWORDS] {
        let mut set = HashSet::new();
        for w in table.windows(2) {
            assert!(w[0] < w[1], "not strictly sorted: {} >= {}", w[0], w[1]);
        }
        for &kw in table {
            assert!(set.insert(kw), "duplicate keyword: {kw}");
        }
    }

    // Every Verilog-2005 keyword is also a SystemVerilog-2017 keyword
    for &kw in VERILOG_2005_KEYWORDS {
        assert!(
            is_keyword(Dialect::SystemVerilog, kw),
            "SV missing Verilog keyword: {kw}"
        );
    }

    // Dialect-specific checks & case sensitivity
    assert!(is_keyword(Dialect::Verilog, "module"));
    assert!(is_keyword(Dialect::Verilog, "wire"));
    assert!(is_keyword(Dialect::Verilog, "endmodule"));
    assert!(!is_keyword(Dialect::Verilog, "Module"));
    assert!(!is_keyword(Dialect::Verilog, "logic"));
    assert!(!is_keyword(Dialect::Verilog, "always_ff"));
    assert!(!is_keyword(Dialect::Verilog, "interface"));

    assert!(is_keyword(Dialect::SystemVerilog, "logic"));
    assert!(is_keyword(Dialect::SystemVerilog, "always_ff"));
    assert!(is_keyword(Dialect::SystemVerilog, "interface"));
    assert!(!is_keyword(Dialect::SystemVerilog, "Logic"));
}

#[test]
fn test_lexer_lossless_and_exclusions() {
    let src = concat!(
        "`define MY_MOD module \\\n",
        "    wire always_ff\n",
        "module top;\n",
        "    wire w;\n",
        "    logic l;\n",
        "    // module wire logic\n",
        "    /* always_ff\n",
        "       endmodule */\n",
        "    integer Module, module_x;\n",
        "    wire \\module ;\n",
        "    initial $display(\"module wire\");\n",
        "    wire x = `module;\n",
        "    always_ff @(posedge clk) begin end\n",
        "endmodule\n",
    );

    // Lossless check
    let tokens = lex(src, Dialect::SystemVerilog);
    let reconstructed: String = tokens.iter().map(|t| t.slice(src)).collect();
    assert_eq!(reconstructed, src);

    // Semantic tokens check in SystemVerilog
    let sv_kws: Vec<String> = decode_semantic_tokens(src, Dialect::SystemVerilog)
        .into_iter()
        .map(|(_, _, _, s)| s)
        .collect();
    assert_eq!(
        sv_kws,
        vec![
            "module",
            "wire",
            "logic",
            "integer",
            "wire",
            "initial",
            "wire",
            "always_ff",
            "posedge",
            "begin",
            "end",
            "endmodule"
        ]
    );

    // Semantic tokens check in Verilog (logic & always_ff excluded)
    let v_kws: Vec<String> = decode_semantic_tokens(src, Dialect::Verilog)
        .into_iter()
        .map(|(_, _, _, s)| s)
        .collect();
    assert_eq!(
        v_kws,
        vec![
            "module",
            "wire",
            "integer",
            "wire",
            "initial",
            "wire",
            "posedge",
            "begin",
            "end",
            "endmodule"
        ]
    );
}

#[test]
fn test_unclosed_block_comment_protects_to_eof() {
    let src = "module m;\n/* unclosed comment\nwire a;\nendmodule\n";
    let kws: Vec<String> = decode_semantic_tokens(src, Dialect::Verilog)
        .into_iter()
        .map(|(_, _, _, s)| s)
        .collect();
    assert_eq!(kws, vec!["module"]);
}

#[test]
fn test_empty_file_semantic_tokens() {
    let st = semantic_tokens_full("", Dialect::SystemVerilog);
    assert!(st.data.is_empty());
}

#[test]
fn test_utf16_chinese_emoji_crlf_positions() {
    // Line 0: "// 中文 😀\r\n"
    // Line 1: "/* 中文😀 */ module m;\r\n"
    // "/* " = 3, "中文" = 2 UTF-16, "😀" = 2 UTF-16, " */ " = 4 => total 11 UTF-16 units before "module"
    let src = "// 中文 😀\r\n/* 中文😀 */ module m;\r\nendmodule\r\n";
    let decoded = decode_semantic_tokens(src, Dialect::Verilog);
    assert_eq!(
        decoded,
        vec![
            (1, 11, 6, "module".to_string()),
            (2, 0, 9, "endmodule".to_string()),
        ]
    );
}

#[test]
fn test_completion_filtering_and_midword_replace() {
    // mod| in Verilog vs SystemVerilog
    let text = "mod";
    let v_items = complete(text, Dialect::Verilog, Position::new(0, 3)).unwrap();
    let v_labels: Vec<_> = v_items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(v_labels, vec!["module"]);

    let sv_items = complete(text, Dialect::SystemVerilog, Position::new(0, 3)).unwrap();
    let sv_labels: Vec<_> = sv_items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(sv_labels, vec!["modport", "module"]);

    // alw|ays mid-word completion replaces whole word `always`
    let mid = "always";
    let sv_mid = complete(mid, Dialect::SystemVerilog, Position::new(0, 3)).unwrap();
    let sv_mid_labels: Vec<_> = sv_mid.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(
        sv_mid_labels,
        vec!["always", "always_comb", "always_ff", "always_latch"]
    );
    for item in &sv_mid {
        assert_eq!(item.kind, Some(CompletionItemKind::KEYWORD));
        match item.text_edit.as_ref().unwrap() {
            CompletionTextEdit::Edit(edit) => {
                assert_eq!(edit.range.start, Position::new(0, 0));
                assert_eq!(edit.range.end, Position::new(0, 6));
                assert_eq!(edit.new_text, item.label);
            }
            _ => panic!("expected TextEdit"),
        }
    }

    let v_mid = complete(mid, Dialect::Verilog, Position::new(0, 3)).unwrap();
    let v_mid_labels: Vec<_> = v_mid.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(v_mid_labels, vec!["always"]);

    // Empty prefix returns full keyword table
    let full = complete("", Dialect::Verilog, Position::new(0, 0)).unwrap();
    assert_eq!(full.len(), keywords_for(Dialect::Verilog).len());

    // Unknown prefix returns empty
    let none = complete("zzz", Dialect::SystemVerilog, Position::new(0, 3)).unwrap();
    assert!(none.is_empty());
}

#[test]
fn test_completion_suppressed_in_protected_contexts() {
    // Line comment
    assert!(complete("// mod", Dialect::Verilog, Position::new(0, 6))
        .unwrap()
        .is_empty());
    // Block comment
    assert!(complete("/* mod */", Dialect::Verilog, Position::new(0, 5))
        .unwrap()
        .is_empty());
    // String literal
    assert!(complete("\"mod\"", Dialect::Verilog, Position::new(0, 4))
        .unwrap()
        .is_empty());
    // Macro name
    assert!(complete("a = `mod", Dialect::Verilog, Position::new(0, 8))
        .unwrap()
        .is_empty());
    // Directive line
    assert!(complete("`define mod", Dialect::Verilog, Position::new(0, 11))
        .unwrap()
        .is_empty());
    // Escaped identifier
    assert!(complete("\\mod", Dialect::Verilog, Position::new(0, 4))
        .unwrap()
        .is_empty());
    // System identifier
    assert!(complete("$disp", Dialect::Verilog, Position::new(0, 5))
        .unwrap()
        .is_empty());
}

#[test]
fn test_completion_invalid_position_rejected() {
    let text = "😀a";
    // Line out of bounds
    assert_eq!(
        complete(text, Dialect::Verilog, Position::new(5, 0)),
        Err(CompletionError::InvalidPosition)
    );
    // Column out of bounds
    assert_eq!(
        complete(text, Dialect::Verilog, Position::new(0, 10)),
        Err(CompletionError::InvalidPosition)
    );
    // Mid surrogate pair (emoji occupies UTF-16 cols 0..2, so col 1 is invalid)
    assert_eq!(
        complete(text, Dialect::Verilog, Position::new(0, 1)),
        Err(CompletionError::InvalidPosition)
    );
}

#[test]
fn test_formatter_nested_blocks_spaces_and_tabs() {
    let input = concat!(
        "module test;\n",
        "always @(posedge clk) begin\n",
        "if (rst) begin\n",
        "data <= 0;\n",
        "end else begin\n",
        "data <= data + 1;\n",
        "end\n",
        "end\n",
        "endmodule\n",
    );

    let expected_4 = concat!(
        "module test;\n",
        "    always @(posedge clk) begin\n",
        "        if (rst) begin\n",
        "            data <= 0;\n",
        "        end else begin\n",
        "            data <= data + 1;\n",
        "        end\n",
        "    end\n",
        "endmodule\n",
    );
    let out_4 = format_text(
        input,
        Dialect::Verilog,
        FormatConfig {
            indent_width: 4,
            use_tabs: false,
        },
    )
    .unwrap();
    assert_eq!(out_4, expected_4);

    // Idempotent second pass -> None / empty edits
    assert!(format_document(
        &out_4,
        Dialect::Verilog,
        FormatConfig {
            indent_width: 4,
            use_tabs: false,
        }
    )
    .is_empty());

    let expected_2 = concat!(
        "module test;\n",
        "  always @(posedge clk) begin\n",
        "    if (rst) begin\n",
        "      data <= 0;\n",
        "    end else begin\n",
        "      data <= data + 1;\n",
        "    end\n",
        "  end\n",
        "endmodule\n",
    );
    let out_2 = format_text(
        input,
        Dialect::Verilog,
        FormatConfig {
            indent_width: 2,
            use_tabs: false,
        },
    )
    .unwrap();
    assert_eq!(out_2, expected_2);

    let expected_tab = concat!(
        "module test;\n",
        "\talways @(posedge clk) begin\n",
        "\t\tif (rst) begin\n",
        "\t\t\tdata <= 0;\n",
        "\t\tend else begin\n",
        "\t\t\tdata <= data + 1;\n",
        "\t\tend\n",
        "\tend\n",
        "endmodule\n",
    );
    let out_tab = format_text(
        input,
        Dialect::Verilog,
        FormatConfig {
            indent_width: 4,
            use_tabs: true,
        },
    )
    .unwrap();
    assert_eq!(out_tab, expected_tab);

    // Lexical content invariant (non-whitespace tokens identical before and after)
    let non_ws_before: Vec<_> = lex(input, Dialect::Verilog)
        .into_iter()
        .filter(|t| !matches!(t.kind, TokenKind::Whitespace | TokenKind::Newline))
        .map(|t| (t.kind, t.slice(input)))
        .collect();
    let non_ws_after: Vec<_> = lex(&out_4, Dialect::Verilog)
        .into_iter()
        .filter(|t| !matches!(t.kind, TokenKind::Whitespace | TokenKind::Newline))
        .map(|t| (t.kind, t.slice(&out_4)))
        .collect();
    assert_eq!(non_ws_before, non_ws_after);
}

#[test]
fn test_formatter_all_block_types_and_preservations() {
    let input = concat!(
        "package pkg;\n",
        "function int f(int x);\n",
        "case (x)\n",
        "0: begin f = 1; end\n",
        "default: f = 2;\n",
        "endcase\n",
        "endfunction\n",
        "task t();\n",
        "  // keep comment indent verbatim\n",
        "\n",
        "`define M \\\n",
        "  1\n",
        "wire \\esc_id ;\n",
        "endtask\n",
        "endpackage\n",
        "interface bus;\n",
        "generate\n",
        "wire a;\n",
        "endgenerate\n",
        "endinterface", // no trailing newline
    );

    let expected = concat!(
        "package pkg;\n",
        "  function int f(int x);\n",
        "    case (x)\n",
        "      0: begin f = 1; end\n",
        "      default: f = 2;\n",
        "    endcase\n",
        "  endfunction\n",
        "  task t();\n",
        "  // keep comment indent verbatim\n",
        "\n",
        "`define M \\\n",
        "  1\n",
        "    wire \\esc_id ;\n",
        "  endtask\n",
        "endpackage\n",
        "interface bus;\n",
        "  generate\n",
        "    wire a;\n",
        "  endgenerate\n",
        "endinterface",
    );

    let out = format_text(
        input,
        Dialect::SystemVerilog,
        FormatConfig {
            indent_width: 2,
            use_tabs: false,
        },
    )
    .unwrap();
    assert_eq!(out, expected);
}

#[test]
fn test_formatter_preserves_crlf() {
    let input = "module m;\r\nwire a;\r\nendmodule\r\n";
    let expected = "module m;\r\n    wire a;\r\nendmodule\r\n";
    let out = format_text(input, Dialect::Verilog, FormatConfig::default()).unwrap();
    assert_eq!(out, expected);
}

#[test]
fn test_formatter_aborts_on_unsafe_inputs() {
    let cfg = FormatConfig::default();
    // Unbalanced
    assert!(format_text("module m;\nbegin\nendmodule\n", Dialect::Verilog, cfg).is_none());
    // Unclosed block at EOF
    assert!(format_text("module m;\nwire a;\n", Dialect::Verilog, cfg).is_none());
    // Conditional compilation
    assert!(format_text(
        "module m;\n`ifdef FOO\nwire a;\n`endif\nendmodule\n",
        Dialect::Verilog,
        cfg
    )
    .is_none());
    // Unclosed block comment
    assert!(format_text("module m;\n/* unclosed\nendmodule\n", Dialect::Verilog, cfg).is_none());
}

#[test]
fn test_config_precedence_and_validation() {
    let req_2_spaces = FormattingOptions {
        tab_size: 2,
        insert_spaces: true,
        ..Default::default()
    };
    let req_tabs = FormattingOptions {
        tab_size: 3,
        insert_spaces: false,
        ..Default::default()
    };

    // Unset init -> uses request
    let unset = InitFormatOptions::from_init_options(None);
    assert_eq!(
        unset.resolve(&req_2_spaces),
        FormatConfig {
            indent_width: 2,
            use_tabs: false
        }
    );
    assert_eq!(
        unset.resolve(&req_tabs),
        FormatConfig {
            indent_width: 3,
            use_tabs: true
        }
    );

    // Partial init override: only useTabs set -> indentWidth still comes from request
    let partial = InitFormatOptions::from_init_options(Some(&json!({
        "format": { "useTabs": true }
    })));
    assert_eq!(
        partial.resolve(&req_2_spaces),
        FormatConfig {
            indent_width: 2,
            use_tabs: true
        }
    );

    // Invalid indentWidth 0 or 9 -> falls back to default 4
    let invalid_0 = InitFormatOptions::from_init_options(Some(&json!({
        "format": { "indentWidth": 0 }
    })));
    assert_eq!(invalid_0.resolve(&req_2_spaces).indent_width, 4);

    let invalid_9 = InitFormatOptions::from_init_options(Some(&json!({
        "format": { "indentWidth": 9 }
    })));
    assert_eq!(invalid_9.resolve(&req_2_spaces).indent_width, 4);

    // Invalid request tab_size 0 or 9 -> falls back to default 4
    let bad_req = FormattingOptions {
        tab_size: 9,
        insert_spaces: true,
        ..Default::default()
    };
    assert_eq!(unset.resolve(&bad_req).indent_width, 4);
}
