use lsp_types::{Position, Range, TextEdit};
use verilog_lang_server::config::FormatConfig;
use verilog_lang_server::dialect::Dialect;
use verilog_lang_server::formatter::{
    format_range_extended, format_text, format_text_detailed, format_text_detailed_extended,
    format_text_extended, ExtendedFormatConfig, FormatStatus,
};
use verilog_lang_server::position::LineIndex;

fn legacy_cfg(indent_width: u32, use_tabs: bool) -> FormatConfig {
    FormatConfig {
        indent_width,
        use_tabs,
    }
}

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

fn ext_switches(indent_width: u32, mask: u8) -> ExtendedFormatConfig {
    ext_full(
        indent_width,
        false,
        mask & 1 != 0,
        mask & 2 != 0,
        mask & 4 != 0,
        mask & 8 != 0,
        mask & 16 != 0,
    )
}

fn format_ext_exact(src: &str, dialect: Dialect, cfg: ExtendedFormatConfig) -> String {
    let result = format_text_detailed_extended(src, dialect, cfg);
    assert!(
        result.status == FormatStatus::Formatted || result.status == FormatStatus::Unchanged,
        "unexpected status: {result:?}"
    );
    assert!(!result.aborted);
    let again = format_text_detailed_extended(&result.formatted, dialect, cfg);
    assert_eq!(
        again.status,
        FormatStatus::Unchanged,
        "second pass must be Unchanged: {again:?}\n{}",
        result.formatted
    );
    assert_eq!(again.formatted, result.formatted);
    assert_eq!(format_text_extended(&result.formatted, dialect, cfg), None);
    result.formatted
}

fn format_legacy_exact(src: &str, dialect: Dialect, cfg: FormatConfig) -> String {
    let result = format_text_detailed(src, dialect, cfg);
    assert!(
        result.status == FormatStatus::Formatted || result.status == FormatStatus::Unchanged,
        "unexpected status: {result:?}"
    );
    assert!(!result.aborted);
    let again = format_text_detailed(&result.formatted, dialect, cfg);
    assert_eq!(
        again.status,
        FormatStatus::Unchanged,
        "second pass must be Unchanged: {again:?}\n{}",
        result.formatted
    );
    assert_eq!(again.formatted, result.formatted);
    assert_eq!(format_text(&result.formatted, dialect, cfg), None);
    result.formatted
}

fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|b| *b == b' ').count()
}

fn line_depths(output: &str, indent_width: usize) -> Vec<usize> {
    output
        .lines()
        .map(|line| leading_spaces(line) / indent_width)
        .collect()
}

fn line_count(text: &str) -> usize {
    text.bytes().filter(|b| *b == b'\n').count()
}

fn apply_edits(text: &str, edits: &[TextEdit]) -> String {
    let index = LineIndex::new(text);
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    for edit in edits {
        let start = index
            .position_to_byte(text, edit.range.start)
            .expect("valid edit start");
        let end = index
            .position_to_byte(text, edit.range.end)
            .expect("valid edit end");
        replacements.push((start, end, edit.new_text.clone()));
    }
    replacements.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    let mut out = text.to_string();
    for (start, end, replacement) in replacements {
        out.replace_range(start..end, &replacement);
    }
    out
}

#[test]
fn test_if_else_matrix_a1_to_a7_and_relative_depths() {
    let src = concat!(
        "module m;\n",
        "if (a)\n",
        "x = 1;\n",
        "else if (b)\n",
        "y = 2;\n",
        "else\n",
        "z = 3;\n",
        "if (c) w = 4;\n",
        "if (d);\n",
        "if (e)\n",
        "if (f)\n",
        "q = 5;\n",
        "else\n",
        "r = 6;\n",
        "next = 7;\n",
        "if (g) begin\n",
        "s = 8;\n",
        "end\n",
        "if (h)\n",
        "begin\n",
        "t = 9;\n",
        "end\n",
        "if (i &&\n",
        "j)\n",
        "u = 10;\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module m;\n",
        "  if (a)\n",
        "    x = 1;\n",
        "  else if (b)\n",
        "    y = 2;\n",
        "  else\n",
        "    z = 3;\n",
        "  if (c) w = 4;\n",
        "  if (d);\n",
        "  if (e)\n",
        "    if (f)\n",
        "      q = 5;\n",
        "    else\n",
        "      r = 6;\n",
        "  next = 7;\n",
        "  if (g) begin\n",
        "    s = 8;\n",
        "  end\n",
        "  if (h)\n",
        "  begin\n",
        "    t = 9;\n",
        "  end\n",
        "  if (i &&\n",
        "  j)\n",
        "    u = 10;\n",
        "endmodule\n",
    );
    let out = format_ext_exact(
        src,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(out, expected);
    assert_eq!(line_count(&out), line_count(src));
    let legacy = format_legacy_exact(src, Dialect::SystemVerilog, legacy_cfg(2, false));
    assert_eq!(legacy, expected);
}

#[test]
fn test_nested_if_else_outer_else_binding_a4_regression() {
    // Destroyer r1 minimal repro: the inner if/else is paired and must not
    // swallow the following outer else.
    let minimal = concat!(
        "module m;\n",
        "always_comb\n",
        "if (a)\n",
        "if (b)\n",
        "x = 1;\n",
        "else\n",
        "y = 2;\n",
        "else\n",
        "z = 3;\n",
        "next = 4;\n",
        "endmodule\n",
    );
    let minimal_expected = concat!(
        "module m;\n",
        "  always_comb\n",
        "    if (a)\n",
        "      if (b)\n",
        "        x = 1;\n",
        "      else\n",
        "        y = 2;\n",
        "    else\n",
        "      z = 3;\n",
        "  next = 4;\n",
        "endmodule\n",
    );
    let out = format_ext_exact(
        minimal,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(out, minimal_expected);
    assert_eq!(line_depths(&out, 2), vec![0, 1, 2, 3, 4, 3, 4, 2, 3, 1, 0]);
    assert_eq!(
        format_legacy_exact(minimal, Dialect::SystemVerilog, legacy_cfg(2, false)),
        minimal_expected
    );

    // Else bodies that are explicit blocks still complete their paired if.
    let blocks = concat!(
        "module m;\n",
        "if (a)\n",
        "if (b)\n",
        "if (c)\n",
        "x = 1;\n",
        "else begin\n",
        "y = 2;\n",
        "end\n",
        "else begin\n",
        "z = 3;\n",
        "end\n",
        "else begin\n",
        "w = 4;\n",
        "end\n",
        "next = 5;\n",
        "endmodule\n",
    );
    let blocks_expected = concat!(
        "module m;\n",
        "  if (a)\n",
        "    if (b)\n",
        "      if (c)\n",
        "        x = 1;\n",
        "      else begin\n",
        "        y = 2;\n",
        "      end\n",
        "    else begin\n",
        "      z = 3;\n",
        "    end\n",
        "  else begin\n",
        "    w = 4;\n",
        "  end\n",
        "  next = 5;\n",
        "endmodule\n",
    );
    assert_eq!(
        format_ext_exact(
            blocks,
            Dialect::SystemVerilog,
            ext_full(2, false, false, false, false, false, false),
        ),
        blocks_expected
    );

    // else-if chains remain open for their next else, then close so an outer
    // else can bind to the outer unmatched if; case/endcase else bodies also
    // release the paired frame.
    let chains = concat!(
        "module m;\n",
        "if (a)\n",
        "if (b)\n",
        "x = 1;\n",
        "else if (c)\n",
        "y = 2;\n",
        "else\n",
        "z = 3;\n",
        "else\n",
        "w = 4;\n",
        "if (d)\n",
        "if (e)\n",
        "case (s)\n",
        "0:\n",
        "q = 1;\n",
        "endcase\n",
        "else\n",
        "r = 2;\n",
        "else\n",
        "t = 3;\n",
        "next = 4;\n",
        "endmodule\n",
    );
    let chains_expected = concat!(
        "module m;\n",
        "  if (a)\n",
        "    if (b)\n",
        "      x = 1;\n",
        "    else if (c)\n",
        "      y = 2;\n",
        "    else\n",
        "      z = 3;\n",
        "  else\n",
        "    w = 4;\n",
        "  if (d)\n",
        "    if (e)\n",
        "      case (s)\n",
        "        0:\n",
        "          q = 1;\n",
        "      endcase\n",
        "    else\n",
        "      r = 2;\n",
        "  else\n",
        "    t = 3;\n",
        "  next = 4;\n",
        "endmodule\n",
    );
    let chain_out = format_ext_exact(
        chains,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(chain_out, chains_expected);
    assert_eq!(
        format_legacy_exact(chains, Dialect::SystemVerilog, legacy_cfg(2, false)),
        chains_expected
    );
}

#[test]
fn test_if_else_nested_case_keep_semicolon_and_endcase_alignment() {
    let src = concat!(
        "module m;\n",
        "if (a)\n",
        "case (s)\n",
        "0:\n",
        "y = 1;\n",
        "endcase\n",
        "next = 2;\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module m;\n",
        "  if (a)\n",
        "    case (s)\n",
        "      0:\n",
        "        y = 1;\n",
        "    endcase\n",
        "  next = 2;\n",
        "endmodule\n",
    );
    let out = format_ext_exact(
        src,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(out, expected);
    let depths = line_depths(&out, 2);
    assert_eq!(&depths[1..7], &[1, 2, 3, 4, 2, 1]);
}

#[test]
fn test_sv_unique_priority_if_and_case_qualifiers() {
    let src = concat!(
        "module m;\n",
        "unique if (a)\n",
        "x = 1;\n",
        "unique0 if (b)\n",
        "y = 2;\n",
        "priority if (c)\n",
        "z = 3;\n",
        "priority case (s)\n",
        "0:\n",
        "q = 4;\n",
        "endcase\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module m;\n",
        "  unique if (a)\n",
        "    x = 1;\n",
        "  unique0 if (b)\n",
        "    y = 2;\n",
        "  priority if (c)\n",
        "    z = 3;\n",
        "  priority case (s)\n",
        "    0:\n",
        "      q = 4;\n",
        "  endcase\n",
        "endmodule\n",
    );
    let out = format_ext_exact(
        src,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(out, expected);
}

#[test]
fn test_loops_b1_to_b4_including_multiline_for_and_nested_do_while() {
    let src = concat!(
        "module m;\n",
        "for (int i = 0; i < 4; i = i + 1)\n",
        "x = x + 1;\n",
        "foreach (arr[i])\n",
        "y = y + 1;\n",
        "while (b)\n",
        "z = 0;\n",
        "repeat (3)\n",
        "w = w + 1;\n",
        "forever\n",
        "q = ~q;\n",
        "for (int i = 0;\n",
        "i < N;\n",
        "i = i + 1)\n",
        "body = 1;\n",
        "after = 2;\n",
        "do\n",
        "p = 1;\n",
        "while (c);\n",
        "do begin\n",
        "r = 2;\n",
        "end while (d);\n",
        "do\n",
        "do\n",
        "s = 3;\n",
        "while (e);\n",
        "while (f);\n",
        "for (k = 0; k < 2; k = k + 1)\n",
        "begin\n",
        "t = 4;\n",
        "end\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module m;\n",
        "  for (int i = 0; i < 4; i = i + 1)\n",
        "    x = x + 1;\n",
        "  foreach (arr[i])\n",
        "    y = y + 1;\n",
        "  while (b)\n",
        "    z = 0;\n",
        "  repeat (3)\n",
        "    w = w + 1;\n",
        "  forever\n",
        "    q = ~q;\n",
        "  for (int i = 0;\n",
        "  i < N;\n",
        "  i = i + 1)\n",
        "    body = 1;\n",
        "  after = 2;\n",
        "  do\n",
        "    p = 1;\n",
        "  while (c);\n",
        "  do begin\n",
        "    r = 2;\n",
        "  end while (d);\n",
        "  do\n",
        "    do\n",
        "      s = 3;\n",
        "    while (e);\n",
        "  while (f);\n",
        "  for (k = 0; k < 2; k = k + 1)\n",
        "  begin\n",
        "    t = 4;\n",
        "  end\n",
        "endmodule\n",
    );
    let out = format_ext_exact(
        src,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(out, expected);
}

#[test]
fn test_procedural_blocks_c1_to_c4_and_c2_relative_depth_contract() {
    let c2_src = concat!(
        "always_comb\n",
        "if (a) begin\n",
        "x = 1;\n",
        "y = 2;\n",
        "end else\n",
        "z = 3;\n",
        "next;\n",
    );
    let c2_expected = concat!(
        "always_comb\n",
        "  if (a) begin\n",
        "    x = 1;\n",
        "    y = 2;\n",
        "  end else\n",
        "    z = 3;\n",
        "next;\n",
    );
    let c2 = format_ext_exact(
        c2_src,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(c2, c2_expected);
    assert_eq!(line_depths(&c2, 2), vec![0, 1, 2, 2, 1, 2, 0]);

    let src = concat!(
        "module m;\n",
        "always\n",
        "a = 1;\n",
        "always @(posedge clk)\n",
        "b = 2;\n",
        "always @*\n",
        "c = 3;\n",
        "always @(*)\n",
        "d = 4;\n",
        "always_comb\n",
        "e = 5;\n",
        "always_ff @(posedge clk or negedge rst_n)\n",
        "f = 6;\n",
        "always_latch\n",
        "g = 7;\n",
        "initial\n",
        "h = 8;\n",
        "final\n",
        "i = 9;\n",
        "initial clk = 0;\n",
        "always #5 clk = ~clk;\n",
        "next = 10;\n",
        "always_comb begin\n",
        "j = 11;\n",
        "end\n",
        "always_comb\n",
        "begin\n",
        "k = 12;\n",
        "end\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module m;\n",
        "  always\n",
        "    a = 1;\n",
        "  always @(posedge clk)\n",
        "    b = 2;\n",
        "  always @*\n",
        "    c = 3;\n",
        "  always @(*)\n",
        "    d = 4;\n",
        "  always_comb\n",
        "    e = 5;\n",
        "  always_ff @(posedge clk or negedge rst_n)\n",
        "    f = 6;\n",
        "  always_latch\n",
        "    g = 7;\n",
        "  initial\n",
        "    h = 8;\n",
        "  final\n",
        "    i = 9;\n",
        "  initial clk = 0;\n",
        "  always #5 clk = ~clk;\n",
        "  next = 10;\n",
        "  always_comb begin\n",
        "    j = 11;\n",
        "  end\n",
        "  always_comb\n",
        "  begin\n",
        "    k = 12;\n",
        "  end\n",
        "endmodule\n",
    );
    let out = format_ext_exact(
        src,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(out, expected);
}

#[test]
fn test_case_branch_labels_d1_to_d4_with_comments_and_allman() {
    let src = concat!(
        "module m;\n",
        "case (s)\n",
        "2'b00:\n",
        "x = 1;\n",
        "2'b01: // trailing comment\n",
        "y = 2;\n",
        "default:\n",
        "z = 3;\n",
        "endcase\n",
        "casex (t)\n",
        "default: /* block comment */\n",
        "q = 4;\n",
        "endcase\n",
        "unique casez (u)\n",
        "0:\n",
        "r = 5;\n",
        "endcase\n",
        "case (v)\n",
        "2'b00: y = 1;\n",
        "2'b01: begin\n",
        "w = 2;\n",
        "end\n",
        "default: q = a[3:0] ? b : c;\n",
        "endcase\n",
        "case (w)\n",
        "2'b00:\n",
        "begin\n",
        "y = 1;\n",
        "end\n",
        "default:\n",
        "begin\n",
        "y = 2;\n",
        "end\n",
        "endcase\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module m;\n",
        "  case (s)\n",
        "    2'b00:\n",
        "      x = 1;\n",
        "    2'b01: // trailing comment\n",
        "      y = 2;\n",
        "    default:\n",
        "      z = 3;\n",
        "  endcase\n",
        "  casex (t)\n",
        "    default: /* block comment */\n",
        "      q = 4;\n",
        "  endcase\n",
        "  unique casez (u)\n",
        "    0:\n",
        "      r = 5;\n",
        "  endcase\n",
        "  case (v)\n",
        "    2'b00: y = 1;\n",
        "    2'b01: begin\n",
        "      w = 2;\n",
        "    end\n",
        "    default: q = a[3:0] ? b : c;\n",
        "  endcase\n",
        "  case (w)\n",
        "    2'b00:\n",
        "    begin\n",
        "      y = 1;\n",
        "    end\n",
        "    default:\n",
        "    begin\n",
        "      y = 2;\n",
        "    end\n",
        "  endcase\n",
        "endmodule\n",
    );
    let out = format_ext_exact(
        src,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(out, expected);

    let non_branch = concat!(
        "module m;\n",
        "a = b ? c : d;\n",
        "pkg::x = 1;\n",
        "begin : lbl\n",
        "y = 1;\n",
        "end\n",
        "endmodule\n",
    );
    let non_branch_expected = concat!(
        "module m;\n",
        "  a = b ? c : d;\n",
        "  pkg::x = 1;\n",
        "  begin : lbl\n",
        "    y = 1;\n",
        "  end\n",
        "endmodule\n",
    );
    assert_eq!(
        format_ext_exact(
            non_branch,
            Dialect::SystemVerilog,
            ext_full(2, false, false, false, false, false, false),
        ),
        non_branch_expected
    );
}

#[test]
fn test_generate_and_module_top_control_flow_e1() {
    let src = concat!(
        "module m;\n",
        "generate\n",
        "if (EN)\n",
        "assign x = 1;\n",
        "else if (OTHER) begin : g_other\n",
        "assign x = 2;\n",
        "end else\n",
        "assign x = 3;\n",
        "for (genvar i = 0; i < N; i = i + 1)\n",
        "child u (.a(a[i]));\n",
        "for (genvar j = 0; j < M; j = j + 1) begin : g_loop\n",
        "assign y[j] = 1;\n",
        "end\n",
        "endgenerate\n",
        "if (TOP)\n",
        "assign z = 1;\n",
        "else\n",
        "assign z = 2;\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module m;\n",
        "  generate\n",
        "    if (EN)\n",
        "      assign x = 1;\n",
        "    else if (OTHER) begin : g_other\n",
        "      assign x = 2;\n",
        "    end else\n",
        "      assign x = 3;\n",
        "    for (genvar i = 0; i < N; i = i + 1)\n",
        "      child u (.a(a[i]));\n",
        "    for (genvar j = 0; j < M; j = j + 1) begin : g_loop\n",
        "      assign y[j] = 1;\n",
        "    end\n",
        "  endgenerate\n",
        "  if (TOP)\n",
        "    assign z = 1;\n",
        "  else\n",
        "    assign z = 2;\n",
        "endmodule\n",
    );
    let out = format_ext_exact(
        src,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(out, expected);
}

#[test]
fn test_generate_allman_labeled_begin_blocks() {
    let src = concat!(
        "module m;\n",
        "generate\n",
        "if (EN)\n",
        "begin : g_if\n",
        "assign x = 1;\n",
        "end\n",
        "else\n",
        "assign x = 2;\n",
        "for (genvar i = 0; i < N; i = i + 1)\n",
        "begin : g_for\n",
        "assign y[i] = 1;\n",
        "end\n",
        "endgenerate\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module m;\n",
        "  generate\n",
        "    if (EN)\n",
        "    begin : g_if\n",
        "      assign x = 1;\n",
        "    end\n",
        "    else\n",
        "      assign x = 2;\n",
        "    for (genvar i = 0; i < N; i = i + 1)\n",
        "    begin : g_for\n",
        "      assign y[i] = 1;\n",
        "    end\n",
        "  endgenerate\n",
        "endmodule\n",
    );
    let out = format_ext_exact(
        src,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(out, expected);
}

#[test]
fn test_incomplete_single_statement_header_cleanup_before_block_closer() {
    let src = concat!(
        "module m;\n",
        "begin\n",
        "if (a)\n",
        "end\n",
        "wire x;\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module m;\n",
        "  begin\n",
        "    if (a)\n",
        "  end\n",
        "  wire x;\n",
        "endmodule\n",
    );
    assert_eq!(
        format_ext_exact(
            src,
            Dialect::SystemVerilog,
            ext_full(2, false, false, false, false, false, false),
        ),
        expected
    );
    assert_eq!(
        format_legacy_exact(src, Dialect::SystemVerilog, legacy_cfg(2, false)),
        expected
    );

    let case_src = concat!(
        "module m;\n",
        "case (s)\n",
        "0:\n",
        "if (a)\n",
        "endcase\n",
        "next = 1;\n",
        "endmodule\n",
    );
    let case_expected = concat!(
        "module m;\n",
        "  case (s)\n",
        "    0:\n",
        "      if (a)\n",
        "  endcase\n",
        "  next = 1;\n",
        "endmodule\n",
    );
    assert_eq!(
        format_ext_exact(
            case_src,
            Dialect::SystemVerilog,
            ext_full(2, false, false, false, false, false, false),
        ),
        case_expected
    );
}

#[test]
fn test_dialect_isolation_verilog_identifiers_do_not_trigger() {
    let src = concat!(
        "module m;\n",
        "final\n",
        "a = 1;\n",
        "always_comb\n",
        "b = 2;\n",
        "always_ff\n",
        "c = 3;\n",
        "always_latch\n",
        "d = 4;\n",
        "foreach\n",
        "e = 5;\n",
        "unique\n",
        "f = 6;\n",
        "unique0\n",
        "g = 7;\n",
        "priority\n",
        "h = 8;\n",
        "do\n",
        "i = 9;\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module m;\n",
        "  final\n",
        "  a = 1;\n",
        "  always_comb\n",
        "  b = 2;\n",
        "  always_ff\n",
        "  c = 3;\n",
        "  always_latch\n",
        "  d = 4;\n",
        "  foreach\n",
        "  e = 5;\n",
        "  unique\n",
        "  f = 6;\n",
        "  unique0\n",
        "  g = 7;\n",
        "  priority\n",
        "  h = 8;\n",
        "  do\n",
        "  i = 9;\n",
        "endmodule\n",
    );
    let out = format_ext_exact(
        src,
        Dialect::Verilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(out, expected);
    assert_eq!(
        format_legacy_exact(src, Dialect::Verilog, legacy_cfg(2, false)),
        expected
    );

    // The same constructs are keywords in SystemVerilog and do trigger.
    let sv_src = concat!(
        "module m;\n",
        "final\n",
        "a = 1;\n",
        "always_comb\n",
        "b = 2;\n",
        "do\n",
        "c = 3;\n",
        "while (d);\n",
        "foreach (arr[i])\n",
        "e = 4;\n",
        "endmodule\n",
    );
    let sv_expected = concat!(
        "module m;\n",
        "  final\n",
        "    a = 1;\n",
        "  always_comb\n",
        "    b = 2;\n",
        "  do\n",
        "    c = 3;\n",
        "  while (d);\n",
        "  foreach (arr[i])\n",
        "    e = 4;\n",
        "endmodule\n",
    );
    assert_eq!(
        format_ext_exact(
            sv_src,
            Dialect::SystemVerilog,
            ext_full(2, false, false, false, false, false, false),
        ),
        sv_expected
    );
}

#[test]
fn test_comments_blank_lines_and_multiline_statement_f1_f2() {
    let src = concat!(
        "module m;\n",
        "if (a)\n",
        "\n",
        "// between header and body\n",
        "x = b\n",
        "+ c;\n",
        "z = 1;\n",
        "case (s)\n",
        "0:\n",
        "// before branch body\n",
        "y = 2;\n",
        "endcase\n",
        "endmodule\n",
    );
    let no_indent_comments = format_ext_exact(
        src,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(
        no_indent_comments,
        concat!(
            "module m;\n",
            "  if (a)\n",
            "\n",
            "// between header and body\n",
            "    x = b\n",
            "    + c;\n",
            "  z = 1;\n",
            "  case (s)\n",
            "    0:\n",
            "// before branch body\n",
            "      y = 2;\n",
            "  endcase\n",
            "endmodule\n",
        )
    );
    let indent_comments = format_ext_exact(
        src,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, true, false),
    );
    assert_eq!(
        indent_comments,
        concat!(
            "module m;\n",
            "  if (a)\n",
            "\n",
            "    // between header and body\n",
            "    x = b\n",
            "    + c;\n",
            "  z = 1;\n",
            "  case (s)\n",
            "    0:\n",
            "      // before branch body\n",
            "      y = 2;\n",
            "  endcase\n",
            "endmodule\n",
        )
    );
}

#[test]
fn test_five_switches_32_combinations_idempotent_line_and_newline_conserving() {
    let src = concat!(
        "module m(\n",
        "input logic a,\n",
        "input logic [3:0] long_port,\n",
        "output logic y\n",
        ");\n",
        "if (a) begin\n",
        "x=1; // one\n",
        "longer_name=2; // two\n",
        "end else\n",
        "z=3; // three\n",
        "endmodule\n",
    );
    let src_lf_count = line_count(src);
    for mask in 0u8..32 {
        let cfg = ext_switches(2, mask);
        let first = format_text_detailed_extended(src, Dialect::SystemVerilog, cfg);
        assert!(
            first.status == FormatStatus::Formatted || first.status == FormatStatus::Unchanged,
            "mask {mask}: {first:?}"
        );
        assert!(!first.aborted, "mask {mask}");
        assert_eq!(
            line_count(&first.formatted),
            src_lf_count,
            "mask {mask} line count"
        );
        let second = format_text_detailed_extended(&first.formatted, Dialect::SystemVerilog, cfg);
        assert_eq!(
            second.status,
            FormatStatus::Unchanged,
            "mask {mask}: {:?}\n{}",
            second.status,
            first.formatted
        );
        assert_eq!(second.formatted, first.formatted, "mask {mask} idempotence");

        let crlf = src.replace('\n', "\r\n");
        let crlf_first = format_text_detailed_extended(&crlf, Dialect::SystemVerilog, cfg);
        assert!(!crlf_first.aborted, "mask {mask} crlf");
        assert_eq!(
            line_count(&crlf_first.formatted),
            line_count(&crlf),
            "mask {mask} crlf line count"
        );
        assert_eq!(
            crlf_first.formatted.matches("\r\n").count(),
            crlf_first.formatted.matches('\n').count(),
            "mask {mask} must preserve CRLF only"
        );
        let crlf_second =
            format_text_detailed_extended(&crlf_first.formatted, Dialect::SystemVerilog, cfg);
        assert_eq!(
            crlf_second.status,
            FormatStatus::Unchanged,
            "mask {mask} crlf idempotence"
        );
    }
}

#[test]
fn test_alignments_do_not_cross_different_depths() {
    let src = concat!(
        "module m;\n",
        "if (a)\n",
        "x=1; // one\n",
        "longer_name=2; // two\n",
        "endmodule\n",
    );
    let align_assign = ext_full(2, false, false, true, false, false, false);
    let out = format_ext_exact(src, Dialect::SystemVerilog, align_assign);
    assert_eq!(
        out,
        concat!(
            "module m;\n",
            "  if (a)\n",
            "    x=1; // one\n",
            "  longer_name=2; // two\n",
            "endmodule\n",
        )
    );
    assert!(!out.contains("x   =1"));
    assert!(!out.contains("x =1"));

    let align_comments = ext_full(2, false, false, false, false, false, true);
    let out = format_ext_exact(src, Dialect::SystemVerilog, align_comments);
    assert_eq!(
        out,
        concat!(
            "module m;\n",
            "  if (a)\n",
            "    x=1; // one\n",
            "  longer_name=2; // two\n",
            "endmodule\n",
        )
    );
    assert!(out.contains("    x=1; // one\n"), "{out}");
    assert!(out.contains("  longer_name=2; // two\n"), "{out}");

    let same_depth = concat!(
        "module m;\n",
        "if (a) begin\n",
        "x=1; // one\n",
        "longer_name=2; // two\n",
        "end\n",
        "endmodule\n",
    );
    let both = ext_full(2, false, false, true, false, false, true);
    let out = format_ext_exact(same_depth, Dialect::SystemVerilog, both);
    assert_eq!(
        out,
        concat!(
            "module m;\n",
            "  if (a) begin\n",
            "    x           =1; // one\n",
            "    longer_name =2; // two\n",
            "  end\n",
            "endmodule\n",
        )
    );
}

#[test]
fn test_range_formatting_body_line_slice_and_second_call_empty() {
    let cfg = ext_full(2, false, false, false, false, false, false);
    let src = concat!(
        "module m;\n",
        "  if (a)\n",
        "x = 1;\n",
        "  y = 2;\n",
        "endmodule\n",
    );
    let full = format_ext_exact(src, Dialect::SystemVerilog, cfg);
    let full_lines: Vec<&str> = full.lines().collect();
    assert_eq!(full_lines[2], "    x = 1;");
    let range = Range::new(Position::new(2, 0), Position::new(3, 0));
    let edits = format_range_extended(src, Dialect::SystemVerilog, cfg, range);
    assert_eq!(edits.len(), 1, "{edits:?}");
    assert_eq!(edits[0].new_text, full_lines[2]);
    let applied = apply_edits(src, &edits);
    assert_eq!(applied, full);
    let second = format_range_extended(&applied, Dialect::SystemVerilog, cfg, range);
    assert!(Vec::<TextEdit>::is_empty(&second), "{second:?}");

    // Selection of only the body line works even when other lines still need
    // formatting; a repeat on the body line returns no edit.
    let partial_src = concat!(
        "module m;\n",
        "if (a)\n",
        "x = 1;\n",
        "y = 2;\n",
        "endmodule\n",
    );
    let partial_full = format_ext_exact(partial_src, Dialect::SystemVerilog, cfg);
    let partial_lines: Vec<&str> = partial_full.lines().collect();
    let edits = format_range_extended(partial_src, Dialect::SystemVerilog, cfg, range);
    assert_eq!(edits.len(), 1, "{edits:?}");
    assert_eq!(edits[0].new_text, partial_lines[2]);
    let applied = apply_edits(partial_src, &edits);
    let second = format_range_extended(&applied, Dialect::SystemVerilog, cfg, range);
    assert!(Vec::<TextEdit>::is_empty(&second), "{second:?}");
}

#[test]
fn test_preserve_transform_protected_and_aborts_f4() {
    let cfg = ext_full(2, false, true, true, true, true, true);
    let src = concat!(
        "module m;\n",
        "`define FOO \\\n",
        "  1\n",
        "if (a)\n",
        "// c\n",
        "x = 1; /* multi\n",
        "   cont */\n",
        "wire s = \"abc\\\n",
        "def\";\n",
        "endmodule\n",
    );
    let out = format_ext_exact(src, Dialect::SystemVerilog, cfg);
    assert!(
        out.contains("`define FOO \\\n  1\n"),
        "directive preserve failed: {out:?}"
    );
    assert!(
        out.contains("x = 1; /* multi\n   cont */\n"),
        "block comment continuation preserve failed: {out:?}"
    );
    assert!(
        out.contains("wire s = \"abc\\\ndef\";\n"),
        "string continuation preserve failed: {out:?}"
    );
    assert!(
        out.contains("\n    // c\n"),
        "comment indentation under if: {out:?}"
    );
    assert!(out.contains("\n    x = 1; /* multi\n"), "{out:?}");
    assert!(out.contains("\n  wire s = \"abc\\\n"), "{out:?}");

    // Multiline attribute start line is transform_protected but not preserve,
    // so it still receives leading indentation while operator spacing skips it.
    let attr_src = concat!(
        "module m;\n",
        "if (a)\n",
        "(* keep = 1,\n",
        "foo = 2 *) wire x=a+b;\n",
        "endmodule\n",
    );
    let out = format_ext_exact(attr_src, Dialect::SystemVerilog, cfg);
    assert!(out.contains("    (* keep = 1,\n"), "{out:?}");
    assert!(out.contains("    foo = 2 *) wire x=a+b;\n"), "{out:?}");
    assert!(!out.contains("a + b"), "advanced pass must skip protected line: {out:?}");

    let bad_inputs = [
        "module m;\n/* unclosed\nwire a;\nendmodule\n",
        "module m;\nwire a = \"unclosed;\nendmodule\n",
        "module m;\n`ifdef FOO\nwire a;\n`endif\nendmodule\n",
        "module m;\n`ifndef FOO\nwire a;\n`endif\nendmodule\n",
        "module m;\n`elsif FOO\nwire a;\nendmodule\n",
        "module m;\n`else\nwire a;\n`endif\nendmodule\n",
        "module m;\nbegin\nendmodule\n",
        "module m;\nwire a;\n",
    ];
    for bad in bad_inputs {
        let legacy = format_text_detailed(bad, Dialect::SystemVerilog, legacy_cfg(2, false));
        assert_eq!(legacy.status, FormatStatus::Aborted, "{bad:?}");
        assert!(legacy.aborted && !legacy.changed);
        assert_eq!(legacy.formatted, bad);
        assert!(format_text(bad, Dialect::SystemVerilog, legacy_cfg(2, false)).is_none());

        let extended = format_text_detailed_extended(bad, Dialect::SystemVerilog, cfg);
        assert_eq!(extended.status, FormatStatus::Aborted, "{bad:?}");
        assert!(extended.aborted && !extended.changed);
        assert_eq!(extended.formatted, bad);
        assert!(format_text_extended(bad, Dialect::SystemVerilog, cfg).is_none());
        let edits = format_range_extended(
            bad,
            Dialect::SystemVerilog,
            cfg,
            Range::new(Position::new(1, 0), Position::new(1, 0)),
        );
        assert!(Vec::<TextEdit>::is_empty(&edits), "{edits:?}");
    }
}

#[test]
fn test_legacy_extended_parity_on_combined_control_flow_document() {
    let src = concat!(
        "module m(input logic a, input logic [3:0] b);\n",
        "generate\n",
        "if (a)\n",
        "assign y = b;\n",
        "else\n",
        "assign y = 4'b0;\n",
        "endgenerate\n",
        "always_comb\n",
        "if (a) begin\n",
        "x=1;\n",
        "y=2;\n",
        "end else\n",
        "z=3;\n",
        "next=4;\n",
        "initial\n",
        "case (b)\n",
        "4'b0000: // zero\n",
        "q=0;\n",
        "default:\n",
        "q=1;\n",
        "endcase\n",
        "for (int i = 0; i < 4; i = i + 1)\n",
        "arr[i]=i;\n",
        "do\n",
        "t=1;\n",
        "while (a);\n",
        "endmodule\n",
    );
    let legacy = format_legacy_exact(src, Dialect::SystemVerilog, legacy_cfg(2, false));
    let extended = format_ext_exact(
        src,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(legacy, extended);
    assert_eq!(line_count(&legacy), line_count(src));
}

#[test]
fn test_header_scan_does_not_swallow_explicit_block_validation() {
    let cfg = ext_full(2, false, false, false, false, false, false);
    let legacy = legacy_cfg(2, false);
    let range = Range::new(Position::new(1, 0), Position::new(1, 0));

    let dangling_begin = "module m;\nif (a begin )\nendmodule\n";
    let legacy_result = format_text_detailed(dangling_begin, Dialect::SystemVerilog, legacy);
    assert_eq!(legacy_result.status, FormatStatus::Aborted);
    assert_eq!(legacy_result.formatted, dangling_begin);
    assert!(format_text(dangling_begin, Dialect::SystemVerilog, legacy).is_none());
    let extended_result = format_text_detailed_extended(dangling_begin, Dialect::SystemVerilog, cfg);
    assert_eq!(extended_result.status, FormatStatus::Aborted);
    assert_eq!(extended_result.formatted, dangling_begin);
    assert!(format_text_extended(dangling_begin, Dialect::SystemVerilog, cfg).is_none());
    assert!(Vec::<TextEdit>::is_empty(&format_range_extended(
        dangling_begin,
        Dialect::SystemVerilog,
        cfg,
        range,
    )));

    let close_in_header = "module m;\nif (a\nendmodule\n";
    let expected = "module m;\n  if (a\nendmodule\n";
    assert_eq!(
        format_legacy_exact(close_in_header, Dialect::SystemVerilog, legacy),
        expected
    );
    assert_eq!(
        format_ext_exact(close_in_header, Dialect::SystemVerilog, cfg),
        expected
    );
    let range = Range::new(Position::new(1, 0), Position::new(2, 0));
    let edits = format_range_extended(close_in_header, Dialect::SystemVerilog, cfg, range);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].new_text, "  if (a");
    let applied = apply_edits(close_in_header, &edits);
    assert_eq!(applied, expected);
    let second = format_range_extended(&applied, Dialect::SystemVerilog, cfg, range);
    assert!(Vec::<TextEdit>::is_empty(&second));
}

#[test]
fn test_end_label_does_not_drop_pending_else() {
    let minimal = concat!(
        "module m;\n",
        "always_comb\n",
        "if (a) begin : b\n",
        "x = 1;\n",
        "end : b\n",
        "else\n",
        "x = 2;\n",
        "next = 3;\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module m;\n",
        "  always_comb\n",
        "    if (a) begin : b\n",
        "      x = 1;\n",
        "    end : b\n",
        "    else\n",
        "      x = 2;\n",
        "  next = 3;\n",
        "endmodule\n",
    );
    let out = format_ext_exact(
        minimal,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(out, expected);
    assert_eq!(line_depths(&out, 2), vec![0, 1, 2, 3, 2, 2, 3, 1, 0]);
    assert_eq!(
        format_legacy_exact(minimal, Dialect::SystemVerilog, legacy_cfg(2, false)),
        expected
    );

    let nested = concat!(
        "module m;\n",
        "always_comb\n",
        "if (a) begin : outer\n",
        "if (b) begin : inner\n",
        "x = 1;\n",
        "end : inner // comment\n",
        "else\n",
        "y = 2;\n",
        "end : outer // comment\n",
        "else\n",
        "z = 3;\n",
        "next = 4;\n",
        "endmodule\n",
    );
    let nested_expected = concat!(
        "module m;\n",
        "  always_comb\n",
        "    if (a) begin : outer\n",
        "      if (b) begin : inner\n",
        "        x = 1;\n",
        "      end : inner // comment\n",
        "      else\n",
        "        y = 2;\n",
        "    end : outer // comment\n",
        "    else\n",
        "      z = 3;\n",
        "  next = 4;\n",
        "endmodule\n",
    );
    let nested_out = format_ext_exact(
        nested,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(nested_out, nested_expected);
    assert_eq!(
        line_depths(&nested_out, 2),
        vec![0, 1, 2, 3, 4, 3, 3, 4, 2, 2, 3, 1, 0]
    );
    assert_eq!(
        format_legacy_exact(nested, Dialect::SystemVerilog, legacy_cfg(2, false)),
        nested_expected
    );
}

#[test]
fn test_case_branch_colon_with_cross_line_ternary_and_nested_ternary() {
    let multiline = concat!(
        "module m;\n",
        "case (s)\n",
        "0: y = a ? b\n",
        ":\n",
        "c;\n",
        "endcase\n",
        "endmodule\n",
    );
    let multiline_expected = concat!(
        "module m;\n",
        "  case (s)\n",
        "    0: y = a ? b\n",
        "    :\n",
        "    c;\n",
        "  endcase\n",
        "endmodule\n",
    );
    let out = format_ext_exact(
        multiline,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(out, multiline_expected);
    assert_eq!(
        format_legacy_exact(multiline, Dialect::SystemVerilog, legacy_cfg(2, false)),
        multiline_expected
    );

    let paired = concat!(
        "module m;\n",
        "case (s)\n",
        "a ? b : c:\n",
        "y = 1;\n",
        "a ? b ? c : d : e:\n",
        "y = 2;\n",
        "endcase\n",
        "endmodule\n",
    );
    let paired_expected = concat!(
        "module m;\n",
        "  case (s)\n",
        "    a ? b : c:\n",
        "      y = 1;\n",
        "    a ? b ? c : d : e:\n",
        "      y = 2;\n",
        "  endcase\n",
        "endmodule\n",
    );
    let out = format_ext_exact(
        paired,
        Dialect::SystemVerilog,
        ext_full(2, false, false, false, false, false, false),
    );
    assert_eq!(out, paired_expected);
    assert_eq!(
        format_legacy_exact(paired, Dialect::SystemVerilog, legacy_cfg(2, false)),
        paired_expected
    );

    let casez_src = concat!(
        "module m;\n",
        "casez (s)\n",
        "4'b1???:\n",
        "y = 1;\n",
        "endcase\n",
        "endmodule\n",
    );
    let casez_expected = concat!(
        "module m;\n",
        "  casez (s)\n",
        "    4'b1???:\n",
        "      y = 1;\n",
        "  endcase\n",
        "endmodule\n",
    );
    assert_eq!(
        format_ext_exact(
            casez_src,
            Dialect::SystemVerilog,
            ext_full(2, false, false, false, false, false, false),
        ),
        casez_expected
    );
}

#[test]
fn test_question_mark_before_number_literal_stays_ternary_d4() {
    let cfg = ext_full(2, false, false, false, false, false, false);
    let src = concat!(
        "module m;\n",
        "always_comb begin\n",
        "case(a)\n",
        "0: y = a?1'b1 :\n",
        "c;\n",
        "default: y=0;\n",
        "endcase\n",
        "end\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module m;\n",
        "  always_comb begin\n",
        "    case(a)\n",
        "      0: y = a?1'b1 :\n",
        "      c;\n",
        "      default: y=0;\n",
        "    endcase\n",
        "  end\n",
        "endmodule\n",
    );
    let out = format_ext_exact(src, Dialect::SystemVerilog, cfg);
    assert_eq!(out, expected);
    assert_eq!(
        format_legacy_exact(src, Dialect::SystemVerilog, legacy_cfg(2, false)),
        expected
    );

    let spaced_src = src.replace("a?1'b1", "a ? 1'b1");
    let spaced_expected = expected.replace("a?1'b1", "a ? 1'b1");
    assert_eq!(
        format_ext_exact(&spaced_src, Dialect::SystemVerilog, cfg),
        spaced_expected
    );

    let space_ops_cfg = ext_full(2, false, false, false, true, false, false);
    let space_ops_expected = expected.replace("default: y=0;", "default: y = 0;");
    assert_eq!(
        format_ext_exact(src, Dialect::SystemVerilog, space_ops_cfg),
        space_ops_expected
    );

    let range = Range::new(Position::new(4, 0), Position::new(5, 0));
    let edits = format_range_extended(src, Dialect::SystemVerilog, cfg, range);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].new_text, "      c;");
    let applied = apply_edits(src, &edits);
    assert_eq!(applied.lines().nth(4), Some("      c;"));
    let second = format_range_extended(&applied, Dialect::SystemVerilog, cfg, range);
    assert!(Vec::<TextEdit>::is_empty(&second), "{second:?}");

    let casez_src = concat!(
        "module m;\n",
        "casez (s)\n",
        "4'b1??0:\n",
        "y = 1;\n",
        "4'sb1?0?:\n",
        "y = 2;\n",
        "?:\n",
        "y = 3;\n",
        "endcase\n",
        "endmodule\n",
    );
    let casez_expected = concat!(
        "module m;\n",
        "  casez (s)\n",
        "    4'b1??0:\n",
        "      y = 1;\n",
        "    4'sb1?0?:\n",
        "      y = 2;\n",
        "    ?:\n",
        "      y = 3;\n",
        "  endcase\n",
        "endmodule\n",
    );
    assert_eq!(
        format_ext_exact(casez_src, Dialect::SystemVerilog, cfg),
        casez_expected
    );
}

#[test]
fn test_casez_labels_with_spaced_literal_and_wildcard_equality_d1_d4() {
    let cfg = ext_full(2, false, false, false, false, false, false);
    let range = Range::new(Position::new(4, 0), Position::new(5, 0));
    for label in [
        "4'b 1??0",
        "a ==? b",
        "a !=? b",
        "4'b1??0",
        "a ? b : c",
    ] {
        let src = format!(
            "module m;\nalways_comb begin\ncasez(s)\n{label}:\ny=1;\nendcase\nend\nendmodule\n"
        );
        let expected = format!(
            "module m;\n  always_comb begin\n    casez(s)\n      {label}:\n        y=1;\n    endcase\n  end\nendmodule\n"
        );
        assert_eq!(format_ext_exact(&src, Dialect::SystemVerilog, cfg), expected);
        assert_eq!(
            format_legacy_exact(&src, Dialect::SystemVerilog, legacy_cfg(2, false)),
            expected
        );
        let expected_lines: Vec<&str> = expected.lines().collect();
        assert_eq!(expected_lines[4], "        y=1;", "label {label:?}");
        let edits = format_range_extended(&src, Dialect::SystemVerilog, cfg, range);
        assert_eq!(edits.len(), 1, "label {label:?}: {edits:?}");
        assert_eq!(edits[0].new_text, "        y=1;", "label {label:?}");
        let applied = apply_edits(&src, &edits);
        assert_eq!(applied.lines().nth(4), Some("        y=1;"), "label {label:?}");
        let second = format_range_extended(&applied, Dialect::SystemVerilog, cfg, range);
        assert!(
            Vec::<TextEdit>::is_empty(&second),
            "label {label:?}: {second:?}"
        );
    }
}

#[test]
fn test_multiline_end_label_preserves_pending_else_c2() {
    let cfg = ext_full(2, false, false, false, false, false, false);
    let src = concat!(
        "module m;\n",
        "always_comb\n",
        "if(a) begin : b\n",
        "x=1;\n",
        "end\n",
        ": b\n",
        "else\n",
        "x=2;\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module m;\n",
        "  always_comb\n",
        "    if(a) begin : b\n",
        "      x=1;\n",
        "    end\n",
        "    : b\n",
        "    else\n",
        "      x=2;\n",
        "endmodule\n",
    );
    let out = format_ext_exact(src, Dialect::SystemVerilog, cfg);
    assert_eq!(out, expected);
    assert_eq!(
        format_legacy_exact(src, Dialect::SystemVerilog, legacy_cfg(2, false)),
        expected
    );

    let range = Range::new(Position::new(5, 0), Position::new(6, 0));
    let edits = format_range_extended(src, Dialect::SystemVerilog, cfg, range);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].new_text, "    : b");
    let applied = apply_edits(src, &edits);
    assert_eq!(applied.lines().nth(5), Some("    : b"));
    let second = format_range_extended(&applied, Dialect::SystemVerilog, cfg, range);
    assert!(Vec::<TextEdit>::is_empty(&second), "{second:?}");

    let comment_src = concat!(
        "module m;\n",
        "always_comb\n",
        "if(a) begin : b\n",
        "x=1;\n",
        "end\n",
        "// cmt\n",
        ": b\n",
        "else\n",
        "x=2;\n",
        "endmodule\n",
    );
    let comment_expected = concat!(
        "module m;\n",
        "  always_comb\n",
        "    if(a) begin : b\n",
        "      x=1;\n",
        "    end\n",
        "// cmt\n",
        "    : b\n",
        "    else\n",
        "      x=2;\n",
        "endmodule\n",
    );
    assert_eq!(
        format_ext_exact(comment_src, Dialect::SystemVerilog, cfg),
        comment_expected
    );
    assert_eq!(
        format_legacy_exact(comment_src, Dialect::SystemVerilog, legacy_cfg(2, false)),
        comment_expected
    );
    let indent_comments_cfg = ext_full(2, false, false, false, false, true, false);
    let indented_comment_expected = comment_expected.replace("\n// cmt\n", "\n    // cmt\n");
    assert_eq!(
        format_ext_exact(comment_src, Dialect::SystemVerilog, indent_comments_cfg),
        indented_comment_expected
    );

    let direct_else = concat!(
        "module m;\n",
        "always_comb\n",
        "if(a) begin : b\n",
        "x=1;\n",
        "end\n",
        "else\n",
        "x=2;\n",
        "endmodule\n",
    );
    let direct_else_expected = concat!(
        "module m;\n",
        "  always_comb\n",
        "    if(a) begin : b\n",
        "      x=1;\n",
        "    end\n",
        "    else\n",
        "      x=2;\n",
        "endmodule\n",
    );
    assert_eq!(
        format_ext_exact(direct_else, Dialect::SystemVerilog, cfg),
        direct_else_expected
    );
}
