#[allow(clippy::zombie_processes, clippy::unnecessary_lazy_evaluations)]
mod common;

use std::collections::HashMap;

use common::{LspClient, TempDir};
use lsp_types::{
    DiagnosticSeverity, FoldingRangeKind, InlayHintKind, InlayHintLabel, NumberOrString, Position,
    Range,
};
use serde_json::json;
use verilog_lang_server::config::FormatConfig;
use verilog_lang_server::dialect::Dialect;
use verilog_lang_server::diagnostics::{diagnostics, diagnostics_with_workspace, VLS007, VLS008};
use verilog_lang_server::folding::folding_ranges;
use verilog_lang_server::formatter::{
    format_range_extended, format_text_detailed, format_text_detailed_extended,
    ExtendedFormatConfig, FormatStatus,
};
use verilog_lang_server::inlay_hints::inlay_hints;
use verilog_lang_server::parser::{ModuleSignature, NetType, PackedDims, PortDirection, PortInfo};
use verilog_lang_server::position::LineIndex;
use verilog_lang_server::semantic_tokens::{semantic_tokens_full_enhanced, TOKEN_TYPE_CLASS};
use verilog_lang_server::server::server_capabilities;

fn diag_code(d: &lsp_types::Diagnostic) -> &str {
    match d.code.as_ref() {
        Some(NumberOrString::String(s)) => s.as_str(),
        _ => "",
    }
}

fn decode_tokens(text: &str, data: &[lsp_types::SemanticToken]) -> Vec<(u32, u32, u32, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut line = 0u32;
    let mut col = 0u32;
    for tok in data {
        line += tok.delta_line;
        if tok.delta_line == 0 {
            col += tok.delta_start;
        } else {
            col = tok.delta_start;
        }
        let slice = lines
            .get(line as usize)
            .and_then(|l| l.get(col as usize..(col + tok.length) as usize))
            .unwrap_or("")
            .to_string();
        out.push((line, col, tok.token_type, slice));
    }
    out
}

#[test]
fn test_vls007_unknown_port_on_known_submodule() {
    let src = concat!(
        "module sub(\n",
        "  input logic a,\n",
        "  output logic y\n",
        ");\n",
        "  assign y = a;\n",
        "endmodule\n",
        "\n",
        "module top(\n",
        "  input logic in_a,\n",
        "  output logic out_y\n",
        ");\n",
        "  logic extra;\n",
        "  assign extra = in_a;\n",
        "  sub u_sub (\n",
        "    .a(in_a),\n",
        "    .y(out_y),\n",
        "    .nonexistent(extra),\n",
        "    .ghost_empty()\n",
        "  );\n",
        "endmodule\n",
    );
    let diags = diagnostics(src, Dialect::SystemVerilog);
    let vls007: Vec<_> = diags.iter().filter(|d| diag_code(d) == VLS007).collect();
    assert_eq!(vls007.len(), 2, "expected 2 VLS007 diagnostics: {diags:?}");
    assert!(vls007
        .iter()
        .all(|d| d.severity == Some(DiagnosticSeverity::ERROR)));
    assert!(vls007[0].message.contains("nonexistent"));
    assert!(vls007[0].message.contains("sub"));
    assert!(vls007[1].message.contains("ghost_empty"));
}

#[test]
fn test_vls008_undeclared_signal_and_false_positive_guards() {
    let src = concat!(
        "module top #(\n",
        "  parameter int WIDTH = 8\n",
        ")(\n",
        "  input logic [WIDTH-1:0] a,\n",
        "  output logic [WIDTH-1:0] y\n",
        ");\n",
        "  typedef enum logic { IDLE, RUN } state_t;\n",
        "  state_t st;\n",
        "  function automatic logic [WIDTH-1:0] helper(input logic [WIDTH-1:0] v);\n",
        "    helper = v;\n",
        "  endfunction\n",
        "  always_comb begin : main_blk\n",
        "    st = IDLE;\n",
        "    if (st == RUN)\n",
        "      y = helper(a) + missing_sig;\n",
        "    else\n",
        "      y = a;\n",
        "  end\n",
        "endmodule\n",
    );
    let diags = diagnostics(src, Dialect::SystemVerilog);
    let vls008: Vec<_> = diags.iter().filter(|d| diag_code(d) == VLS008).collect();
    assert_eq!(
        vls008.len(),
        1,
        "only missing_sig should trigger VLS008: {diags:?}"
    );
    assert_eq!(vls008[0].severity, Some(DiagnosticSeverity::ERROR));
    assert!(vls008[0].message.contains("missing_sig"));

    // Package import suppresses VLS008 to avoid false positives on imported symbols.
    let imported = concat!(
        "module m(output logic y);\n",
        "  import my_pkg::*;\n",
        "  assign y = PKG_CONST;\n",
        "endmodule\n",
    );
    let imp_diags = diagnostics(imported, Dialect::SystemVerilog);
    assert!(
        !imp_diags.iter().any(|d| diag_code(d) == VLS008),
        "import should suppress VLS008: {imp_diags:?}"
    );

    // Cross-file external signature unknown port + undeclared host net.
    let mut ext_sigs = HashMap::new();
    ext_sigs.insert(
        "ext_sub".to_string(),
        ModuleSignature {
            name: "ext_sub".to_string(),
            ports: vec![PortInfo {
                name: "a".to_string(),
                direction: Some(PortDirection::Input),
                range: (0, 0),
                packed: PackedDims::Scalar,
                net_type: NetType::None,
                has_unpacked_dims: false,
            }],
        },
    );
    let caller = concat!(
        "module caller;\n",
        "  ext_sub u0 (.a(undef_wire), .bad_p(1'b0));\n",
        "endmodule\n",
    );
    let cdiags = diagnostics_with_workspace(caller, Dialect::SystemVerilog, &ext_sigs);
    assert!(cdiags.iter().any(|d| diag_code(d) == VLS007 && d.message.contains("bad_p")));
    assert!(cdiags.iter().any(|d| diag_code(d) == VLS008 && d.message.contains("undef_wire")));
}

#[test]
fn test_multiline_instantiation_module_name_highlighted() {
    let src = concat!(
        "module top(input logic a, output logic y);\n",
        "  sub_a u_a\n",
        "  (\n",
        "    .a(a),\n",
        "    .y(y)\n",
        "  );\n",
        "  sub_b\n",
        "  #(\n",
        "    .W(8)\n",
        "  )\n",
        "  u_b\n",
        "  (\n",
        "    .a(a)\n",
        "  );\n",
        "  sub_arr u_arr [0:3][0:1]\n",
        "  (\n",
        "    .a(a)\n",
        "  );\n",
        "endmodule\n",
    );
    let sem = semantic_tokens_full_enhanced(src, Dialect::SystemVerilog);
    let decoded = decode_tokens(src, &sem.data);
    for mod_name in ["sub_a", "sub_b", "sub_arr"] {
        assert!(
            decoded
                .iter()
                .any(|&(_, _, tt, ref s)| s == mod_name && tt == TOKEN_TYPE_CLASS),
            "expected {mod_name} to be highlighted as CLASS: {decoded:?}"
        );
    }
}

#[test]
fn test_formatter_splits_multiple_instantiation_ports_on_same_line() {
    // 1. Multi-line instantiation with 2 ports on the same line + align_ports.
    let src = concat!(
        "module top;\n",
        "  sub u_sub (\n",
        "    .a(sig_a), .long_port(sig_b)\n",
        "  );\n",
        "endmodule\n",
    );
    let cfg = ExtendedFormatConfig {
        indent_width: 2,
        use_tabs: false,
        align_ports: true,
        align_assignments: false,
        space_around_operators: false,
        indent_comments: false,
        align_comments: false,
    };
    let res = format_text_detailed_extended(src, Dialect::SystemVerilog, cfg);
    assert_eq!(res.status, FormatStatus::Formatted);
    assert_eq!(
        res.formatted,
        concat!(
            "module top;\n",
            "  sub u_sub (\n",
            "  .a        (sig_a),\n",
            "  .long_port(sig_b)\n",
            "  );\n",
            "endmodule\n",
        )
    );
    // Idempotent.
    let res2 = format_text_detailed_extended(&res.formatted, Dialect::SystemVerilog, cfg);
    assert_eq!(res2.status, FormatStatus::Unchanged);

    // 2. Single-line instantiation with 2+ ports splits in both legacy and extended.
    let one_line = "module top;\n  sub u (.a(a), .b(b));\nendmodule\n";
    let leg = format_text_detailed(
        one_line,
        Dialect::Verilog,
        FormatConfig {
            indent_width: 2,
            use_tabs: false,
        },
    );
    assert_eq!(leg.status, FormatStatus::Formatted);
    assert_eq!(
        leg.formatted,
        "module top;\n  sub u (\n  .a(a),\n  .b(b)\n  );\nendmodule\n"
    );

    // 3. Range formatting on line 1 (the single-line instantiation) returns the split edit.
    let edits = format_range_extended(
        one_line,
        Dialect::Verilog,
        ExtendedFormatConfig {
            indent_width: 2,
            ..ExtendedFormatConfig::default()
        },
        Range::new(Position::new(1, 0), Position::new(1, 22)),
    );
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].new_text, "  sub u (\n  .a(a),\n  .b(b)\n  );");

    // 4. Single-port instantiation stays on one line.
    let single_port = "module top;\n  sub u (.a(a));\nendmodule\n";
    let sp_res = format_text_detailed(
        single_port,
        Dialect::Verilog,
        FormatConfig {
            indent_width: 2,
            use_tabs: false,
        },
    );
    assert_eq!(sp_res.status, FormatStatus::Unchanged);
}

#[test]
fn test_folding_ranges_blocks_comments_and_parens() {
    let src = concat!(
        "// header line 1\n",      // 0
        "// header line 2\n",      // 1
        "module m (\n",            // 2
        "  input logic a,\n",      // 3
        "  output logic y\n",      // 4
        ");\n",                    // 5
        "  /* block\n",            // 6
        "     comment */\n",       // 7
        "  always_comb begin\n",   // 8
        "    case (a)\n",          // 9
        "      1'b0: y = 1'b1;\n", // 10
        "      default: y = 1'b0;\n", // 11
        "    endcase\n",           // 12
        "  end\n",                 // 13
        "  typedef class fwd;\n",  // 14
        "  initial disable fork;\n", // 15
        "endmodule\n",             // 16
    );
    let ranges = folding_ranges(src, Dialect::SystemVerilog);
    let pairs: Vec<(u32, u32, Option<FoldingRangeKind>)> = ranges
        .iter()
        .map(|r| (r.start_line, r.end_line, r.kind.clone()))
        .collect();
    assert!(pairs.contains(&(0, 1, Some(FoldingRangeKind::Comment))), "{pairs:?}");
    assert!(pairs.contains(&(2, 5, Some(FoldingRangeKind::Region))), "{pairs:?}");
    assert!(pairs.contains(&(2, 16, Some(FoldingRangeKind::Region))), "{pairs:?}");
    assert!(pairs.contains(&(6, 7, Some(FoldingRangeKind::Comment))), "{pairs:?}");
    assert!(pairs.contains(&(8, 13, Some(FoldingRangeKind::Region))), "{pairs:?}");
    assert!(pairs.contains(&(9, 12, Some(FoldingRangeKind::Region))), "{pairs:?}");
}

#[test]
fn test_inlay_hints_named_and_positional_port_directions() {
    let src = concat!(
        "module sub(\n",
        "  input logic clk,\n",
        "  output logic q,\n",
        "  inout wire io\n",
        ");\n",
        "  assign q = clk;\n",
        "endmodule\n",
        "\n",
        "module top(input logic c, output logic o, inout wire w);\n",
        "  sub u_named (\n",
        "    .clk(c),\n",
        "    .q(o),\n",
        "    .io(w)\n",
        "  );\n",
        "  sub u_pos (c, o, w);\n",
        "endmodule\n",
    );
    let idx = LineIndex::new(src);
    let full = idx.full_range(src);
    let hints = inlay_hints(src, Dialect::SystemVerilog, full, &HashMap::new());
    let labels: Vec<(u32, String)> = hints
        .iter()
        .map(|h| {
            let lbl = match &h.label {
                InlayHintLabel::String(s) => s.clone(),
                InlayHintLabel::LabelParts(_) => String::new(),
            };
            (h.position.line, lbl)
        })
        .collect();
    assert_eq!(
        labels,
        vec![
            (10, "input".to_string()),
            (11, "output".to_string()),
            (12, "inout".to_string()),
            (14, "in clk:".to_string()),
            (14, "out q:".to_string()),
            (14, "inout io:".to_string()),
        ]
    );
    assert!(hints.iter().all(|h| h.kind == Some(InlayHintKind::PARAMETER)));

    // Range filtering: only line 11.
    let sub_hints = inlay_hints(
        src,
        Dialect::SystemVerilog,
        Range::new(Position::new(11, 0), Position::new(11, 20)),
        &HashMap::new(),
    );
    assert_eq!(sub_hints.len(), 1);
    assert_eq!(sub_hints[0].position.line, 11);

    // Server capabilities advertise both foldingRange and inlayHint.
    let caps = server_capabilities();
    assert!(caps.folding_range_provider.is_some());
    assert!(caps.inlay_hint_provider.is_some());
}

#[test]
fn test_vls007_generate_for_and_directive_lines() {
    let src = concat!(
        "module sub(input logic a, output logic y);\n",
        "  assign y = a;\n",
        "endmodule\n",
        "module top(input logic x, output logic y);\n",
        "  generate\n",
        "    for (genvar i = 0; i < 3; i++) begin : g\n",
        "      sub u0(.bad0(undef_generate));\n",
        "    end\n",
        "    if (x) begin : g_if\n",
        "      sub u1(.bad1(x));\n",
        "    end\n",
        "  endgenerate\n",
        "  sub\n",
        "`line 1 \"a.sv\" 0\n",
        "  u2(.bad2(x));\n",
        "  sub u3\n",
        "`line 2 \"b.sv\" 0\n",
        "  (.bad3(x));\n",
        "endmodule\n",
    );
    let diags = diagnostics(src, Dialect::SystemVerilog);
    let vls007: Vec<_> = diags.iter().filter(|d| diag_code(d) == VLS007).collect();
    let joined: Vec<String> = vls007.iter().map(|d| d.message.clone()).collect();
    for port in ["bad0", "bad1", "bad2", "bad3"] {
        assert!(
            joined.iter().any(|m| m.contains(port)),
            "missing VLS007 for {port}: {diags:?}"
        );
    }
    assert_eq!(vls007.len(), 4, "expected exactly 4 VLS007: {diags:?}");
    assert!(
        diags
            .iter()
            .any(|d| diag_code(d) == VLS008 && d.message.contains("undef_generate")),
        "directive/generate instantiation expression must report VLS008: {diags:?}"
    );
}

#[test]
fn test_vls008_false_positives_pkg_hier_inline_struct_enum_and_macro() {
    let src = concat!(
        "module top(input logic y, output logic o);\n",
        "  struct packed { logic a; logic b; } s;\n",
        "  enum logic { RED, BLUE } e;\n",
        "  assign o = pkg::x;\n",
        "  assign y = top.u.sig;\n",
        "  assign s = RED;\n",
        "  assign e = BLUE;\n",
        "  assign y = s.a;\n",
        "  assign o = e;\n",
        "  assign o = `MY_MACRO(undeclared_macro_arg);\n",
        "endmodule\n",
    );
    let diags = diagnostics(src, Dialect::SystemVerilog);
    let vls008: Vec<_> = diags.iter().filter(|d| diag_code(d) == VLS008).collect();
    assert!(
        vls008.is_empty(),
        "false-positive guards must avoid VLS008: {diags:?}"
    );
}

#[test]
fn test_vls008_reports_implicit_ports_module_names_params_and_widths() {
    // Unknown module implicit named host connection.
    let unknown_implicit = concat!(
        "module top;\n",
        "  unknown u(.a);\n",
        "endmodule\n",
    );
    let diags = diagnostics(unknown_implicit, Dialect::SystemVerilog);
    assert!(
        diags
            .iter()
            .any(|d| diag_code(d) == VLS008 && d.message.contains("a")),
        "unknown u(.a) must report VLS008 for a: {diags:?}"
    );
    assert!(!diags.iter().any(|d| diag_code(d) == VLS007));

    // Known module with unknown implicit port reports both VLS007 and VLS008.
    let known_unknown_implicit = concat!(
        "module sub(input logic p);\n",
        "endmodule\n",
        "module top;\n",
        "  sub u(.bad);\n",
        "endmodule\n",
    );
    let diags = diagnostics(known_unknown_implicit, Dialect::SystemVerilog);
    assert!(
        diags
            .iter()
            .any(|d| diag_code(d) == VLS007 && d.message.contains("bad")),
        "expected VLS007 for bad: {diags:?}"
    );
    assert!(
        diags
            .iter()
            .any(|d| diag_code(d) == VLS008 && d.message.contains("bad")),
        "expected VLS008 for bad: {diags:?}"
    );

    // Known module name used as an RHS signal is not exempted by signatures.
    let module_name_rhs = concat!(
        "module sub(input logic p);\n",
        "endmodule\n",
        "module top;\n",
        "  wire y;\n",
        "  assign y = sub;\n",
        "endmodule\n",
    );
    let diags = diagnostics(module_name_rhs, Dialect::SystemVerilog);
    assert!(
        diags
            .iter()
            .any(|d| diag_code(d) == VLS008 && d.message.contains("sub")),
        "expected VLS008 for module name sub: {diags:?}"
    );

    // Named parameter override scans the actual expression but not the
    // parameter name `.P`.
    let param_override = concat!(
        "module sub #(parameter logic P = 1'b0)(input logic a, output logic b);\n",
        "  assign b = a;\n",
        "endmodule\n",
        "module top;\n",
        "  sub #(.P(unknown_param_arg)) u(.a(1'b1), .b());\n",
        "endmodule\n",
    );
    let diags = diagnostics(param_override, Dialect::SystemVerilog);
    let vls008: Vec<_> = diags
        .iter()
        .filter(|d| diag_code(d) == VLS008)
        .collect();
    assert_eq!(vls008.len(), 1, "expected only unknown_param_arg: {diags:?}");
    assert!(vls008[0].message.contains("unknown_param_arg"), "{diags:?}");
    assert!(!vls008[0].message.contains("'P'"), "{diags:?}");

    // Packed declaration range expression identifiers are tracked.
    let width_expr = concat!(
        "module top;\n",
        "  wire [missing_width-1:0] y;\n",
        "  assign y = 0;\n",
        "endmodule\n",
    );
    let diags = diagnostics(width_expr, Dialect::SystemVerilog);
    let vls008: Vec<_> = diags
        .iter()
        .filter(|d| diag_code(d) == VLS008)
        .collect();
    assert_eq!(vls008.len(), 1, "expected only missing_width: {diags:?}");
    assert!(vls008[0].message.contains("missing_width"), "{diags:?}");
}

#[test]
fn test_vls008_implicit_connection_respects_local_scope() {
    let with_local = concat!(
        "module sub(input logic a);\n",
        "endmodule\n",
        "module top;\n",
        "  generate\n",
        "    for (genvar i = 0; i < 2; i++) begin : g\n",
        "      wire a;\n",
        "      sub u(.a);\n",
        "    end\n",
        "  endgenerate\n",
        "endmodule\n",
    );
    let diags = diagnostics(with_local, Dialect::SystemVerilog);
    assert!(
        !diags.iter().any(|d| diag_code(d) == VLS008),
        "local wire a must satisfy implicit .a connection: {diags:?}"
    );

    let without_local = concat!(
        "module sub(input logic a);\n",
        "endmodule\n",
        "module top;\n",
        "  generate\n",
        "    for (genvar i = 0; i < 2; i++) begin : g\n",
        "      sub u(.a);\n",
        "    end\n",
        "  endgenerate\n",
        "endmodule\n",
    );
    let diags = diagnostics(without_local, Dialect::SystemVerilog);
    assert!(
        diags
            .iter()
            .any(|d| diag_code(d) == VLS008 && d.message.contains("a")),
        "missing local a must report VLS008: {diags:?}"
    );

    let unknown = concat!(
        "module top;\n",
        "  unknown u(.a);\n",
        "endmodule\n",
    );
    let diags = diagnostics(unknown, Dialect::SystemVerilog);
    assert!(
        diags
            .iter()
            .any(|d| diag_code(d) == VLS008 && d.message.contains("a")),
        "unknown implicit connection must report VLS008: {diags:?}"
    );
}

#[test]
fn test_vls008_module_names_and_local_enum_members_are_not_values() {
    let instantiated_name = concat!(
        "module sub(input logic a);\n",
        "endmodule\n",
        "module top(output logic y);\n",
        "  sub u(.a(1'b0));\n",
        "  assign y = sub;\n",
        "endmodule\n",
    );
    let diags = diagnostics(instantiated_name, Dialect::SystemVerilog);
    assert!(
        diags
            .iter()
            .any(|d| diag_code(d) == VLS008 && d.message.contains("sub")),
        "instantiated module name as value must report VLS008: {diags:?}"
    );

    let own_module_name = concat!(
        "module m;\n",
        "  wire y;\n",
        "  assign y = m;\n",
        "endmodule\n",
    );
    let diags = diagnostics(own_module_name, Dialect::SystemVerilog);
    assert!(
        diags
            .iter()
            .any(|d| diag_code(d) == VLS008 && d.message.contains("m")),
        "own module name as value must report VLS008: {diags:?}"
    );

    let local_enum = concat!(
        "module top(output logic y);\n",
        "  initial begin\n",
        "    enum logic { RED, BLUE } x;\n",
        "    x = RED;\n",
        "  end\n",
        "  assign y = RED;\n",
        "endmodule\n",
    );
    let diags = diagnostics(local_enum, Dialect::SystemVerilog);
    let vls008: Vec<_> = diags
        .iter()
        .filter(|d| diag_code(d) == VLS008)
        .collect();
    assert_eq!(
        vls008.len(),
        1,
        "local enum member must not leak to module scope: {diags:?}"
    );
    assert!(vls008[0].message.contains("RED"), "{diags:?}");

    let module_enum = concat!(
        "module top(output logic y);\n",
        "  enum logic { RED, BLUE } x;\n",
        "  assign x = RED;\n",
        "  assign y = x;\n",
        "endmodule\n",
    );
    let diags = diagnostics(module_enum, Dialect::SystemVerilog);
    assert!(
        !diags.iter().any(|d| diag_code(d) == VLS008),
        "module-level enum member must stay valid: {diags:?}"
    );
}

#[test]
fn test_vls008_ansi_header_and_unpacked_declaration_dimensions() {
    let ansi_header = concat!(
        "module m(input [missing-1:0] a);\n",
        "endmodule\n",
    );
    let diags = diagnostics(ansi_header, Dialect::SystemVerilog);
    assert!(
        diags
            .iter()
            .any(|d| diag_code(d) == VLS008 && d.message.contains("missing")),
        "ANSI port width must report VLS008: {diags:?}"
    );

    let unpacked = concat!(
        "module top;\n",
        "  wire a[missing-1:0];\n",
        "endmodule\n",
    );
    let diags = diagnostics(unpacked, Dialect::SystemVerilog);
    assert!(
        diags
            .iter()
            .any(|d| diag_code(d) == VLS008 && d.message.contains("missing")),
        "unpacked declaration dimension must report VLS008: {diags:?}"
    );

    let unpacked_multi = concat!(
        "module top;\n",
        "  wire a[missing_hi-1:0][missing_lo-1:0];\n",
        "endmodule\n",
    );
    let diags = diagnostics(unpacked_multi, Dialect::SystemVerilog);
    let joined: String = diags
        .iter()
        .filter(|d| diag_code(d) == VLS008)
        .map(|d| d.message.clone())
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(joined.contains("missing_hi"), "{diags:?}");
    assert!(joined.contains("missing_lo"), "{diags:?}");

    let valid_param = concat!(
        "module m #(parameter int W = 8)(\n",
        "  input logic [W-1:0] a,\n",
        "  output logic [W-1:0] y\n",
        ");\n",
        "  assign y = a;\n",
        "endmodule\n",
    );
    let diags = diagnostics(valid_param, Dialect::SystemVerilog);
    assert!(
        !diags.iter().any(|d| diag_code(d) == VLS008),
        "ANSI dimension using header parameter W must not report VLS008: {diags:?}"
    );
}

#[test]
fn test_generate_if_condition_and_branch_scope_isolation() {
    let conditional = concat!(
        "module sub(input logic a, output logic y);\n",
        "  assign y = a;\n",
        "endmodule\n",
        "module top #(parameter logic EN = 1'b1)(input logic x, output logic y);\n",
        "  generate\n",
        "    if (missing) begin : g\n",
        "      sub u(.bad(x));\n",
        "    end\n",
        "    if (EN) begin : h\n",
        "      assign y = x;\n",
        "    end\n",
        "  endgenerate\n",
        "endmodule\n",
    );
    let diags = diagnostics(conditional, Dialect::SystemVerilog);
    let vls008: Vec<_> = diags
        .iter()
        .filter(|d| diag_code(d) == VLS008)
        .collect();
    assert_eq!(vls008.len(), 1, "expected only missing condition: {diags:?}");
    assert!(vls008[0].message.contains("missing"), "{diags:?}");
    assert!(
        diags
            .iter()
            .any(|d| diag_code(d) == VLS007 && d.message.contains("bad")),
        "expected VLS007 for bad: {diags:?}"
    );
    assert!(
        !diags
            .iter()
            .any(|d| diag_code(d) == VLS008 && d.message.contains("'EN'")),
        "declared parameter EN must not report VLS008: {diags:?}"
    );

    let isolated = concat!(
        "module sub(input logic a);\n",
        "endmodule\n",
        "module top(output logic y);\n",
        "  generate\n",
        "    if (1) begin : g\n",
        "      wire a;\n",
        "      enum logic { RED, BLUE } x;\n",
        "      sub u(.a);\n",
        "      sub u2(.a(a));\n",
        "      assign x = RED;\n",
        "      assign y = a;\n",
        "    end\n",
        "    if (1) begin : h\n",
        "      sub v(.a);\n",
        "      sub w(.a(a));\n",
        "    end\n",
        "  endgenerate\n",
        "  assign y = a;\n",
        "  assign y = RED;\n",
        "  assign y = g.a;\n",
        "endmodule\n",
    );
    let diags = diagnostics(isolated, Dialect::SystemVerilog);
    let vls008: Vec<_> = diags
        .iter()
        .filter(|d| diag_code(d) == VLS008)
        .collect();
    assert_eq!(
        vls008.len(),
        4,
        "expected 3 undeclared a refs and 1 RED ref: {diags:?}"
    );
    let a_count = vls008
        .iter()
        .filter(|d| d.message.contains("'a'"))
        .count();
    let red_count = vls008
        .iter()
        .filter(|d| d.message.contains("'RED'"))
        .count();
    assert_eq!(a_count, 3, "{diags:?}");
    assert_eq!(red_count, 1, "{diags:?}");
    assert!(
        vls008
            .iter()
            .all(|d| d.message.contains("'a'") || d.message.contains("'RED'")),
        "{diags:?}"
    );
    assert!(
        !vls008.iter().any(|d| d.message.contains("'g.a'")),
        "hierarchical g.a must not report VLS008: {diags:?}"
    );
}

#[test]
fn test_generate_if_end_label_else_and_local_scope() {
    let src = concat!(
        "module sub(input logic a);\n",
        "endmodule\n",
        "module top(output logic y);\n",
        "  generate\n",
        "    if (0) begin : g\n",
        "      if (0) begin : n\n",
        "      end : n\n",
        "    end : g\n",
        "    else begin : h\n",
        "      wire a;\n",
        "      sub u(.a);\n",
        "    end : h\n",
        "  endgenerate\n",
        "  assign y = a;\n",
        "  sub v(.a);\n",
        "endmodule\n",
    );
    let diags = diagnostics(src, Dialect::SystemVerilog);
    let vls008: Vec<_> = diags
        .iter()
        .filter(|d| diag_code(d) == VLS008)
        .collect();
    assert_eq!(
        vls008.len(),
        2,
        "expected two outer undeclared a refs: {diags:?}"
    );
    assert!(
        vls008.iter().all(|d| d.message.contains("'a'")),
        "only a should be undeclared: {diags:?}"
    );
}

#[test]
fn test_generate_if_local_typedef_and_import() {
    let typedef_src = concat!(
        "module top(output logic y);\n",
        "  generate\n",
        "    if (1) begin : g\n",
        "      typedef enum logic { RED, BLUE } typ;\n",
        "      typ val;\n",
        "      assign val = RED;\n",
        "    end\n",
        "  endgenerate\n",
        "  assign y = RED;\n",
        "endmodule\n",
    );
    let diags = diagnostics(typedef_src, Dialect::SystemVerilog);
    let vls008: Vec<_> = diags
        .iter()
        .filter(|d| diag_code(d) == VLS008)
        .collect();
    assert_eq!(
        vls008.len(),
        1,
        "expected only module-level RED to be undeclared: {diags:?}"
    );
    assert!(vls008[0].message.contains("'RED'"), "{diags:?}");
    assert!(
        !diags
            .iter()
            .any(|d| diag_code(d) == VLS008 && d.message.contains("'typ'")),
        "local typedef name typ must not report VLS008: {diags:?}"
    );
    assert!(
        !diags
            .iter()
            .any(|d| diag_code(d) == VLS008 && d.message.contains("'val'")),
        "local typedef variable val must not report VLS008: {diags:?}"
    );

    let import_src = concat!(
        "module top(output logic y);\n",
        "  generate\n",
        "    if (1) begin : g\n",
        "      import pkg::*;\n",
        "      wire a;\n",
        "      assign a = RED;\n",
        "      assign y = a;\n",
        "    end\n",
        "  endgenerate\n",
        "endmodule\n",
    );
    let diags = diagnostics(import_src, Dialect::SystemVerilog);
    assert!(
        !diags.iter().any(|d| diag_code(d) == VLS008),
        "import inside generate block must suppress in-block VLS008: {diags:?}"
    );
}

#[test]
fn test_local_import_does_not_suppress_vls008_outside_scope() {
    for import_line in ["import pkg::RED;", "import pkg::*;"] {
        let src = concat!(
            "package pkg;\n",
            "  parameter RED = 1;\n",
            "endpackage\n",
            "module sub(input logic a);\n",
            "endmodule\n",
            "module top;\n",
            "  wire y;\n",
            "  assign y = before_bad;\n",
            "  if (1) begin : g\n",
            "    __IMPORT__\n",
            "    wire z;\n",
            "    assign z = RED;\n",
            "  end : g\n",
            "  else begin : h\n",
            "    sub u(.a);\n",
            "  end : h\n",
            "  assign y = RED;\n",
            "  sub v(.bad(x));\n",
            "endmodule\n",
        )
        .replace("__IMPORT__", import_line);
        let diags = diagnostics(&src, Dialect::SystemVerilog);
        let vls008: Vec<_> = diags
            .iter()
            .filter(|d| diag_code(d) == VLS008)
            .collect();
        assert_eq!(
            vls008.len(),
            4,
            "import_line={import_line:?} expected four VLS008: {diags:?}"
        );
        for name in ["before_bad", "a", "RED", "x"] {
            assert!(
                vls008
                    .iter()
                    .any(|d| d.message.contains(&format!("'{name}'"))),
                "import_line={import_line:?} missing VLS008 for {name}: {diags:?}"
            );
        }
        assert!(
            !vls008
                .iter()
                .any(|d| d.message.contains("'z'") || d.message.contains("'y'")),
            "import_line={import_line:?} local z/y must not be undeclared: {diags:?}"
        );
        assert_eq!(
            diags
                .iter()
                .filter(|d| diag_code(d) == VLS007 && d.message.contains("bad"))
                .count(),
            1,
            "import_line={import_line:?} expected VLS007 bad: {diags:?}"
        );
    }
}

#[test]
fn test_inlay_hints_half_open_range_and_directive_lines() {
    let src = concat!(
        "module sub(input logic a, output logic q);\n",
        "  assign q = a;\n",
        "endmodule\n",
        "module top(input logic x, output logic y);\n",
        "  sub\n",
        "`line 1 \"a.sv\" 0\n",
        "  u1 (.a(x), .q(y));\n",
        "  sub u2\n",
        "`line 2 \"b.sv\" 0\n",
        "  (.a(x), .q(y));\n",
        "endmodule\n",
    );
    let idx = LineIndex::new(src);
    let full = idx.full_range(src);
    let hints = inlay_hints(src, Dialect::SystemVerilog, full, &HashMap::new());
    let positions: Vec<(u32, u32, String)> = hints
        .iter()
        .map(|h| {
            let lbl = match &h.label {
                InlayHintLabel::String(s) => s.clone(),
                InlayHintLabel::LabelParts(_) => String::new(),
            };
            (h.position.line, h.position.character, lbl)
        })
        .collect();
    assert_eq!(positions.len(), 4, "directive lines must not hide hints: {positions:?}");
    assert_eq!(positions[0].2, "input");
    assert_eq!(positions[1].2, "output");
    assert_eq!(positions[2].2, "input");
    assert_eq!(positions[3].2, "output");

    // Empty range at a hint position returns no hint.
    let p0 = hints[0].position;
    let p1 = hints[1].position;
    let empty = inlay_hints(
        src,
        Dialect::SystemVerilog,
        Range::new(p0, p0),
        &HashMap::new(),
    );
    assert!(empty.is_empty(), "empty range must be exclusive: {empty:?}");

    // Half-open [p0, p1) includes p0 and excludes the endpoint p1.
    let bounded = inlay_hints(
        src,
        Dialect::SystemVerilog,
        Range::new(p0, p1),
        &HashMap::new(),
    );
    assert_eq!(bounded.len(), 1, "{bounded:?}");
    assert_eq!(bounded[0].position, p0);

    // A range ending exactly at p0 excludes p0.
    let excluded = inlay_hints(
        src,
        Dialect::SystemVerilog,
        Range::new(Position::new(0, 0), p0),
        &HashMap::new(),
    );
    assert!(
        excluded.iter().all(|h| h.position != p0),
        "range end must be exclusive: {excluded:?}"
    );
}

#[test]
fn test_formatter_function_and_task_headers_not_split() {
    let src = concat!(
        "module top;\n",
        "  function automatic my_t f(input a, input b);\n",
        "    return a;\n",
        "  endfunction\n",
        "  task automatic t(input logic x, output logic y);\n",
        "    y = x;\n",
        "  endtask\n",
        "  sub u (.a(a), .b(b));\n",
        "endmodule\n",
    );
    let res = format_text_detailed(
        src,
        Dialect::SystemVerilog,
        FormatConfig {
            indent_width: 2,
            use_tabs: false,
        },
    );
    assert_eq!(res.status, FormatStatus::Formatted);
    assert!(
        res.formatted
            .contains("  function automatic my_t f(input a, input b);\n"),
        "function header must not split: {}",
        res.formatted
    );
    assert!(
        res.formatted
            .contains("  task automatic t(input logic x, output logic y);\n"),
        "task header must not split: {}",
        res.formatted
    );
    assert!(
        res.formatted.contains("  sub u (\n  .a(a),\n  .b(b)\n  );\n"),
        "module instantiation ports should still split: {}",
        res.formatted
    );
    let again = format_text_detailed(
        &res.formatted,
        Dialect::SystemVerilog,
        FormatConfig {
            indent_width: 2,
            use_tabs: false,
        },
    );
    assert_eq!(again.status, FormatStatus::Unchanged);
}

#[test]
fn test_stdio_lsp_inlay_hints_and_folding_range() {
    let dir = TempDir::new("phase5-stdio-lsp");
    let config_path = dir.join("config.json");
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_params(json!({
        "processId": null,
        "rootUri": null,
        "capabilities": {},
        "initializationOptions": {}
    }));
    let uri = "file:///workspace/phase5_stdio.sv";
    let src = concat!(
        "module sub(input logic a, output logic y);\n",
        "  assign y = a;\n",
        "endmodule\n",
        "\n",
        "module top(input logic i, output logic o);\n",
        "  sub u_named (\n",
        "    .a(i),\n",
        "    .y(o)\n",
        "  );\n",
        "  sub u_pos (i, o);\n",
        "  // fold 1\n",
        "  // fold 2\n",
        "endmodule\n",
    );
    client.open(uri, "systemverilog", src);
    let resp = client.request(
        "textDocument/inlayHint",
        json!({
            "textDocument": { "uri": uri },
            "range": {
                "start": { "line": 0, "character": 0 },
                "end": { "line": 13, "character": 0 }
            }
        }),
    );
    assert!(resp.get("error").is_none(), "{resp}");
    let hints = resp["result"].as_array().unwrap();
    assert_eq!(hints.len(), 4, "stdio inlay hints: {resp}");
    let p0 = Position::new(
        hints[0]["position"]["line"].as_u64().unwrap() as u32,
        hints[0]["position"]["character"].as_u64().unwrap() as u32,
    );
    let p1 = Position::new(
        hints[1]["position"]["line"].as_u64().unwrap() as u32,
        hints[1]["position"]["character"].as_u64().unwrap() as u32,
    );
    let empty = client.request(
        "textDocument/inlayHint",
        json!({
            "textDocument": { "uri": uri },
            "range": {
                "start": { "line": p0.line, "character": p0.character },
                "end": { "line": p0.line, "character": p0.character }
            }
        }),
    );
    assert_eq!(empty["result"], json!([]), "{empty}");
    let bounded = client.request(
        "textDocument/inlayHint",
        json!({
            "textDocument": { "uri": uri },
            "range": {
                "start": { "line": p0.line, "character": p0.character },
                "end": { "line": p1.line, "character": p1.character }
            }
        }),
    );
    let bounded_hints = bounded["result"].as_array().unwrap();
    assert_eq!(bounded_hints.len(), 1, "half-open stdio hints: {bounded}");
    assert_eq!(
        bounded_hints[0]["position"]["line"].as_u64().unwrap() as u32,
        p0.line
    );
    assert_eq!(
        bounded_hints[0]["position"]["character"].as_u64().unwrap() as u32,
        p0.character
    );

    let fold_resp = client.request(
        "textDocument/foldingRange",
        json!({ "textDocument": { "uri": uri } }),
    );
    assert!(fold_resp.get("error").is_none(), "{fold_resp}");
    let folds = fold_resp["result"].as_array().unwrap();
    assert!(
        folds.iter().any(|r| {
            r["startLine"] == 4 && r["endLine"] == 12
        }),
        "expected module top folding range [4,12]: {fold_resp}"
    );
    assert!(
        folds.iter().any(|r| {
            r["startLine"] == 10 && r["endLine"] == 11
        }),
        "expected comment folding range [10,11]: {fold_resp}"
    );
    client.shutdown();
}
