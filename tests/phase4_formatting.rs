mod common;

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use common::{
    get_token, http, post_config, preview, put_config, GuiProcess, LspClient, TempDir,
};
use verilog_lang_server::config::{save_config_atomic, AppConfig, FormatSettings};
use verilog_lang_server::dialect::Dialect;
use verilog_lang_server::formatter::{
    format_document_extended, format_range_extended, format_text_detailed_extended,
    format_text_extended, ExtendedFormatConfig, FormatStatus,
};
use verilog_lang_server::position::LineIndex;
use verilog_lang_server::workspace::path_to_uri;

fn ext(
    indent_width: u32,
    align_ports: bool,
    align_assignments: bool,
    space_around_operators: bool,
) -> ExtendedFormatConfig {
    ExtendedFormatConfig {
        indent_width,
        use_tabs: false,
        align_ports,
        align_assignments,
        space_around_operators,
        indent_comments: false,
        align_comments: false,
    }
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

fn formatting_request(client: &mut LspClient, uri: &str, method: &str, range: Option<Value>) -> Value {
    let mut params = json!({
        "textDocument": { "uri": uri },
        "options": { "tabSize": 4, "insertSpaces": true }
    });
    if let Some(range) = range {
        params["range"] = range;
    }
    client.request(method, params)
}

#[test]
fn test_operator_spacing_positive_and_protected_matrix() {
    let src = concat!(
        "module m;\n",
        "  assign a=b+c;\n",
        "  assign q<=d;\n",
        "  assign x<<=1;\n",
        "  assign p=a**b;\n",
        "  i++;\n",
        "  assign t=a~^b;\n",
        "  assign s=1e+3;\n",
        "  assign w=a[7:0];\n",
        "  assign n=-a;\n",
        "  assign e=1.5e-2;\n",
        "  assign h=8'hFF;\n",
        "  // a+b in comment\n",
        "  /* c+d */ assign k=1; // e+f\n",
        "  assign str=\"a+b\";\n",
        "  always @(*) q = d;\n",
        "  child u (.*);\n",
        "  (* keep = 1 *) wire keep_w = a;\n",
        "  assign esc = \\esc  +b;\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module m;\n",
        "  assign a = b + c;\n",
        "  assign q <= d;\n",
        "  assign x <<= 1;\n",
        "  assign p = a**b;\n",
        "  i++;\n",
        "  assign t = a~^b;\n",
        "  assign s = 1e+3;\n",
        "  assign w = a[7:0];\n",
        "  assign n = -a;\n",
        "  assign e = 1.5e-2;\n",
        "  assign h = 8'hFF;\n",
        "  // a+b in comment\n",
        "  /* c+d */ assign k = 1; // e+f\n",
        "  assign str = \"a+b\";\n",
        "  always @(*) q = d;\n",
        "  child u (.*);\n",
        "  (* keep = 1 *) wire keep_w = a;\n",
        "  assign esc = \\esc  + b;\n",
        "endmodule\n",
    );
    let cfg = ext(2, false, false, true);
    let result = format_text_detailed_extended(src, Dialect::SystemVerilog, cfg);
    assert_eq!(result.status_str(), "formatted");
    assert_eq!(result.formatted, expected);
    assert_eq!(format_text_extended(&result.formatted, Dialect::SystemVerilog, cfg), None);

    // Unbalanced parentheses / unclosed attribute conservatively skip the line.
    let safe = "module m;\n  assign a=(b+c;\n  assign d=1;\nendmodule\n";
    let out = format_text_extended(safe, Dialect::Verilog, cfg).unwrap();
    assert!(out.contains("assign a=(b+c;"), "{out}");
    assert!(out.contains("assign d = 1;"), "{out}");
}

#[test]
fn test_align_ports_ansi_named_and_parameter_override_exclusion() {
    let src = concat!(
        "module top(\n",
        "  input logic clk,\n",
        "  input logic [7:0] data_in,\n",
        "  output logic q\n",
        ");\n",
        "assign q = clk;\n",
        "endmodule\n",
    );
    let cfg = ext(2, true, false, false);
    let out = format_text_extended(src, Dialect::SystemVerilog, cfg).unwrap();
    assert_eq!(
        out,
        concat!(
            "module top(\n",
            "  input logic       clk,\n",
            "  input logic [7:0] data_in,\n",
            "  output logic      q\n",
            "  );\n",
            "  assign q = clk;\n",
            "endmodule\n",
        )
    );
    assert_eq!(format_text_extended(&out, Dialect::SystemVerilog, cfg), None);

    let inst = concat!(
        "module top;\n",
        "  child #(\n",
        "    .P(1),\n",
        "    .LONG(2)\n",
        "  ) u_child (\n",
        "    .a(foo),\n",
        "    .long_name(bar)\n",
        "  );\n",
        "endmodule\n",
    );
    let cfg2 = ext(2, true, false, false);
    let out2 = format_text_extended(inst, Dialect::SystemVerilog, cfg2).unwrap();
    assert_eq!(
        out2,
        concat!(
            "module top;\n",
            "  child #(\n",
            "  .P(1),\n",
            "  .LONG(2)\n",
            "  ) u_child (\n",
            "  .a        (foo),\n",
            "  .long_name(bar)\n",
            "  );\n",
            "endmodule\n",
        )
    );
    assert!(!out2.contains(".P        (1)"), "{out2}");
    assert_eq!(format_text_extended(&out2, Dialect::SystemVerilog, cfg2), None);
}

#[test]
fn test_align_assignments_standalone_rhs_preservation_and_all_combinations_idempotent() {
    let src = concat!(
        "module m;\n",
        "  wire [3:0] a;\n",
        "  assign a=1;\n",
        "  assign longer  =   2;\n",
        "  if (a\n",
        "    <= b)\n",
        "    assign c = d;\n",
        "endmodule\n",
    );
    // The if line opens a block construct (if itself is harmless, but the
    // final endmodule balance only depends on keywords). Use a balanced form.
    let src = src.replace("  if (a\n    <= b)\n", "");
    let cfg = ext(2, false, true, false);
    let out = format_text_extended(&src, Dialect::SystemVerilog, cfg).unwrap();
    assert_eq!(
        out,
        concat!(
            "module m;\n",
            "  wire [3:0] a;\n",
            "  assign a      =1;\n",
            "  assign longer =   2;\n",
            "  assign c      = d;\n",
            "endmodule\n",
        )
    );
    assert_eq!(format_text_extended(&out, Dialect::SystemVerilog, cfg), None);

    // Combined operator spacing then alignment.
    let combined_cfg = ext(2, false, true, true);
    let combined = format_text_extended(&src, Dialect::SystemVerilog, combined_cfg).unwrap();
    assert_eq!(
        combined,
        concat!(
            "module m;\n",
            "  wire [3:0] a;\n",
            "  assign a      = 1;\n",
            "  assign longer = 2;\n",
            "  assign c      = d;\n",
            "endmodule\n",
        )
    );
    assert_eq!(
        format_text_extended(&combined, Dialect::SystemVerilog, combined_cfg),
        None
    );

    // Cross-line parenthesized comparison is never aligned.
    let cross = "module m;\n  if (a\n    <= b)\n    x=1;\n  y=2;\nendmodule\n";
    let out = format_text_extended(cross, Dialect::Verilog, ext(2, false, true, false)).unwrap();
    assert!(out.contains("\n  <= b)\n"), "{out}");
    assert!(!out.contains("  <=  b)"), "{out}");
    assert!(out.contains("\n    x=1;\n"), "{out}");
    assert!(out.contains("\n  y=2;\n"), "{out}");

    // All 8 boolean combinations are idempotent.
    let sample = concat!(
        "module m(\n",
        "  input logic a,\n",
        "  input logic [3:0] long_port,\n",
        "  output logic y\n",
        ");\n",
        "  assign y=a+1;\n",
        "  assign mid=long_port-2;\n",
        "  sub u_sub (\n",
        "    .a(a),\n",
        "    .long_port(long_port)\n",
        "  );\n",
        "endmodule\n",
    );
    let expected_by_mask: [&str; 8] = [
        // mask 0: base indentation only
        concat!(
            "module m(\n",
            "  input logic a,\n",
            "  input logic [3:0] long_port,\n",
            "  output logic y\n",
            "  );\n",
            "  assign y=a+1;\n",
            "  assign mid=long_port-2;\n",
            "  sub u_sub (\n",
            "  .a(a),\n",
            "  .long_port(long_port)\n",
            "  );\n",
            "endmodule\n",
        ),
        // mask 1: align_ports
        concat!(
            "module m(\n",
            "  input logic       a,\n",
            "  input logic [3:0] long_port,\n",
            "  output logic      y\n",
            "  );\n",
            "  assign y=a+1;\n",
            "  assign mid=long_port-2;\n",
            "  sub u_sub (\n",
            "  .a        (a),\n",
            "  .long_port(long_port)\n",
            "  );\n",
            "endmodule\n",
        ),
        // mask 2: align_assignments
        concat!(
            "module m(\n",
            "  input logic a,\n",
            "  input logic [3:0] long_port,\n",
            "  output logic y\n",
            "  );\n",
            "  assign y   =a+1;\n",
            "  assign mid =long_port-2;\n",
            "  sub u_sub (\n",
            "  .a(a),\n",
            "  .long_port(long_port)\n",
            "  );\n",
            "endmodule\n",
        ),
        // mask 3: align_ports + align_assignments
        concat!(
            "module m(\n",
            "  input logic       a,\n",
            "  input logic [3:0] long_port,\n",
            "  output logic      y\n",
            "  );\n",
            "  assign y   =a+1;\n",
            "  assign mid =long_port-2;\n",
            "  sub u_sub (\n",
            "  .a        (a),\n",
            "  .long_port(long_port)\n",
            "  );\n",
            "endmodule\n",
        ),
        // mask 4: space_around_operators
        concat!(
            "module m(\n",
            "  input logic a,\n",
            "  input logic [3:0] long_port,\n",
            "  output logic y\n",
            "  );\n",
            "  assign y = a + 1;\n",
            "  assign mid = long_port - 2;\n",
            "  sub u_sub (\n",
            "  .a(a),\n",
            "  .long_port(long_port)\n",
            "  );\n",
            "endmodule\n",
        ),
        // mask 5: space_around_operators + align_ports
        concat!(
            "module m(\n",
            "  input logic       a,\n",
            "  input logic [3:0] long_port,\n",
            "  output logic      y\n",
            "  );\n",
            "  assign y = a + 1;\n",
            "  assign mid = long_port - 2;\n",
            "  sub u_sub (\n",
            "  .a        (a),\n",
            "  .long_port(long_port)\n",
            "  );\n",
            "endmodule\n",
        ),
        // mask 6: space_around_operators + align_assignments
        concat!(
            "module m(\n",
            "  input logic a,\n",
            "  input logic [3:0] long_port,\n",
            "  output logic y\n",
            "  );\n",
            "  assign y   = a + 1;\n",
            "  assign mid = long_port - 2;\n",
            "  sub u_sub (\n",
            "  .a(a),\n",
            "  .long_port(long_port)\n",
            "  );\n",
            "endmodule\n",
        ),
        // mask 7: all three advanced switches
        concat!(
            "module m(\n",
            "  input logic       a,\n",
            "  input logic [3:0] long_port,\n",
            "  output logic      y\n",
            "  );\n",
            "  assign y   = a + 1;\n",
            "  assign mid = long_port - 2;\n",
            "  sub u_sub (\n",
            "  .a        (a),\n",
            "  .long_port(long_port)\n",
            "  );\n",
            "endmodule\n",
        ),
    ];
    for mask in 0..8usize {
        let cfg = ext(2, mask & 1 != 0, mask & 2 != 0, mask & 4 != 0);
        let first = format_text_detailed_extended(sample, Dialect::SystemVerilog, cfg);
        assert_eq!(
            first.status,
            FormatStatus::Formatted,
            "mask {mask} first pass status"
        );
        assert!(first.changed && !first.aborted);
        assert_eq!(
            first.formatted, expected_by_mask[mask],
            "mask {mask} first pass exact text"
        );
        let second =
            format_text_detailed_extended(&first.formatted, Dialect::SystemVerilog, cfg);
        assert_eq!(
            second.status,
            FormatStatus::Unchanged,
            "mask {mask} second pass must be Unchanged, got {:?}\n{}",
            second.status,
            first.formatted
        );
        assert!(!second.changed && !second.aborted);
        assert_eq!(second.formatted, first.formatted);
    }
}

#[test]
fn test_unary_merging_reduction_sva_and_multiline_attribute_protection() {
    let src = concat!(
        "module top;\n",
        "  assign q=- -a;\n",
        "  assign p=+ +b;\n",
        "  assign z=& &a;\n",
        "  assign r=~& a;\n",
        "  assign rr=~| a;\n",
        "  assign rrr=~^ a;\n",
        "  assign r4=^~ a;\n",
        "  assign u=| |a;\n",
        "  assign mix=- >a;\n",
        "  assert property (@(posedge a) a |-> b);\n",
        "  assert property (@(posedge a) a |=> b);\n",
        "  (* keep=1,\n",
        "  foo=2+3,\n",
        "  bar=4 *) wire x;\n",
        "  (* single=1 *) wire y=1;\n",
        "endmodule\n",
    );
    let expected = concat!(
        "module top;\n",
        "  assign q = - -a;\n",
        "  assign p = + +b;\n",
        "  assign z = & &a;\n",
        "  assign r = ~&a;\n",
        "  assign rr = ~|a;\n",
        "  assign rrr = ~^a;\n",
        "  assign r4 = ^~a;\n",
        "  assign u = | |a;\n",
        "  assign mix = - >a;\n",
        "  assert property (@(posedge a) a |-> b);\n",
        "  assert property (@(posedge a) a |=> b);\n",
        "  (* keep=1,\n",
        "  foo=2+3,\n",
        "  bar=4 *) wire x;\n",
        "  (* single=1 *) wire y = 1;\n",
        "endmodule\n",
    );
    let cfg = ext(2, false, false, true);
    let first = format_text_detailed_extended(src, Dialect::SystemVerilog, cfg);
    assert_eq!(first.status, FormatStatus::Formatted);
    assert_eq!(first.formatted, expected);
    let second = format_text_detailed_extended(&first.formatted, Dialect::SystemVerilog, cfg);
    assert_eq!(second.status, FormatStatus::Unchanged, "{second:?}");
    assert_eq!(second.formatted, expected);

    // Exact battleship-r3 reproduction document.
    let repro = concat!(
        "module top(input logic a);\n",
        "wire q,z,r;\n",
        "assign q=- -a;\n",
        "assign z=& &a;\n",
        "assign r=~& a;\n",
        "(* keep=1,\n",
        "foo=2+3,\n",
        "bar=4 *) wire x;\n",
        "child #(.WIDTH(8)) u(.p(a));\n",
        "initial obj.unknown(a);\n",
        "endmodule\n",
    );
    let repro_expected = concat!(
        "module top(input logic a);\n",
        "  wire q,z,r;\n",
        "  assign q = - -a;\n",
        "  assign z = & &a;\n",
        "  assign r = ~&a;\n",
        "  (* keep=1,\n",
        "  foo=2+3,\n",
        "  bar=4 *) wire x;\n",
        "  child #(.WIDTH(8)) u(.p(a));\n",
        "  initial obj.unknown(a);\n",
        "endmodule\n",
    );
    let repro_result = format_text_detailed_extended(repro, Dialect::SystemVerilog, cfg);
    assert_eq!(repro_result.status, FormatStatus::Formatted);
    assert_eq!(repro_result.formatted, repro_expected);
    assert_eq!(
        format_text_detailed_extended(&repro_result.formatted, Dialect::SystemVerilog, cfg).status,
        FormatStatus::Unchanged
    );

    // All advanced options enabled must still keep every attribute byte intact.
    let all_cfg = ext(2, true, true, true);
    let all_out = format_text_detailed_extended(src, Dialect::SystemVerilog, all_cfg);
    assert_eq!(all_out.status, FormatStatus::Formatted);
    assert!(all_out.formatted.contains("  (* keep=1,\n  foo=2+3,\n  bar=4 *)"), "{all_out:?}");
    assert!(all_out.formatted.contains("  (* single=1 *)"), "{all_out:?}");
    let again =
        format_text_detailed_extended(&all_out.formatted, Dialect::SystemVerilog, all_cfg);
    assert_eq!(again.status, FormatStatus::Unchanged, "{again:?}");
}

#[test]
fn test_extended_formatting_lsp_config_priority_and_range_protocol() {
    let dir = TempDir::new("phase4-format");
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let config_path = dir.join("config.json");
    // Old file without the Phase 4 booleans: init alignPorts=true must survive.
    write_file(
        &config_path,
        r#"{ "format": { "indentWidth": 4, "useTabs": false } }"#,
    );
    let root = path_to_uri(&ws);
    let mut client = LspClient::spawn(&config_path);
    let init = client.request(
        "initialize",
        json!({
            "processId": null,
            "rootUri": root,
            "capabilities": {},
            "initializationOptions": {
                "format": {
                    "indentWidth": 4,
                    "useTabs": false,
                    "alignPorts": true
                }
            }
        }),
    );
    assert!(init.get("error").is_none(), "{init}");
    assert_eq!(
        init["result"]["capabilities"]["documentRangeFormattingProvider"],
        true
    );
    client.notify("initialized", json!({}));

    let uri = "file:///workspace/priority.sv";
    let priority_src = concat!(
        "module top(\n",
        "  input logic a,\n",
        "  input logic [3:0] data,\n",
        "  output logic y\n",
        ");\n",
        "  assign y=a;\n",
        "endmodule\n",
    );
    client.open(uri, "systemverilog", priority_src);
    let resp = formatting_request(&mut client, uri, "textDocument/formatting", None);
    assert!(resp.get("error").is_none(), "{resp}");
    let edits = resp["result"].as_array().unwrap();
    let formatted = apply_edits(priority_src, edits);
    assert_eq!(
        formatted,
        concat!(
            "module top(\n",
            "    input logic       a,\n",
            "    input logic [3:0] data,\n",
            "    output logic      y\n",
            "    );\n",
            "    assign y=a;\n",
            "endmodule\n",
        )
    );

    // Old config.json only indentWidth -> init alignPorts=true remains effective.
    write_file(&config_path, r#"{ "format": { "indentWidth": 2 } }"#);
    let resp = formatting_request(&mut client, uri, "textDocument/formatting", None);
    let formatted = apply_edits(priority_src, resp["result"].as_array().unwrap());
    assert!(formatted.contains("  input logic       a,"), "{formatted}");

    // Explicit persisted false overrides init true.
    write_file(
        &config_path,
        r#"{ "format": { "indentWidth": 2, "alignPorts": false } }"#,
    );
    let resp = formatting_request(&mut client, uri, "textDocument/formatting", None);
    let formatted = apply_edits(priority_src, resp["result"].as_array().unwrap());
    assert!(formatted.contains("  input logic a,"), "{formatted}");
    assert!(formatted.contains("  input logic [3:0] data,"), "{formatted}");

    // Reset deletes persisted file -> init true restored.
    let reset = client.request("shutdown", Value::Null);
    assert!(reset.get("error").is_none());
    client.notify("exit", Value::Null);

    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_params(json!({
        "processId": null,
        "rootUri": root,
        "capabilities": {},
        "initializationOptions": {
            "format": { "indentWidth": 4, "useTabs": false, "alignPorts": true }
        }
    }));
    client.open(uri, "systemverilog", priority_src);
    let _ = fs::remove_file(&config_path);
    let resp = formatting_request(&mut client, uri, "textDocument/formatting", None);
    let formatted = apply_edits(priority_src, resp["result"].as_array().unwrap());
    assert!(formatted.contains("    input logic       a,"), "{formatted}");

    // Unopened document -> empty list.
    let unopened = formatting_request(
        &mut client,
        "file:///workspace/not_open.sv",
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } })),
    );
    assert_eq!(unopened["result"], json!([]));

    // Disable formatting -> formatting/rangeFormatting return [].
    let mut disabled_cfg = AppConfig::default();
    disabled_cfg.format = FormatSettings {
        indent_width: 2,
        use_tabs: false,
        align_ports: true,
        align_assignments: false,
        space_around_operators: false,
        indent_comments: false,
        align_comments: false,
    };
    disabled_cfg.features.formatting = false;
    save_config_atomic(&config_path, &disabled_cfg).unwrap();
    let disabled = formatting_request(&mut client, uri, "textDocument/formatting", None);
    assert_eq!(disabled["result"], json!([]));
    let disabled_range = formatting_request(
        &mut client,
        uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 0, "character": 0 }, "end": { "line": 3, "character": 0 } })),
    );
    assert_eq!(disabled_range["result"], json!([]));

    // Invalid ranges return -32602 (out of bounds, reversed, surrogate midpoint).
    let mut cfg = AppConfig::default();
    cfg.format = FormatSettings {
        indent_width: 2,
        use_tabs: false,
        align_ports: true,
        align_assignments: false,
        space_around_operators: false,
        indent_comments: false,
        align_comments: false,
    };
    save_config_atomic(&config_path, &cfg).unwrap();
    for bad_range in [
        json!({ "start": { "line": 99, "character": 0 }, "end": { "line": 99, "character": 0 } }),
        json!({ "start": { "line": 2, "character": 0 }, "end": { "line": 1, "character": 0 } }),
        json!({ "start": { "line": 0, "character": 3 }, "end": { "line": 0, "character": 1 } }),
    ] {
        let resp = formatting_request(
            &mut client,
            uri,
            "textDocument/rangeFormatting",
            Some(bad_range),
        );
        assert_eq!(resp["error"]["code"], -32602, "{resp}");
    }
    let emoji_uri = "file:///workspace/emoji.sv";
    let emoji_src = "module m;\n  // 😀😀\n  assign y = a;\nendmodule\n";
    client.open(emoji_uri, "systemverilog", emoji_src);
    let resp = formatting_request(
        &mut client,
        emoji_uri,
        "textDocument/rangeFormatting",
        Some(json!({
            "start": { "line": 1, "character": 6 },
            "end": { "line": 1, "character": 7 }
        })),
    );
    assert_eq!(resp["error"]["code"], -32602, "{resp}");

    // Range formatting: exact line edit excluding end newline, CRLF,
    // empty cursor line, trailing empty line, and selection outside errors.
    write_file(
        &config_path,
        r#"{ "format": { "indentWidth": 2, "useTabs": false, "alignAssignments": true, "spaceAroundOperators": true } }"#,
    );
    let range_uri = "file:///workspace/range.sv";
    let range_src = "module m;\n  assign x=a+1;\n  assign longer=b+2;\nendmodule\n";
    client.open(range_uri, "systemverilog", range_src);
    let resp = formatting_request(
        &mut client,
        range_uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 1, "character": 0 }, "end": { "line": 3, "character": 0 } })),
    );
    assert!(resp.get("error").is_none(), "{resp}");
    let edits = resp["result"].as_array().unwrap();
    assert_eq!(edits.len(), 1, "{resp}");
    assert_eq!(
        edits[0]["range"],
        json!({
            "start": { "line": 1, "character": 0 },
            "end": { "line": 2, "character": 20 }
        })
    );
    assert_eq!(
        edits[0]["newText"],
        "  assign x      = a + 1;\n  assign longer = b + 2;"
    );
    let applied = apply_edits(range_src, edits);
    assert!(applied.starts_with("module m;\n"));
    assert!(applied.ends_with("\nendmodule\n"));
    assert_eq!(format_text_extended(&applied, Dialect::SystemVerilog, ext(2, true, true, true)), None);

    // Empty cursor edits the selected line (single-line format).
    let req_src = "module m;\nassign x=a+1;\nendmodule\n";
    client.change(range_uri, 2, req_src);
    let resp = formatting_request(
        &mut client,
        range_uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 1, "character": 2 }, "end": { "line": 1, "character": 2 } })),
    );
    let edits = resp["result"].as_array().unwrap();
    assert_eq!(edits.len(), 1, "{resp}");
    assert_eq!(edits[0]["range"]["start"], json!({ "line": 1, "character": 0 }));
    assert_eq!(edits[0]["range"]["end"], json!({ "line": 1, "character": 13 }));
    assert_eq!(edits[0]["newText"], "  assign x = a + 1;");

    // Trailing empty line selection -> [].
    let resp = formatting_request(
        &mut client,
        range_uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 3, "character": 0 }, "end": { "line": 3, "character": 0 } })),
    );
    assert_eq!(resp["result"], json!([]));

    // CRLF exact content end excludes CRLF.
    let crlf_src = "module m;\r\nassign x=a+1;\r\nendmodule\r\n";
    client.change(range_uri, 3, crlf_src);
    let resp = formatting_request(
        &mut client,
        range_uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 1, "character": 0 }, "end": { "line": 1, "character": 13 } })),
    );
    let edits = resp["result"].as_array().unwrap();
    assert_eq!(edits.len(), 1, "{resp}");
    assert_eq!(edits[0]["range"]["end"], json!({ "line": 1, "character": 13 }));
    assert_eq!(edits[0]["newText"], "  assign x = a + 1;");

    // Unclosed comment outside the selected range aborts the whole document.
    let bad_src = "module m;\nassign x=a+1;\n/* unclosed\nendmodule\n";
    client.change(range_uri, 4, bad_src);
    let resp = formatting_request(
        &mut client,
        range_uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 1, "character": 0 }, "end": { "line": 1, "character": 13 } })),
    );
    assert_eq!(resp["result"], json!([]));

    // Direct API sanity.
    let direct = format_document_extended(
        "module m;\nwire a;\nendmodule\n",
        Dialect::Verilog,
        ext(2, false, false, false),
    );
    assert_eq!(direct.len(), 1);
    assert_eq!(direct[0].new_text, "module m;\n  wire a;\nendmodule\n");
    let direct_range = format_range_extended(
        "module m;\nwire a;\nendmodule\n",
        Dialect::Verilog,
        ext(2, false, false, false),
        lsp_types::Range::new(
            lsp_types::Position::new(1, 0),
            lsp_types::Position::new(1, 6),
        ),
    );
    assert_eq!(direct_range.len(), 1);
    assert_eq!(direct_range[0].new_text, "  wire a;");

    client.shutdown();
}

#[test]
fn test_range_formatting_full_document_contract() {
    let dir = TempDir::new("phase4-range-full");
    let config_path = dir.join("config.json");
    write_file(
        &config_path,
        r#"{ "format": { "indentWidth": 2, "useTabs": false, "spaceAroundOperators": true }, "features": { "semanticTokens": true, "completion": true, "formatting": true } }"#,
    );
    let mut client = LspClient::spawn(&config_path);
    client.initialize_with_params(json!({
        "processId": null,
        "rootUri": null,
        "capabilities": {},
        "initializationOptions": {}
    }));

    let uri = "file:///workspace/range_full.sv";
    let src = concat!(
        "module top(input logic a);\n",
        "  wire q,z,r;\n",
        "  assign q=- -a;\n",
        "  assign z=& &a;\n",
        "  assign r=~& a;\n",
        "  child #(.WIDTH(8)) u(.p(a));\n",
        "  initial obj.unknown(a);\n",
        "endmodule\n",
    );
    client.open(uri, "systemverilog", src);
    // Whole-line selection [2:0, 4:0) excludes line 4; outside bytes unchanged.
    let resp = formatting_request(
        &mut client,
        uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 2, "character": 0 }, "end": { "line": 4, "character": 0 } })),
    );
    assert!(resp.get("error").is_none(), "{resp}");
    let edits = resp["result"].as_array().unwrap();
    assert_eq!(edits.len(), 1, "{resp}");
    let applied = apply_edits(src, edits);
    let expected = concat!(
        "module top(input logic a);\n",
        "  wire q,z,r;\n",
        "  assign q = - -a;\n",
        "  assign z = & &a;\n",
        "  assign r=~& a;\n",
        "  child #(.WIDTH(8)) u(.p(a));\n",
        "  initial obj.unknown(a);\n",
        "endmodule\n",
    );
    assert_eq!(applied, expected);

    // Empty cursor on line 3 formats only that line.
    let resp = formatting_request(
        &mut client,
        uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 3, "character": 0 }, "end": { "line": 3, "character": 0 } })),
    );
    let edits = resp["result"].as_array().unwrap();
    assert_eq!(edits.len(), 1, "{resp}");
    let applied = apply_edits(src, edits);
    let expected = concat!(
        "module top(input logic a);\n",
        "  wire q,z,r;\n",
        "  assign q=- -a;\n",
        "  assign z = & &a;\n",
        "  assign r=~& a;\n",
        "  child #(.WIDTH(8)) u(.p(a));\n",
        "  initial obj.unknown(a);\n",
        "endmodule\n",
    );
    assert_eq!(applied, expected);

    // Trailing empty line after the final newline -> no edits, document intact.
    let resp = formatting_request(
        &mut client,
        uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 8, "character": 0 }, "end": { "line": 8, "character": 0 } })),
    );
    assert_eq!(resp["result"], json!([]));
    assert_eq!(apply_edits(src, resp["result"].as_array().unwrap()), src);

    // Last physical line without trailing newline: empty cursor edits that line.
    let last_uri = "file:///workspace/last_no_newline.sv";
    let last_src = "module top;\n  wire a;\n  assign q=- -a;\n  endmodule";
    client.open(last_uri, "systemverilog", last_src);
    let resp = formatting_request(
        &mut client,
        last_uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 3, "character": 0 }, "end": { "line": 3, "character": 0 } })),
    );
    let edits = resp["result"].as_array().unwrap();
    assert_eq!(edits.len(), 1, "{resp}");
    assert_eq!(
        apply_edits(last_src, edits),
        "module top;\n  wire a;\n  assign q=- -a;\nendmodule"
    );

    // CRLF whole-line selection [2:0, 4:0) preserves CRLF and outside lines.
    let crlf_uri = "file:///workspace/crlf_range.sv";
    let crlf_src =
        "module top;\r\n  wire a;\r\n  assign q=- -a;\r\n  assign z=& &a;\r\nendmodule\r\n";
    client.open(crlf_uri, "systemverilog", crlf_src);
    let resp = formatting_request(
        &mut client,
        crlf_uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 2, "character": 0 }, "end": { "line": 4, "character": 0 } })),
    );
    let edits = resp["result"].as_array().unwrap();
    assert_eq!(edits.len(), 1, "{resp}");
    assert_eq!(
        apply_edits(crlf_src, edits),
        "module top;\r\n  wire a;\r\n  assign q = - -a;\r\n  assign z = & &a;\r\nendmodule\r\n"
    );

    // Multi-line attribute positive: indentation may change, attribute bytes
    // (`foo=2+3,`) must stay verbatim and the following line is outside range.
    let attr_uri = "file:///workspace/attr_range.sv";
    let attr_src = concat!(
        "module top;\n",
        "(* keep=1,\n",
        "foo=2+3,\n",
        "bar=4 *) wire x;\n",
        "  assign y=a+1;\n",
        "endmodule\n",
    );
    client.open(attr_uri, "systemverilog", attr_src);
    let resp = formatting_request(
        &mut client,
        attr_uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 1, "character": 0 }, "end": { "line": 4, "character": 0 } })),
    );
    let edits = resp["result"].as_array().unwrap();
    assert_eq!(edits.len(), 1, "{resp}");
    assert_eq!(
        apply_edits(attr_src, edits),
        concat!(
            "module top;\n",
            "  (* keep=1,\n",
            "  foo=2+3,\n",
            "  bar=4 *) wire x;\n",
            "  assign y=a+1;\n",
            "endmodule\n",
        )
    );

    // Attribute already indented -> range returns [] (never rewrites `foo=2+3,`).
    let attr_neg_uri = "file:///workspace/attr_range_neg.sv";
    let attr_neg_src = concat!(
        "module top;\n",
        "  (* keep=1,\n",
        "  foo=2+3,\n",
        "  bar=4 *) wire x;\n",
        "endmodule\n",
    );
    client.open(attr_neg_uri, "systemverilog", attr_neg_src);
    let resp = formatting_request(
        &mut client,
        attr_neg_uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 1, "character": 0 }, "end": { "line": 4, "character": 0 } })),
    );
    assert_eq!(resp["result"], json!([]));
    assert_eq!(
        apply_edits(attr_neg_src, resp["result"].as_array().unwrap()),
        attr_neg_src
    );

    // SVA implication operators are never split in range formatting.
    let sva_uri = "file:///workspace/sva_range.sv";
    let sva_src = concat!(
        "module top;\n",
        "assert property (@(posedge a) a |-> b);\n",
        "assert property (@(posedge a) a |=> b);\n",
        "endmodule\n",
    );
    client.open(sva_uri, "systemverilog", sva_src);
    let resp = formatting_request(
        &mut client,
        sva_uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 1, "character": 0 }, "end": { "line": 3, "character": 0 } })),
    );
    let edits = resp["result"].as_array().unwrap();
    assert_eq!(edits.len(), 1, "{resp}");
    assert_eq!(
        apply_edits(sva_src, edits),
        concat!(
            "module top;\n",
            "  assert property (@(posedge a) a |-> b);\n",
            "  assert property (@(posedge a) a |=> b);\n",
            "endmodule\n",
        )
    );

    // Error outside the selected range still aborts the full document.
    let bad_uri = "file:///workspace/bad_outside_range.sv";
    let bad_src = "module top;\n  assign q=- -a;\n  /* unclosed\nendmodule\n";
    client.open(bad_uri, "systemverilog", bad_src);
    let resp = formatting_request(
        &mut client,
        bad_uri,
        "textDocument/rangeFormatting",
        Some(json!({ "start": { "line": 1, "character": 0 }, "end": { "line": 2, "character": 0 } })),
    );
    assert_eq!(resp["result"], json!([]));

    client.shutdown();
}

#[test]
fn test_http_config_and_preview_phase4_compatibility_and_gui_assets() {
    let dir = TempDir::new("phase4-http-config");
    let config_path = dir.join("config.json");
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;
    let host = format!("127.0.0.1:{port}");
    let token = get_token(port);

    let page = http(port, "GET", "/", &host, &[], &[]);
    assert_eq!(page.status, 200);
    let html = page.text();
    for id in [
        "align-ports",
        "align-assignments",
        "space-around-operators",
        "feature-semantic-tokens-enhanced",
    ] {
        assert!(html.contains(&format!("id=\"{id}\"")), "missing #{id}");
    }

    let initial = http(port, "GET", "/api/config", &host, &[], &[]);
    let cfg = initial.json()["config"].clone();
    assert_eq!(cfg["format"].as_object().unwrap().len(), 7);
    assert_eq!(cfg["features"].as_object().unwrap().len(), 7);
    for key in [
        "alignPorts",
        "alignAssignments",
        "spaceAroundOperators",
        "indentComments",
        "alignComments",
    ] {
        assert_eq!(cfg["format"][key], false);
    }
    assert_eq!(cfg["features"]["semanticTokensEnhanced"], false);

    // Legacy client payload omits all four new keys: accepted with false defaults.
    let legacy = json!({
        "format": { "indentWidth": 2, "useTabs": false },
        "features": { "semanticTokens": true, "completion": true, "formatting": true },
        "dialect": { "mode": "auto" }
    });
    let reply = put_config(port, &token, &legacy);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let body = reply.json();
    assert_eq!(body["config"]["format"].as_object().unwrap().len(), 7);
    assert_eq!(body["config"]["features"].as_object().unwrap().len(), 7);
    assert_eq!(body["config"]["format"]["alignPorts"], false);
    assert_eq!(body["config"]["features"]["semanticTokensEnhanced"], false);
    let disk: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    assert_eq!(disk["format"].as_object().unwrap().len(), 7);
    assert_eq!(disk["features"].as_object().unwrap().len(), 7);

    let mut enabled = legacy.clone();
    enabled["format"]["alignPorts"] = json!(true);
    enabled["format"]["alignAssignments"] = json!(true);
    enabled["format"]["spaceAroundOperators"] = json!(true);
    enabled["features"]["semanticTokensEnhanced"] = json!(true);
    let reply = post_config(port, &token, &enabled);
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.json()["config"]["format"]["alignPorts"], true);
    assert_eq!(reply.json()["config"]["format"]["alignAssignments"], true);
    assert_eq!(reply.json()["config"]["format"]["spaceAroundOperators"], true);
    assert_eq!(
        reply.json()["config"]["features"]["semanticTokensEnhanced"],
        true
    );
    let saved_bytes = fs::read(&config_path).unwrap();
    let disk: Value = serde_json::from_slice(&saved_bytes).unwrap();
    assert_eq!(disk["format"]["alignPorts"], true);
    assert_eq!(disk["features"]["semanticTokensEnhanced"], true);

    // Non-boolean new values and unknown keys are rejected without disk writes.
    for (path, value, field) in [
        ("format", json!("yes"), "format.alignPorts"),
        ("format", json!(1), "format.alignAssignments"),
        ("format", json!(null), "format.spaceAroundOperators"),
        ("features", json!("yes"), "features.semanticTokensEnhanced"),
    ] {
        let mut bad = enabled.clone();
        bad[path][field.split('.').nth(1).unwrap()] = value;
        for method in ["PUT", "POST"] {
            let reply = if method == "PUT" {
                put_config(port, &token, &bad)
            } else {
                post_config(port, &token, &bad)
            };
            assert_eq!(reply.status, 400, "{method} {field}: {}", reply.text());
            assert!(
                reply.json()["fields"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|f| f == field),
                "{method} {field}: {}",
                reply.text()
            );
            assert_eq!(fs::read(&config_path).unwrap(), saved_bytes);
        }
    }
    let mut unknown = enabled.clone();
    unknown["format"]["newUnknown"] = json!(true);
    let reply = put_config(port, &token, &unknown);
    assert_eq!(reply.status, 400);
    assert_eq!(fs::read(&config_path).unwrap(), saved_bytes);

    // Preview preserves legacy fields, accepts optional booleans, and never writes disk.
    let source = concat!(
        "module top(\n",
        "input logic a,\n",
        "input logic [3:0] long_port,\n",
        "output logic y\n",
        ");\n",
        "assign y=a+1;\n",
        "endmodule\n",
    );
    let base = json!({
        "code": source,
        "format": { "indentWidth": 2, "useTabs": false },
        "dialect": { "mode": "systemverilog" }
    });
    let legacy_preview = preview(port, &base);
    assert_eq!(legacy_preview.status, 200, "{}", legacy_preview.text());
    assert_eq!(legacy_preview.json()["status"], "formatted");

    let mut ports = base.clone();
    ports["format"]["alignPorts"] = json!(true);
    let p = preview(port, &ports);
    assert_eq!(p.status, 200, "{}", p.text());
    assert_ne!(p.json()["formatted"], legacy_preview.json()["formatted"]);
    assert!(p.json()["formatted"]
        .as_str()
        .unwrap()
        .contains("input logic [3:0] long_port"));

    let mut ops = base.clone();
    ops["format"]["spaceAroundOperators"] = json!(true);
    let p = preview(port, &ops);
    assert_eq!(p.status, 200, "{}", p.text());
    assert!(p.json()["formatted"].as_str().unwrap().contains("a + 1"));

    let mut bad_preview = base.clone();
    bad_preview["format"]["alignPorts"] = json!("yes");
    assert_eq!(preview(port, &bad_preview).status, 400);
    let mut unknown_preview = base.clone();
    unknown_preview["format"]["extra"] = json!(true);
    assert_eq!(preview(port, &unknown_preview).status, 400);
    assert_eq!(fs::read(&config_path).unwrap(), saved_bytes);
}
