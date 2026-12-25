mod common;

use serde_json::json;

use common::{
    config_value, get_token, put_config, reset_config, GuiProcess, LspClient, TempDir,
};

#[test]
fn test_gui_and_lsp_live_reload_features_and_dialect_switching() {
    let dir = TempDir::new("gui-lsp-live");
    let config_path = dir.join("config.json");
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;
    let token = get_token(port);

    let mut lsp = LspClient::spawn(&config_path);
    lsp.initialize(json!({
        "format": { "indentWidth": 4, "useTabs": false }
    }));

    let uri_v = "file:///workspace/top.v";
    let source = "module m;\nwire a;\nendmodule\n";
    lsp.open(uri_v, "verilog", source);

    // Baseline from initializationOptions indentWidth=4, ignoring request tabSize=2.
    assert_eq!(
        lsp.format_new_text(uri_v, 2, true).as_deref(),
        Some("module m;\n    wire a;\nendmodule\n")
    );

    // 1. Save indentWidth=2, useTabs=false through GUI -> next LSP request sees it.
    let cfg2 = config_value(2, false, true, true, true, "auto");
    let reply = put_config(port, &token, &cfg2);
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(
        lsp.format_new_text(uri_v, 4, true).as_deref(),
        Some("module m;\n  wire a;\nendmodule\n")
    );

    // 2. Same-length rewrite indentWidth 2 -> 6 must be visible immediately.
    let cfg6 = config_value(6, false, true, true, true, "auto");
    assert_eq!(
        serde_json::to_vec(&cfg2).unwrap().len(),
        serde_json::to_vec(&cfg6).unwrap().len(),
        "test requires same-length config rewrite"
    );
    assert_eq!(put_config(port, &token, &cfg6).status, 200);
    assert_eq!(
        lsp.format_new_text(uri_v, 4, true).as_deref(),
        Some("module m;\n      wire a;\nendmodule\n")
    );

    // 3. Switch useTabs=true independently -> tab indentation immediately.
    let cfg_tabs = config_value(6, true, true, true, true, "auto");
    assert_eq!(put_config(port, &token, &cfg_tabs).status, 200);
    assert_eq!(
        lsp.format_new_text(uri_v, 4, true).as_deref(),
        Some("module m;\n\twire a;\nendmodule\n")
    );

    // 4. Feature switches take effect per request and restore immediately.
    let baseline_tokens = lsp.semantic_tokens_data(uri_v);
    assert_eq!(baseline_tokens.len(), 3 * 5, "module/wire/endmodule");
    let baseline_completion = lsp.completion_labels(uri_v, 0, 2);
    assert!(
        baseline_completion.iter().any(|l| l == "module"),
        "labels: {baseline_completion:?}"
    );
    assert!(!lsp.formatting_edits(uri_v, 4, true).is_empty());

    // semanticTokens off
    let off = config_value(6, true, false, true, true, "auto");
    assert_eq!(put_config(port, &token, &off).status, 200);
    assert!(lsp.semantic_tokens_data(uri_v).is_empty());
    // Other features still work while semanticTokens is off.
    assert!(!lsp.completion_labels(uri_v, 0, 2).is_empty());
    assert!(!lsp.formatting_edits(uri_v, 4, true).is_empty());
    // semanticTokens restored
    assert_eq!(put_config(port, &token, &cfg_tabs).status, 200);
    assert_eq!(lsp.semantic_tokens_data(uri_v), baseline_tokens);

    // completion off
    let off = config_value(6, true, true, false, true, "auto");
    assert_eq!(put_config(port, &token, &off).status, 200);
    assert!(lsp.completion_labels(uri_v, 0, 2).is_empty());
    // Invalid position still returns InvalidParams even when completion is off?
    // (params parse first; feature-off short-circuit returns empty array for valid params)
    assert_eq!(lsp.semantic_tokens_data(uri_v), baseline_tokens);
    assert!(!lsp.formatting_edits(uri_v, 4, true).is_empty());
    // completion restored
    assert_eq!(put_config(port, &token, &cfg_tabs).status, 200);
    assert_eq!(lsp.completion_labels(uri_v, 0, 2), baseline_completion);

    // formatting off
    let off = config_value(6, true, true, true, false, "auto");
    assert_eq!(put_config(port, &token, &off).status, 200);
    assert!(lsp.formatting_edits(uri_v, 4, true).is_empty());
    assert_eq!(lsp.semantic_tokens_data(uri_v), baseline_tokens);
    assert_eq!(lsp.completion_labels(uri_v, 0, 2), baseline_completion);
    // formatting restored
    assert_eq!(put_config(port, &token, &cfg_tabs).status, 200);
    assert!(!lsp.formatting_edits(uri_v, 4, true).is_empty());

    // 5. Dialect switching for an already-open document without reopening/restarting.
    let uri_sv = "file:///workspace/logic_doc.sv";
    let sv_source = "module m;\nlogic x;\nendmodule\n";
    lsp.open(uri_sv, "systemverilog", sv_source);

    // auto mode -> SystemVerilog: module, logic, endmodule; completion sees logic.
    let auto_tokens = lsp.semantic_tokens_data(uri_sv);
    assert_eq!(auto_tokens.len(), 3 * 5, "auto SV tokens");
    let auto_completion = lsp.completion_labels(uri_sv, 1, 3);
    assert!(
        auto_completion.iter().any(|l| l == "logic"),
        "auto completion: {auto_completion:?}"
    );

    // Force verilog via GUI; same document stays open untouched.
    let cfg_verilog = config_value(2, false, true, true, true, "verilog");
    assert_eq!(put_config(port, &token, &cfg_verilog).status, 200);
    let verilog_tokens = lsp.semantic_tokens_data(uri_sv);
    assert_eq!(
        verilog_tokens.len(),
        2 * 5,
        "forced Verilog: module + endmodule only, logic excluded"
    );
    assert!(
        lsp.completion_labels(uri_sv, 1, 3).is_empty(),
        "logic must not complete under forced Verilog"
    );
    // Formatting also still works on the open document.
    assert_eq!(
        lsp.format_new_text(uri_sv, 4, true).as_deref(),
        Some("module m;\n  logic x;\nendmodule\n")
    );

    // Switch back to auto; logic recognition recovers without reopen/restart.
    let cfg_auto = config_value(2, false, true, true, true, "auto");
    assert_eq!(put_config(port, &token, &cfg_auto).status, 200);
    let recovered_tokens = lsp.semantic_tokens_data(uri_sv);
    assert_eq!(recovered_tokens.len(), 3 * 5);
    assert!(lsp
        .completion_labels(uri_sv, 1, 3)
        .iter()
        .any(|l| l == "logic"));

    // Force systemverilog explicitly on a Verilog-tagged doc: logic becomes keyword.
    let uri_v2 = "file:///workspace/tagged_v.v";
    lsp.open(uri_v2, "verilog", sv_source);
    assert_eq!(lsp.semantic_tokens_data(uri_v2).len(), 2 * 5);
    let cfg_sv = config_value(2, false, true, true, true, "systemverilog");
    assert_eq!(put_config(port, &token, &cfg_sv).status, 200);
    assert_eq!(lsp.semantic_tokens_data(uri_v2).len(), 3 * 5);
    assert!(lsp
        .completion_labels(uri_v2, 1, 3)
        .iter()
        .any(|l| l == "logic"));

    // 6. GUI reset removes the persisted file -> editor/initializationOptions
    // priority is restored (indentWidth 4 from init beats request tabSize 2).
    assert_eq!(put_config(port, &token, &cfg_auto).status, 200);
    assert_eq!(
        lsp.format_new_text(uri_v, 4, true).as_deref(),
        Some("module m;\n  wire a;\nendmodule\n")
    );
    let reset = reset_config(port, &token);
    assert_eq!(reset.status, 200, "{}", reset.text());
    assert_eq!(reset.json()["persisted"], false);
    assert!(!config_path.exists());
    assert_eq!(
        lsp.format_new_text(uri_v, 2, true).as_deref(),
        Some("module m;\n    wire a;\nendmodule\n")
    );
    // After reset semantic tokens still work in auto (SV doc keeps logic).
    assert_eq!(lsp.semantic_tokens_data(uri_sv).len(), 3 * 5);

    // Verify the open document's text was never changed by dialect switching.
    assert_eq!(lsp.semantic_tokens_data(uri_sv).len(), 3 * 5);

    // Clean LSP shutdown (optional; Drop also kills).
    lsp.shutdown();
}
