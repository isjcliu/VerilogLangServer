mod common;

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use lsp_types::{FormattingOptions, FormattingProperty};
use serde_json::{json, Value};

use common::{
    config_value, get_token, legacy_config_value, post_config, preview, put_config, reset_config,
    GuiProcess, LspClient, TempDir,
};
use verilog_lang_server::config::{
    load_config_report, AppConfig, FormatSettings, InitFormatOptions, PersistedConfig,
    PersistedFormat,
};
use verilog_lang_server::dialect::Dialect;
use verilog_lang_server::formatter::{
    format_range_extended, format_text_detailed_extended, format_text_extended,
    ExtendedFormatConfig, FormatStatus,
};
use verilog_lang_server::position::LineIndex;

fn ext_full(
    indent_width: u32,
    use_tabs: bool,
    align_ports: bool,
    align_assignments: bool,
    space_around_operators: bool,
    indent_comments: bool,
    align_comments: bool,
) -> ExtendedFormatConfig {
    ExtendedFormatConfig {
        indent_width,
        use_tabs,
        align_ports,
        align_assignments,
        space_around_operators,
        indent_comments,
        align_comments,
    }
}

fn render_expected(src: &str, cfg: ExtendedFormatConfig) -> String {
    let result = format_text_detailed_extended(src, Dialect::SystemVerilog, cfg);
    assert_eq!(
        result.status,
        FormatStatus::Formatted,
        "expected Formatted, got {result:?}"
    );
    assert!(result.changed);
    assert!(!result.aborted);
    let again = format_text_detailed_extended(&result.formatted, Dialect::SystemVerilog, cfg);
    assert_eq!(
        again.status,
        FormatStatus::Unchanged,
        "second format must be Unchanged: {:?}",
        again
    );
    assert_eq!(again.formatted, result.formatted);
    result.formatted
}

fn assert_formats(src: &str, cfg: ExtendedFormatConfig, expected: &str) {
    let actual = render_expected(src, cfg);
    assert_eq!(actual, expected);
}

fn assert_unchanged(src: &str, cfg: ExtendedFormatConfig) {
    let result = format_text_detailed_extended(src, Dialect::SystemVerilog, cfg);
    assert_eq!(result.status, FormatStatus::Unchanged, "{result:?}");
    assert_eq!(result.formatted, src);
    assert!(!result.changed);
    assert!(!result.aborted);
}

fn write_file(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn apply_edits(text: &str, edits: &[Value]) -> String {
    let index = LineIndex::new(text);
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    for edit in edits {
        let start = lsp_types::Position::new(
            edit["range"]["start"]["line"].as_u64().unwrap() as u32,
            edit["range"]["start"]["character"].as_u64().unwrap() as u32,
        );
        let end = lsp_types::Position::new(
            edit["range"]["end"]["line"].as_u64().unwrap() as u32,
            edit["range"]["end"]["character"].as_u64().unwrap() as u32,
        );
        let s = index.position_to_byte(text, start).unwrap();
        let e = index.position_to_byte(text, end).unwrap();
        replacements.push((s, e, edit["newText"].as_str().unwrap().to_string()));
    }
    replacements.sort_by_key(|r| std::cmp::Reverse(r.0));
    let mut out = text.to_string();
    for (s, e, rep) in replacements {
        out.replace_range(s..e, &rep);
    }
    out
}

fn formatting_request(client: &mut LspClient, uri: &str, method: &str, range: Option<Value>, properties: Value) -> Value {
    let mut options = json!({
        "tabSize": 4,
        "insertSpaces": true
    });
    if let Some(obj) = properties.as_object() {
        for (key, value) in obj {
            options[key] = value.clone();
        }
    }
    let mut params = json!({
        "textDocument": { "uri": uri },
        "options": options
    });
    if let Some(range) = range {
        params["range"] = range;
    }
    client.request(method, params)
}

#[test]
fn test_indent_comments_pure_comment_lines_tabs_and_crlf() {
    let src = concat!(
        "module m;\n",
        "// line comment at col 0\n",
        "/* single block */\n",
        "/* a */ /* b */\n",
        "/* a */ // b\n",
        "begin\n",
        "// nested comment\n",
        "end\n",
        "endmodule\n",
    );

    // Disabled: pure comment lines keep their original leading whitespace.
    let disabled = ext_full(2, false, false, false, false, false, false);
    assert_formats(
        src,
        disabled,
        concat!(
            "module m;\n",
            "// line comment at col 0\n",
            "/* single block */\n",
            "/* a */ /* b */\n",
            "/* a */ // b\n",
            "  begin\n",
            "// nested comment\n",
            "  end\n",
            "endmodule\n",
        ),
    );

    // Enabled: every single-line closed comment-only line follows block depth.
    let enabled = ext_full(2, false, false, false, false, true, false);
    assert_formats(
        src,
        enabled,
        concat!(
            "module m;\n",
            "  // line comment at col 0\n",
            "  /* single block */\n",
            "  /* a */ /* b */\n",
            "  /* a */ // b\n",
            "  begin\n",
            "    // nested comment\n",
            "  end\n",
            "endmodule\n",
        ),
    );

    // useTabs follows the configured indentation unit.
    let tabs_src = concat!(
        "module m;\n",
        "// note\n",
        "begin\n",
        "// inner\n",
        "end\n",
        "endmodule\n",
    );
    let tabs_cfg = ext_full(4, true, false, false, false, true, false);
    assert_formats(
        tabs_src,
        tabs_cfg,
        concat!(
            "module m;\n",
            "\t// note\n",
            "\tbegin\n",
            "\t\t// inner\n",
            "\tend\n",
            "endmodule\n",
        ),
    );

    // CRLF endings are preserved 1-to-1 together with align_comments.
    let crlf_src = concat!(
        "module m;\r\n",
        "// note\r\n",
        "wire a; // one\r\n",
        "wire longer_name; // two\r\n",
        "endmodule\r\n",
    );
    let crlf_cfg = ext_full(2, false, false, false, false, true, true);
    assert_formats(
        crlf_src,
        crlf_cfg,
        concat!(
            "module m;\r\n",
            "  // note\r\n",
            "  wire a;           // one\r\n",
            "  wire longer_name; // two\r\n",
            "endmodule\r\n",
        ),
    );
}

#[test]
fn test_indent_comments_protected_multiline_directives_attributes_and_strings() {
    // Multiline block comments: a code-free first line is preserved,
    // continuation lines are preserved, and a code-leading first line keeps
    // legacy code indentation.
    let block_src = concat!(
        "module m;\n",
        "/* box\n",
        "   line2 */\n",
        "x = 1; /* frame\n",
        "   more */\n",
        "// plain\n",
        "endmodule\n",
    );
    let block_cfg = ext_full(2, false, false, false, false, true, false);
    assert_formats(
        block_src,
        block_cfg,
        concat!(
            "module m;\n",
            "/* box\n",
            "   line2 */\n",
            "  x = 1; /* frame\n",
            "   more */\n",
            "  // plain\n",
            "endmodule\n",
        ),
    );

    // Directive line + backslash continuation are preserved, while ordinary
    // comment lines and code lines follow indentation. Inside a multiline
    // attribute, its inner `//` line is skipped by indent_comments.
    let directive_src = concat!(
        "module m;\n",
        "`define FOO \\\n",
        "  bar\n",
        "(* keep = 1,\n",
        "   // attr comment\n",
        "   set = 2 *)\n",
        "// after attr\n",
        "wire a;\n",
        "endmodule\n",
    );
    let directive_cfg = ext_full(2, false, false, false, false, true, true);
    assert_formats(
        directive_src,
        directive_cfg,
        concat!(
            "module m;\n",
            "`define FOO \\\n",
            "  bar\n",
            "  (* keep = 1,\n",
            "   // attr comment\n",
            "  set = 2 *)\n",
            "  // after attr\n",
            "  wire a;\n",
            "endmodule\n",
        ),
    );

    // Multiline string continuation is preserved and breaks alignment groups.
    let string_src = concat!(
        "module m;\n",
        "wire s = \"abc\\\n",
        "def\"; // after\n",
        "// plain\n",
        "endmodule\n",
    );
    let string_cfg = ext_full(2, false, false, false, false, true, true);
    assert_formats(
        string_src,
        string_cfg,
        concat!(
            "module m;\n",
            "  wire s = \"abc\\\n",
            "def\"; // after\n",
            "  // plain\n",
            "endmodule\n",
        ),
    );
}

#[test]
fn test_align_comments_disabled_identity_isolated_and_basic_groups() {
    let group_src = concat!(
        "wire a; // one\n",
        "wire longer_name; // two\n",
        "wire b; // three\n",
    );
    let expected_group = concat!(
        "wire a;           // one\n",
        "wire longer_name; // two\n",
        "wire b;           // three\n",
    );

    // align_comments == false is a strict identity for the fifth pass.
    assert_unchanged(group_src, ext_full(4, false, false, false, false, false, false));
    assert_unchanged(
        group_src,
        ext_full(4, false, true, true, true, false, false),
    );

    // Isolated single eligible line stays at the step-4 result.
    assert_unchanged(
        "wire a; // solo\n",
        ext_full(4, false, false, false, false, false, true),
    );

    // Consecutive eligible lines align to max_prefix_end + 1.
    let align_cfg = ext_full(4, false, false, false, false, false, true);
    assert_formats(group_src, align_cfg, expected_group);

    // Group identity is (leading_ws_prefix, line_depth): endmodule and the
    // following module header share ("", 0).
    let modules_src = concat!(
        "module short;\n",
        "endmodule // a\n",
        "module longer; // b\n",
        "endmodule\n",
    );
    assert_formats(
        modules_src,
        align_cfg,
        concat!(
            "module short;\n",
            "endmodule      // a\n",
            "module longer; // b\n",
            "endmodule\n",
        ),
    );
}

#[test]
fn test_align_comments_escaped_identifier_and_mixed_block_comment_exact() {
    let align_cfg = ext_full(4, false, false, false, false, false, true);

    // Escaped identifier line keeps the first terminating whitespace byte
    // (\t) counted as 1 column; the shorter line pads to target_col = 10.
    let short_src = concat!("\\foo//bar\t// real\n", "wire a; // short\n");
    assert_formats(
        short_src,
        align_cfg,
        concat!("\\foo//bar\t// real\n", "wire a;   // short\n"),
    );

    // Escaped line as the shorter member pads with ASCII spaces after the
    // preserved tab: target_col = 18 -> 18 - (9 + 1) = 8 spaces.
    let long_src = concat!("\\foo//bar\t// real\n", "wire longer_name; // long\n");
    assert_formats(
        long_src,
        align_cfg,
        concat!(
            "\\foo//bar\t        // real\n",
            "wire longer_name; // long\n",
        ),
    );

    // More than one whitespace byte after the escaped identifier: only the
    // first original byte is retained, then padding is recomputed.
    let multi_ws_src = concat!("\\foo//bar  // real\n", "wire a; // short\n");
    assert_formats(
        multi_ws_src,
        align_cfg,
        concat!("\\foo//bar // real\n", "wire a;   // short\n"),
    );

    // Inline closed block comment before the trailing line comment is kept
    // byte-for-byte and contributes to prefix_end_col.
    let mixed_src = concat!(
        "wire a; /* note */ // first\n",
        "wire b; // second\n",
    );
    assert_formats(
        mixed_src,
        align_cfg,
        concat!(
            "wire a; /* note */ // first\n",
            "wire b;            // second\n",
        ),
    );
}

#[test]
fn test_align_comments_attribute_string_delimiters_b1_regression() {
    // Regression B1: string literals inside attributes and initialization
    // expressions contain "*/" or "(*" delimiters that must not confuse the
    // attribute boundary scan. Both trailing // columns must align to zero
    // based column 37 (26 spaces after "wire b;").
    let b1_src = concat!(
        "module z_mega_reg_top(input logic in_bus);\n",
        "(* note=\"*)\" *) string a = \"(*\"; // first\n",
        "wire b; // second\n",
        "endmodule\n",
    );
    let b1_expected = concat!(
        "module z_mega_reg_top(input logic in_bus);\n",
        "    (* note=\"*)\" *) string a = \"(*\"; // first\n",
        "    wire b;                          // second\n",
        "endmodule\n",
    );

    // Same-width control with a plain attribute value.
    let ok_src = concat!(
        "module z_mega_reg_top(input logic in_bus);\n",
        "(* note=\"ok\" *) string a = \"(*\"; // first\n",
        "wire b; // second\n",
        "endmodule\n",
    );
    let ok_expected = concat!(
        "module z_mega_reg_top(input logic in_bus);\n",
        "    (* note=\"ok\" *) string a = \"(*\"; // first\n",
        "    wire b;                          // second\n",
        "endmodule\n",
    );

    // Compact assignment variant without spaces around `=`: the legacy
    // step-2 operator scanner leaves this attribute+string line untouched, so
    // with alignComments enabled step 5 aligns both comments to column 35.
    let compact_src = concat!(
        "module z_mega_reg_top(input logic in_bus);\n",
        "(* note=\"*)\" *) string a=\"(*\"; // first\n",
        "wire b; // second\n",
        "endmodule\n",
    );
    let compact_expected = format!(
        concat!(
            "module z_mega_reg_top(input logic in_bus);\n",
            "    (* note=\"*)\" *) string a=\"(*\"; // first\n",
            "    wire b;{}// second\n",
            "endmodule\n",
        ),
        " ".repeat(24)
    );

    let configs = [
        ext_full(4, false, false, false, false, false, true),
        ext_full(4, false, false, false, false, true, true),
        ext_full(4, false, false, false, true, false, true),
        ext_full(4, false, false, false, true, true, true),
    ];

    for cfg in configs {
        // assert_formats also checks the second format is Unchanged.
        assert_formats(b1_src, cfg, b1_expected);
        assert_formats(ok_src, cfg, ok_expected);
        let rendered = render_expected(b1_src, cfg);
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[1].find("//"), Some(37), "line: {:?}", lines[1]);
        assert_eq!(lines[2].find("//"), Some(37), "line: {:?}", lines[2]);
        assert_eq!(
            lines[2],
            format!("    wire b;{}// second", " ".repeat(26)),
            "wire b; must be followed by exactly 26 spaces"
        );
    }

    // The compact assignment combination stays aligned on the step-4 output
    // with both the legacy operator scanner and alignComments enabled.
    let ops_cfg = ext_full(4, false, false, false, true, false, true);
    let ops_all_cfg = ext_full(4, false, false, false, true, true, true);
    for cfg in [ops_cfg, ops_all_cfg] {
        let rendered = render_expected(compact_src, cfg);
        assert_eq!(rendered, compact_expected);
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines[1].find("//"), Some(35), "line: {:?}", lines[1]);
        assert_eq!(lines[2].find("//"), Some(35), "line: {:?}", lines[2]);
        assert_eq!(lines[2], format!("    wire b;{}// second", " ".repeat(24)));
    }
}

#[test]
fn test_space_around_operators_attribute_string_delimiters_b2_regression() {
    // Regression B2: with both comment switches off, step 2 must keep the
    // legacy attribute scan, so a raw pseudo-closer inside the attribute
    // string makes the operator-spacing pass leave the line untouched.
    let src = concat!(
        "module z_mega_reg_top(input logic in_bus);\n",
        "(* note=\"*)\" *) wire a=1; // first\n",
        "wire b; // second\n",
        "endmodule\n",
    );
    let legacy_four_step_expected = concat!(
        "module z_mega_reg_top(input logic in_bus);\n",
        "    (* note=\"*)\" *) wire a=1; // first\n",
        "    wire b; // second\n",
        "endmodule\n",
    );
    let ops_only = ext_full(4, false, false, false, true, false, false);
    assert_formats(src, ops_only, legacy_four_step_expected);
    let rendered = render_expected(src, ops_only);
    assert_eq!(rendered, legacy_four_step_expected);
    assert!(rendered.contains("(* note=\"*)\" *) wire a=1; // first"));
    assert!(!rendered.contains("wire a = 1"));

    // With alignComments enabled, step 2 still preserves the legacy four-step
    // output while step 5 aligns both trailing // to zero-based column 30
    // (19 spaces after "wire b;").
    let aligned_expected = format!(
        concat!(
            "module z_mega_reg_top(input logic in_bus);\n",
            "    (* note=\"*)\" *) wire a=1; // first\n",
            "    wire b;{}// second\n",
            "endmodule\n",
        ),
        " ".repeat(19)
    );
    for cfg in [
        ext_full(4, false, false, false, true, false, true),
        ext_full(4, false, false, false, true, true, true),
    ] {
        // render_expected also asserts the second format is Unchanged.
        let rendered = render_expected(src, cfg);
        assert_eq!(rendered, aligned_expected);
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[1].find("//"), Some(30), "line: {:?}", lines[1]);
        assert_eq!(lines[2].find("//"), Some(30), "line: {:?}", lines[2]);
        assert_eq!(lines[2], format!("    wire b;{}// second", " ".repeat(19)));
    }
}

#[test]
fn test_align_comments_group_breaks_and_non_comment_markers() {
    let align_cfg = ext_full(4, false, false, false, false, false, true);

    // Blank lines, pure comment lines, and code lines without a trailing
    // line comment always break groups.
    let breaks_src = concat!(
        "wire very_long_name; // alone\n",
        "// pure separator\n",
        "wire a; // one\n",
        "wire longer_name; // two\n",
        "\n",
        "wire b; // three\n",
        "wire mid;\n",
        "wire c; // four\n",
        "wire longer_c; // five\n",
    );
    assert_formats(
        breaks_src,
        align_cfg,
        concat!(
            "wire very_long_name; // alone\n",
            "// pure separator\n",
            "wire a;           // one\n",
            "wire longer_name; // two\n",
            "\n",
            "wire b; // three\n",
            "wire mid;\n",
            "wire c;        // four\n",
            "wire longer_c; // five\n",
        ),
    );

    // Strings containing "//" and block comments containing "//" are not
    // mistaken for trailing line comments; real comments after them still
    // participate in alignment.
    let marker_src = concat!(
        "wire s = \"//\"; // real one\n",
        "wire longer_name = \"//\"; // real two\n",
        "wire no_comment = \"//\";\n",
        "wire b; // after\n",
        "wire longer_name; // after2\n",
    );
    assert_formats(
        marker_src,
        align_cfg,
        concat!(
            "wire s = \"//\";           // real one\n",
            "wire longer_name = \"//\"; // real two\n",
            "wire no_comment = \"//\";\n",
            "wire b;           // after\n",
            "wire longer_name; // after2\n",
        ),
    );

    let block_marker_src = concat!(
        "wire a; /* // note */\n",
        "wire b; // one\n",
        "wire longer_name; // two\n",
    );
    assert_formats(
        block_marker_src,
        align_cfg,
        concat!(
            "wire a; /* // note */\n",
            "wire b;           // one\n",
            "wire longer_name; // two\n",
        ),
    );

    // `//` inside a multiline attribute has code before it on the physical
    // line, yet the line is protected and must not join the alignment group.
    let attr_src = concat!(
        "module m;\n",
        "(* foo = 1,\n",
        "   bar = 2 // inside attr\n",
        "   baz = 3 *)\n",
        "wire a; // one\n",
        "wire longer_name; // two\n",
        "endmodule\n",
    );
    let attr_cfg = ext_full(2, false, false, false, false, false, true);
    assert_formats(
        attr_src,
        attr_cfg,
        concat!(
            "module m;\n",
            "  (* foo = 1,\n",
            "  bar = 2 // inside attr\n",
            "  baz = 3 *)\n",
            "  wire a;           // one\n",
            "  wire longer_name; // two\n",
            "endmodule\n",
        ),
    );

    // A single-line attribute containing `(* ... // ... *)` is conservatively
    // protected (unclosed attribute lexically) and not mis-split.
    let one_line_attr_src = concat!(
        "module m;\n",
        "(* keep = 1 // note *) wire a; // a\n",
        "wire b; // b\n",
        "wire longer_name; // c\n",
        "endmodule\n",
    );
    assert_formats(
        one_line_attr_src,
        attr_cfg,
        concat!(
            "module m;\n",
            "  (* keep = 1 // note *) wire a; // a\n",
            "  wire b; // b\n",
            "  wire longer_name; // c\n",
            "endmodule\n",
        ),
    );

    // @(*) is a sensitivity wildcard, not an attribute: a real trailing //
    // comment on that line is aligned normally.
    let wildcard_src = concat!(
        "always @(*) q=d; // one\n",
        "always @(*) q=longer; // two\n",
    );
    assert_formats(
        wildcard_src,
        align_cfg,
        concat!(
            "always @(*) q=d;      // one\n",
            "always @(*) q=longer; // two\n",
        ),
    );
}

#[test]
fn test_align_comments_protected_lines_break_and_never_cross() {
    let align_cfg = ext_full(4, false, false, false, false, false, true);

    // The middle line is a continuation of a multiline block comment from the
    // previous line, even though its text looks like code + trailing comment.
    // It is protected: it breaks the group and adjacent lone lines stay put.
    let block_cont_src = concat!(
        "wire a; // one\n",
        "/* multi\n",
        "line */ wire b; // two\n",
        "wire longer_name; // three\n",
    );
    assert_unchanged(block_cont_src, align_cfg);

    // Eligible lines after the protected line only align with each other.
    let after_protected_src = concat!(
        "wire very_long_name; // before\n",
        "/* multi\n",
        "line */ wire mid; // protected\n",
        "wire a; // one\n",
        "wire longer_name; // two\n",
    );
    assert_formats(
        after_protected_src,
        align_cfg,
        concat!(
            "wire very_long_name; // before\n",
            "/* multi\n",
            "line */ wire mid; // protected\n",
            "wire a;           // one\n",
            "wire longer_name; // two\n",
        ),
    );

    // Multiline attribute lines are protected and break groups.
    let attr_break_src = concat!(
        "wire very_long_name; // before\n",
        "(* keep = 1,\n",
        "   // inside attr\n",
        "   set = 2 *)\n",
        "wire a; // one\n",
        "wire longer_name; // two\n",
    );
    assert_formats(
        attr_break_src,
        align_cfg,
        concat!(
            "wire very_long_name; // before\n",
            "(* keep = 1,\n",
            "   // inside attr\n",
            "set = 2 *)\n",
            "wire a;           // one\n",
            "wire longer_name; // two\n",
        ),
    );
}

#[test]
fn test_align_comments_with_other_passes_full_off_on_and_crlf() {
    // spaceAroundOperators changes step-4 prefix widths before alignment.
    let ops_src = concat!(
        "wire a=1; // one\n",
        "wire longer_name=2; // two\n",
    );
    let ops_cfg = ext_full(4, false, false, false, true, false, true);
    assert_formats(
        ops_src,
        ops_cfg,
        concat!(
            "wire a = 1;           // one\n",
            "wire longer_name = 2; // two\n",
        ),
    );

    // alignAssignments changes step-4 prefix widths before alignment.
    let assign_src = concat!(
        "module m;\n",
        "assign a=1; // one\n",
        "assign longer_name=22; // two\n",
        "endmodule\n",
    );
    let assign_cfg = ext_full(2, false, false, true, false, false, true);
    assert_formats(
        assign_src,
        assign_cfg,
        concat!(
            "module m;\n",
            "  assign a           =1;  // one\n",
            "  assign longer_name =22; // two\n",
            "endmodule\n",
        ),
    );

    let full_src = concat!(
        "module top(\n",
        "input logic a, // short\n",
        "input logic [3:0] longer, // wide\n",
        "output logic y // out\n",
        ");\n",
        "assign a=1; // one\n",
        "assign longer_name=22; // two\n",
        "endmodule\n",
    );

    // All advanced flags off: only step-1 indentation applies.
    let all_off = ext_full(2, false, false, false, false, false, false);
    assert_formats(
        full_src,
        all_off,
        concat!(
            "module top(\n",
            "  input logic a, // short\n",
            "  input logic [3:0] longer, // wide\n",
            "  output logic y // out\n",
            "  );\n",
            "  assign a=1; // one\n",
            "  assign longer_name=22; // two\n",
            "endmodule\n",
        ),
    );

    // All advanced flags on: fixed order indent -> operators -> ports ->
    // assignments -> comments.
    let all_on = ext_full(2, false, true, true, true, false, true);
    assert_formats(
        full_src,
        all_on,
        concat!(
            "module top(\n",
            "  input logic       a,      // short\n",
            "  input logic [3:0] longer, // wide\n",
            "  output logic      y       // out\n",
            "  );\n",
            "  assign a           = 1;  // one\n",
            "  assign longer_name = 22; // two\n",
            "endmodule\n",
        ),
    );

    // Both comment options off must equal the legacy four-pass pipeline.
    let legacy = ext_full(2, false, true, true, true, false, false);
    assert_formats(
        full_src,
        legacy,
        concat!(
            "module top(\n",
            "  input logic       a, // short\n",
            "  input logic [3:0] longer, // wide\n",
            "  output logic      y // out\n",
            "  );\n",
            "  assign a           = 1; // one\n",
            "  assign longer_name = 22; // two\n",
            "endmodule\n",
        ),
    );

    // CRLF variant of a combined comment configuration.
    let crlf_src = concat!(
        "module m;\r\n",
        "// note\r\n",
        "wire a; // one\r\n",
        "wire longer_name; // two\r\n",
        "endmodule\r\n",
    );
    let crlf_cfg = ext_full(2, false, false, false, false, true, true);
    assert_formats(
        crlf_src,
        crlf_cfg,
        concat!(
            "module m;\r\n",
            "  // note\r\n",
            "  wire a;           // one\r\n",
            "  wire longer_name; // two\r\n",
            "endmodule\r\n",
        ),
    );
}

#[test]
fn test_align_comments_range_formatting_single_line_and_aborted() {
    let align_cfg = ext_full(4, false, false, false, false, false, true);
    let src = concat!(
        "wire a; // one\n",
        "wire longer_name; // two\n",
        "wire b; // three\n",
    );

    // Whole-document alignment target applies even when the selection covers
    // only one line of the group; bytes outside the selection stay untouched.
    let range = lsp_types::Range::new(
        lsp_types::Position::new(0, 0),
        lsp_types::Position::new(0, 0),
    );
    let edits = format_range_extended(src, Dialect::SystemVerilog, align_cfg, range);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].new_text, "wire a;           // one");
    assert_eq!(edits[0].range.start, lsp_types::Position::new(0, 0));
    assert_eq!(edits[0].range.end, lsp_types::Position::new(0, 14));
    let applied = format!("{}\nwire longer_name; // two\nwire b; // three\n", edits[0].new_text);
    assert_eq!(
        applied,
        concat!(
            "wire a;           // one\n",
            "wire longer_name; // two\n",
            "wire b; // three\n",
        )
    );

    // Third line selection shifts the earlier lines in the computed document
    // but only returns the selected line's edit.
    let range_last = lsp_types::Range::new(
        lsp_types::Position::new(2, 0),
        lsp_types::Position::new(2, 0),
    );
    let edits = format_range_extended(src, Dialect::SystemVerilog, align_cfg, range_last);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].new_text, "wire b;           // three");
    assert_eq!(edits[0].range.start, lsp_types::Position::new(2, 0));
    assert_eq!(edits[0].range.end, lsp_types::Position::new(2, 16));

    // Without alignment the selected line may already match step-4 output.
    let edits = format_range_extended(
        src,
        Dialect::SystemVerilog,
        ext_full(4, false, false, false, false, false, false),
        range,
    );
    assert!(edits.is_empty());

    // Aborted paths: unbalanced blocks, unclosed comments, conditional
    // directives -> original document intact, no range edits.
    let abort_cfg = ext_full(2, false, true, true, true, true, true);
    for bad in [
        "module m;\nwire a; // c\nendmodule\nendmodule\n",
        "module m;\n/* unclosed\nwire a; // c\nendmodule\n",
        "module m;\n`ifdef FOO\nwire a; // c\n`endif\nendmodule\n",
    ] {
        let result = format_text_detailed_extended(bad, Dialect::SystemVerilog, abort_cfg);
        assert_eq!(result.status, FormatStatus::Aborted, "{bad:?}");
        assert!(result.aborted);
        assert!(!result.changed);
        assert_eq!(result.formatted, bad);
        assert!(format_text_extended(bad, Dialect::SystemVerilog, abort_cfg).is_none());
        let edits = format_range_extended(
            bad,
            Dialect::SystemVerilog,
            abort_cfg,
            lsp_types::Range::new(
                lsp_types::Position::new(1, 0),
                lsp_types::Position::new(1, 0),
            ),
        );
        assert!(edits.is_empty(), "{edits:?}");
    }
}

#[test]
fn test_comment_config_direct_parse_priority_and_defaults() {
    let legacy = json!({
        "format": { "indentWidth": 4, "useTabs": false },
        "features": { "semanticTokens": true, "completion": true, "formatting": true },
        "dialect": { "mode": "auto" }
    });
    let parsed = AppConfig::parse_strict_value(&legacy).expect("legacy payload accepted");
    assert!(!parsed.format.indent_comments);
    assert!(!parsed.format.align_comments);
    let canonical = parsed.to_json_value();
    assert_eq!(canonical["format"].as_object().unwrap().len(), 7);
    assert_eq!(canonical["format"]["indentComments"], false);
    assert_eq!(canonical["format"]["alignComments"], false);

    let mut enabled = legacy.clone();
    enabled["format"]["indentComments"] = json!(true);
    enabled["format"]["alignComments"] = json!(true);
    let parsed = AppConfig::parse_strict_value(&enabled).expect("explicit booleans accepted");
    assert!(parsed.format.indent_comments);
    assert!(parsed.format.align_comments);
    assert_eq!(parsed.to_json_value()["format"].as_object().unwrap().len(), 7);
    let stored = parsed.to_storage_json_string();
    let reparsed = AppConfig::parse_strict_json(stored.as_bytes()).unwrap();
    assert_eq!(reparsed, parsed);
    let disk: Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(disk["format"]["indentComments"], true);
    assert_eq!(disk["format"]["alignComments"], true);

    for key in ["indentComments", "alignComments"] {
        for bad in [json!("true"), json!(1), json!(null), json!([])] {
            let mut payload = legacy.clone();
            payload["format"][key] = bad.clone();
            let err = AppConfig::parse_strict_value(&payload).expect_err("non-bool must reject");
            assert!(
                err.fields.contains(&format!("format.{key}")),
                "bad {bad}: {:?}",
                err.fields
            );
        }
    }
    let mut unknown = legacy.clone();
    unknown["format"]["commentUnknown"] = json!(true);
    let err = AppConfig::parse_strict_value(&unknown).expect_err("unknown key must reject");
    assert!(err.fields.contains(&"format.commentUnknown".to_string()));

    // initializationOptions.format resolves both switches; LSP
    // FormattingOptions.properties is never consulted.
    let init = InitFormatOptions::from_init_options(Some(&json!({
        "format": { "indentComments": true, "alignComments": true }
    })));
    let mut properties = HashMap::new();
    properties.insert(
        "indentComments".to_string(),
        FormattingProperty::Bool(false),
    );
    properties.insert("alignComments".to_string(), FormattingProperty::Bool(false));
    let req = FormattingOptions {
        tab_size: 2,
        insert_spaces: false,
        properties,
        ..Default::default()
    };
    let resolved = init.resolve_extended(&req);
    assert!(resolved.indent_comments);
    assert!(resolved.align_comments);
    assert_eq!(resolved.indent_width, 2);
    assert!(resolved.use_tabs);
    let resolved_default = init.resolve_default_extended();
    assert!(resolved_default.indent_comments);
    assert!(resolved_default.align_comments);

    // Invalid initializationOptions values fall back to default false.
    let invalid_init = InitFormatOptions::from_init_options(Some(&json!({
        "format": { "indentComments": "yes", "alignComments": 1 }
    })));
    let resolved = invalid_init.resolve_extended(&req);
    assert!(!resolved.indent_comments);
    assert!(!resolved.align_comments);
    let resolved_default = invalid_init.resolve_default_extended();
    assert!(!resolved_default.indent_comments);
    assert!(!resolved_default.align_comments);

    // Persisted priority: explicit Some overrides baseline/init; omitted
    // inherits baseline/init; defaults are false.
    let baseline = ExtendedFormatConfig {
        indent_comments: true,
        align_comments: true,
        ..Default::default()
    };
    let persisted_omit = PersistedConfig::default();
    assert_eq!(persisted_omit.apply_to_extended_format(baseline), baseline);
    let persisted = PersistedConfig {
        format: PersistedFormat {
            indent_comments: Some(false),
            align_comments: Some(false),
            ..Default::default()
        },
        ..Default::default()
    };
    let out = persisted.apply_to_extended_format(baseline);
    assert!(!out.indent_comments);
    assert!(!out.align_comments);
    let persisted_true = PersistedConfig {
        format: PersistedFormat {
            indent_comments: Some(true),
            align_comments: Some(true),
            ..Default::default()
        },
        ..Default::default()
    };
    let out = persisted_true.apply_to_extended_format(ExtendedFormatConfig::default());
    assert!(out.indent_comments);
    assert!(out.align_comments);
    let settings = FormatSettings {
        indent_comments: true,
        align_comments: true,
        ..Default::default()
    };
    let out = settings.to_extended_format_config();
    assert!(out.indent_comments);
    assert!(out.align_comments);

    // Tolerant disk loading: legacy file lacking the two keys warns nothing
    // and falls back to false defaults in effective AppConfig.
    let dir = TempDir::new("phase4-comment-config-direct");
    let path = dir.join("config.json");
    write_file(
        &path,
        r#"{ "format": { "indentWidth": 2, "useTabs": false }, "features": { "semanticTokens": true, "completion": true, "formatting": true }, "dialect": { "mode": "auto" } }"#,
    );
    let report = load_config_report(&path);
    assert!(report.persisted);
    assert!(report.warning.is_none(), "{:?}", report.warning);
    assert_eq!(report.persisted_config.format.indent_comments, None);
    assert_eq!(report.persisted_config.format.align_comments, None);
    assert!(!report.effective.format.indent_comments);
    assert!(!report.effective.format.align_comments);
}

#[test]
fn test_comment_config_priority_reset_lsp_and_ignore_request_properties() {
    let dir = TempDir::new("phase4-comment-lsp");
    let config_path = dir.join("config.json");
    // Old disk file missing the two new keys: initializationOptions applies.
    write_file(
        &config_path,
        r#"{ "format": { "indentWidth": 2, "useTabs": false } }"#,
    );
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_params(json!({
        "processId": null,
        "rootUri": null,
        "capabilities": {},
        "initializationOptions": {
            "format": {
                "indentWidth": 2,
                "useTabs": false,
                "indentComments": true,
                "alignComments": true
            }
        }
    }));

    let uri = "file:///workspace/comment_priority.sv";
    let src = concat!(
        "module m;\n",
        "// note\n",
        "wire a; // x\n",
        "wire longer_name; // y\n",
        "endmodule\n",
    );
    let expected_enabled = concat!(
        "module m;\n",
        "  // note\n",
        "  wire a;           // x\n",
        "  wire longer_name; // y\n",
        "endmodule\n",
    );
    let expected_disabled = concat!(
        "module m;\n",
        "// note\n",
        "  wire a; // x\n",
        "  wire longer_name; // y\n",
        "endmodule\n",
    );
    client.open(uri, "systemverilog", src);

    // LSP FormattingOptions.properties claims false, but must be ignored.
    let resp = formatting_request(
        &mut client,
        uri,
        "textDocument/formatting",
        None,
        json!({ "indentComments": false, "alignComments": false }),
    );
    assert!(resp.get("error").is_none(), "{resp}");
    let formatted = apply_edits(src, resp["result"].as_array().unwrap());
    assert_eq!(formatted, expected_enabled);

    // Range formatting selecting only one group line still returns the aligned
    // line computed from whole-document step 5; outside bytes untouched.
    let resp = formatting_request(
        &mut client,
        uri,
        "textDocument/rangeFormatting",
        Some(json!({
            "start": { "line": 2, "character": 0 },
            "end": { "line": 2, "character": 0 }
        })),
        json!({ "indentComments": false, "alignComments": false }),
    );
    assert!(resp.get("error").is_none(), "{resp}");
    let edits = resp["result"].as_array().unwrap();
    assert_eq!(edits.len(), 1, "{resp}");
    assert_eq!(edits[0]["newText"], "  wire a;           // x");
    assert_eq!(edits[0]["range"]["start"], json!({ "line": 2, "character": 0 }));
    assert_eq!(edits[0]["range"]["end"], json!({ "line": 2, "character": 12 }));
    let applied_range = apply_edits(src, edits);
    assert_eq!(
        applied_range,
        concat!(
            "module m;\n",
            "// note\n",
            "  wire a;           // x\n",
            "wire longer_name; // y\n",
            "endmodule\n",
        )
    );

    // Explicit persisted false overrides init true for both switches.
    write_file(
        &config_path,
        r#"{ "format": { "indentWidth": 2, "useTabs": false, "indentComments": false, "alignComments": false } }"#,
    );
    let resp = formatting_request(
        &mut client,
        uri,
        "textDocument/formatting",
        None,
        json!({ "indentComments": true, "alignComments": true }),
    );
    let formatted = apply_edits(src, resp["result"].as_array().unwrap());
    assert_eq!(formatted, expected_disabled);

    // Old disk file missing both keys inherits init=true again.
    write_file(&config_path, r#"{ "format": { "indentWidth": 2 } }"#);
    let resp = formatting_request(
        &mut client,
        uri,
        "textDocument/formatting",
        None,
        json!({ "indentComments": false, "alignComments": false }),
    );
    let formatted = apply_edits(src, resp["result"].as_array().unwrap());
    assert_eq!(formatted, expected_enabled);

    // Reset deletes the persisted file -> LSP falls back to init=true.
    fs::remove_file(&config_path).unwrap();
    let resp = formatting_request(
        &mut client,
        uri,
        "textDocument/formatting",
        None,
        json!({ "indentComments": false, "alignComments": false }),
    );
    let formatted = apply_edits(src, resp["result"].as_array().unwrap());
    assert_eq!(formatted, expected_enabled);
    client.shutdown();

    // Invalid initializationOptions values fall back to default false, and
    // request properties claiming true are still ignored.
    let config_path2 = dir.join("config-invalid-init.json");
    let mut client = LspClient::spawn(&config_path2);
    client.initialize_with_params(json!({
        "processId": null,
        "rootUri": null,
        "capabilities": {},
        "initializationOptions": {
            "format": {
                "indentWidth": 2,
                "useTabs": false,
                "indentComments": "yes",
                "alignComments": 1
            }
        }
    }));
    client.open(uri, "systemverilog", src);
    let resp = formatting_request(
        &mut client,
        uri,
        "textDocument/formatting",
        None,
        json!({ "indentComments": true, "alignComments": true }),
    );
    let formatted = apply_edits(src, resp["result"].as_array().unwrap());
    assert_eq!(formatted, expected_disabled);
    client.shutdown();
}

#[test]
fn test_comment_http_config_gui_preview_and_validation() {
    let dir = TempDir::new("phase4-comment-http");
    let config_path = dir.join("config.json");
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;
    let host = format!("127.0.0.1:{port}");
    let token = get_token(port);

    // Static page exposes both checkboxes, bindings and preview sample lines.
    let page = common::http(port, "GET", "/", &host, &[], &[]);
    assert_eq!(page.status, 200);
    let html = page.text();
    for needle in [
        "id=\"indent-comments\"",
        "id=\"align-comments\"",
        "indentComments",
        "alignComments",
        "el('indent-comments')",
        "el('align-comments')",
        "wire a=1; // short",
        "wire longer_name=2; // long",
        "// unindented module comment",
    ] {
        assert!(html.contains(needle), "GUI page missing {needle}");
    }

    // GET /api/config exposes canonical 7 format keys + 7 feature keys.
    let initial = common::http(port, "GET", "/api/config", &host, &[], &[]);
    assert_eq!(initial.status, 200);
    let body = initial.json();
    assert_eq!(body["config"]["format"].as_object().unwrap().len(), 7);
    assert_eq!(body["config"]["features"].as_object().unwrap().len(), 7);
    assert_eq!(body["config"]["format"]["indentComments"], false);
    assert_eq!(body["config"]["format"]["alignComments"], false);
    assert!(!config_path.exists(), "GET must not write disk");

    // Legacy payload omitting both new keys is accepted and writes false.
    let legacy = json!({
        "format": { "indentWidth": 2, "useTabs": false },
        "features": { "semanticTokens": true, "completion": true, "formatting": true },
        "dialect": { "mode": "auto" }
    });
    let reply = put_config(port, &token, &legacy);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let body = reply.json();
    assert_eq!(body["config"]["format"].as_object().unwrap().len(), 7);
    assert_eq!(body["config"]["format"]["indentComments"], false);
    assert_eq!(body["config"]["format"]["alignComments"], false);
    let disk: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    assert_eq!(disk["format"].as_object().unwrap().len(), 7);
    assert_eq!(disk["format"]["indentComments"], false);
    assert_eq!(disk["format"]["alignComments"], false);
    assert_eq!(disk["features"].as_object().unwrap().len(), 7);
    let legacy_bytes = fs::read(&config_path).unwrap();

    // POST legacy payload also accepted; new keys remain false.
    let legacy_post = legacy.clone();
    let reply = post_config(port, &token, &legacy_post);
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.json()["config"]["format"]["indentComments"], false);
    assert_eq!(reply.json()["config"]["format"]["alignComments"], false);
    assert_eq!(fs::read(&config_path).unwrap(), legacy_bytes);

    // Explicit true values persist and are read back by GET.
    let mut enabled = legacy.clone();
    enabled["format"]["indentComments"] = json!(true);
    enabled["format"]["alignComments"] = json!(true);
    let reply = put_config(port, &token, &enabled);
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.json()["config"]["format"]["indentComments"], true);
    assert_eq!(reply.json()["config"]["format"]["alignComments"], true);
    let disk: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    assert_eq!(disk["format"]["indentComments"], true);
    assert_eq!(disk["format"]["alignComments"], true);
    let enabled_bytes = fs::read(&config_path).unwrap();
    let get = common::http(port, "GET", "/api/config", &host, &[], &[]);
    assert_eq!(get.json()["config"]["format"]["indentComments"], true);
    assert_eq!(get.json()["config"]["format"]["alignComments"], true);

    // Non-boolean or unknown keys -> 400, exact field path, disk bytes kept.
    for (key, bad) in [
        ("indentComments", json!("yes")),
        ("indentComments", json!(1)),
        ("indentComments", json!(null)),
        ("alignComments", json!("yes")),
        ("alignComments", json!(0)),
        ("alignComments", json!(null)),
        ("commentUnknown", json!(true)),
    ] {
        let mut payload = enabled.clone();
        payload["format"][key] = bad.clone();
        for method in ["PUT", "POST"] {
            let reply = if method == "PUT" {
                put_config(port, &token, &payload)
            } else {
                post_config(port, &token, &payload)
            };
            assert_eq!(
                reply.status, 400,
                "{method} format.{key}={bad}: {}",
                reply.text()
            );
            assert!(
                reply.json()["fields"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|f| f == &format!("format.{key}")),
                "{method} format.{key}: {}",
                reply.text()
            );
            assert_eq!(fs::read(&config_path).unwrap(), enabled_bytes);
        }
    }

    // Preview compatibility and visible effect of each option individually.
    let code = concat!(
        "module m;\n",
        "// note\n",
        "wire a; // short\n",
        "wire longer_name; // long\n",
        "endmodule\n",
    );
    let base = json!({
        "code": code,
        "format": { "indentWidth": 2, "useTabs": false },
        "dialect": { "mode": "systemverilog" }
    });
    let baseline = preview(port, &base);
    assert_eq!(baseline.status, 200, "{}", baseline.text());
    assert_eq!(baseline.json()["status"], "formatted");
    assert_eq!(
        baseline.json()["formatted"],
        concat!(
            "module m;\n",
            "// note\n",
            "  wire a; // short\n",
            "  wire longer_name; // long\n",
            "endmodule\n",
        )
    );

    let mut indented = base.clone();
    indented["format"]["indentComments"] = json!(true);
    let p = preview(port, &indented);
    assert_eq!(p.status, 200, "{}", p.text());
    assert_eq!(
        p.json()["formatted"],
        concat!(
            "module m;\n",
            "  // note\n",
            "  wire a; // short\n",
            "  wire longer_name; // long\n",
            "endmodule\n",
        )
    );
    assert_ne!(p.json()["formatted"], baseline.json()["formatted"]);

    let mut aligned = base.clone();
    aligned["format"]["alignComments"] = json!(true);
    let p = preview(port, &aligned);
    assert_eq!(p.status, 200, "{}", p.text());
    assert_eq!(
        p.json()["formatted"],
        concat!(
            "module m;\n",
            "// note\n",
            "  wire a;           // short\n",
            "  wire longer_name; // long\n",
            "endmodule\n",
        )
    );
    assert_ne!(p.json()["formatted"], baseline.json()["formatted"]);

    let mut both = base.clone();
    both["format"]["indentComments"] = json!(true);
    both["format"]["alignComments"] = json!(true);
    let p = preview(port, &both);
    assert_eq!(p.status, 200, "{}", p.text());
    assert_eq!(
        p.json()["formatted"],
        concat!(
            "module m;\n",
            "  // note\n",
            "  wire a;           // short\n",
            "  wire longer_name; // long\n",
            "endmodule\n",
        )
    );

    // Preview rejects non-boolean/unknown new keys without writing disk.
    for (key, bad) in [
        ("indentComments", json!("yes")),
        ("alignComments", json!(1)),
        ("indentComments", json!(null)),
        ("commentUnknown", json!(true)),
    ] {
        let mut payload = base.clone();
        payload["format"][key] = bad.clone();
        let reply = preview(port, &payload);
        assert_eq!(reply.status, 400, "format.{key}={bad}: {}", reply.text());
        assert_eq!(fs::read(&config_path).unwrap(), enabled_bytes);
    }

    // Explicit false persists through POST as well.
    let mut disabled = enabled.clone();
    disabled["format"]["indentComments"] = json!(false);
    disabled["format"]["alignComments"] = json!(false);
    let reply = post_config(port, &token, &disabled);
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.json()["config"]["format"]["indentComments"], false);
    assert_eq!(reply.json()["config"]["format"]["alignComments"], false);

    // Reset deletes disk and GUI/API show default false for both keys.
    let reply = reset_config(port, &token);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let body = reply.json();
    assert_eq!(body["persisted"], false);
    assert_eq!(body["config"]["format"]["indentComments"], false);
    assert_eq!(body["config"]["format"]["alignComments"], false);
    assert!(!config_path.exists(), "reset must delete config file");
    let get = common::http(port, "GET", "/api/config", &host, &[], &[]);
    assert_eq!(get.json()["persisted"], false);
    assert_eq!(get.json()["config"]["format"]["indentComments"], false);
    assert_eq!(get.json()["config"]["format"]["alignComments"], false);

    // Sanity: helper payload with explicit new keys uses 7 format keys too.
    let _ = config_value(2, false, true, true, true, "auto");
    let _ = legacy_config_value(2, false, true, true, true, "auto");
}
