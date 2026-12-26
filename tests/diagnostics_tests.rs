use std::time::{Duration, Instant};

use lsp_types::{Diagnostic, DiagnosticSeverity, NumberOrString};
use serde_json::json;

use verilog_lang_server::diagnostics::{
    diagnostics, VLS001, VLS002, VLS003, VLS004, VLS005, VLS006,
};
use verilog_lang_server::dialect::Dialect;
use verilog_lang_server::parser::{analyze_document, module_signatures, PortDirection};
use verilog_lang_server::position::LineIndex;

fn diags(src: &str) -> Vec<Diagnostic> {
    diagnostics(src, Dialect::SystemVerilog)
}

fn diags_verilog(src: &str) -> Vec<Diagnostic> {
    diagnostics(src, Dialect::Verilog)
}

fn code_of(d: &Diagnostic) -> &str {
    match d.code.as_ref() {
        Some(NumberOrString::String(s)) => s.as_str(),
        _ => "",
    }
}

fn range_text(src: &str, d: &Diagnostic) -> String {
    let idx = LineIndex::new(src);
    let s = idx
        .position_to_byte(src, d.range.start)
        .expect("start in range");
    let e = idx.position_to_byte(src, d.range.end).expect("end in range");
    src[s..e].to_string()
}

fn assert_shape(d: &Diagnostic, code: &str, severity: DiagnosticSeverity) {
    assert_eq!(code_of(d), code, "diagnostic: {d:?}");
    assert_eq!(d.severity, Some(severity), "diagnostic: {d:?}");
    assert_eq!(d.source.as_deref(), Some("verilog-lang-server"));
    assert!(
        (d.range.start.line, d.range.start.character)
            <= (d.range.end.line, d.range.end.character),
        "range start must be <= end: {d:?}"
    );
}

fn named<'a>(src: &'a str, items: &'a [Diagnostic], code: &str) -> Vec<(&'a Diagnostic, String)> {
    items
        .iter()
        .filter(|d| code_of(d) == code)
        .map(|d| (d, range_text(src, d)))
        .collect()
}

#[test]
fn test_zero_diagnostics_empty_comment_only_example_and_comment_pseudo_directives() {
    for text in [
        "",
        "   \n\t\n",
        "// only a comment\n",
        "/* block comment */\n",
        "// module m;\n/* begin `ifdef FOO `endif endmodule */\n// \"unclosed quote in comment\n",
    ] {
        assert!(
            diags(text).is_empty(),
            "expected zero diagnostics for {text:?}, got {:?}",
            diags(text)
        );
    }

    let example = include_str!("../examples/test_counter.v");
    assert!(
        diags(example).is_empty(),
        "example diagnostics: {:?}",
        diags(example)
            .iter()
            .map(|d| (code_of(d), range_text(example, d), d.message.clone()))
            .collect::<Vec<_>>()
    );
    assert!(
        diags_verilog(example).is_empty(),
        "example Verilog diagnostics: {:?}",
        diags_verilog(example)
            .iter()
            .map(|d| (code_of(d), range_text(example, d), d.message.clone()))
            .collect::<Vec<_>>()
    );
}

#[test]
fn test_diagnostic_shape_utf16_ranges_and_deterministic_sorting() {
    // Emoji (2 UTF-16 units) in a block comment before `module` shifts its
    // UTF-16 start column on line 0: "/* 😀 */ " -> 9 UTF-16 units.
    let src = "/* 😀 */ module m;\nwire a;\n";
    let list = diags(src);
    assert!(!list.is_empty());
    // VLS001 at `module` (unclosed module) and VLS003/VLS004 at `a`.
    let vls001 = list.iter().find(|d| code_of(d) == VLS001).expect("VLS001");
    assert_shape(vls001, VLS001, DiagnosticSeverity::ERROR);
    assert_eq!(vls001.range.start.line, 0);
    assert_eq!(vls001.range.start.character, 9);
    assert_eq!(
        vls001.range.end.character,
        9 + "module".encode_utf16().count() as u32
    );
    assert_eq!(range_text(src, vls001), "module");

    for d in &list {
        assert!(
            (d.range.start.line, d.range.start.character)
                <= (d.range.end.line, d.range.end.character)
        );
        assert_eq!(d.source.as_deref(), Some("verilog-lang-server"));
    }
    // Stable deterministic ordering by (line, character, code, message).
    let keys: Vec<_> = list
        .iter()
        .map(|d| {
            (
                d.range.start.line,
                d.range.start.character,
                code_of(d).to_string(),
                d.message.clone(),
            )
        })
        .collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted);
    assert_eq!(list, diags(src));
    assert_eq!(list, diagnostics(src, Dialect::SystemVerilog));

    // Chinese and CRLF positions on a later line.
    let crlf = "// 中文 😀\r\nmodule m;\r\nwire lonely;\r\nendmodule\r\n";
    let list = diags(crlf);
    let lonely: Vec<_> = list
        .iter()
        .filter(|d| range_text(crlf, d) == "lonely")
        .collect();
    assert_eq!(lonely.len(), 2, "expect VLS003 + VLS004: {list:?}");
    for d in lonely {
        assert_eq!(d.range.start.line, 2);
        assert_eq!(d.range.start.character, 5);
        assert_eq!(d.range.end.character, 11);
    }
}

#[test]
fn test_vls001_block_mismatch_and_unclosed() {
    // Mismatched closer is reported at the unexpected closing keyword.
    let src = "module m;\nbegin\nendmodule\n";
    let list = diags(src);
    let found = named(src, &list, VLS001);
    assert_eq!(found.len(), 1, "diagnostics: {list:?}");
    assert_eq!(found[0].1, "endmodule");
    assert_shape(found[0].0, VLS001, DiagnosticSeverity::ERROR);

    // Unclosed module at EOF is reported at the opening `module`.
    let src = "module m;\nwire a;\n";
    let list = diags(src);
    let found = named(src, &list, VLS001);
    assert_eq!(found.len(), 1, "diagnostics: {list:?}");
    assert_eq!(found[0].1, "module");

    // Unexpected closer with no opener.
    let src = "module m;\nendmodule\nend\n";
    let list = diags(src);
    let found = named(src, &list, VLS001);
    assert_eq!(found.len(), 1, "diagnostics: {list:?}");
    assert_eq!(found[0].1, "end");

    // Missing endfunction / endtask / endcase / endgenerate closers.
    for (src, closer_word, opener_word) in [
        (
            "module m;\nfunction f;\nbegin\nend\nendmodule\n",
            "endmodule",
            "function",
        ),
        (
            "module m;\ntask t;\nbegin\nend\nendmodule\n",
            "endmodule",
            "task",
        ),
        (
            "module m;\ninitial case (1)\n1: begin end\nendmodule\n",
            "endmodule",
            "case",
        ),
        (
            "module m;\ngenerate\nendmodule\n",
            "endmodule",
            "generate",
        ),
    ] {
        let list = diags(src);
        let found = named(src, &list, VLS001);
        assert!(
            found.iter().any(|(_, t)| t == closer_word),
            "missing VLS001 at {closer_word} for {src:?}; got {found:?}; opener {opener_word}"
        );
    }

    // Conditional compilation suppresses VLS001 document-wide.
    let src = "`ifdef FOO\nmodule m;\nbegin\n";
    assert!(
        named(src, &diags(src), VLS001).is_empty(),
        "VLS001 must be skipped when conditional directives exist"
    );
    let src = "module a;\n`ifndef BAR\nbegin\n`endif\nendmodule\nmodule b;\n";
    assert!(
        named(src, &diags(src), VLS001).is_empty(),
        "VLS001 is document-wide suppressed"
    );
}

#[test]
fn test_vls002_unclosed_comment_and_string_always_detected() {
    // Unclosed block comment runs to EOF.
    let src = "/* unclosed 中文 😀\nmodule m;\n";
    let list = diags(src);
    let v2: Vec<_> = list.iter().filter(|d| code_of(d) == VLS002).collect();
    assert_eq!(v2.len(), 1, "diagnostics: {list:?}");
    assert_shape(v2[0], VLS002, DiagnosticSeverity::ERROR);
    assert_eq!(range_text(src, v2[0]), src);

    // Unclosed string stops before the unescaped newline (matches lexer).
    let src = "module m;\ninitial $display(\"hello\nendmodule\n";
    let list = diags(src);
    let v2: Vec<_> = list.iter().filter(|d| code_of(d) == VLS002).collect();
    assert_eq!(v2.len(), 1, "diagnostics: {list:?}");
    assert_eq!(range_text(src, v2[0]), "\"hello");
    assert_eq!(v2[0].range.start.line, 1);

    // Escaped newline keeps the string open across lines; closed string is fine.
    let src = "module m;\ninitial $display(\"a\\\nb\");\nendmodule\n";
    assert!(named(src, &diags(src), VLS002).is_empty(), "diagnostics: {:?}", diags(src));
    let src = "module m;\ninitial $display(\"a\\\nb\nendmodule\n";
    let list = diags(src);
    let v2: Vec<_> = list.iter().filter(|d| code_of(d) == VLS002).collect();
    assert_eq!(v2.len(), 1, "escaped newline unclosed string: {list:?}");
    assert_eq!(range_text(src, v2[0]), "\"a\\\nb");

    // VLS002 remains independent of conditional compilation (which suppresses VLS001).
    let src = "`ifdef FOO\nmodule m;\ninitial $display(\"oops\nendmodule\n`endif\n";
    let list = diags(src);
    assert!(named(src, &list, VLS001).is_empty());
    let v2: Vec<_> = list.iter().filter(|d| code_of(d) == VLS002).collect();
    assert_eq!(v2.len(), 1, "diagnostics: {list:?}");
    assert_eq!(range_text(src, v2[0]), "\"oops");
}

#[test]
fn test_vls003_004_ports_signals_supplies_initializers_and_merging() {
    let src = concat!(
        "module m(\n",
        "  input a,\n",
        "  input b,\n",
        "  output y,\n",
        "  inout io,\n",
        "  output reg z\n",
        ");\n",
        "wire lonely;\n",
        "wire init_ok = a;\n",
        "supply0 gnd;\n",
        "reg driven_unread;\n",
        "wire read_only;\n",
        "output reg z2;\n",
        "assign z2 = read_only;\n",
        "always @(*) begin\n",
        "  driven_unread = a;\n",
        "  y = b;\n",
        "end\n",
        "endmodule\n",
    );
    let list = diags(src);
    let v3 = named(src, &list, VLS003);
    let v4 = named(src, &list, VLS004);
    let names3: Vec<&str> = v3.iter().map(|(_, t)| t.as_str()).collect();
    let names4: Vec<&str> = v4.iter().map(|(_, t)| t.as_str()).collect();
    assert_eq!(names3, vec!["z", "lonely", "read_only"], "all: {list:?}");
    // init_ok, gnd, driven_unread are driven but unread.
    // lonely is undriven and unread.
    // read_only is read but undriven.
    assert_eq!(names4, vec!["lonely", "init_ok", "gnd", "driven_unread"], "all: {list:?}");
    for d in &list {
        assert_eq!(d.source.as_deref(), Some("verilog-lang-server"));
    }
    // Inputs/inout never produce undriven; output/inout never produce unused.
    assert!(!names3.contains(&"a") && !names3.contains(&"b") && !names3.contains(&"io"));
    assert!(!names4.contains(&"y") && !names4.contains(&"z2") && !names4.contains(&"io"));

    // Declaration initialization marks the RHS as read.
    let src = "module m;\nwire a;\nwire b = a;\nendmodule\n";
    let list = diags(src);
    let n3: Vec<_> = named(src, &list, VLS003).into_iter().map(|(_, t)| t).collect();
    let n4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    assert_eq!(n3, vec!["a"]);
    assert_eq!(n4, vec!["b"]);

    // ANSI and non-ANSI merge into unique symbols with the first declaration range.
    let src = concat!(
        "module m(a, y);\n",
        "input a;\n",
        "output y;\n",
        "reg y;\n",
        "assign y = a;\n",
        "endmodule\n",
    );
    assert!(diags(src).is_empty(), "merged module diagnostics: {:?}", diags(src));
    let analysis = analyze_document(src, Dialect::SystemVerilog);
    let module = &analysis.modules[0];
    assert_eq!(module.signals.len(), 2, "symbols: {:?}", module.signals);
    let a = module.signals.iter().find(|s| s.name == "a").unwrap();
    let y = module.signals.iter().find(|s| s.name == "y").unwrap();
    assert_eq!(a.direction, Some(PortDirection::Input));
    assert_eq!(y.direction, Some(PortDirection::Output));
    assert!(a.read && !a.driven);
    assert!(y.driven && !y.read);

    // Non-ANSI diagnostics point at the header port identifier, once only.
    let src = "module m(a, y);\ninput a;\noutput y;\nreg y;\nendmodule\n";
    let list = diags(src);
    let v3: Vec<_> = named(src, &list, VLS003).into_iter().map(|(_, t)| t).collect();
    let v4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    assert_eq!(v3, vec!["y"]);
    assert_eq!(v4, vec!["a"]);
    assert_eq!(named(src, &list, VLS003)[0].0.range.start.line, 0);
    assert_eq!(named(src, &list, VLS004)[0].0.range.start.line, 0);

    // Isolated internal signal produces exactly VLS003 + VLS004 at same range.
    let src = "module m;\nwire lonely;\nendmodule\n";
    let list = diags(src);
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(code_of(&list[0]), VLS003);
    assert_eq!(code_of(&list[1]), VLS004);
    assert_eq!(range_text(src, &list[0]), "lonely");
    assert_eq!(range_text(src, &list[1]), "lonely");
}

#[test]
fn test_local_scope_shadowing_function_task_for() {
    // Function local input shadows module signal x: module x stays undriven/unused.
    let src = concat!(
        "module m(input clk, output reg q);\n",
        "wire x;\n",
        "function f;\n",
        "  input x;\n",
        "  begin\n",
        "    x = 1'b1;\n",
        "    f = x;\n",
        "  end\n",
        "endfunction\n",
        "always @(posedge clk) q <= 1'b0;\n",
        "endmodule\n",
    );
    let list = diags(src);
    assert_eq!(named(src, &list, VLS003).len(), 1, "{list:?}");
    assert_eq!(named(src, &list, VLS003)[0].1, "x");
    assert_eq!(named(src, &list, VLS004).len(), 1, "{list:?}");
    assert_eq!(named(src, &list, VLS004)[0].1, "x");

    // ANSI function/task parameters and local variables shadow module x; module a
    // is read at the call site and module g is read (non-shadowed) inside f.
    let src = concat!(
        "module m(input a, output reg q, output reg r);\n",
        "wire x;\n",
        "wire g;\n",
        "function automatic int helper(input int x, input int a);\n",
        "  int y;\n",
        "  begin\n",
        "    y = x + a + g;\n",
        "    helper = y;\n",
        "  end\n",
        "endfunction\n",
        "task t(input int x);\n",
        "  begin\n",
        "    x = 1;\n",
        "  end\n",
        "endtask\n",
        "always @(*) begin\n",
        "  q = helper(1, a);\n",
        "  r = 0;\n",
        "end\n",
        "endmodule\n",
    );
    let list = diags(src);
    let v3: Vec<_> = named(src, &list, VLS003).into_iter().map(|(_, t)| t).collect();
    let v4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    assert_eq!(v3, vec!["x", "g"], "diagnostics: {list:?}");
    assert_eq!(v4, vec!["x"], "diagnostics: {list:?}");

    // for (int i = ...) shadows module signal i; non-shadowed clk is still read.
    let src = concat!(
        "module m(input clk, output reg q);\n",
        "wire i;\n",
        "always @(posedge clk) begin\n",
        "  for (int i = 0; i < 4; i = i + 1) begin\n",
        "    q <= 1'b0;\n",
        "  end\n",
        "end\n",
        "endmodule\n",
    );
    let list = diags(src);
    let v3: Vec<_> = named(src, &list, VLS003).into_iter().map(|(_, t)| t).collect();
    let v4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    assert_eq!(v3, vec!["i"], "diagnostics: {list:?}");
    assert_eq!(v4, vec!["i"], "diagnostics: {list:?}");
}

#[test]
fn test_comparison_contexts_and_assignment_index_concat_disambiguation() {
    let src = concat!(
        "module m(input clk, output reg q);\n",
        "wire a;\n",
        "wire b;\n",
        "wire c;\n",
        "wire d;\n",
        "wire e;\n",
        "wire f;\n",
        "always @(posedge clk) begin\n",
        "  if (a <= b) q <= 1'b1;\n",
        "  else q <= 1'b0;\n",
        "  while (c <= d) q <= 1'b1;\n",
        "  case (e <= f)\n",
        "    1'b1: q <= 1'b1;\n",
        "    default: q <= 1'b0;\n",
        "  endcase\n",
        "  q <= (a <= b) ? 1'b1 : 1'b0;\n",
        "  for (int i = 0; a <= b; i = i + 1) q <= 1'b0;\n",
        "end\n",
        "initial $display(\"%b\", a <= b);\n",
        "endmodule\n",
    );
    let list = diags(src);
    let v3: Vec<_> = named(src, &list, VLS003).into_iter().map(|(_, t)| t).collect();
    let v4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    // a..f are only read in comparison contexts: undriven but never "unused".
    assert_eq!(v3, vec!["a", "b", "c", "d", "e", "f"], "diagnostics: {list:?}");
    assert!(v4.is_empty(), "comparison must not mark driven: {list:?}");

    // Indexed and concatenated lvalues: bases driven, indices/RHS read.
    let src = concat!(
        "module m(input clk, input din, output reg q);\n",
        "reg [3:0] mem;\n",
        "wire [1:0] idx;\n",
        "wire hi, lo;\n",
        "assign {hi, lo} = {din, din};\n",
        "always @(posedge clk) begin\n",
        "  mem[idx] <= din;\n",
        "  q <= mem[idx];\n",
        "end\n",
        "endmodule\n",
    );
    let list = diags(src);
    let v3: Vec<_> = named(src, &list, VLS003).into_iter().map(|(_, t)| t).collect();
    let v4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    assert_eq!(v3, vec!["idx"], "diagnostics: {list:?}");
    assert_eq!(v4, vec!["hi", "lo"], "diagnostics: {list:?}");

    // Procedural concatenation assignment `{hi, lo} = ...` drives both members.
    let src = concat!(
        "module m(input clk, input bus, output reg q);\n",
        "reg hi, lo;\n",
        "always @(posedge clk) begin\n",
        "  {hi, lo} = {bus, bus};\n",
        "  q <= hi;\n",
        "end\n",
        "endmodule\n",
    );
    let list = diags(src);
    let v3: Vec<_> = named(src, &list, VLS003).into_iter().map(|(_, t)| t).collect();
    let v4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    assert!(v3.is_empty(), "diagnostics: {list:?}");
    assert_eq!(v4, vec!["lo"], "diagnostics: {list:?}");
}

#[test]
fn test_forward_non_ansi_instantiations_and_custom_type_declarations() {
    let src = concat!(
        "module top(input clk, output [7:0] dout);\n",
        "wire to_sub;\n",
        "wire from_sub;\n",
        "sub #(.W(8)) u0 (.a(clk), .y(dout));\n",
        "sub #(8) u1 (.a(to_sub), .y(from_sub));\n",
        "endmodule\n",
        "\n",
        "module sub(a, y);\n",
        "parameter W = 8;\n",
        "input [W-1:0] a;\n",
        "output [W-1:0] y;\n",
        "assign y = a;\n",
        "endmodule\n",
    );
    let list = diags(src);
    let v3: Vec<_> = named(src, &list, VLS003).into_iter().map(|(_, t)| t).collect();
    let v4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    assert_eq!(v3, vec!["to_sub"], "diagnostics: {list:?}");
    assert_eq!(v4, vec!["from_sub"], "diagnostics: {list:?}");
    assert!(named(src, &list, VLS005).is_empty());
    assert!(named(src, &list, VLS006).is_empty());

    let sigs = module_signatures(src, Dialect::SystemVerilog);
    let sub = sigs.get("sub").expect("sub signature");
    let a = sub.ports.iter().find(|p| p.name == "a").unwrap();
    let y = sub.ports.iter().find(|p| p.name == "y").unwrap();
    assert_eq!(a.direction, Some(PortDirection::Input));
    assert_eq!(y.direction, Some(PortDirection::Output));
    let top = sigs.get("top").expect("top signature");
    assert_eq!(top.ports.len(), 2);

    // Custom type declaration is a variable declaration, not an instantiation.
    let src = concat!(
        "module m(input a, output y);\n",
        "my_type sig;\n",
        "my_type unused_sig;\n",
        "assign y = a & sig;\n",
        "endmodule\n",
    );
    let list = diags(src);
    let v3: Vec<_> = named(src, &list, VLS003).into_iter().map(|(_, t)| t).collect();
    let v4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    assert_eq!(v3, vec!["sig", "unused_sig"], "diagnostics: {list:?}");
    assert_eq!(v4, vec!["unused_sig"], "diagnostics: {list:?}");
    assert!(named(src, &list, VLS005).is_empty());
    assert!(named(src, &list, VLS006).is_empty());
}

#[test]
fn test_instantiation_port_slots_named_empty_missing_and_excess() {
    let src = concat!(
        "module top(output o1, output o2, output o3, output o4, output o5, output o6, output o7);\n",
        "  sub u_pos_slot(o1, , o2);\n",
        "  sub u_empty();\n",
        "  sub u_named_empty(.p1(o3), .p2(), .p3(o4));\n",
        "  sub u_excess(o5, o6, o5, o5);\n",
        "  sub u_named_missing(.p1(o7), .p3(o6));\n",
        "  zero u_zero();\n",
        "endmodule\n",
        "\n",
        "module sub(output p1, output p2, output p3);\n",
        "  assign p1 = 1'b0;\n",
        "  assign p2 = 1'b0;\n",
        "  assign p3 = 1'b0;\n",
        "endmodule\n",
        "\n",
        "module zero();\n",
        "endmodule\n",
    );
    let list = diags(src);
    assert_eq!(
        named(src, &list, VLS003).len(),
        0,
        "unexpected undriven: {list:?}"
    );
    assert_eq!(
        named(src, &list, VLS004).len(),
        0,
        "unexpected unused: {list:?}"
    );
    let v5 = named(src, &list, VLS005);
    let v6 = named(src, &list, VLS006);
    // u_empty -> 3 missing ports (p1,p2,p3) all anchored at instance name;
    // named empty .p2() -> 1 at p2; positional empty slot -> 1 at following comma;
    // named missing p2 -> 1 at instance name.
    assert_eq!(v5.len(), 6, "VLS005: {v5:?}; all {list:?}");
    let empty_missing: Vec<_> = v5
        .iter()
        .filter(|(d, t)| t == "u_empty" && d.message.contains("not connected"))
        .collect();
    assert_eq!(empty_missing.len(), 3);
    for port in ["p1", "p2", "p3"] {
        assert!(
            empty_missing
                .iter()
                .any(|(d, _)| d.message.contains(&format!("'{port}'"))),
            "missing port {port} in {empty_missing:?}"
        );
    }
    assert_eq!(
        v5.iter().filter(|(_, t)| t == "p2").count(),
        1,
        "explicit .p2() should report once at port name: {v5:?}"
    );
    assert_eq!(
        v5.iter().filter(|(_, t)| t == ",").count(),
        1,
        "positional empty slot should anchor at comma: {v5:?}"
    );
    assert_eq!(
        v5.iter().filter(|(_, t)| t == "u_named_missing").count(),
        1,
        "named missing p2 anchors at instance name: {v5:?}"
    );
    // Excess slot: VLS006 anchored at first excess actual token (the 4th `o5`).
    assert_eq!(v6.len(), 1, "VLS006: {v6:?}");
    assert_eq!(v6[0].1, "o5");
    let excess_pos = v6[0].0.range.start;
    let src_lines: Vec<&str> = src.lines().collect();
    assert_eq!(src_lines[excess_pos.line as usize], "  sub u_excess(o5, o6, o5, o5);");
    assert!(excess_pos.character >= 24, "should point at 4th arg: {excess_pos:?}");
    // zero-port module instantiation with u() must not warn.
    assert!(!v5.iter().any(|(_, t)| t == "u_zero"));
}

#[test]
fn test_wildcard_known_and_unknown_and_conditional_submodule() {
    // Known .* applies real direction accounting; unrelated host signals still warn.
    let src = concat!(
        "module top(input p_in, output p_out, inout p_io);\n",
        "  wire extra;\n",
        "  sub u0(.*);\n",
        "endmodule\n",
        "\n",
        "module sub(input p_in, output p_out, inout p_io);\n",
        "  assign p_out = p_in;\n",
        "endmodule\n",
    );
    let list = diags(src);
    let v3: Vec<_> = named(src, &list, VLS003).into_iter().map(|(_, t)| t).collect();
    let v4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    assert_eq!(v3, vec!["extra"], "diagnostics: {list:?}");
    assert_eq!(v4, vec!["extra"], "diagnostics: {list:?}");
    assert!(named(src, &list, VLS005).is_empty());

    // Explicit empty overrides wildcard for that port; wildcard still covers others.
    let src = concat!(
        "module top(input p_in, output p_out);\n",
        "  sub u0(.p_in(), .*);\n",
        "endmodule\n",
        "\n",
        "module sub(input p_in, output p_out);\n",
        "  assign p_out = p_in;\n",
        "endmodule\n",
    );
    let list = diags(src);
    let v5 = named(src, &list, VLS005);
    assert_eq!(v5.len(), 1, "{list:?}");
    assert_eq!(v5[0].1, "p_in");
    // p_in is explicitly empty, so wildcard does not connect it -> unused input.
    let v4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    assert_eq!(v4, vec!["p_in"], "diagnostics: {list:?}");
    // p_out is connected by wildcard -> driven, no diagnostics.
    assert!(named(src, &list, VLS003).is_empty(), "diagnostics: {list:?}");

    // Unknown module .* conservatively marks all host signals/ports both ways,
    // but explicit .p() still reports VLS005 (once) and named/positional args
    // are conservatively both ways without missing/excess diagnostics.
    let src = concat!(
        "module top(input a, output y);\n",
        "  wire x;\n",
        "  unknown_mod u_wild(.*);\n",
        "  unknown_mod u_empty(.p());\n",
        "  unknown_mod u_expr(.q(a), .r(y));\n",
        "  unknown_mod u_pos(a, , y);\n",
        "endmodule\n",
    );
    let list = diags(src);
    assert!(named(src, &list, VLS003).is_empty(), "diagnostics: {list:?}");
    assert!(named(src, &list, VLS004).is_empty(), "diagnostics: {list:?}");
    assert!(named(src, &list, VLS006).is_empty(), "diagnostics: {list:?}");
    let v5 = named(src, &list, VLS005);
    assert_eq!(v5.len(), 2, "expected .p() and positional empty slot: {list:?}");
    assert_eq!(v5.iter().filter(|(_, t)| t == "p").count(), 1);
    assert_eq!(v5.iter().filter(|(_, t)| t == ",").count(), 1);
}

#[test]
fn test_conditional_compilation_module_scoping_and_multi_module_isolation() {
    let src = concat!(
        "module A(input a, output y);\n",
        "  wire lonelyA;\n",
        "  B u_b(.p1(a), .p2(), .p3(y));\n",
        "  B u_b_missing(.p1(a));\n",
        "  B u_b_pos(a, , y);\n",
        "endmodule\n",
        "\n",
        "module B(input p1, input p2, output p3);\n",
        "  wire unusedB;\n",
        "`ifdef FOO\n",
        "  wire condB;\n",
        "`endif\n",
        "  assign p3 = p1;\n",
        "endmodule\n",
        "\n",
        "module C(input c_in, output c_out);\n",
        "  begin\n",
        "  assign c_out = c_in;\n",
        "endmodule\n",
        "\n",
        "`ifdef OUTER\n",
        "module D(input d_in, output d_out);\n",
        "  wire unusedD;\n",
        "  assign d_out = d_in;\n",
        "endmodule\n",
        "`endif\n",
        "\n",
        "module E(input e_in, output e_out);\n",
        "  wire lonelyE;\n",
        "  assign e_out = e_in;\n",
        "endmodule\n",
    );
    let list = diags(src);
    // Conditional compilation suppresses VLS001 document-wide (C has begin/endmodule mismatch).
    assert!(named(src, &list, VLS001).is_empty(), "VLS001 suppressed");
    // B and D are conditional modules: skipped entirely.
    let all_with_range: Vec<_> = list
        .iter()
        .map(|d| (code_of(d), range_text(src, d), d.message.clone()))
        .collect();
    assert!(
        !all_with_range.iter().any(|(_, t, _)| t == "unusedB" || t == "condB" || t == "unusedD"),
        "conditional modules must be skipped: {all_with_range:?}"
    );
    // A normal module still analyzed; B instantiated as unknown:
    // lonelyA VLS003+VLS004, explicit .p2() VLS005 at p2, positional empty VLS005 at comma;
    // no missing-port diagnostics from unknown u_b_missing, no excess/missing from u_b_pos.
    let v3: Vec<_> = named(src, &list, VLS003).into_iter().map(|(_, t)| t).collect();
    let v4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    assert_eq!(v3, vec!["lonelyA", "lonelyE"], "diagnostics: {list:?}");
    assert_eq!(v4, vec!["lonelyA", "lonelyE"], "diagnostics: {list:?}");
    let v5 = named(src, &list, VLS005);
    assert_eq!(v5.len(), 2, "VLS005: {v5:?}");
    assert_eq!(v5.iter().filter(|(_, t)| t == "p2").count(), 1);
    assert_eq!(v5.iter().filter(|(_, t)| t == ",").count(), 1);
    assert!(named(src, &list, VLS006).is_empty());

    // Conditional modules are not trusted signatures.
    let sigs = module_signatures(src, Dialect::SystemVerilog);
    assert!(sigs.contains_key("A"));
    assert!(sigs.contains_key("C"));
    assert!(sigs.contains_key("E"));
    assert!(!sigs.contains_key("B"));
    assert!(!sigs.contains_key("D"));

    // VLS002 still independently detected inside conditional files/modules.
    let src = "`ifdef X\nmodule m;\ninitial $display(\"oops\nendmodule\n`endif\n";
    let list = diags(src);
    assert!(named(src, &list, VLS001).is_empty());
    assert!(named(src, &list, VLS002).len() == 1, "VLS002: {list:?}");
    assert_eq!(named(src, &list, VLS002)[0].1, "\"oops");
}

#[test]
fn test_declaration_forms_ansi_inheritance_types_and_parameters() {
    let src = concat!(
        "module decls #(parameter W = 8) (\n",
        "  input wire [W-1:0] a, b,\n",
        "  output reg [W-1:0] y,\n",
        "  output logic z\n",
        ");\n",
        "  parameter P = 1;\n",
        "  localparam LP = 2;\n",
        "  genvar g;\n",
        "  wire [3:0] w1, w2 = a[0];\n",
        "  reg r1, r2;\n",
        "  integer i1;\n",
        "  int i2;\n",
        "  tri t1;\n",
        "  wand wa;\n",
        "  wor wo;\n",
        "  logic lg;\n",
        "  bit bt;\n",
        "  supply0 gnd;\n",
        "  supply1 vdd;\n",
        "  my_type mt;\n",
        "  assign y = {w1, w2, r1, r2, i1[0], i2[0], t1, wa, wo, lg, bt, mt, gnd, vdd};\n",
        "  always @(*) begin\n",
        "    z = b[0];\n",
        "    w1 = 4'b0;\n",
        "    r1 = 1'b0;\n",
        "    r2 = 1'b0;\n",
        "    i1 = 0;\n",
        "    i2 = 0;\n",
        "    t1 = 1'b0;\n",
        "    wa = 1'b0;\n",
        "    wo = 1'b0;\n",
        "    lg = 1'b0;\n",
        "    bt = 1'b0;\n",
        "    mt = 1'b0;\n",
        "  end\n",
        "endmodule\n",
    );
    let list = diags(src);
    // a is read by the w2 initializer; b is read by z; all declared typed
    // signals are driven and read; parameters/supply nets are handled without
    // false undriven warnings; ANSI `input ... a, b` inherited direction for b.
    assert!(list.is_empty(), "unexpected diagnostics: {list:?}");
    assert!(named(src, &list, VLS003).is_empty());
    assert!(named(src, &list, VLS004).is_empty());

    let analysis = analyze_document(src, Dialect::SystemVerilog);
    let module = &analysis.modules[0];
    let by_name = |name: &str| {
        module
            .signals
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("missing symbol {name}: {:?}", module.signals))
    };
    assert_eq!(by_name("a").direction, Some(PortDirection::Input));
    assert_eq!(by_name("b").direction, Some(PortDirection::Input));
    assert_eq!(by_name("y").direction, Some(PortDirection::Output));
    assert_eq!(by_name("z").direction, Some(PortDirection::Output));
    assert!(by_name("gnd").is_supply && by_name("gnd").driven);
    assert!(by_name("vdd").is_supply && by_name("vdd").driven);
    for param in ["P", "LP", "g"] {
        assert!(by_name(param).is_parameter, "{param} should be parameter-like");
    }
    // Multi-declarator and initializer symbols exist exactly once.
    for name in ["w1", "w2", "r1", "r2", "i1", "i2", "t1", "wa", "wo", "lg", "bt", "mt"] {
        assert_eq!(
            module.signals.iter().filter(|s| s.name == name).count(),
            1,
            "duplicate symbol {name}"
        );
    }
    assert!(by_name("w2").driven);
}

#[test]
fn test_forward_host_declarations_implicit_named_and_empty_excess_slot() {
    // Known wildcard with host signals declared after the instance.
    let src = concat!(
        "module top;\n",
        "  sub u0(.*);\n",
        "  wire p_in;\n",
        "  wire p_out;\n",
        "  wire p_io;\n",
        "endmodule\n",
        "\n",
        "module sub(input p_in, output p_out, inout p_io);\n",
        "  assign p_out = p_in;\n",
        "endmodule\n",
    );
    let list = diags(src);
    let v3: Vec<_> = named(src, &list, VLS003).into_iter().map(|(_, t)| t).collect();
    let v4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    assert_eq!(v3, vec!["p_in"], "diagnostics: {list:?}");
    assert_eq!(v4, vec!["p_out"], "diagnostics: {list:?}");

    // Unknown wildcard with a signal declared after the instance is still
    // conservatively marked read+driven.
    let src = "module top;\n  unknown u(.*);\n  wire late;\nendmodule\n";
    assert!(diags(src).is_empty(), "diagnostics: {:?}", diags(src));

    // Implicit named connections `.p` connect same-named host signals with
    // child port directions; all ports are mentioned so no missing warnings.
    let src = concat!(
        "module top;\n",
        "  wire p_in;\n",
        "  wire p_out;\n",
        "  wire p_io;\n",
        "  sub u0(.p_in, .p_out, .p_io);\n",
        "endmodule\n",
        "\n",
        "module sub(input p_in, output p_out, inout p_io);\n",
        "  assign p_out = p_in;\n",
        "endmodule\n",
    );
    let list = diags(src);
    let v3: Vec<_> = named(src, &list, VLS003).into_iter().map(|(_, t)| t).collect();
    let v4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    assert_eq!(v3, vec!["p_in"], "diagnostics: {list:?}");
    assert_eq!(v4, vec!["p_out"], "diagnostics: {list:?}");
    assert!(named(src, &list, VLS005).is_empty());

    // Excess positional slot: both the in-range empty slot and the first excess
    // empty slot anchor at their corresponding following commas.
    let src = concat!(
        "module top3(output a);\n",
        "  sub2 u_pos(a, , , );\n",
        "endmodule\n",
        "\n",
        "module sub2(output o1, output o2);\n",
        "  assign o1 = 1'b0;\n",
        "  assign o2 = 1'b0;\n",
        "endmodule\n",
    );
    let list = diags(src);
    assert!(named(src, &list, VLS003).is_empty(), "diagnostics: {list:?}");
    assert!(named(src, &list, VLS004).is_empty(), "diagnostics: {list:?}");
    let v5 = named(src, &list, VLS005);
    let v6 = named(src, &list, VLS006);
    assert_eq!(v5.len(), 1, "VLS005: {v5:?}");
    assert_eq!(v5[0].1, ",");
    assert_eq!(v6.len(), 1, "VLS006: {v6:?}");
    assert_eq!(v6[0].1, ",");
    assert!(
        v6[0].0.range.start.character > v5[0].0.range.start.character,
        "excess empty slot should use the later comma: {v5:?} {v6:?}"
    );
}

#[test]
fn test_based_numeric_literals_are_not_signal_reads() {
    // Four battleship counterexamples (exact ranges and codes).
    let src = "module m(output y); wire b0; assign y = 1'b0; endmodule\n";
    let list = diags(src);
    assert_eq!(list.len(), 2, "1'b0: {list:?}");
    assert_eq!(code_of(&list[0]), VLS003);
    assert_eq!(code_of(&list[1]), VLS004);
    for d in &list {
        assert_eq!(range_text(src, d), "b0");
        assert_eq!(d.range.start.line, 0);
        assert_eq!(d.range.start.character, 25);
        assert_eq!(d.range.end.character, 27);
    }

    let src = "module m(output y); wire b0; assign y = 0; endmodule\n";
    let list = diags(src);
    assert_eq!(
        list.iter().map(code_of).collect::<Vec<_>>(),
        vec![VLS003, VLS004],
        "0: {list:?}"
    );
    assert!(list.iter().all(|d| range_text(src, d) == "b0"));

    let src = "module m(output y); wire b0; assign y = b0; endmodule\n";
    let list = diags(src);
    assert_eq!(
        list.iter().map(code_of).collect::<Vec<_>>(),
        vec![VLS003],
        "real b0 reference must still be read: {list:?}"
    );
    assert_eq!(range_text(src, &list[0]), "b0");

    let src = "module m(input hFF,output [7:0] y); assign y=8'hFF; endmodule\n";
    let list = diags(src);
    assert_eq!(
        list.iter().map(code_of).collect::<Vec<_>>(),
        vec![VLS004],
        "8'hFF must not read input hFF: {list:?}"
    );
    assert_eq!(range_text(src, &list[0]), "hFF");
    assert_eq!(list[0].range.start.line, 0);
    assert_eq!(list[0].range.start.character, 15);

    // Binary / octal / decimal / signed / whitespace / uppercase / hex letters /
    // underscores: a same-named isolated wire must stay both undriven and unread.
    let cases = [
        ("b0", "1'b0"),
        ("b1", "'b1"),
        ("b1010", "8'b1010"),
        ("b10_01", "8'b10_01"),
        ("o17", "8'o17"),
        ("d15", "8'd15"),
        ("sd3", "4'sd3"),
        ("sb10", "'sb10"),
        ("hFF", "8'hFF"),
        ("DEAD_BEEF", "16'hDEAD_BEEF"),
        ("F", "8'h 0F"),
        ("ABC", "12'h ABC"),
        ("hdead", "'hdead"),
        ("shAB", "'shAB"),
        ("bx", "4'bx1z0"),
    ];
    for (name, literal) in cases {
        let src = format!(
            "module m(output y); wire {name}; assign y = {literal}; endmodule\n"
        );
        let list = diags(&src);
        let codes: Vec<_> = list.iter().map(code_of).collect();
        assert_eq!(
            codes,
            vec![VLS003, VLS004],
            "literal {literal} should not read signal {name}: {list:?}"
        );
        assert!(
            list.iter().all(|d| range_text(&src, d) == name),
            "literal {literal} range: {list:?}"
        );
    }

    // Real identifier reads remain effective alongside based literals.
    let src = "module m(output y); wire b0; assign y = b0 + 1'b0; endmodule\n";
    let list = diags(src);
    assert_eq!(
        list.iter().map(code_of).collect::<Vec<_>>(),
        vec![VLS003],
        "real identifier + literal: {list:?}"
    );
    assert_eq!(range_text(src, &list[0]), "b0");

    // System-task arguments and constant port connections ignore literals.
    let src = concat!(
        "module m(output y);\n",
        "  wire hFF;\n",
        "  wire b0;\n",
        "  initial $display(8'hFF, 1'b0, 'hFF);\n",
        "  assign y = 1'b0;\n",
        "endmodule\n",
    );
    let list = diags(src);
    for name in ["hFF", "b0"] {
        for code in [VLS003, VLS004] {
            assert_eq!(
                named(src, &list, code)
                    .into_iter()
                    .filter(|(_, t)| t == name)
                    .count(),
                1,
                "$display literal read {name} ({code}): {list:?}"
            );
        }
    }
    assert_eq!(list.len(), 4, "unexpected extra diagnostics: {list:?}");

    let src = concat!(
        "module top(output y);\n",
        "  wire b0;\n",
        "  sub u(.p(1'b0), .q(y));\n",
        "endmodule\n",
        "module sub(input p, output q);\n",
        "  assign q = p;\n",
        "endmodule\n",
    );
    let list = diags(src);
    assert_eq!(
        list.iter().map(code_of).collect::<Vec<_>>(),
        vec![VLS003, VLS004],
        "constant port connection must not read b0: {list:?}"
    );
    assert!(list.iter().all(|d| range_text(src, d) == "b0"));

    // Casts and assignment patterns are not numeric literals and remain valid.
    let src = concat!(
        "module m(input [3:0] a, output [3:0] y);\n",
        "  assign y = my_type'(a);\n",
        "endmodule\n",
    );
    assert!(diags(src).is_empty(), "cast diagnostics: {:?}", diags(src));
    let src = concat!(
        "module m(output [3:0] y);\n",
        "  assign y = '{default: 4'b0};\n",
        "endmodule\n",
    );
    assert!(
        diags(src).is_empty(),
        "assignment pattern diagnostics: {:?}",
        diags(src)
    );
}

#[test]
fn test_numeric_literal_boundary_pairs_and_utf16_ranges() {
    // Group 1: base flag followed by LF/CRLF/space/attached digits.
    let gen1 = |rhs: &str| {
        format!("module m(input FF,output [7:0] y); assign y={rhs}; endmodule\n")
    };
    for rhs in ["8'h\nFF", "8'h\r\nFF", "8'h FF", "8'hFF"] {
        let src = gen1(rhs);
        let list = diags(&src);
        assert_eq!(list.len(), 1, "RHS {rhs:?}: {list:?}");
        assert_shape(&list[0], VLS004, DiagnosticSeverity::WARNING);
        assert_eq!(range_text(&src, &list[0]), "FF");
        assert_eq!(list[0].range.start.line, 0, "RHS {rhs:?}");
        assert_eq!(list[0].range.start.character, 15, "RHS {rhs:?}");
        assert_eq!(list[0].range.end.line, 0, "RHS {rhs:?}");
        assert_eq!(list[0].range.end.character, 17, "RHS {rhs:?}");
    }
    let src = gen1("FF");
    assert!(
        diags(&src).is_empty(),
        "real FF reference must be read: {:?}",
        diags(&src)
    );

    // Group 2: non-leading underscores in decimal literals vs real `_000`.
    let gen2 = |rhs: &str| {
        format!("module m(input _000,output [15:0] y); assign y={rhs}; endmodule\n")
    };
    for rhs in ["1_000", "1000", "1_000_000"] {
        let src = gen2(rhs);
        let list = diags(&src);
        assert_eq!(list.len(), 1, "RHS {rhs:?}: {list:?}");
        assert_shape(&list[0], VLS004, DiagnosticSeverity::WARNING);
        assert_eq!(range_text(&src, &list[0]), "_000");
        assert_eq!(list[0].range.start.line, 0, "RHS {rhs:?}");
        assert_eq!(list[0].range.start.character, 15, "RHS {rhs:?}");
        assert_eq!(list[0].range.end.character, 19, "RHS {rhs:?}");
    }
    let src = gen2("_000");
    assert!(
        diags(&src).is_empty(),
        "real _000 reference must be read: {:?}",
        diags(&src)
    );

    // Group 3: underscores in the width part of a sized based literal.
    let gen3 = |rhs: &str| {
        format!("module m(input _024,output y); assign y={rhs}; endmodule\n")
    };
    for rhs in ["1_024'h0", "1024'h0"] {
        let src = gen3(rhs);
        let list = diags(&src);
        assert_eq!(list.len(), 1, "RHS {rhs:?}: {list:?}");
        assert_shape(&list[0], VLS004, DiagnosticSeverity::WARNING);
        assert_eq!(range_text(&src, &list[0]), "_024");
        assert_eq!(list[0].range.start.line, 0, "RHS {rhs:?}");
        assert_eq!(list[0].range.start.character, 15, "RHS {rhs:?}");
        assert_eq!(list[0].range.end.character, 19, "RHS {rhs:?}");
    }
    let src = gen3("_024");
    assert!(
        diags(&src).is_empty(),
        "real _024 reference must be read: {:?}",
        diags(&src)
    );

    // Real scientific notation controls (paired with real identifier reads).
    let src = "module m(input e3,output y); assign y=1.5e3; endmodule\n";
    let list = diags(src);
    assert_eq!(list.len(), 1, "1.5e3: {list:?}");
    assert_shape(&list[0], VLS004, DiagnosticSeverity::WARNING);
    assert_eq!(range_text(src, &list[0]), "e3");
    assert_eq!(list[0].range.start.line, 0);
    assert_eq!(list[0].range.start.character, 15);
    assert_eq!(list[0].range.end.character, 17);
    let src = "module m(input e3,output y); assign y=e3; endmodule\n";
    assert!(diags(src).is_empty());

    let src = "module m(input e,output y); assign y=1.5e-3; endmodule\n";
    let list = diags(src);
    assert_eq!(list.len(), 1, "1.5e-3: {list:?}");
    assert_shape(&list[0], VLS004, DiagnosticSeverity::WARNING);
    assert_eq!(range_text(src, &list[0]), "e");
    assert_eq!(list[0].range.start.character, 15);
    assert_eq!(list[0].range.end.character, 16);
    assert!(diags("module m(input e,output y); assign y=e; endmodule\n").is_empty());

    let src = "module m(input _000,output y); assign y=1_000.25e+2; endmodule\n";
    let list = diags(src);
    assert_eq!(list.len(), 1, "1_000.25e+2: {list:?}");
    assert_shape(&list[0], VLS004, DiagnosticSeverity::WARNING);
    assert_eq!(range_text(src, &list[0]), "_000");
    assert_eq!(list[0].range.start.character, 15);
    assert_eq!(list[0].range.end.character, 19);
    let src = "module m(input e,output y); assign y=1_000.25e+2; endmodule\n";
    let list = diags(src);
    assert_eq!(list.len(), 1, "1_000.25e+2 / e: {list:?}");
    assert_shape(&list[0], VLS004, DiagnosticSeverity::WARNING);
    assert_eq!(range_text(src, &list[0]), "e");

    // Cast and assignment-pattern controls stay untouched.
    let src = concat!(
        "module m(input [3:0] a, output [3:0] y);\n",
        "  assign y = my_type'(a);\n",
        "endmodule\n",
    );
    assert!(diags(src).is_empty(), "cast: {:?}", diags(src));
    let src = concat!(
        "module m(output [3:0] y);\n",
        "  assign y = '{default: 4'b0};\n",
        "endmodule\n",
    );
    assert!(diags(src).is_empty(), "pattern: {:?}", diags(src));
}

#[test]
fn test_numeric_literal_r5_boundary_and_combination_matrix() {
    let template = |name: &str, rhs: &str| {
        format!("module m(input {name},output [15:0] y); assign y={rhs}; endmodule\n")
    };

    // Battleship r5 table: 4 groups x (problem constant, equivalent, real ref).
    let groups: [(&str, [&str; 2], u32); 4] = [
        ("_000e3", ["1_000e3", "1000e3"], 21),
        ("_5e", ["1.2_5e+2", "1.25e+2"], 18),
        ("_763_e", ["236.123_763_e-12", "236.123763e-12"], 21),
        ("FF", ["8'h\x0cFF", "8'h\tFF"], 17),
    ];
    for (name, literals, expected_end) in groups {
        for rhs in literals {
            let src = template(name, rhs);
            let list = diags(&src);
            assert_eq!(list.len(), 1, "NAME={name} RHS={rhs:?}: {list:?}");
            assert_shape(&list[0], VLS004, DiagnosticSeverity::WARNING);
            assert_eq!(range_text(&src, &list[0]), name, "RHS={rhs:?}");
            assert_eq!(list[0].range.start.line, 0, "RHS={rhs:?}");
            assert_eq!(list[0].range.start.character, 15, "RHS={rhs:?}");
            assert_eq!(list[0].range.end.line, 0, "RHS={rhs:?}");
            assert_eq!(list[0].range.end.character, expected_end, "RHS={rhs:?}");
        }
        let src = template(name, name);
        assert!(
            diags(&src).is_empty(),
            "real reference {name} must be read: {:?}",
            diags(&src)
        );
    }

    // Mantissa/underscore/exponent combinations (uppercase E, plus/minus,
    // integer and real mantissas, trailing exponent underscores, form feed).
    let matrix: [(&str, &str, u32); 16] = [
        ("_000E", "1_000E-2", 20),
        ("_000", "1_000E+2_0", 19),
        ("_000", "1_000.25_e-1_0", 19),
        ("_0e", "0.5_0e+1_0", 18),
        ("_0", "0.5_0e+1_0", 17),
        ("_e", "1_000.25_e-1_0", 17),
        ("_0", "1_000.25_e-1_0", 17),
        ("_5e", "1.2_5e-2", 18),
        ("_5e", "1.2_5E+2", 18),
        ("_e", "1_000.25_E-1", 17),
        ("_1", "8'b\x0c10_1", 17),
        ("_2", "8'o\x0c17_2", 17),
        ("_5", "8'd\x0c1_5", 17),
        ("F_F", "8'h\x0cF_F", 18),
        ("FF", "8\x0c'hFF", 17),
        ("FF", "8'h\r\nFF", 17),
    ];
    let mut reference_names: Vec<&str> = Vec::new();
    for (name, rhs, expected_end) in matrix {
        if !reference_names.contains(&name) {
            reference_names.push(name);
        }
        let src = template(name, rhs);
        let list = diags(&src);
        assert_eq!(list.len(), 1, "NAME={name} RHS={rhs:?}: {list:?}");
        assert_shape(&list[0], VLS004, DiagnosticSeverity::WARNING);
        assert_eq!(range_text(&src, &list[0]), name, "RHS={rhs:?}");
        assert_eq!(list[0].range.start.line, 0, "RHS={rhs:?}");
        assert_eq!(list[0].range.start.character, 15, "RHS={rhs:?}");
        assert_eq!(list[0].range.end.line, 0, "RHS={rhs:?}");
        assert_eq!(list[0].range.end.character, expected_end, "RHS={rhs:?}");
    }
    for name in reference_names {
        let src = template(name, name);
        assert!(
            diags(&src).is_empty(),
            "real reference {name} must be read: {:?}",
            diags(&src)
        );
    }

    // Mixed real references alongside numeric literals.
    let src = concat!(
        "module m(input _000e3, input _5e, input _763_e, input FF, output [15:0] y);\n",
        "  assign y = {_000e3, _5e, _763_e, FF};\n",
        "endmodule\n",
    );
    assert!(diags(src).is_empty(), "mixed refs: {:?}", diags(src));
    let src = "module m(input _000e3, output y);\nassign y = 1_000e3 + _000e3;\nendmodule\n";
    assert!(
        diags(src).is_empty(),
        "literal + real ref: {:?}",
        diags(src)
    );

    // Boundary safety: a malformed literal immediately followed by identifier
    // characters must not swallow only part of the adjacent identifier.
    let src = "module m(input _000e3foo, output y); assign y=1_000e3foo; endmodule\n";
    assert!(
        diags(src).is_empty(),
        "must not partially swallow adjacent identifier: {:?}",
        diags(src)
    );
}

#[test]
fn test_multiple_instances_in_one_declaration() {
    // Skip-free named multi-instance: w driven by u then read by v.
    let src = concat!(
        "module top(input a, output y);\n",
        "  wire w;\n",
        "  sub u(.p(a), .q(w)), v(.p(w), .q(y));\n",
        "endmodule\n",
        "module sub(input p, output q);\n",
        "  assign q = p;\n",
        "endmodule\n",
    );
    assert!(diags(src).is_empty(), "named multi-instance: {:?}", diags(src));

    // Parameterized named multi-instance.
    let src = concat!(
        "module top #(parameter W = 8) (input [W-1:0] a, output [W-1:0] y);\n",
        "  wire [W-1:0] w;\n",
        "  sub #(.W(W)) u(.p(a), .q(w)), v(.p(w), .q(y));\n",
        "endmodule\n",
        "module sub #(parameter W = 8) (input [W-1:0] p, output [W-1:0] q);\n",
        "  assign q = p;\n",
        "endmodule\n",
    );
    assert!(
        diags(src).is_empty(),
        "parameterized multi-instance: {:?}",
        diags(src)
    );

    // Positional multi-instance.
    let src = concat!(
        "module top(input a, output y, output z);\n",
        "  wire w;\n",
        "  sub u(a, w), v(w, y), t(a, z);\n",
        "endmodule\n",
        "module sub(input p, output q);\n",
        "  assign q = p;\n",
        "endmodule\n",
    );
    assert!(
        diags(src).is_empty(),
        "positional multi-instance: {:?}",
        diags(src)
    );

    // Missing ports on the second instance are still reported at its name.
    let src = concat!(
        "module top(input a, output y);\n",
        "  sub u(.p(a), .q(y)), v(.p(a));\n",
        "endmodule\n",
        "module sub(input p, output q);\n",
        "  assign q = p;\n",
        "endmodule\n",
    );
    let list = diags(src);
    let v5: Vec<_> = named(src, &list, VLS005)
        .into_iter()
        .filter(|(_, t)| t == "v")
        .collect();
    assert_eq!(v5.len(), 1, "second instance missing port: {list:?}");
    assert!(named(src, &list, VLS003).is_empty());
    assert!(named(src, &list, VLS004).is_empty());
}

#[test]
fn test_deep_nesting_malformed_recovery_and_later_module() {
    let mut src = String::new();
    // Module with deep nested `if` conditions, missing semicolons and deep
    // concatenation/index nesting; must finish quickly and never panic.
    src.push_str("module deep;\n");
    src.push_str("initial begin\n");
    src.push_str(&"if (1) ".repeat(300));
    src.push_str("q = 1\n");
    src.push_str(&"end ".repeat(300));
    src.push_str("\nend\n");
    src.push_str("assign dummy = ");
    src.push_str(&"(".repeat(2000));
    src.push_str("1'b0");
    src.push_str(&")".repeat(2000));
    src.push_str(";\n");
    src.push_str("always @(*) begin\n");
    src.push_str(&"begin\n".repeat(800));
    src.push_str("q = 1;\n");
    src.push_str(&"end\n".repeat(800));
    src.push_str("end\n");
    src.push_str(&"begin\n".repeat(1500));
    src.push_str(&"end\n".repeat(1500));
    src.push_str("wire a\n");
    src.push_str("wire b;\n");
    src.push_str("assign a = 1'b0;\n");
    src.push_str("endmodule\n");
    // Complete subsequent module with a definite expected warning.
    src.push_str("module after(input in_a, output out_y);\n");
    src.push_str("  wire lonely_after;\n");
    src.push_str("  assign out_y = in_a;\n");
    src.push_str("endmodule\n");

    let start = Instant::now();
    let list = diags(&src);
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "deep/malformed analysis took too long: {elapsed:?}"
    );
    let lonely3 = named(&src, &list, VLS003)
        .into_iter()
        .filter(|(_, t)| t == "lonely_after")
        .count();
    let lonely4 = named(&src, &list, VLS004)
        .into_iter()
        .filter(|(_, t)| t == "lonely_after")
        .count();
    assert_eq!(lonely3, 1, "later module VLS003 missing: {list:?}");
    assert_eq!(lonely4, 1, "later module VLS004 missing: {list:?}");

    // Missing semicolon between declarations does not swallow the next declaration.
    let src = "module broken;\nwire a\nwire b;\nassign a = 1'b0;\nendmodule\nmodule after;\nwire z;\nendmodule\n";
    let list = diags(src);
    let v4: Vec<_> = named(src, &list, VLS004).into_iter().map(|(_, t)| t).collect();
    assert!(v4.contains(&"a".to_string()) || v4.contains(&"b".to_string()), "diagnostics: {list:?}");
    assert!(v4.contains(&"z".to_string()), "later module missing z warning: {list:?}");
}

#[test]
fn test_diagnostic_json_shape_via_lsp_types() {
    let src = "module m;\nwire lonely;\nendmodule\n";
    let d = &diags(src)[0];
    let value = serde_json::to_value(d).unwrap();
    assert_eq!(value["source"], "verilog-lang-server");
    assert_eq!(value["code"], VLS003);
    assert_eq!(value["severity"], 2); // Warning
    assert_eq!(
        value["range"],
        json!({
            "start": { "line": 1, "character": 5 },
            "end": { "line": 1, "character": 11 }
        })
    );
    assert_eq!(DiagnosticSeverity::ERROR, DiagnosticSeverity::ERROR);
    assert_eq!(DiagnosticSeverity::WARNING, DiagnosticSeverity::WARNING);
}
