mod common;

use std::fs;
use std::path::Path;

use lsp_types::FormattingOptions;
use serde_json::{json, Value};

use verilog_lang_server::config::{
    atomic_write_bytes, config_response_json, default_config_path, load_config_report,
    load_persisted_config, parse_valid_indent_width, reset_config_file, resolve_config_path,
    save_config_atomic, AppConfig, ConfigValidationError, DialectMode, FormatConfig,
    InitFormatOptions, PersistedConfig, PersistedFeatures, PersistedFormat, WorkspaceSettings,
    CONFIG_ENV_VAR, DEFAULT_INDENT_WIDTH, MAX_INDENT_WIDTH, MAX_WORKSPACE_INCLUDE_PATHS,
    MIN_INDENT_WIDTH,
};
use verilog_lang_server::dialect::Dialect;

use common::{default_config, TempDir};

fn write_text(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn req(tab_size: u32, insert_spaces: bool) -> FormattingOptions {
    FormattingOptions {
        tab_size,
        insert_spaces,
        ..Default::default()
    }
}

#[test]
fn test_persisted_format_two_layer_priority_and_fallbacks() {
    let dir = TempDir::new("config-priority");
    let path = dir.join("config.json");

    // Missing file: persisted false, no warning, defaults, overrides nothing.
    let missing = load_config_report(&path);
    assert!(!missing.persisted);
    assert!(missing.warning.is_none());
    assert_eq!(missing.effective, AppConfig::default());
    let baseline = FormatConfig {
        indent_width: 2,
        use_tabs: true,
    };
    assert_eq!(missing.persisted_config.apply_to_format(baseline), baseline);

    // Baseline with invalid non-null initializationOptions: R1 rule falls back
    // to built-in default 4 / false, NOT to the request's values (2 / tabs).
    let init_invalid = InitFormatOptions::from_init_options(Some(&json!({
        "format": { "indentWidth": 0, "useTabs": "yes" }
    })));
    let baseline = init_invalid.resolve(&req(2, false));
    assert_eq!(
        baseline,
        FormatConfig {
            indent_width: 4,
            use_tabs: false
        }
    );
    assert_eq!(baseline.indent_width, DEFAULT_INDENT_WIDTH);

    // Persisted valid fields override the baseline per field, including
    // overriding a baseline that came from invalid initializationOptions.
    write_text(&path, r#"{ "format": { "indentWidth": 8, "useTabs": true } }"#);
    let report = load_config_report(&path);
    assert!(report.persisted);
    assert!(report.warning.is_none(), "warning: {:?}", report.warning);
    let effective = report.persisted_config.apply_to_format(baseline);
    assert_eq!(
        effective,
        FormatConfig {
            indent_width: 8,
            use_tabs: true
        }
    );
    assert_eq!(report.effective.format.indent_width, 8);
    assert_eq!(report.effective.format.use_tabs, true);

    // Persisted invalid fields are ignored; invalid initializationOptions stays
    // at built-in default 4/false instead of falling through to request 2/tabs.
    write_text(
        &path,
        r#"{ "format": { "indentWidth": 9, "useTabs": null } }"#,
    );
    let report = load_config_report(&path);
    assert!(report.persisted);
    assert!(report.warning.is_some());
    assert_eq!(report.persisted_config.format.indent_width, None);
    assert_eq!(report.persisted_config.format.use_tabs, None);
    assert_eq!(report.persisted_config.apply_to_format(baseline), baseline);

    // Valid initializationOptions indentWidth 3, unset useTabs -> baseline uses
    // request tab behavior; persisted only sets indentWidth, leaving useTabs.
    let init_valid = InitFormatOptions::from_init_options(Some(&json!({
        "format": { "indentWidth": 3 }
    })));
    let base2 = init_valid.resolve(&req(2, false));
    assert_eq!(
        base2,
        FormatConfig {
            indent_width: 3,
            use_tabs: true
        }
    );
    write_text(&path, r#"{ "format": { "indentWidth": 7 } }"#);
    let report = load_config_report(&path);
    assert!(report.warning.is_none());
    assert_eq!(
        report.persisted_config.apply_to_format(base2),
        FormatConfig {
            indent_width: 7,
            use_tabs: true
        }
    );

    // Only useTabs persisted -> indentWidth comes from baseline/request.
    write_text(&path, r#"{ "format": { "useTabs": false } }"#);
    let report = load_config_report(&path);
    let unset = InitFormatOptions::from_init_options(None);
    let base3 = unset.resolve(&req(2, false));
    assert_eq!(
        report.persisted_config.apply_to_format(base3),
        FormatConfig {
            indent_width: 2,
            use_tabs: false
        }
    );

    // Reset removes the file and falls back to baseline/editor priority.
    assert!(reset_config_file(&path).unwrap());
    assert!(!reset_config_file(&path).unwrap());
    let after = load_config_report(&path);
    assert!(!after.persisted);
    assert_eq!(after.effective, AppConfig::default());
    assert_eq!(after.persisted_config.apply_to_format(base2), base2);
}

#[test]
fn test_indent_width_boundaries_and_types() {
    assert_eq!(MIN_INDENT_WIDTH, 1);
    assert_eq!(MAX_INDENT_WIDTH, 8);
    assert_eq!(parse_valid_indent_width(&json!(1)), Some(1));
    assert_eq!(parse_valid_indent_width(&json!(8)), Some(8));
    for bad in [
        json!(0),
        json!(9),
        json!(-1),
        json!(4.5),
        json!(4.0),
        json!("4"),
        json!(null),
        json!(true),
        json!([]),
        json!({}),
    ] {
        assert_eq!(parse_valid_indent_width(&bad), None, "value {bad}");
    }

    let dir = TempDir::new("config-boundaries");
    let path = dir.join("config.json");
    // 1 is legal and overrides.
    write_text(&path, r#"{ "format": { "indentWidth": 1, "useTabs": false } }"#);
    let report = load_config_report(&path);
    assert!(report.warning.is_none());
    assert_eq!(report.effective.format.indent_width, 1);
    // 8 is legal and overrides (same JSON length rewrite included).
    write_text(&path, r#"{ "format": { "indentWidth": 8, "useTabs": false } }"#);
    let report = load_config_report(&path);
    assert!(report.warning.is_none());
    assert_eq!(report.effective.format.indent_width, 8);
    // 0, 9, negative, float, string, null are all invalid for indentWidth.
    for bad in ["0", "9", "-1", "4.5", "\"4\"", "null", "true"] {
        let content = format!(r#"{{ "format": {{ "indentWidth": {bad}, "useTabs": true }} }}"#);
        write_text(&path, &content);
        let report = load_config_report(&path);
        assert!(report.persisted);
        assert!(report.warning.is_some(), "expected warning for {bad}");
        assert_eq!(report.effective.format.indent_width, 4, "value {bad}");
        // Valid sibling field still takes effect.
        assert!(report.effective.format.use_tabs);
    }
}

#[test]
fn test_tolerant_partial_invalid_corrupt_and_unknown_fields() {
    let dir = TempDir::new("config-tolerant");
    let path = dir.join("config.json");

    // Partial invalid: valid siblings take effect, invalid ones warn and fall back.
    write_text(
        &path,
        r#"{
            "format": { "indentWidth": 9, "useTabs": true },
            "features": { "semanticTokens": "nope", "completion": false },
            "dialect": { "mode": "bogus" },
            "unknownRoot": 123
        }"#,
    );
    let report = load_config_report(&path);
    assert!(report.persisted);
    let warning = report.warning.expect("warning expected");
    assert!(warning.contains("format.indentWidth"), "warning: {warning}");
    assert!(warning.contains("features.semanticTokens"));
    assert!(warning.contains("dialect.mode"));
    assert_eq!(report.effective.format.indent_width, 4);
    assert!(report.effective.format.use_tabs);
    assert!(report.effective.features.semantic_tokens);
    assert!(!report.effective.features.completion);
    assert!(report.effective.features.formatting);
    assert_eq!(report.effective.dialect_mode, DialectMode::Auto);

    // All features and valid dialect modes are parsed.
    write_text(
        &path,
        r#"{
            "format": { "indentWidth": 2, "useTabs": false },
            "features": { "semanticTokens": false, "completion": false, "formatting": false },
            "dialect": { "mode": "systemverilog" }
        }"#,
    );
    let report = load_config_report(&path);
    assert!(report.warning.is_none(), "{:?}", report.warning);
    let p = report.persisted_config;
    assert!(!p.semantic_tokens_enabled());
    assert!(!p.completion_enabled());
    assert!(!p.formatting_enabled());
    // Legacy file without features.diagnostics defaults to enabled silently.
    assert_eq!(p.features.diagnostics, None);
    assert!(p.diagnostics_enabled());
    assert!(report.effective.features.diagnostics);
    assert_eq!(
        p.effective_dialect(Dialect::Verilog),
        Dialect::SystemVerilog
    );

    // All dialect modes.
    for (raw, expected) in [
        ("auto", DialectMode::Auto),
        ("verilog", DialectMode::Verilog),
        ("systemverilog", DialectMode::SystemVerilog),
    ] {
        write_text(&path, &format!(r#"{{ "dialect": {{ "mode": "{raw}" }} }}"#));
        let report = load_config_report(&path);
        assert!(report.warning.is_none());
        assert_eq!(report.effective.dialect_mode, expected);
    }
    // Mode is exact/case-sensitive.
    write_text(&path, r#"{ "dialect": { "mode": "Verilog" } }"#);
    let report = load_config_report(&path);
    assert!(report.warning.is_some());
    assert_eq!(report.effective.dialect_mode, DialectMode::Auto);

    // Unknown fields are ignored on read without discarding valid fields.
    write_text(
        &path,
        r#"{ "format": { "indentWidth": 5, "extra": 1 }, "something": true }"#,
    );
    let report = load_config_report(&path);
    assert!(report.persisted);
    assert!(report.warning.is_none(), "{:?}", report.warning);
    assert_eq!(report.effective.format.indent_width, 5);

    // Corrupt JSON does not crash and falls back to defaults with warning.
    write_text(&path, "{ not valid json !!!");
    let report = load_config_report(&path);
    assert!(report.persisted);
    assert!(report.warning.is_some());
    assert_eq!(report.effective, AppConfig::default());

    // Non-object root and empty file.
    for content in ["[]", "\"text\"", "42", "null", ""] {
        write_text(&path, content);
        let report = load_config_report(&path);
        assert!(report.persisted);
        assert!(report.warning.is_some(), "content {content:?}");
        assert_eq!(report.effective, AppConfig::default());
    }

    // Invalid non-object sections are individually warned.
    write_text(&path, r#"{ "format": 5, "features": [], "dialect": "auto" }"#);
    let report = load_config_report(&path);
    let warning = report.warning.expect("warning");
    assert!(warning.contains("format"));
    assert!(warning.contains("features"));
    assert!(warning.contains("dialect"));
    assert_eq!(report.effective, AppConfig::default());

    // Non-UTF8 bytes.
    fs::write(&path, [0xffu8, 0xfe, 0xfd]).unwrap();
    let report = load_config_report(&path);
    assert!(report.persisted);
    assert!(report.warning.is_some());

    // Reading never creates a file.
    let absent = dir.join("absent.json");
    let report = load_config_report(&absent);
    assert!(!report.persisted);
    assert!(!absent.exists());
}

#[test]
fn test_strict_write_validation() {
    let valid = default_config();
    let parsed = AppConfig::parse_strict_json(serde_json::to_string(&valid).unwrap().as_bytes())
        .expect("valid config");
    assert_eq!(parsed.to_json_value(), valid);
    assert_eq!(parsed, AppConfig::default());

    // Boundary values 1 and 8 accepted.
    for width in [1u32, 8] {
        let v = common::config_value(width, true, false, false, false, "verilog");
        let cfg = AppConfig::parse_strict_json(serde_json::to_string(&v).unwrap().as_bytes())
            .expect("boundary config");
        assert_eq!(cfg.format.indent_width, width);
        assert!(cfg.format.use_tabs);
        assert!(!cfg.features.semantic_tokens);
        assert!(!cfg.features.completion);
        assert!(!cfg.features.formatting);
        assert_eq!(cfg.dialect_mode, DialectMode::Verilog);
    }

    let err = |value: Value| -> ConfigValidationError {
        AppConfig::parse_strict_value(&value).expect_err("expected validation failure")
    };

    // Missing root fields.
    for missing in ["format", "features", "dialect"] {
        let mut v = default_config();
        v.as_object_mut().unwrap().remove(missing);
        let e = err(v);
        assert!(e.fields.iter().any(|f| f == missing), "fields: {:?}", e.fields);
        assert!(!e.error.is_empty());
    }

    // Unknown root field.
    let mut v = default_config();
    v.as_object_mut().unwrap().insert("extra".into(), json!(1));
    let e = err(v);
    assert!(e.fields.iter().any(|f| f == "extra"), "fields: {:?}", e.fields);

    // Missing nested fields.
    for (section, field, path) in [
        ("format", "indentWidth", "format.indentWidth"),
        ("format", "useTabs", "format.useTabs"),
        ("features", "semanticTokens", "features.semanticTokens"),
        ("features", "completion", "features.completion"),
        ("features", "formatting", "features.formatting"),
        ("dialect", "mode", "dialect.mode"),
    ] {
        let mut v = default_config();
        v[section].as_object_mut().unwrap().remove(field);
        let e = err(v);
        assert!(e.fields.iter().any(|f| f == path), "missing {path}: {:?}", e.fields);
    }

    // Unknown nested fields.
    for (section, key, path) in [
        ("format", "extra", "format.extra"),
        ("features", "extra", "features.extra"),
        ("dialect", "extra", "dialect.extra"),
    ] {
        let mut v = default_config();
        v[section].as_object_mut().unwrap().insert(key.into(), json!(true));
        let e = err(v);
        assert!(e.fields.iter().any(|f| f == path), "unknown {path}: {:?}", e.fields);
    }

    // Invalid indentWidth values.
    for bad in [
        json!(0),
        json!(9),
        json!(-1),
        json!(4.5),
        json!("4"),
        json!(null),
        json!(true),
    ] {
        let mut v = default_config();
        v["format"]["indentWidth"] = bad.clone();
        let e = err(v);
        assert!(
            e.fields.iter().any(|f| f == "format.indentWidth"),
            "bad {bad}: {:?}",
            e.fields
        );
    }

    // Invalid boolean fields.
    for bad in [json!("true"), json!(1), json!(null)] {
        let mut v = default_config();
        v["format"]["useTabs"] = bad.clone();
        assert!(err(v).fields.contains(&"format.useTabs".to_string()));
        let mut v = default_config();
        v["features"]["semanticTokens"] = bad.clone();
        assert!(err(v).fields.contains(&"features.semanticTokens".to_string()));
        let mut v = default_config();
        v["features"]["completion"] = bad.clone();
        assert!(err(v).fields.contains(&"features.completion".to_string()));
        let mut v = default_config();
        v["features"]["formatting"] = bad.clone();
        assert!(err(v).fields.contains(&"features.formatting".to_string()));
    }

    // Invalid dialect modes.
    for bad in [
        json!(""),
        json!("Verilog"),
        json!("sv"),
        json!("auto "),
        json!(1),
        json!(null),
    ] {
        let mut v = default_config();
        v["dialect"]["mode"] = bad.clone();
        let e = err(v);
        assert!(
            e.fields.contains(&"dialect.mode".to_string()),
            "bad {bad}: {:?}",
            e.fields
        );
    }

    // Wrong section types.
    for section in ["format", "features", "dialect"] {
        let mut v = default_config();
        v[section] = json!([]);
        let e = err(v);
        assert!(e.fields.iter().any(|f| f == section), "{:?}", e.fields);
    }

    // Non-object root and malformed JSON.
    let e = AppConfig::parse_strict_value(&json!([1, 2, 3])).unwrap_err();
    assert!(!e.fields.is_empty());
    let e = AppConfig::parse_strict_json(b"{broken").unwrap_err();
    assert!(!e.error.is_empty());
    assert!(e.fields.is_empty());
}

#[test]
fn test_atomic_write_auto_creates_parents_replaces_and_is_immediately_visible() {
    let dir = TempDir::new("atomic-write");
    let path = dir.join("nested").join("deeper").join("config.json");
    let parent = path.parent().unwrap().to_path_buf();

    let cfg2 = AppConfig {
        format: verilog_lang_server::config::FormatSettings {
            indent_width: 2,
            use_tabs: false,
            align_ports: false,
            align_assignments: false,
            space_around_operators: false,
            indent_comments: false,
            align_comments: false,
        },
        ..AppConfig::default()
    };
    save_config_atomic(&path, &cfg2).unwrap();
    assert!(path.exists());
    let entries: Vec<_> = fs::read_dir(&parent)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries.len(), 1, "unexpected leftover temp files: {entries:?}");
    assert_eq!(entries[0], "config.json");

    // Stored file is strict-valid and round-trips.
    let on_disk = fs::read(&path).unwrap();
    let parsed = AppConfig::parse_strict_json(&on_disk).unwrap();
    assert_eq!(parsed, cfg2);
    assert_eq!(load_config_report(&path).effective, cfg2);
    assert!(load_config_report(&path).warning.is_none());

    // Overwrite through atomic replace; temp files leave no residue.
    let cfg6 = AppConfig {
        format: verilog_lang_server::config::FormatSettings {
            indent_width: 6,
            use_tabs: true,
            align_ports: false,
            align_assignments: false,
            space_around_operators: false,
            indent_comments: false,
            align_comments: false,
        },
        ..cfg2.clone()
    };
    save_config_atomic(&path, &cfg6).unwrap();
    assert_eq!(load_config_report(&path).effective, cfg6);
    let entries: Vec<_> = fs::read_dir(&parent)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries.len(), 1, "unexpected leftover temp files: {entries:?}");

    // Same-length rapid rewrite (indentWidth 2 -> 6) is visible immediately.
    save_config_atomic(&path, &cfg2).unwrap();
    assert_eq!(load_config_report(&path).effective.format.indent_width, 2);
    let cfg6_same_len = AppConfig {
        format: verilog_lang_server::config::FormatSettings {
            indent_width: 6,
            use_tabs: false,
            align_ports: false,
            align_assignments: false,
            space_around_operators: false,
            indent_comments: false,
            align_comments: false,
        },
        ..cfg2.clone()
    };
    save_config_atomic(&path, &cfg6_same_len).unwrap();
    assert_eq!(load_config_report(&path).effective.format.indent_width, 6);
    assert_eq!(
        load_persisted_config(&path).format.indent_width,
        Some(6)
    );

    // Overwrite a corrupted hand-written file.
    fs::write(&path, "{ corrupt").unwrap();
    save_config_atomic(&path, &cfg6_same_len).unwrap();
    assert_eq!(load_config_report(&path).effective.format.indent_width, 6);
    assert!(load_config_report(&path).warning.is_none());

    // Atomic byte write helper also replaces and cleans up temp files.
    atomic_write_bytes(&path, br#"{ "format": { "indentWidth": 1 } }"#).unwrap();
    assert_eq!(load_config_report(&path).effective.format.indent_width, 1);
    let entries: Vec<_> = fs::read_dir(&parent)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries.len(), 1, "unexpected leftover temp files: {entries:?}");

    // Config response JSON shape.
    let report = load_config_report(&path);
    let response = report.to_response_json();
    assert_eq!(response["persisted"], true);
    assert!(response["warning"].is_null());
    assert!(response["configPath"].as_str().unwrap().ends_with("config.json"));
    assert_eq!(response["config"]["format"]["indentWidth"], 1);
    let custom = config_response_json(Path::new("C:/x.json"), false, &AppConfig::default(), Some("warn"));
    assert_eq!(custom["persisted"], false);
    assert_eq!(custom["warning"], "warn");
}

fn temp_files_in(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".tmp-"))
        .collect()
}

#[test]
fn test_atomic_replace_failure_preserves_existing_file_bytes() {
    let dir = TempDir::new("atomic-fail");
    let path = dir.join("config.json");
    let old_cfg = AppConfig {
        format: verilog_lang_server::config::FormatSettings {
            indent_width: 2,
            use_tabs: false,
            align_ports: false,
            align_assignments: false,
            space_around_operators: false,
            indent_comments: false,
            align_comments: false,
        },
        ..AppConfig::default()
    };
    save_config_atomic(&path, &old_cfg).unwrap();
    let old_bytes = fs::read(&path).unwrap();

    let new_cfg = AppConfig {
        format: verilog_lang_server::config::FormatSettings {
            indent_width: 8,
            use_tabs: true,
            align_ports: false,
            align_assignments: false,
            space_around_operators: false,
            indent_comments: false,
            align_comments: false,
        },
        ..AppConfig::default()
    };

    #[cfg(windows)]
    {
        // Read-only destination makes MoveFileExW fail; old bytes must survive.
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&path, perms).unwrap();

        let err = save_config_atomic(&path, &new_cfg).expect_err("read-only replace must fail");
        assert!(!err.is_empty());
        assert_eq!(fs::read(&path).unwrap(), old_bytes);
        assert!(
            temp_files_in(&dir.path).is_empty(),
            "temp files leaked: {:?}",
            temp_files_in(&dir.path)
        );

        // Restore writable so TempDir cleanup and subsequent writes succeed.
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(false);
        fs::set_permissions(&path, perms).unwrap();
    }

    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let old_dir_perms = fs::metadata(&dir.path).unwrap().permissions();
        let mut readonly = old_dir_perms.clone();
        readonly.set_mode(0o555);
        fs::set_permissions(&dir.path, readonly).unwrap();

        let err = save_config_atomic(&path, &new_cfg).expect_err("read-only dir must fail");
        assert!(!err.is_empty());
        assert_eq!(fs::read(&path).unwrap(), old_bytes);

        fs::set_permissions(&dir.path, old_dir_perms).unwrap();
        assert!(
            temp_files_in(&dir.path).is_empty(),
            "temp files leaked: {:?}",
            temp_files_in(&dir.path)
        );
    }

    // Destination path is an existing directory (path conflict): replace fails
    // and the directory content is preserved.
    let conflict = dir.join("conflict-dir");
    fs::create_dir_all(&conflict).unwrap();
    fs::write(conflict.join("keep.txt"), b"keep").unwrap();
    let err = save_config_atomic(&conflict, &new_cfg).expect_err("directory destination must fail");
    assert!(!err.is_empty());
    assert_eq!(fs::read(conflict.join("keep.txt")).unwrap(), b"keep");
    assert!(temp_files_in(&dir.path).is_empty());

    // Ordinary save still works after failures.
    save_config_atomic(&path, &new_cfg).unwrap();
    assert_eq!(load_config_report(&path).effective, new_cfg);
}

#[test]
fn test_diagnostics_feature_config_compatibility() {
    let dir = TempDir::new("config-diagnostics-compat");
    let path = dir.join("config.json");

    // Canonical config output always includes all six feature switches and workspace.
    let canonical = AppConfig::default().to_json_value();
    assert_eq!(
        canonical["features"],
        json!({
            "semanticTokens": true,
            "semanticTokensEnhanced": false,
            "completion": true,
            "formatting": true,
            "diagnostics": true,
            "navigation": true,
            "refactor": true
        })
    );
    assert_eq!(
        canonical["workspace"],
        json!({
            "includePaths": [],
            "filelist": ""
        })
    );

    // Legacy file lacking features.diagnostics: defaults to true with NO warning.
    write_text(
        &path,
        r#"{
            "format": { "indentWidth": 2, "useTabs": false },
            "features": { "semanticTokens": false, "completion": false, "formatting": false },
            "dialect": { "mode": "verilog" }
        }"#,
    );
    let report = load_config_report(&path);
    assert!(report.persisted);
    assert!(report.warning.is_none(), "legacy missing key must not warn: {:?}", report.warning);
    assert_eq!(report.persisted_config.features.diagnostics, None);
    assert!(report.persisted_config.diagnostics_enabled());
    assert!(report.effective.features.diagnostics);
    assert!(!report.effective.features.semantic_tokens);
    assert!(!report.effective.features.completion);
    assert!(!report.effective.features.formatting);

    // Explicit valid diagnostics=false is honored with no warning.
    write_text(
        &path,
        r#"{ "features": { "semanticTokens": true, "completion": true, "formatting": true, "diagnostics": false } }"#,
    );
    let report = load_config_report(&path);
    assert!(report.warning.is_none(), "{:?}", report.warning);
    assert_eq!(report.persisted_config.features.diagnostics, Some(false));
    assert!(!report.persisted_config.diagnostics_enabled());
    assert!(!report.effective.features.diagnostics);

    // Present-but-invalid diagnostics warns and falls back to true.
    for bad in ["\"yes\"", "1", "null", "[]"] {
        let content = format!(
            r#"{{ "features": {{ "semanticTokens": false, "completion": true, "formatting": true, "diagnostics": {bad} }} }}"#
        );
        write_text(&path, &content);
        let report = load_config_report(&path);
        let warning = report.warning.expect("warning expected");
        assert!(
            warning.contains("features.diagnostics"),
            "warning: {warning}"
        );
        assert_eq!(report.persisted_config.features.diagnostics, None);
        assert!(report.effective.features.diagnostics);
        assert!(!report.effective.features.semantic_tokens);
    }

    // Strict parse: legacy three-switch payload defaults diagnostics to true.
    let legacy = json!({
        "format": { "indentWidth": 4, "useTabs": false },
        "features": { "semanticTokens": true, "completion": true, "formatting": true },
        "dialect": { "mode": "auto" }
    });
    let parsed = AppConfig::parse_strict_value(&legacy).expect("legacy payload is accepted");
    assert!(parsed.features.diagnostics);
    assert_eq!(parsed.to_json_value()["features"]["diagnostics"], true);

    // Explicit diagnostics values are accepted when boolean.
    for value in [true, false] {
        let mut payload = legacy.clone();
        payload["features"]["diagnostics"] = json!(value);
        let parsed = AppConfig::parse_strict_value(&payload).expect("explicit diagnostics");
        assert_eq!(parsed.features.diagnostics, value);
    }

    // Non-boolean diagnostics is rejected with features.diagnostics in fields.
    for bad in [json!("false"), json!(0), json!(null), json!([])] {
        let mut payload = legacy.clone();
        payload["features"]["diagnostics"] = bad.clone();
        let err = AppConfig::parse_strict_value(&payload).expect_err("invalid diagnostics");
        assert!(
            err.fields.contains(&"features.diagnostics".to_string()),
            "bad {bad}: {:?}",
            err.fields
        );
    }

    // Original three feature switches remain required even when diagnostics exists.
    for (field, path_name) in [
        ("semanticTokens", "features.semanticTokens"),
        ("completion", "features.completion"),
        ("formatting", "features.formatting"),
    ] {
        let mut payload = legacy.clone();
        payload["features"]["diagnostics"] = json!(true);
        payload["features"].as_object_mut().unwrap().remove(field);
        let err = AppConfig::parse_strict_value(&payload).expect_err("missing required switch");
        assert!(
            err.fields.contains(&path_name.to_string()),
            "missing {path_name}: {:?}",
            err.fields
        );
    }

    // Unknown fields in features are still rejected.
    let mut payload = legacy.clone();
    payload["features"]["extra"] = json!(true);
    let err = AppConfig::parse_strict_value(&payload).expect_err("unknown feature field");
    assert!(err.fields.contains(&"features.extra".to_string()));
}

#[test]
fn test_navigation_and_workspace_config_strict_and_tolerant() {
    let dir = TempDir::new("config-nav-workspace");
    let path = dir.join("config.json");

    // Defaults: navigation=true, workspace defaults.
    let defaults = AppConfig::default();
    assert!(defaults.features.navigation);
    assert_eq!(defaults.workspace, WorkspaceSettings::default());
    assert_eq!(defaults.workspace.include_paths, Vec::<String>::new());
    assert_eq!(defaults.workspace.filelist, "");
    assert_eq!(
        defaults.to_json_value()["workspace"],
        json!({ "includePaths": [], "filelist": "" })
    );
    assert_eq!(
        defaults.to_json_value()["features"]["navigation"],
        true
    );

    // Legacy 3-switch and 4-switch payloads are accepted, filling defaults.
    let legacy3 = json!({
        "format": { "indentWidth": 4, "useTabs": false },
        "features": { "semanticTokens": true, "completion": true, "formatting": true },
        "dialect": { "mode": "auto" }
    });
    let parsed = AppConfig::parse_strict_value(&legacy3).expect("legacy 3-switch");
    assert!(parsed.features.navigation);
    assert!(parsed.features.diagnostics);
    assert_eq!(parsed.workspace, WorkspaceSettings::default());
    assert_eq!(parsed.to_json_value()["features"]["navigation"], true);

    let mut legacy4 = legacy3.clone();
    legacy4["features"]["diagnostics"] = json!(false);
    let parsed = AppConfig::parse_strict_value(&legacy4).expect("legacy 4-switch");
    assert!(!parsed.features.diagnostics);
    assert!(parsed.features.navigation);
    assert_eq!(parsed.workspace, WorkspaceSettings::default());

    // Explicit navigation booleans work; non-booleans reject with field path.
    for v in [true, false] {
        let mut p = legacy3.clone();
        p["features"]["navigation"] = json!(v);
        let parsed = AppConfig::parse_strict_value(&p).unwrap();
        assert_eq!(parsed.features.navigation, v);
    }
    for bad in [json!("true"), json!(1), json!(null), json!([])] {
        let mut p = legacy3.clone();
        p["features"]["navigation"] = bad.clone();
        let err = AppConfig::parse_strict_value(&p).expect_err("bad navigation");
        assert!(
            err.fields.contains(&"features.navigation".to_string()),
            "bad {bad}: {:?}",
            err.fields
        );
    }

    // Empty workspace object and each single-key object fill missing defaults.
    for (value, expected) in [
        (
            json!({}),
            WorkspaceSettings {
                include_paths: vec![],
                filelist: String::new(),
            },
        ),
        (
            json!({ "includePaths": ["rtl/inc", "  common  "] }),
            WorkspaceSettings {
                include_paths: vec!["rtl/inc".to_string(), "common".to_string()],
                filelist: String::new(),
            },
        ),
        (
            json!({ "filelist": " files.f " }),
            WorkspaceSettings {
                include_paths: vec![],
                filelist: "files.f".to_string(),
            },
        ),
        (
            json!({ "includePaths": [], "filelist": "" }),
            WorkspaceSettings::default(),
        ),
    ] {
        let mut p = legacy3.clone();
        p["workspace"] = value.clone();
        let parsed = AppConfig::parse_strict_value(&p)
            .unwrap_or_else(|e| panic!("workspace {value} should be valid: {e:?}"));
        assert_eq!(parsed.workspace, expected);
    }

    // 64 includePaths valid, 65 rejected.
    let max_paths: Vec<String> = (0..MAX_WORKSPACE_INCLUDE_PATHS)
        .map(|i| format!("inc/{i}"))
        .collect();
    let mut p = legacy3.clone();
    p["workspace"] = json!({ "includePaths": max_paths });
    let parsed = AppConfig::parse_strict_value(&p).expect("64 paths accepted");
    assert_eq!(parsed.workspace.include_paths.len(), MAX_WORKSPACE_INCLUDE_PATHS);
    let too_many: Vec<String> = (0..=MAX_WORKSPACE_INCLUDE_PATHS)
        .map(|i| format!("inc/{i}"))
        .collect();
    let mut p = legacy3.clone();
    p["workspace"] = json!({ "includePaths": too_many });
    let err = AppConfig::parse_strict_value(&p).expect_err("65 paths rejected");
    assert!(err.fields.contains(&"workspace.includePaths".to_string()));

    // Invalid workspace fields.
    let invalid_workspaces: Vec<(Value, &str)> = vec![
        (json!({ "includePaths": "rtl" }), "workspace.includePaths"),
        (json!({ "includePaths": [""] }), "workspace.includePaths"),
        (json!({ "includePaths": ["   "] }), "workspace.includePaths"),
        (json!({ "includePaths": ["ok", 1] }), "workspace.includePaths"),
        (json!({ "filelist": "   " }), "workspace.filelist"),
        (json!({ "filelist": 5 }), "workspace.filelist"),
        (json!({ "filelist": null }), "workspace.filelist"),
        (json!({ "extra": true }), "workspace.extra"),
        (json!([1, 2]), "workspace"),
        (json!("workspace"), "workspace"),
    ];
    for (ws, field) in invalid_workspaces {
        let mut p = legacy3.clone();
        p["workspace"] = ws.clone();
        let err = match AppConfig::parse_strict_value(&p) {
            Ok(_) => panic!("workspace {ws} should be rejected"),
            Err(e) => e,
        };
        assert!(
            err.fields.contains(&field.to_string()),
            "workspace {ws}: expected {field}, got {:?}",
            err.fields
        );
    }

    // Tolerant disk read: missing navigation/workspace keys produce no warning.
    write_text(
        &path,
        r#"{ "format": { "indentWidth": 3, "useTabs": true }, "features": { "semanticTokens": false, "completion": true, "formatting": true, "diagnostics": true } }"#,
    );
    let report = load_config_report(&path);
    assert!(report.warning.is_none(), "{:?}", report.warning);
    assert!(report.effective.features.navigation);
    assert_eq!(report.effective.workspace, WorkspaceSettings::default());
    assert_eq!(report.persisted_config.features.navigation, None);
    assert_eq!(report.persisted_config.workspace.include_paths, None);
    assert_eq!(report.persisted_config.workspace.filelist, None);

    // Invalid navigation flag warns and falls back to true while keeping valid siblings.
    write_text(
        &path,
        r#"{ "features": { "semanticTokens": false, "completion": true, "formatting": true, "diagnostics": false, "navigation": "yes" } }"#,
    );
    let report = load_config_report(&path);
    let warning = report.warning.expect("navigation warning");
    assert!(warning.contains("features.navigation"), "{warning}");
    assert!(report.effective.features.navigation);
    assert!(!report.effective.features.semantic_tokens);
    assert!(!report.effective.features.diagnostics);

    // Valid workspace fields are honored.
    write_text(
        &path,
        r#"{ "workspace": { "includePaths": ["rtl", " ip "], "filelist": " files.f " } }"#,
    );
    let report = load_config_report(&path);
    assert!(report.warning.is_none(), "{:?}", report.warning);
    assert_eq!(
        report.effective.workspace,
        WorkspaceSettings {
            include_paths: vec!["rtl".to_string(), "ip".to_string()],
            filelist: "files.f".to_string(),
        }
    );

    // One invalid workspace field preserves the valid sibling with a warning.
    write_text(
        &path,
        r#"{ "workspace": { "includePaths": "bad", "filelist": "good.f" } }"#,
    );
    let report = load_config_report(&path);
    let warning = report.warning.expect("workspace warning");
    assert!(warning.contains("workspace.includePaths"), "{warning}");
    assert!(report.effective.workspace.include_paths.is_empty());
    assert_eq!(report.effective.workspace.filelist, "good.f");
    assert_eq!(report.persisted_config.workspace.include_paths, None);
    assert_eq!(
        report.persisted_config.workspace.filelist.as_deref(),
        Some("good.f")
    );

    write_text(
        &path,
        r#"{ "workspace": { "includePaths": ["valid"], "filelist": "   " } }"#,
    );
    let report = load_config_report(&path);
    let warning = report.warning.expect("filelist warning");
    assert!(warning.contains("workspace.filelist"), "{warning}");
    assert_eq!(report.effective.workspace.include_paths, vec!["valid".to_string()]);
    assert_eq!(report.effective.workspace.filelist, "");

    // Unknown workspace keys are tolerated on read without discarding valid keys.
    write_text(
        &path,
        r#"{ "workspace": { "includePaths": ["ok"], "filelist": "a.f", "unknown": 1 } }"#,
    );
    let report = load_config_report(&path);
    assert!(report.warning.is_none(), "{:?}", report.warning);
    assert_eq!(report.effective.workspace.include_paths, vec!["ok".to_string()]);
    assert_eq!(report.effective.workspace.filelist, "a.f");
}

#[test]
fn test_refactor_feature_config_compatibility() {
    let dir = TempDir::new("config-refactor-compat");
    let path = dir.join("config.json");

    let canonical = AppConfig::default().to_json_value();
    assert_eq!(canonical["features"]["refactor"], true);
    assert_eq!(canonical["features"].as_object().unwrap().len(), 7);

    // Legacy 3/4/5-switch payloads omit refactor => true, no strict error.
    let legacy3 = json!({
        "format": { "indentWidth": 4, "useTabs": false },
        "features": { "semanticTokens": true, "completion": true, "formatting": true },
        "dialect": { "mode": "auto" }
    });
    let parsed = AppConfig::parse_strict_value(&legacy3).expect("legacy 3");
    assert!(parsed.features.refactor);
    let mut legacy5 = legacy3.clone();
    legacy5["features"]["diagnostics"] = json!(true);
    legacy5["features"]["navigation"] = json!(false);
    let parsed = AppConfig::parse_strict_value(&legacy5).expect("legacy 5");
    assert!(parsed.features.refactor);
    assert_eq!(parsed.to_json_value()["features"]["refactor"], true);

    // Explicit booleans accepted; non-booleans reject with exact field path.
    for v in [true, false] {
        let mut p = legacy3.clone();
        p["features"]["refactor"] = json!(v);
        let parsed = AppConfig::parse_strict_value(&p).unwrap();
        assert_eq!(parsed.features.refactor, v);
    }
    for bad in [json!("true"), json!(1), json!(null), json!([])] {
        let mut p = legacy3.clone();
        p["features"]["refactor"] = bad.clone();
        let err = AppConfig::parse_strict_value(&p).expect_err("bad refactor");
        assert!(
            err.fields.contains(&"features.refactor".to_string()),
            "bad {bad}: {:?}",
            err.fields
        );
    }

    // Disk missing refactor: defaults true silently.
    write_text(
        &path,
        r#"{ "features": { "semanticTokens": true, "completion": true, "formatting": true, "diagnostics": true, "navigation": true } }"#,
    );
    let report = load_config_report(&path);
    assert!(report.warning.is_none(), "{:?}", report.warning);
    assert!(report.effective.features.refactor);
    assert_eq!(report.persisted_config.features.refactor, None);

    // Invalid refactor warns and falls back to true preserving valid siblings.
    write_text(
        &path,
        r#"{ "features": { "semanticTokens": false, "completion": true, "formatting": true, "diagnostics": true, "navigation": false, "refactor": "yes" } }"#,
    );
    let report = load_config_report(&path);
    let warning = report.warning.expect("refactor warning");
    assert!(warning.contains("features.refactor"), "{warning}");
    assert!(report.effective.features.refactor);
    assert!(!report.effective.features.semantic_tokens);
    assert!(!report.effective.features.navigation);
    assert_eq!(report.persisted_config.features.refactor, None);

    // Explicit valid disk false is honored.
    write_text(&path, r#"{ "features": { "refactor": false } }"#);
    let report = load_config_report(&path);
    assert!(report.warning.is_none());
    assert!(!report.effective.features.refactor);
    assert_eq!(report.persisted_config.features.refactor, Some(false));
}

#[test]
fn test_navigation_and_workspace_helpers_round_trip_write() {
    let dir = TempDir::new("config-nav-roundtrip");
    let path = dir.join("config.json");
    let cfg = AppConfig {
        workspace: WorkspaceSettings {
            include_paths: vec!["rtl/inc".to_string(), "ip".to_string()],
            filelist: "files.f".to_string(),
        },
        ..AppConfig::default()
    };
    save_config_atomic(&path, &cfg).unwrap();
    let report = load_config_report(&path);
    assert!(report.warning.is_none());
    assert_eq!(report.effective, cfg);
    let parsed = AppConfig::parse_strict_json(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(parsed, cfg);
    assert_eq!(
        parsed.to_json_value()["workspace"],
        json!({ "includePaths": ["rtl/inc", "ip"], "filelist": "files.f" })
    );
}

#[test]
fn test_persisted_config_helpers_and_path_resolution() {
    let p = PersistedConfig {
        format: PersistedFormat {
            indent_width: Some(5),
            use_tabs: Some(true),
            align_ports: None,
            align_assignments: None,
            space_around_operators: None,
            indent_comments: None,
            align_comments: None,
        },
        features: PersistedFeatures {
            semantic_tokens: Some(false),
            semantic_tokens_enhanced: None,
            completion: Some(true),
            formatting: Some(false),
            diagnostics: Some(false),
            navigation: Some(false),
            refactor: Some(false),
        },
        dialect_mode: Some(DialectMode::Verilog),
        workspace: verilog_lang_server::config::PersistedWorkspace {
            include_paths: Some(vec!["rtl/inc".to_string()]),
            filelist: Some("filelist.f".to_string()),
        },
    };
    let eff = p.to_app_config();
    assert_eq!(eff.format.indent_width, 5);
    assert!(eff.format.use_tabs);
    assert!(!eff.features.semantic_tokens);
    assert!(eff.features.completion);
    assert!(!eff.features.formatting);
    assert!(!eff.features.diagnostics);
    assert!(!eff.features.navigation);
    assert!(!eff.features.refactor);
    assert_eq!(eff.workspace.include_paths, vec!["rtl/inc".to_string()]);
    assert_eq!(eff.workspace.filelist, "filelist.f");
    assert!(!p.navigation_enabled());
    assert!(!p.refactor_enabled());
    assert_eq!(
        p.effective_workspace(),
        verilog_lang_server::config::WorkspaceSettings {
            include_paths: vec!["rtl/inc".to_string()],
            filelist: "filelist.f".to_string(),
        }
    );
    assert_eq!(eff.dialect_mode, DialectMode::Verilog);
    assert_eq!(
        p.effective_dialect(Dialect::SystemVerilog),
        Dialect::Verilog
    );
    assert_eq!(DialectMode::Auto.as_str(), "auto");
    assert_eq!(DialectMode::parse_exact("verilog"), Some(DialectMode::Verilog));
    assert_eq!(DialectMode::parse_exact("systemverilog"), Some(DialectMode::SystemVerilog));
    assert_eq!(DialectMode::parse_exact("bogus"), None);

    // Explicit CLI path always becomes absolute; relative resolves against cwd.
    let dir = TempDir::new("resolve-path");
    let abs = dir.join("explicit.json");
    assert_eq!(resolve_config_path(Some(&abs)), abs);
    let relative = resolve_config_path(Some(Path::new("relative-config.json")));
    assert!(relative.is_absolute(), "{}", relative.display());
    assert!(relative.ends_with("relative-config.json"));

    // Default config location sits next to the running executable with the fixed filename.
    let default = default_config_path();
    assert!(default.is_absolute(), "{}", default.display());
    let expected_default = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .join("config.json");
    assert_eq!(default, expected_default);
    assert_eq!(CONFIG_ENV_VAR, "VERILOG_LS_CONFIG");

    // InitFormatOptions still exposes the exact R1 default behavior.
    let init = InitFormatOptions::from_init_options(Some(&json!({
        "format": { "indentWidth": 4, "useTabs": false }
    })));
    assert_eq!(
        init.resolve(&req(2, false)),
        FormatConfig {
            indent_width: 4,
            use_tabs: false
        }
    );
}
