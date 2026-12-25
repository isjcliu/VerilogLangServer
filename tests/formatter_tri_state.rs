use verilog_lang_server::config::FormatConfig;
use verilog_lang_server::dialect::Dialect;
use verilog_lang_server::formatter::{
    format_document, format_text, format_text_detailed, FormatResult, FormatStatus,
};

#[test]
fn test_format_text_detailed_tri_state_semantics() {
    let cfg2 = FormatConfig {
        indent_width: 2,
        use_tabs: false,
    };
    let source = "module m;\nwire a;\nendmodule\n";
    let expected = "module m;\n  wire a;\nendmodule\n";

    // formatted: changed=true, aborted=false
    let formatted = format_text_detailed(source, Dialect::Verilog, cfg2);
    assert_eq!(formatted.status, FormatStatus::Formatted);
    assert_eq!(formatted.status_str(), "formatted");
    assert!(formatted.changed);
    assert!(!formatted.aborted);
    assert_eq!(formatted.formatted, expected);
    assert_eq!(
        format_text(source, Dialect::Verilog, cfg2),
        Some(expected.to_string())
    );

    // unchanged: already formatted and empty input -> changed=false, aborted=false
    let unchanged = format_text_detailed(expected, Dialect::Verilog, cfg2);
    assert_eq!(unchanged.status, FormatStatus::Unchanged);
    assert_eq!(unchanged.status_str(), "unchanged");
    assert!(!unchanged.changed);
    assert!(!unchanged.aborted);
    assert_eq!(unchanged.formatted, expected);
    assert_eq!(format_text(expected, Dialect::Verilog, cfg2), None);

    let empty = format_text_detailed("", Dialect::SystemVerilog, cfg2);
    assert_eq!(empty.status, FormatStatus::Unchanged);
    assert!(!empty.changed && !empty.aborted);
    assert_eq!(empty.formatted, "");
    assert_eq!(format_text("", Dialect::SystemVerilog, cfg2), None);

    // aborted: changed=false, aborted=true, original text preserved
    let aborted_cases = [
        "module m;\nbegin\nendmodule\n",            // mismatched block
        "module m;\nwire a;\n",                     // unclosed block at EOF
        "module m;\n`ifdef FOO\nwire a;\n`endif\nendmodule\n", // conditional directive
        "module m;\n/* unclosed\nendmodule\n",      // unclosed block comment
        "module m;\nwire a = \"unclosed;\nendmodule\n", // unclosed string
        "endmodule\nmodule m;\n",                   // leading closer underflow
    ];
    for src in aborted_cases {
        let result = format_text_detailed(src, Dialect::Verilog, cfg2);
        assert_eq!(result.status, FormatStatus::Aborted, "src: {src:?}");
        assert_eq!(result.status_str(), "aborted");
        assert!(!result.changed, "src: {src:?}");
        assert!(result.aborted, "src: {src:?}");
        assert_eq!(result.formatted, src, "src: {src:?}");
        assert_eq!(format_text(src, Dialect::Verilog, cfg2), None);
        // format_document stays consistent: no edits on abort.
        assert!(format_document(src, Dialect::Verilog, cfg2).is_empty());
    }

    // Tabs tri-state: formatted output uses one tab per indent level.
    let tabs_cfg = FormatConfig {
        indent_width: 4,
        use_tabs: true,
    };
    let tabbed = format_text_detailed(source, Dialect::SystemVerilog, tabs_cfg);
    assert_eq!(tabbed.status, FormatStatus::Formatted);
    assert!(tabbed.changed && !tabbed.aborted);
    assert_eq!(tabbed.formatted, "module m;\n\twire a;\nendmodule\n");
    let tab_unchanged = format_text_detailed(&tabbed.formatted, Dialect::SystemVerilog, tabs_cfg);
    assert_eq!(tab_unchanged.status, FormatStatus::Unchanged);
    assert!(!tab_unchanged.changed && !tab_unchanged.aborted);

    // Existing format_document signature/behavior unchanged.
    let result: FormatResult = format_text_detailed(source, Dialect::Verilog, cfg2);
    assert_eq!(result.status, FormatStatus::Formatted);
    let edits = format_document(source, Dialect::Verilog, cfg2);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].new_text, expected);
    assert!(format_document(expected, Dialect::Verilog, cfg2).is_empty());
}
