mod common;

use std::fs;
use std::thread;

use serde_json::{json, Value};

use verilog_lang_server::config::{
    load_config_report, save_config_atomic, AppConfig, FormatSettings,
};

use common::{
    config_value, default_config, get_token, http, legacy_config_value, post_config, put_config,
    raw_exchange, reset_config, GuiProcess, RequestBuilder, TempDir,
};

fn host_ip(port: u16) -> String {
    format!("127.0.0.1:{port}")
}

fn host_local(port: u16) -> String {
    format!("localhost:{port}")
}

fn origin_for(host: &str) -> String {
    format!("http://{host}")
}

#[test]
fn test_gui_page_assets_config_api_and_routes() {
    let dir = TempDir::new("gui-basic");
    let config_path = dir.join("config.json");
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;

    assert!(
        gui.url.starts_with("http://127.0.0.1:"),
        "stdout URL line should contain full URL, got {}",
        gui.url
    );
    assert!(gui.url.ends_with('/'), "url: {}", gui.url);
    assert!(gui.url.contains(&format!(":{port}/")));

    let host = host_ip(port);

    // GET / serves the self-contained HTML page with the token embedded.
    let page = http(port, "GET", "/", &host, &[], &[]);
    assert_eq!(page.status, 200);
    assert_eq!(
        page.header("Content-Type"),
        Some("text/html; charset=utf-8")
    );
    let html = page.text();
    assert!(html.contains("<!DOCTYPE html>"));
    assert!(html.contains("保存配置"));
    assert!(html.contains("恢复默认"));
    assert!(html.contains("indentWidth"));
    assert!(html.contains("useTabs"));
    assert!(html.contains("semanticTokens"));
    assert!(html.contains("completion"));
    assert!(html.contains("formatting"));
    assert!(html.contains("diagnostics"));
    assert!(html.contains("feature-diagnostics"));
    assert!(html.contains("dialect"));
    assert!(html.contains("已格式化"));
    assert!(html.contains("无需变更"));
    assert!(html.contains("安全跳过"));
    // Self-contained: no external resources/links.
    let lower = html.to_ascii_lowercase();
    assert!(!lower.contains("http://"), "external http link in page");
    assert!(!lower.contains("https://"), "external https link in page");
    assert!(!lower.contains("<script src"));
    assert!(!lower.contains("<link "));
    assert!(!lower.contains("@import"));

    // GET /api/config returns token header and default state for missing file.
    let cfg_reply = http(port, "GET", "/api/config", &host, &[], &[]);
    assert_eq!(cfg_reply.status, 200);
    assert_eq!(
        cfg_reply.header("Content-Type"),
        Some("application/json; charset=utf-8")
    );
    let token = cfg_reply
        .header("X-Vls-Token")
        .expect("X-Vls-Token header")
        .to_string();
    assert!(token.len() >= 32, "token too short: {token}");
    assert!(
        token.bytes().all(|b| b.is_ascii_hexdigit()),
        "token must be hex: {token}"
    );
    assert!(
        html.contains(&token),
        "token must be embedded in the served HTML"
    );
    let body = cfg_reply.json();
    assert_eq!(body["configPath"], config_path.to_string_lossy().as_ref());
    assert_eq!(body["persisted"], false);
    assert!(body["warning"].is_null());
    assert_eq!(body["config"], default_config());
    assert!(cfg_reply
        .headers
        .iter()
        .all(|(k, _)| !k.to_ascii_lowercase().starts_with("access-control-")));

    // Token header is present on GET API only as specified; no CORS on HTML.
    assert!(page
        .headers
        .iter()
        .all(|(k, _)| !k.to_ascii_lowercase().starts_with("access-control-")));

    // Case-insensitive localhost Host accepted.
    let cfg_local = http(port, "GET", "/api/config", &host_local(port), &[], &[]);
    assert_eq!(cfg_local.status, 200);
    let cfg_local_upper = http(
        port,
        "GET",
        "/api/config",
        &format!("LOCALHOST:{port}"),
        &[],
        &[],
    );
    assert_eq!(cfg_local_upper.status, 200);

    // Query strings are stripped for routing.
    let cfg_query = http(port, "GET", "/api/config?x=1", &host, &[], &[]);
    assert_eq!(cfg_query.status, 200);

    // 404 unknown paths for various methods.
    for (method, path) in [
        ("GET", "/unknown"),
        ("POST", "/unknown"),
        ("GET", "/api/unknown"),
        ("DELETE", "/api/config/unknown"),
        ("OPTIONS", "/unknown"),
    ] {
        let reply = http(port, method, path, &host, &[], &[]);
        assert_eq!(reply.status, 404, "{method} {path}");
        assert_eq!(
            reply.header("Content-Type"),
            Some("application/json; charset=utf-8")
        );
    }

    // 405 unsupported methods on known paths (same-origin headers valid).
    let origin = origin_for(&host);
    for (method, path, body) in [
        ("POST", "/", b"".as_slice()),
        ("DELETE", "/api/config", b"".as_slice()),
        ("GET", "/api/config/reset", b"".as_slice()),
        ("GET", "/api/preview", b"".as_slice()),
        ("PUT", "/api/preview", b"{}".as_slice()),
        ("POST", "/api/config/unknown", b"".as_slice()),
    ] {
        let reply = http(
            port,
            method,
            path,
            &host,
            &[("Origin", &origin), ("Sec-Fetch-Site", "same-origin")],
            body,
        );
        if path == "/api/config/unknown" {
            assert_eq!(reply.status, 404, "{method} {path}");
        } else {
            assert_eq!(reply.status, 405, "{method} {path}");
            assert_eq!(
                reply.header("Content-Type"),
                Some("application/json; charset=utf-8")
            );
        }
    }
}

#[test]
fn test_host_origin_fetch_site_and_token_protection() {
    let dir = TempDir::new("gui-security");
    let config_path = dir.join("config.json");
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;
    let host = host_ip(port);
    let local = host_local(port);
    let origin_ip = origin_for(&host);
    let origin_local = origin_for(&local);

    let initial = AppConfig {
        format: FormatSettings {
            indent_width: 3,
            use_tabs: false,
            align_ports: false,
            align_assignments: false,
            space_around_operators: false,
            indent_comments: false,
            align_comments: false,
        },
        ..AppConfig::default()
    };
    save_config_atomic(&config_path, &initial).unwrap();
    let old_bytes = fs::read(&config_path).unwrap();
    let token = get_token(port);
    let valid_body = serde_json::to_vec(&config_value(7, true, true, true, true, "auto")).unwrap();

    // --- Host checks (rest of request otherwise valid) ---
    let bad_hosts = [
        format!("evil.example:{port}"),
        format!("127.0.0.1:{}", port.wrapping_add(1)),
        "127.0.0.1".to_string(),
        format!("127.0.0.1:{port}.evil"),
        format!("127.0.0.1:0{port}"),
        format!("evil@127.0.0.1:{port}"),
        format!("[::1]:{port}"),
    ];
    for bad in &bad_hosts {
        let reply = http(port, "GET", "/api/config", bad, &[], &[]);
        assert_eq!(reply.status, 403, "bad Host {bad}");
        let reply = http(port, "GET", "/", bad, &[], &[]);
        assert_eq!(reply.status, 403, "bad Host on / {bad}");
        let reply = http(
            port,
            "PUT",
            "/api/config",
            bad,
            &[("X-Vls-Token", &token)],
            &valid_body,
        );
        assert_eq!(reply.status, 403, "bad Host on PUT {bad}");
    }
    // Missing Host header -> 403.
    let missing_host = raw_exchange(
        port,
        &RequestBuilder::new(port, "GET", "/api/config")
            .no_host()
            .build(),
    );
    assert_eq!(missing_host.status, 403);
    // Duplicate Host header -> 403.
    let dup_host = raw_exchange(
        port,
        &RequestBuilder::new(port, "GET", "/api/config")
            .header("Host", host.clone())
            .build(),
    );
    assert_eq!(dup_host.status, 403);
    assert_eq!(fs::read(&config_path).unwrap(), old_bytes);

    // --- Origin and Sec-Fetch-Site checks on /api/* ---
    // Cross combination: Host 127.0.0.1 + Origin localhost -> 403.
    let cross1 = http(
        port,
        "GET",
        "/api/config",
        &host,
        &[("Origin", &origin_local)],
        &[],
    );
    assert_eq!(cross1.status, 403);
    // Cross combination: Host localhost + Origin 127.0.0.1 -> 403.
    let cross2 = http(
        port,
        "GET",
        "/api/config",
        &local,
        &[("Origin", &origin_ip)],
        &[],
    );
    assert_eq!(cross2.status, 403);
    // Same family pairings are allowed.
    assert_eq!(
        http(
            port,
            "GET",
            "/api/config",
            &host,
            &[("Origin", &origin_ip)],
            &[]
        )
        .status,
        200
    );
    assert_eq!(
        http(
            port,
            "GET",
            "/api/config",
            &local,
            &[("Origin", &origin_local)],
            &[]
        )
        .status,
        200
    );

    for bad_origin in [
        "http://evil.example".to_string(),
        format!("http://127.0.0.1:{}", port.wrapping_add(1)),
        format!("https://127.0.0.1:{port}"),
        format!("http://127.0.0.1:{port}/"),
        format!("http://evil.example@127.0.0.1:{port}"),
        "null".to_string(),
        "".to_string(),
    ] {
        for (method, path) in [("GET", "/api/config"), ("POST", "/api/preview")] {
            let reply = http(
                port,
                method,
                path,
                &host,
                &[("Origin", &bad_origin)],
                b"{}",
            );
            assert_eq!(reply.status, 403, "Origin {bad_origin:?} on {method} {path}");
        }
        let put = http(
            port,
            "PUT",
            "/api/config",
            &host,
            &[("Origin", &bad_origin), ("X-Vls-Token", &token)],
            &valid_body,
        );
        assert_eq!(put.status, 403, "Origin {bad_origin:?} on PUT");
    }

    for bad_site in ["cross-site", "same-site", "cross", ""] {
        let reply = http(
            port,
            "GET",
            "/api/config",
            &host,
            &[("Sec-Fetch-Site", bad_site)],
            &[],
        );
        assert_eq!(reply.status, 403, "Sec-Fetch-Site {bad_site:?}");
        let put = http(
            port,
            "PUT",
            "/api/config",
            &host,
            &[
                ("Origin", &origin_ip),
                ("Sec-Fetch-Site", bad_site),
                ("X-Vls-Token", &token),
            ],
            &valid_body,
        );
        assert_eq!(put.status, 403, "Sec-Fetch-Site {bad_site:?} on PUT");
    }
    // Sec-Fetch-Site same-origin / none / absent are accepted.
    for allowed in [Some("same-origin"), Some("none"), None] {
        let mut headers: Vec<(&str, &str)> = vec![("Origin", origin_ip.as_str())];
        if let Some(site) = allowed {
            headers.push(("Sec-Fetch-Site", site));
        }
        let reply = http(port, "GET", "/api/config", &host, &headers, &[]);
        assert_eq!(reply.status, 200, "Sec-Fetch-Site {allowed:?}");
    }

    // Non-API GET / only enforces Host (Origin still ignored there).
    assert_eq!(
        http(
            port,
            "GET",
            "/",
            &host,
            &[("Origin", "http://evil.example")],
            &[]
        )
        .status,
        200
    );

    // --- OPTIONS preflight ordering ---
    // Cross-site OPTIONS is rejected by origin check first -> 403.
    for (host_hdr, origin_hdr, site) in [
        (host.as_str(), "http://evil.example", "same-origin"),
        (host.as_str(), origin_local.as_str(), "same-origin"),
        (local.as_str(), origin_ip.as_str(), "same-origin"),
        (host.as_str(), origin_ip.as_str(), "cross-site"),
        (local.as_str(), origin_local.as_str(), "same-site"),
    ] {
        let reply = http(
            port,
            "OPTIONS",
            "/api/config",
            host_hdr,
            &[("Origin", origin_hdr), ("Sec-Fetch-Site", site)],
            &[],
        );
        assert_eq!(
            reply.status, 403,
            "cross-site OPTIONS host={host_hdr} origin={origin_hdr} site={site}"
        );
        let reply = http(
            port,
            "OPTIONS",
            "/",
            host_hdr,
            &[("Origin", origin_hdr), ("Sec-Fetch-Site", site)],
            &[],
        );
        assert_eq!(reply.status, 403);
    }
    // Same-origin OPTIONS passes origin check then returns 405 (no token needed).
    for (host_hdr, origin_hdr) in [
        (host.as_str(), origin_ip.as_str()),
        (local.as_str(), origin_local.as_str()),
    ] {
        let reply = http(
            port,
            "OPTIONS",
            "/api/config",
            host_hdr,
            &[("Origin", origin_hdr), ("Sec-Fetch-Site", "same-origin")],
            &[],
        );
        assert_eq!(reply.status, 405);
        let reply = http(
            port,
            "OPTIONS",
            "/api/config",
            host_hdr,
            &[("Origin", origin_hdr), ("Sec-Fetch-Site", "none")],
            &[],
        );
        assert_eq!(reply.status, 405);
    }
    assert_eq!(fs::read(&config_path).unwrap(), old_bytes);

    // --- X-Vls-Token checks on state-changing endpoints ---
    // Missing token on PUT with otherwise valid request and body.
    let put_no_token = http(
        port,
        "PUT",
        "/api/config",
        &host,
        &[("Origin", &origin_ip), ("Sec-Fetch-Site", "same-origin")],
        &valid_body,
    );
    assert_eq!(put_no_token.status, 403);
    // Wrong token on PUT.
    let put_bad_token = http(
        port,
        "PUT",
        "/api/config",
        &host,
        &[
            ("Origin", &origin_ip),
            ("Sec-Fetch-Site", "same-origin"),
            ("X-Vls-Token", "deadbeef"),
        ],
        &valid_body,
    );
    assert_eq!(put_bad_token.status, 403);
    // Wrong token on POST /api/config.
    let post_bad_token = http(
        port,
        "POST",
        "/api/config",
        &host,
        &[
            ("Origin", &origin_ip),
            ("Sec-Fetch-Site", "same-origin"),
            ("X-Vls-Token", "deadbeef"),
        ],
        &valid_body,
    );
    assert_eq!(post_bad_token.status, 403);
    // Missing / wrong token on reset with empty body.
    for headers in [
        vec![("Origin", origin_ip.as_str()), ("Sec-Fetch-Site", "same-origin")],
        vec![
            ("Origin", origin_ip.as_str()),
            ("Sec-Fetch-Site", "same-origin"),
            ("X-Vls-Token", "deadbeef"),
        ],
    ] {
        let reset = http(port, "POST", "/api/config/reset", &host, &headers, &[]);
        assert_eq!(reset.status, 403);
    }
    // Invalid body without token still returns 403, never 400/500, no side effect.
    let put_no_token_bad_body = http(
        port,
        "PUT",
        "/api/config",
        &host,
        &[("Origin", &origin_ip)],
        b"{ broken",
    );
    assert_eq!(put_no_token_bad_body.status, 403);
    assert_eq!(
        fs::read(&config_path).unwrap(),
        old_bytes,
        "403 responses must not touch disk"
    );
    assert_eq!(load_config_report(&config_path).effective, initial);

    // --- Valid no-Origin local clients can fetch token then write/reset ---
    let token2 = get_token(port);
    assert_eq!(token, token2, "token stays fixed for the process lifetime");
    let new_cfg = config_value(5, true, false, true, true, "verilog");
    let new_bytes = serde_json::to_vec(&new_cfg).unwrap();
    let put_ok = http(
        port,
        "PUT",
        "/api/config",
        &host,
        &[("X-Vls-Token", &token)],
        &new_bytes,
    );
    assert_eq!(put_ok.status, 200, "{}", put_ok.text());
    let body = put_ok.json();
    assert_eq!(body["persisted"], true);
    assert!(body["warning"].is_null());
    assert_eq!(body["config"], new_cfg);
    assert_eq!(load_config_report(&config_path).effective.format.indent_width, 5);

    // POST /api/config with localhost Host and token (no Origin) -> 200.
    let post_cfg = config_value(6, false, true, false, true, "systemverilog");
    let post_ok = http(
        port,
        "POST",
        "/api/config",
        &local,
        &[("X-Vls-Token", &token)],
        &serde_json::to_vec(&post_cfg).unwrap(),
    );
    assert_eq!(post_ok.status, 200, "{}", post_ok.text());
    assert_eq!(post_ok.json()["config"], post_cfg);

    // Reset with no Origin and valid token -> 200, defaults, file removed.
    let reset_ok = http(
        port,
        "POST",
        "/api/config/reset",
        &host,
        &[("X-Vls-Token", &token)],
        &[],
    );
    assert_eq!(reset_ok.status, 200, "{}", reset_ok.text());
    let reset_body = reset_ok.json();
    assert_eq!(reset_body["persisted"], false);
    assert!(reset_body["warning"].is_null());
    assert_eq!(reset_body["config"], default_config());
    assert!(!config_path.exists());
}

#[test]
fn test_put_post_validation_and_disk_failure_paths() {
    let dir = TempDir::new("gui-validation");
    let config_path = dir.join("config.json");
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;
    let host = host_ip(port);
    let token = get_token(port);

    let invalid_payloads: Vec<(&str, Vec<u8>, bool)> = vec![
        ("empty body", b"".to_vec(), false),
        ("malformed JSON", b"{not json".to_vec(), false),
        ("non-object root", b"[]".to_vec(), false),
        ("missing format", {
            let mut v = default_config();
            v.as_object_mut().unwrap().remove("format");
            serde_json::to_vec(&v).unwrap()
        }, true),
        ("missing features", {
            let mut v = default_config();
            v.as_object_mut().unwrap().remove("features");
            serde_json::to_vec(&v).unwrap()
        }, true),
        ("missing dialect", {
            let mut v = default_config();
            v.as_object_mut().unwrap().remove("dialect");
            serde_json::to_vec(&v).unwrap()
        }, true),
        ("missing useTabs", {
            let mut v = default_config();
            v["format"].as_object_mut().unwrap().remove("useTabs");
            serde_json::to_vec(&v).unwrap()
        }, true),
        ("missing mode", {
            let mut v = default_config();
            v["dialect"].as_object_mut().unwrap().remove("mode");
            serde_json::to_vec(&v).unwrap()
        }, true),
        ("unknown root field", {
            let mut v = default_config();
            v["extra"] = json!(1);
            serde_json::to_vec(&v).unwrap()
        }, true),
        ("unknown nested field", {
            let mut v = default_config();
            v["format"]["extra"] = json!(1);
            serde_json::to_vec(&v).unwrap()
        }, true),
        ("indent 0", serde_json::to_vec(&config_value(0, false, true, true, true, "auto")).unwrap(), true),
        ("indent 9", serde_json::to_vec(&config_value(9, false, true, true, true, "auto")).unwrap(), true),
        ("indent float", b"{\"format\":{\"indentWidth\":4.5,\"useTabs\":false},\"features\":{\"semanticTokens\":true,\"completion\":true,\"formatting\":true},\"dialect\":{\"mode\":\"auto\"}}".to_vec(), true),
        ("indent string", b"{\"format\":{\"indentWidth\":\"4\",\"useTabs\":false},\"features\":{\"semanticTokens\":true,\"completion\":true,\"formatting\":true},\"dialect\":{\"mode\":\"auto\"}}".to_vec(), true),
        ("bad useTabs", b"{\"format\":{\"indentWidth\":4,\"useTabs\":\"false\"},\"features\":{\"semanticTokens\":true,\"completion\":true,\"formatting\":true},\"dialect\":{\"mode\":\"auto\"}}".to_vec(), true),
        ("bad feature", {
            let mut v = default_config();
            v["features"]["completion"] = json!(1);
            serde_json::to_vec(&v).unwrap()
        }, true),
        ("bad dialect", serde_json::to_vec(&config_value(4, false, true, true, true, "sv")).unwrap(), true),
    ];

    for (label, payload, expect_fields) in &invalid_payloads {
        for method in ["PUT", "POST"] {
            let reply = http(
                port,
                method,
                "/api/config",
                &host,
                &[
                    ("Origin", &origin_for(&host)),
                    ("Sec-Fetch-Site", "same-origin"),
                    ("X-Vls-Token", &token),
                    ("Content-Type", "application/json"),
                ],
                payload,
            );
            assert_eq!(reply.status, 400, "{method} {label}: {}", reply.text());
            let body = reply.json();
            assert!(
                body["error"].as_str().map(|s| !s.is_empty()).unwrap_or(false),
                "missing error for {label}: {body}"
            );
            assert!(body["fields"].is_array(), "fields missing for {label}: {body}");
            if *expect_fields {
                assert!(
                    !body["fields"].as_array().unwrap().is_empty(),
                    "fields empty for {label}: {body}"
                );
            }
            assert!(!config_path.exists(), "400 must not write disk ({label})");
        }
    }

    // Valid PUT then POST overwrite.
    let cfg_put = config_value(2, false, true, true, true, "auto");
    let put = put_config(port, &token, &cfg_put);
    assert_eq!(put.status, 200, "{}", put.text());
    assert_eq!(put.json()["persisted"], true);
    assert_eq!(load_config_report(&config_path).effective.format.indent_width, 2);

    let cfg_post = config_value(8, true, false, false, false, "systemverilog");
    let post = post_config(port, &token, &cfg_post);
    assert_eq!(post.status, 200, "{}", post.text());
    let post_body = post.json();
    assert_eq!(post_body["config"], cfg_post);
    let report = load_config_report(&config_path);
    assert!(report.warning.is_none());
    assert_eq!(report.effective.format.indent_width, 8);
    assert!(report.effective.format.use_tabs);
    assert_eq!(report.effective.dialect_mode.as_str(), "systemverilog");

    // Disk replacement failure: read-only target on Windows -> 500, old bytes kept.
    #[cfg(windows)]
    {
        let old_bytes = fs::read(&config_path).unwrap();
        let mut perms = fs::metadata(&config_path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&config_path, perms).unwrap();

        let attempt = put_config(port, &token, &config_value(1, false, true, true, true, "auto"));

        // Always restore writable before asserting/cleanup.
        let mut perms = fs::metadata(&config_path).unwrap().permissions();
        perms.set_readonly(false);
        fs::set_permissions(&config_path, perms).unwrap();

        assert_eq!(attempt.status, 500, "{}", attempt.text());
        let err_body = attempt.json();
        assert!(err_body["error"].as_str().map(|s| !s.is_empty()).unwrap_or(false));
        assert_eq!(fs::read(&config_path).unwrap(), old_bytes, "old file corrupted");
        let leftover: Vec<_> = fs::read_dir(&dir.path)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp-"))
            .collect();
        assert!(leftover.is_empty(), "temp files leaked: {leftover:?}");
    }

    // Path conflict: config path is a directory -> PUT / reset return 500 and
    // the directory content is preserved.
    let conflict_dir = dir.join("config-as-dir");
    fs::create_dir_all(&conflict_dir).unwrap();
    fs::write(conflict_dir.join("marker.txt"), b"marker").unwrap();
    let gui_conflict = GuiProcess::spawn_with_config(&conflict_dir);
    let cport = gui_conflict.port;
    let ctoken = get_token(cport);
    let conflict_put = put_config(cport, &ctoken, &config_value(2, false, true, true, true, "auto"));
    assert_eq!(conflict_put.status, 500, "{}", conflict_put.text());
    assert!(!conflict_put.json()["error"].as_str().unwrap_or("").is_empty());
    assert_eq!(fs::read(conflict_dir.join("marker.txt")).unwrap(), b"marker");
    let conflict_reset = reset_config(cport, &ctoken);
    assert_eq!(conflict_reset.status, 500, "{}", conflict_reset.text());
    assert!(conflict_dir.is_dir());
    assert_eq!(fs::read(conflict_dir.join("marker.txt")).unwrap(), b"marker");
    // GET reports persisted with readable warning for unreadable/dir path.
    let conflict_get = http(
        cport,
        "GET",
        "/api/config",
        &host_ip(cport),
        &[],
        &[],
    );
    assert_eq!(conflict_get.status, 200);
    assert_eq!(conflict_get.json()["persisted"], true);
    assert!(!conflict_get.json()["warning"].as_str().unwrap_or("").is_empty());
}

fn concurrent_test_configs() -> Vec<(Value, AppConfig, String)> {
    let mut configs = Vec::new();
    for i in 0..24u32 {
        let width = (i % 8) + 1;
        let tabs = i % 2 == 0;
        let st = i % 3 != 0;
        let comp = i % 5 != 0;
        let fmt = i % 7 != 0;
        let mode = ["auto", "verilog", "systemverilog"][(i % 3) as usize];
        let value = config_value(width, tabs, st, comp, fmt, mode);
        let encoded = serde_json::to_vec(&value).unwrap();
        let parsed = AppConfig::parse_strict_json(&encoded).unwrap();
        let storage = parsed.to_storage_json_string();
        configs.push((value, parsed, storage));
    }
    configs
}

fn assert_no_temp_files(dir: &std::path::Path) {
    let leftover: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp-"))
        .collect();
    assert!(leftover.is_empty(), "temp files leaked: {leftover:?}");
}

#[test]
fn test_diagnostics_feature_http_compat_and_validation() {
    let dir = TempDir::new("gui-diag-config");
    let config_path = dir.join("config.json");
    // Legacy three-switch file on disk: missing diagnostics key -> true, no warning.
    let legacy_disk = legacy_config_value(2, false, false, true, true, "verilog");
    fs::write(
        &config_path,
        serde_json::to_vec(&legacy_disk).unwrap(),
    )
    .unwrap();
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;
    let host = host_ip(port);
    let token = get_token(port);

    let get = http(port, "GET", "/api/config", &host, &[], &[]);
    assert_eq!(get.status, 200, "{}", get.text());
    let body = get.json();
    assert_eq!(body["persisted"], true);
    assert!(
        body["warning"].is_null(),
        "legacy missing diagnostics key must yield warning null: {}",
        get.text()
    );
    assert_eq!(body["config"]["features"]["diagnostics"], true);
    assert_eq!(body["config"]["features"]["semanticTokens"], false);
    assert_eq!(body["config"]["features"]["completion"], true);
    assert_eq!(body["config"]["features"]["formatting"], true);
    assert_eq!(body["config"]["format"]["indentWidth"], 2);
    assert_eq!(
        body["config"]["features"].as_object().unwrap().len(),
        7,
        "GET /api/config must output all six feature switches: {}",
        get.text()
    );
    assert_eq!(body["config"]["features"]["navigation"], true);
    assert_eq!(body["config"]["features"]["refactor"], true);
    assert_eq!(
        body["config"]["workspace"],
        json!({ "includePaths": [], "filelist": "" })
    );
    assert!(
        body["config"].as_object().unwrap().contains_key("workspace"),
        "GET /api/config must include top-level workspace: {}",
        get.text()
    );

    // PUT legacy three-switch payload: accepted, diagnostics defaults to true.
    let legacy_put = legacy_config_value(3, true, true, false, true, "auto");
    let reply = put_config(port, &token, &legacy_put);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let body = reply.json();
    assert_eq!(body["config"]["features"]["diagnostics"], true);
    assert_eq!(body["config"]["features"]["navigation"], true);
    assert_eq!(body["config"]["features"]["refactor"], true);
    assert_eq!(body["config"]["features"]["completion"], false);
    assert_eq!(body["config"]["features"].as_object().unwrap().len(), 7);
    let disk_value: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    assert_eq!(disk_value["features"]["diagnostics"], true);
    assert_eq!(disk_value["features"]["navigation"], true);
    assert_eq!(disk_value["features"].as_object().unwrap().len(), 7);
    assert_eq!(disk_value["workspace"]["includePaths"], json!([]));
    assert_eq!(disk_value["workspace"]["filelist"], "");
    let after_put = fs::read(&config_path).unwrap();

    // POST legacy three-switch payload: accepted, diagnostics defaults to true.
    let legacy_post = legacy_config_value(6, false, false, false, false, "systemverilog");
    let reply = post_config(port, &token, &legacy_post);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let body = reply.json();
    assert_eq!(body["config"]["features"]["diagnostics"], true);
    assert_eq!(body["config"]["features"]["semanticTokens"], false);
    assert_eq!(body["config"]["features"]["refactor"], true);
    let disk_value: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    assert_eq!(disk_value["features"]["diagnostics"], true);
    assert_eq!(disk_value["features"]["navigation"], true);
    assert_eq!(disk_value["features"].as_object().unwrap().len(), 7);
    let after_post = fs::read(&config_path).unwrap();

    // Non-boolean features.diagnostics -> 400 with fields including that path, no write.
    for method in ["PUT", "POST"] {
        for bad in [json!("true"), json!(0), json!(null), json!([]) ] {
            let mut payload = default_config();
            payload["features"]["diagnostics"] = bad.clone();
            let reply = http(
                port,
                method,
                "/api/config",
                &host,
                &[
                    ("Origin", &origin_for(&host)),
                    ("Sec-Fetch-Site", "same-origin"),
                    ("X-Vls-Token", &token),
                ],
                &serde_json::to_vec(&payload).unwrap(),
            );
            assert_eq!(reply.status, 400, "{method} bad diagnostics {bad}: {}", reply.text());
            let body = reply.json();
            assert!(
                body["fields"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|f| f.as_str() == Some("features.diagnostics")),
                "fields missing features.diagnostics: {body}"
            );
            assert_eq!(
                fs::read(&config_path).unwrap(),
                after_post,
                "{method} bad diagnostics must not write disk"
            );
        }
    }

    // Original three feature switches remain required for both PUT and POST.
    for method in ["PUT", "POST"] {
        for (field, path_name) in [
            ("semanticTokens", "features.semanticTokens"),
            ("completion", "features.completion"),
            ("formatting", "features.formatting"),
        ] {
            let mut payload = default_config();
            payload["features"].as_object_mut().unwrap().remove(field);
            payload["features"]["diagnostics"] = json!(true);
            let reply = http(
                port,
                method,
                "/api/config",
                &host,
                &[
                    ("Origin", &origin_for(&host)),
                    ("Sec-Fetch-Site", "same-origin"),
                    ("X-Vls-Token", &token),
                ],
                &serde_json::to_vec(&payload).unwrap(),
            );
            assert_eq!(reply.status, 400, "{method} missing {field}: {}", reply.text());
            let body = reply.json();
            assert!(
                body["fields"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|f| f.as_str() == Some(path_name)),
                "fields missing {path_name}: {body}"
            );
            assert_eq!(fs::read(&config_path).unwrap(), after_post);
        }
    }

    // Unknown feature key is still rejected with 400 and no write.
    for method in ["PUT", "POST"] {
        let mut payload = default_config();
        payload["features"]["extra"] = json!(true);
        let reply = http(
            port,
            method,
            "/api/config",
            &host,
            &[
                ("Origin", &origin_for(&host)),
                ("Sec-Fetch-Site", "same-origin"),
                ("X-Vls-Token", &token),
            ],
            &serde_json::to_vec(&payload).unwrap(),
        );
        assert_eq!(reply.status, 400, "{method} unknown key: {}", reply.text());
        let body = reply.json();
        assert!(body["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f.as_str() == Some("features.extra")));
        assert_eq!(fs::read(&config_path).unwrap(), after_post);
    }

    // Explicit diagnostics=false flows through both endpoints and full JSON.
    let disabled = common::config_value_with_diagnostics(4, false, true, true, true, false, "auto");
    let reply = put_config(port, &token, &disabled);
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.json()["config"]["features"]["diagnostics"], false);
    let reply = post_config(port, &token, &disabled);
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.json()["config"]["features"]["diagnostics"], false);
    let disk_value: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    assert_eq!(disk_value["features"]["diagnostics"], false);
    assert_eq!(
        disk_value.as_object().unwrap()["features"]
            .as_object()
            .unwrap()
            .len(),
        7
    );
    // silence unused variables kept for byte comparisons clarity
    let _ = (after_put, after_post);
}

#[test]
fn test_navigation_workspace_http_compat_gui_and_validation() {
    let dir = TempDir::new("gui-nav-ws");
    let config_path = dir.join("config.json");
    // Legacy 3-switch file on disk: navigation and workspace default silently.
    let legacy_disk = legacy_config_value(2, false, false, true, true, "verilog");
    fs::write(&config_path, serde_json::to_vec(&legacy_disk).unwrap()).unwrap();
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;
    let host = host_ip(port);
    let token = get_token(port);

    let get = http(port, "GET", "/api/config", &host, &[], &[]);
    assert_eq!(get.status, 200, "{}", get.text());
    let body = get.json();
    assert_eq!(body["persisted"], true);
    assert!(body["warning"].is_null(), "warning: {}", get.text());
    assert_eq!(body["config"]["features"]["navigation"], true);
    assert_eq!(body["config"]["features"].as_object().unwrap().len(), 7);
    assert_eq!(
        body["config"]["workspace"],
        json!({ "includePaths": [], "filelist": "" })
    );

    // GUI page includes the new navigation and workspace controls/JS.
    let page = http(port, "GET", "/", &host, &[], &[]);
    assert_eq!(page.status, 200);
    let html = page.text();
    for needle in [
        "feature-navigation",
        "feature-refactor",
        "workspace-include-paths",
        "workspace-filelist",
        "config.workspace",
        "config.features.navigation",
    ] {
        assert!(html.contains(needle), "GUI page missing {needle}");
    }

    // PUT legacy 3-switch payload: accepted, navigation + workspace default to canonical.
    let legacy_put = legacy_config_value(3, true, true, false, true, "auto");
    let reply = put_config(port, &token, &legacy_put);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let body = reply.json();
    assert_eq!(body["config"]["features"]["navigation"], true);
    assert_eq!(body["config"]["features"].as_object().unwrap().len(), 7);
    assert_eq!(
        body["config"]["workspace"],
        json!({ "includePaths": [], "filelist": "" })
    );
    let disk_value: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    assert_eq!(disk_value["features"]["navigation"], true);
    assert_eq!(disk_value["features"].as_object().unwrap().len(), 7);
    assert_eq!(
        disk_value["workspace"],
        json!({ "includePaths": [], "filelist": "" })
    );

    // POST legacy 4-switch payload (diagnostics but no navigation/workspace).
    let mut legacy4 = legacy_config_value(6, false, false, false, false, "systemverilog");
    legacy4["features"]["diagnostics"] = json!(false);
    let reply = post_config(port, &token, &legacy4);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let body = reply.json();
    assert_eq!(body["config"]["features"]["diagnostics"], false);
    assert_eq!(body["config"]["features"]["navigation"], true);
    assert_eq!(body["config"]["features"].as_object().unwrap().len(), 7);
    assert_eq!(
        body["config"]["workspace"],
        json!({ "includePaths": [], "filelist": "" })
    );

    // Valid workspace forms accepted; explicit navigation false flows through.
    let mut valid_ws_payload = config_value(4, false, true, true, true, "auto");
    valid_ws_payload["features"]["navigation"] = json!(false);
    valid_ws_payload["workspace"] = json!({});
    let reply = put_config(port, &token, &valid_ws_payload);
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.json()["config"]["features"]["navigation"], false);
    assert_eq!(
        reply.json()["config"]["workspace"],
        json!({ "includePaths": [], "filelist": "" })
    );

    let max_paths: Vec<String> = (0..64).map(|i| format!("inc/{i}")).collect();
    let mut max_payload = config_value(4, false, true, true, true, "auto");
    max_payload["workspace"] = json!({ "includePaths": max_paths });
    let reply = post_config(port, &token, &max_payload);
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(
        reply.json()["config"]["workspace"]["includePaths"]
            .as_array()
            .unwrap()
            .len(),
        64
    );
    assert_eq!(reply.json()["config"]["workspace"]["filelist"], "");

    // Baseline for strict rejection disk-hash preservation checks.
    let baseline_payload = config_value(4, false, true, true, true, "auto");
    let reply = put_config(port, &token, &baseline_payload);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let baseline_disk = fs::read(&config_path).unwrap();

    let mut too_many = max_paths.clone();
    too_many.push("inc/extra".to_string());
    let mut matrix: Vec<(Value, &str)> = Vec::new();

    for bad in [json!("true"), json!(1), json!(null), json!([])] {
        let mut p = default_config();
        p["features"]["navigation"] = bad;
        matrix.push((p, "features.navigation"));
    }
    for bad in [json!("true"), json!(0), json!(null), json!([])] {
        let mut p = default_config();
        p["features"]["refactor"] = bad;
        matrix.push((p, "features.refactor"));
    }
    for ws in [
        json!({ "includePaths": too_many }),
        json!({ "includePaths": [""] }),
        json!({ "includePaths": ["   "] }),
        json!({ "includePaths": ["ok", 3] }),
        json!({ "includePaths": "not-array" }),
        json!({ "filelist": "   " }),
        json!({ "filelist": 7 }),
        json!({ "filelist": null }),
        json!({ "extra": true }),
        json!([1, 2]),
    ] {
        let mut p = default_config();
        p["workspace"] = ws.clone();
        let field = if ws.get("includePaths").is_some() {
            "workspace.includePaths"
        } else if ws.get("filelist").is_some() {
            "workspace.filelist"
        } else if ws.get("extra").is_some() {
            "workspace.extra"
        } else {
            "workspace"
        };
        matrix.push((p, field));
    }

    for (payload, expected_field) in matrix {
        for method in ["PUT", "POST"] {
            let reply = http(
                port,
                method,
                "/api/config",
                &host,
                &[
                    ("Origin", &origin_for(&host)),
                    ("Sec-Fetch-Site", "same-origin"),
                    ("X-Vls-Token", &token),
                    ("Content-Type", "application/json"),
                ],
                &serde_json::to_vec(&payload).unwrap(),
            );
            assert_eq!(
                reply.status,
                400,
                "{method} invalid payload {payload}: {}",
                reply.text()
            );
            let body = reply.json();
            assert!(
                body["fields"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|f| f.as_str() == Some(expected_field)),
                "{method} expected field {expected_field}, got {body}"
            );
            assert_eq!(
                fs::read(&config_path).unwrap(),
                baseline_disk,
                "{method} rejected payload must not modify disk: {payload}"
            );
        }
    }

    // Tolerant disk read for navigation/workspace: invalid fields warn and fall
    // back while valid siblings are preserved; unknown workspace keys ignored.
    fs::write(
        &config_path,
        br#"{
            "features": {
                "semanticTokens": true,
                "completion": true,
                "formatting": true,
                "diagnostics": true,
                "navigation": "bad"
            },
            "workspace": {
                "includePaths": ["rtl/inc"],
                "filelist": "   ",
                "unknown": 1
            }
        }"#,
    )
    .unwrap();
    let get = http(port, "GET", "/api/config", &host, &[], &[]);
    assert_eq!(get.status, 200, "{}", get.text());
    let body = get.json();
    let warning = body["warning"].as_str().expect("warning expected");
    assert!(warning.contains("features.navigation"), "{warning}");
    assert!(warning.contains("workspace.filelist"), "{warning}");
    assert_eq!(body["config"]["features"]["navigation"], true);
    assert_eq!(body["config"]["features"]["refactor"], true);
    assert_eq!(
        body["config"]["workspace"],
        json!({ "includePaths": ["rtl/inc"], "filelist": "" })
    );
}

#[test]
fn test_concurrent_save_and_reset_consistency() {
    let dir = TempDir::new("gui-concurrent-reset");
    let config_path = dir.join("config.json");
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;
    let token = get_token(port);
    let configs = concurrent_test_configs();

    // Every thread's last operation (round 7) is a successful reset, so in any
    // serialization of the locked write/reset operations the final operation is
    // a reset: the config file MUST be absent at the end.
    let mut handles = Vec::new();
    for t in 0..3usize {
        let configs = configs.clone();
        let token = token.clone();
        handles.push(thread::spawn(move || {
            for round in 0..8usize {
                let idx = (t * 8 + round) % configs.len();
                if round % 4 == 3 {
                    let reply = reset_config(port, &token);
                    assert_eq!(reply.status, 200, "reset failed: {}", reply.text());
                    let body = reply.json();
                    assert_eq!(body["persisted"], false);
                    assert_eq!(body["config"], default_config());
                } else {
                    let (value, _, _) = configs[idx].clone();
                    let reply = if (t + round) % 2 == 0 {
                        put_config(port, &token, &value)
                    } else {
                        post_config(port, &token, &value)
                    };
                    assert_eq!(reply.status, 200, "save failed: {}", reply.text());
                    let body = reply.json();
                    assert_eq!(body["persisted"], true);
                    assert_eq!(body["config"], value);
                }
            }
        }));
    }
    for handle in handles {
        handle.join().expect("worker thread panicked");
    }

    assert!(
        !config_path.exists(),
        "all threads ended with a successful reset; config file must not exist"
    );
    let state = http(port, "GET", "/api/config", &host_ip(port), &[], &[]);
    assert_eq!(state.status, 200);
    assert_eq!(state.json()["persisted"], false);
    assert_eq!(state.json()["config"], default_config());
    assert_no_temp_files(&dir.path);
}

#[test]
fn test_concurrent_saves_end_with_one_complete_saved_config() {
    let dir = TempDir::new("gui-concurrent-save");
    let config_path = dir.join("config.json");
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;
    let token = get_token(port);
    let configs = concurrent_test_configs();

    // Every operation is a successful save of a distinct complete legal config,
    // so the final file must exist and equal one complete save byte-for-byte
    // (consistent with a serial order whose final operation is that save).
    let mut handles = Vec::new();
    for t in 0..3usize {
        let configs = configs.clone();
        let token = token.clone();
        handles.push(thread::spawn(move || {
            let mut saved: Vec<(Value, AppConfig, String)> = Vec::new();
            for round in 0..8usize {
                let idx = (t * 8 + round) % configs.len();
                let (value, parsed, storage) = configs[idx].clone();
                let reply = if (t + round) % 2 == 0 {
                    put_config(port, &token, &value)
                } else {
                    post_config(port, &token, &value)
                };
                assert_eq!(reply.status, 200, "save failed: {}", reply.text());
                let body = reply.json();
                assert_eq!(body["persisted"], true);
                assert!(body["warning"].is_null());
                assert_eq!(body["config"], value);
                saved.push((value, parsed, storage));
            }
            saved
        }));
    }
    let all_saved: Vec<(Value, AppConfig, String)> = handles
        .into_iter()
        .flat_map(|h| h.join().expect("worker thread panicked"))
        .collect();

    assert!(config_path.exists(), "save-ending concurrency must leave a file");
    let bytes = fs::read(&config_path).unwrap();
    let on_disk = AppConfig::parse_strict_json(&bytes)
        .expect("final disk file must be a complete legal config");
    let report = load_config_report(&config_path);
    assert!(report.persisted);
    assert!(report.warning.is_none(), "{:?}", report.warning);
    assert_eq!(report.effective, on_disk);
    assert!(
        all_saved
            .iter()
            .any(|(value, parsed, storage)| value == &on_disk.to_json_value()
                && parsed == &on_disk
                && storage.as_bytes() == bytes.as_slice()),
        "final bytes are not an exact complete save from a successful response"
    );
    let state = http(port, "GET", "/api/config", &host_ip(port), &[], &[]);
    assert_eq!(state.status, 200);
    let state_json = state.json();
    assert_eq!(state_json["persisted"], true);
    assert!(state_json["warning"].is_null());
    assert_eq!(state_json["config"], on_disk.to_json_value());
    assert_no_temp_files(&dir.path);
}

#[test]
fn test_write_endpoints_full_origin_and_token_negative_matrix() {
    let dir = TempDir::new("gui-write-matrix");
    let config_path = dir.join("config.json");
    let initial = AppConfig {
        format: FormatSettings {
            indent_width: 3,
            use_tabs: false,
            align_ports: false,
            align_assignments: false,
            space_around_operators: false,
            indent_comments: false,
            align_comments: false,
        },
        ..AppConfig::default()
    };
    save_config_atomic(&config_path, &initial).unwrap();
    let old_bytes = fs::read(&config_path).unwrap();
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;
    let host = host_ip(port);
    let local = host_local(port);
    let origin_ip = origin_for(&host);
    let origin_local = origin_for(&local);
    let token = get_token(port);
    let new_cfg = config_value(6, true, false, true, true, "verilog");
    let new_body = serde_json::to_vec(&new_cfg).unwrap();

    let endpoints: [(&str, &str, &str, Vec<u8>); 3] = [
        ("PUT /api/config", "PUT", "/api/config", new_body.clone()),
        ("POST /api/config", "POST", "/api/config", new_body.clone()),
        (
            "POST /api/config/reset",
            "POST",
            "/api/config/reset",
            Vec::new(),
        ),
    ];

    struct Case<'a> {
        label: &'a str,
        host: String,
        origin: Option<String>,
        site: Option<&'a str>,
        token: Option<&'a str>,
    }

    for (endpoint, method, path, payload) in &endpoints {
        let cases = vec![
            Case {
                label: "invalid Host",
                host: format!("evil.example:{port}"),
                origin: Some(origin_ip.clone()),
                site: Some("same-origin"),
                token: Some(&token),
            },
            Case {
                label: "wrong-port Host",
                host: format!("127.0.0.1:{}", port.wrapping_add(1)),
                origin: Some(origin_ip.clone()),
                site: Some("same-origin"),
                token: Some(&token),
            },
            Case {
                label: "foreign Origin",
                host: host.clone(),
                origin: Some("http://evil.example".to_string()),
                site: Some("same-origin"),
                token: Some(&token),
            },
            Case {
                label: "cross Origin localhost with 127 Host",
                host: host.clone(),
                origin: Some(origin_local.clone()),
                site: Some("same-origin"),
                token: Some(&token),
            },
            Case {
                label: "cross Origin 127 with localhost Host",
                host: local.clone(),
                origin: Some(origin_ip.clone()),
                site: Some("same-origin"),
                token: Some(&token),
            },
            Case {
                label: "cross-site Sec-Fetch-Site",
                host: host.clone(),
                origin: Some(origin_ip.clone()),
                site: Some("cross-site"),
                token: Some(&token),
            },
            Case {
                label: "missing X-Vls-Token",
                host: host.clone(),
                origin: Some(origin_ip.clone()),
                site: Some("same-origin"),
                token: None,
            },
            Case {
                label: "wrong X-Vls-Token",
                host: host.clone(),
                origin: Some(origin_ip.clone()),
                site: Some("same-origin"),
                token: Some("deadbeef"),
            },
        ];

        for case in &cases {
            let mut builder = RequestBuilder::new(port, method, path)
                .host(case.host.clone())
                .body(payload.clone());
            if let Some(origin) = &case.origin {
                builder = builder.header("Origin", origin.clone());
            }
            if let Some(site) = case.site {
                builder = builder.header("Sec-Fetch-Site", site);
            }
            if let Some(tok) = case.token {
                builder = builder.header("X-Vls-Token", tok);
            }
            if !payload.is_empty() {
                builder = builder.header("Content-Type", "application/json");
            }
            let reply = raw_exchange(port, &builder.build());
            assert_eq!(
                reply.status,
                403,
                "{endpoint} / {} expected 403, got {} ({})",
                case.label,
                reply.status,
                reply.text()
            );
            assert_eq!(
                fs::read(&config_path).unwrap(),
                old_bytes,
                "{endpoint} / {} changed disk bytes",
                case.label
            );
            assert!(
                config_path.exists(),
                "{endpoint} / {} must not delete the config file",
                case.label
            );
        }

        // Missing Host is also a single-factor 403 for every write endpoint.
        let mut builder = RequestBuilder::new(port, method, path)
            .no_host()
            .body(payload.clone())
            .header("Origin", origin_ip.clone())
            .header("Sec-Fetch-Site", "same-origin")
            .header("X-Vls-Token", token.clone());
        if !payload.is_empty() {
            builder = builder.header("Content-Type", "application/json");
        }
        let reply = raw_exchange(port, &builder.build());
        assert_eq!(
            reply.status,
            403,
            "{endpoint} / missing Host expected 403, got {} ({})",
            reply.status,
            reply.text()
        );
        assert_eq!(
            fs::read(&config_path).unwrap(),
            old_bytes,
            "{endpoint} / missing Host changed disk bytes"
        );
        assert!(
            config_path.exists(),
            "{endpoint} / missing Host must not delete the config file"
        );
    }

    // Positive controls: each write endpoint succeeds with fully valid headers.
    let put = put_config(port, &token, &new_cfg);
    assert_eq!(put.status, 200, "{}", put.text());
    let post = post_config(port, &token, &new_cfg);
    assert_eq!(post.status, 200, "{}", post.text());
    let reset = reset_config(port, &token);
    assert_eq!(reset.status, 200, "{}", reset.text());
    assert_eq!(reset.json()["persisted"], false);
    assert!(!config_path.exists());
}
