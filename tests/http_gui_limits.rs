mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use verilog_lang_server::config::{
    save_config_atomic, AppConfig, DialectMode, FormatSettings, CONFIG_FILE_NAME,
};
use verilog_lang_server::dialect::Dialect;
use verilog_lang_server::gui::{
    resolve_preview_dialect, CONNECTION_TIMEOUT, MAX_BODY_BYTES, MAX_CONNECTIONS, MAX_HEADER_BYTES,
};

use common::{
    config_value, default_config, get_token, http, preview, raw_exchange, read_http_reply,
    GuiProcess, RequestBuilder, TempDir,
};

fn host_ip(port: u16) -> String {
    format!("127.0.0.1:{port}")
}

fn origin_for(host: &str) -> String {
    format!("http://{host}")
}

#[test]
fn test_fixed_limits_and_malformed_http_robustness() {
    assert_eq!(MAX_HEADER_BYTES, 8192);
    assert_eq!(MAX_BODY_BYTES, 65536);
    assert_eq!(MAX_CONNECTIONS, 16);
    assert_eq!(CONNECTION_TIMEOUT, Duration::from_secs(5));

    let dir = TempDir::new("gui-limits");
    let config_path = dir.join(CONFIG_FILE_NAME);
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;
    let host = host_ip(port);
    let origin = origin_for(&host);
    let token = get_token(port);

    // --- Body limit boundary: exactly 65536 bytes is accepted ---
    let cfg5 = config_value(5, false, true, true, true, "auto");
    let mut body_65536 = serde_json::to_vec(&cfg5).unwrap();
    assert!(body_65536.len() < 65536);
    body_65536.resize(65536, b' ');
    assert_eq!(body_65536.len(), 65536);
    let raw = RequestBuilder::new(port, "PUT", "/api/config")
        .header("Origin", &origin)
        .header("Sec-Fetch-Site", "same-origin")
        .header("X-Vls-Token", &token)
        .header("Content-Type", "application/json")
        .body(body_65536)
        .build();
    let reply = raw_exchange(port, &raw);
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.json()["config"]["format"]["indentWidth"], 5);
    let saved_bytes = fs::read(&config_path).unwrap();

    // --- 65537 bytes is rejected with 413 and does not touch disk ---
    let cfg2 = config_value(2, true, false, false, false, "verilog");
    let mut body_65537 = serde_json::to_vec(&cfg2).unwrap();
    body_65537.resize(65537, b' ');
    assert_eq!(body_65537.len(), 65537);
    let raw = RequestBuilder::new(port, "PUT", "/api/config")
        .header("Origin", &origin)
        .header("Sec-Fetch-Site", "same-origin")
        .header("X-Vls-Token", &token)
        .body(body_65537.clone())
        .build();
    let reply = raw_exchange(port, &raw);
    assert_eq!(reply.status, 413, "{}", reply.text());
    assert_eq!(fs::read(&config_path).unwrap(), saved_bytes);

    // Preview endpoint obeys the same 65537 -> 413 limit.
    let mut preview_body = serde_json::to_vec(&json!({
        "code": "module m;\nendmodule\n",
        "format": { "indentWidth": 2, "useTabs": false },
        "dialect": { "mode": "auto" }
    }))
    .unwrap();
    preview_body.resize(65537, b' ');
    let raw = RequestBuilder::new(port, "POST", "/api/preview")
        .header("Origin", &origin)
        .body(preview_body)
        .build();
    assert_eq!(raw_exchange(port, &raw).status, 413);
    assert_eq!(fs::read(&config_path).unwrap(), saved_bytes);
    assert!(config_path.exists());

    // Oversized declared Content-Length is rejected before reading any body.
    let raw = RequestBuilder::new(port, "PUT", "/api/config")
        .header("Origin", &origin)
        .header("X-Vls-Token", &token)
        .content_length(10_000_000)
        .build();
    assert_eq!(raw_exchange(port, &raw).status, 413);
    assert_eq!(fs::read(&config_path).unwrap(), saved_bytes);

    // --- Header limit: exactly 8192 bytes allowed, 8193 rejected with 431 ---
    let build_head = |total: usize| -> Vec<u8> {
        let prefix = format!(
            "GET /api/config HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nX-Pad: "
        );
        let suffix = "\r\n\r\n";
        assert!(prefix.len() + suffix.len() < total);
        let pad = total - prefix.len() - suffix.len();
        let mut raw = prefix.into_bytes();
        raw.extend(std::iter::repeat(b'a').take(pad));
        raw.extend_from_slice(suffix.as_bytes());
        assert_eq!(raw.len(), total);
        raw
    };
    let exact = raw_exchange(port, &build_head(8192));
    assert_eq!(exact.status, 200, "8192-byte head must be accepted: {}", exact.text());
    let too_big = raw_exchange(port, &build_head(8193));
    assert_eq!(too_big.status, 431, "8193-byte head must be 431: {}", too_big.text());
    assert_eq!(
        too_big.header("Content-Type"),
        Some("application/json; charset=utf-8")
    );

    // Much larger header (e.g. 16 KiB) also 431 and server stays alive.
    let mut huge_req = format!("GET / HTTP/1.1\r\nHost: {host}\r\nX-Big: ").into_bytes();
    huge_req.extend(std::iter::repeat(b'x').take(16384));
    huge_req.extend_from_slice(b"\r\n\r\n");
    assert_eq!(raw_exchange(port, &huge_req).status, 431);

    let alive = |port: u16, host: &str| -> bool {
        http(port, "GET", "/api/config", host, &[], &[]).status == 200
    };
    assert!(alive(port, &host));

    // --- Malformed HTTP requests -> 400 and server remains healthy ---
    let malformed: Vec<Vec<u8>> = vec![
        b"GARBAGE\r\n\r\n".to_vec(),
        b"GET /\r\n\r\n".to_vec(),
        format!("GET / HTTP/2.0\r\nHost: {host}\r\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\nHost: {host}\r\nBadHeader\r\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\nHost: {host}\r\nBad Header: x\r\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\nHost: {host}\r\nX-Fold: a\r\n b\r\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\nHost: {host}\r\nContent-Length: abc\r\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\nHost: {host}\r\nContent-Length: -5\r\n\r\n").into_bytes(),
        format!(
            "GET / HTTP/1.1\r\nHost: {host}\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n"
        )
        .into_bytes(),
        format!(
            "GET / HTTP/1.1\r\nHost: {host}\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
        )
        .into_bytes(),
        format!("GET http://127.0.0.1/ HTTP/1.1\r\nHost: {host}\r\n\r\n").into_bytes(),
    ];
    for raw in &malformed {
        let reply = raw_exchange(port, raw);
        assert_eq!(
            reply.status,
            400,
            "expected 400 for {:?}, got {} ({})",
            String::from_utf8_lossy(raw),
            reply.status,
            reply.text()
        );
        assert!(alive(port, &host), "server unhealthy after malformed request");
    }

    // Truncated request (client half-closes mid-head) -> 400, server alive.
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .write_all(format!("GET /api/config HTTP/1.1\r\nHost: {host}\r\n").as_bytes())
        .unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let reply = read_http_reply(&mut stream);
    assert_eq!(reply.status, 400);
    drop(stream);
    assert!(alive(port, &host));

    // Abruptly closed connection with no bytes does not hurt the server.
    {
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        drop(stream);
    }
    assert!(alive(port, &host));

    // 404/405 still behave and server remains alive.
    assert_eq!(http(port, "GET", "/nope", &host, &[], &[]).status, 404);
    assert_eq!(http(port, "POST", "/", &host, &[], &[]).status, 405);
    assert!(alive(port, &host));
}

#[test]
fn test_reset_rejects_truncated_and_non_empty_bodies() {
    let dir = TempDir::new("gui-reset-body");
    let config_path = dir.join(CONFIG_FILE_NAME);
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
    let origin = origin_for(&host);
    let token = get_token(port);

    let assert_unchanged_and_healthy = |label: &str| {
        assert!(config_path.exists(), "{label}: config file was deleted");
        assert_eq!(
            fs::read(&config_path).unwrap(),
            old_bytes,
            "{label}: config bytes changed"
        );
        let reply = http(port, "GET", "/api/config", &host, &[], &[]);
        assert_eq!(reply.status, 200, "{label}: server unhealthy");
        let body = reply.json();
        assert_eq!(body["persisted"], true, "{label}: persisted flag");
        assert_eq!(body["config"]["format"]["indentWidth"], 3);
        assert_eq!(body["config"]["format"]["useTabs"], false);
        let leftover: Vec<_> = fs::read_dir(&dir.path)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp-"))
            .collect();
        assert!(leftover.is_empty(), "{label}: temp files leaked: {leftover:?}");
    };

    // 1. Truncated reset: complete head declares Content-Length: 1, then the
    // client half-closes without sending the body byte.
    let raw_head = format!(
        "POST /api/config/reset HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nSec-Fetch-Site: same-origin\r\nX-Vls-Token: {token}\r\nContent-Length: 1\r\nConnection: close\r\n\r\n"
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(raw_head.as_bytes()).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let reply = read_http_reply(&mut stream);
    drop(stream);
    assert_eq!(reply.status, 400, "truncated reset: {}", reply.text());
    assert_unchanged_and_healthy("truncated reset");

    // 2. Non-empty reset bodies (Content-Length declared) are rejected with
    // 400 and must not delete or modify the config file.
    for body in [b"x".to_vec(), b"{\"keep\":true}".to_vec()] {
        let raw = RequestBuilder::new(port, "POST", "/api/config/reset")
            .header("Origin", &origin)
            .header("Sec-Fetch-Site", "same-origin")
            .header("X-Vls-Token", &token)
            .body(body)
            .build();
        let reply = raw_exchange(port, &raw);
        assert_eq!(reply.status, 400, "non-empty reset: {}", reply.text());
        assert_unchanged_and_healthy("non-empty reset");
    }

    // 3. Legal empty body (no Content-Length) resets with 200 and deletes file.
    let raw = RequestBuilder::new(port, "POST", "/api/config/reset")
        .header("Origin", &origin)
        .header("Sec-Fetch-Site", "same-origin")
        .header("X-Vls-Token", &token)
        .build();
    let reply = raw_exchange(port, &raw);
    assert_eq!(reply.status, 200, "empty reset: {}", reply.text());
    let body = reply.json();
    assert_eq!(body["persisted"], false);
    assert!(body["warning"].is_null());
    assert_eq!(body["config"], default_config());
    assert!(!config_path.exists(), "empty reset must delete config file");

    // 3b. Legal explicit Content-Length: 0 also returns 200 and deletes file.
    save_config_atomic(&config_path, &initial).unwrap();
    let raw = RequestBuilder::new(port, "POST", "/api/config/reset")
        .header("Origin", &origin)
        .header("Sec-Fetch-Site", "same-origin")
        .header("X-Vls-Token", &token)
        .header("Content-Length", "0")
        .build();
    let reply = raw_exchange(port, &raw);
    assert_eq!(
        reply.status,
        200,
        "Content-Length: 0 reset: {}",
        reply.text()
    );
    assert!(!config_path.exists());

    // Server remains healthy after all reset attempts.
    let health = http(port, "GET", "/api/config", &host, &[], &[]);
    assert_eq!(health.status, 200);
    assert_eq!(health.json()["persisted"], false);
    assert_eq!(health.json()["config"], default_config());
}

#[test]
fn test_slow_connection_does_not_block_and_times_out() {
    let dir = TempDir::new("gui-slow");
    let config_path = dir.join("config.json");
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;
    let host = host_ip(port);

    let mut slow = TcpStream::connect(("127.0.0.1", port)).unwrap();
    slow.write_all(b"GET /api/config HTTP/1.1\r\n").unwrap();
    slow.flush().unwrap();

    // While the slow connection is held open, normal requests respond promptly.
    let start = Instant::now();
    let reply = http(port, "GET", "/api/config", &host, &[], &[]);
    let elapsed = start.elapsed();
    assert_eq!(reply.status, 200);
    assert!(
        elapsed < Duration::from_secs(3),
        "normal request blocked by slow connection: {elapsed:?}"
    );

    // A second silent connection also must not block normal traffic.
    let _silent = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let start = Instant::now();
    let reply = http(port, "GET", "/", &host, &[], &[]);
    assert_eq!(reply.status, 200);
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "normal request blocked by silent connection"
    );

    // The slow connection times out and is disconnected after ~5 seconds.
    slow.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
    let timeout_start = Instant::now();
    let mut buf = [0u8; 64];
    let mut total = 0usize;
    loop {
        match slow.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total += n;
                if total > 4096 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let waited = timeout_start.elapsed();
    assert_eq!(total, 0, "timed-out slow connection should receive no body");
    assert!(
        waited >= Duration::from_millis(3500),
        "slow connection closed too early: {waited:?}"
    );
    assert!(
        waited <= Duration::from_secs(8),
        "slow connection not closed by timeout: {waited:?}"
    );

    // Server stays healthy after the slow connection timed out.
    let after = http(port, "GET", "/api/config", &host, &[], &[]);
    assert_eq!(after.status, 200);
    assert_eq!(after.json()["config"], default_config());
}

fn preview_body(code: &str, indent: u32, tabs: bool, mode: &str) -> Value {
    json!({
        "code": code,
        "format": { "indentWidth": indent, "useTabs": tabs },
        "dialect": { "mode": mode }
    })
}

#[test]
fn test_preview_tri_state_defaults_and_validation() {
    let dir = TempDir::new("gui-preview");
    let config_path = dir.join("config.json");
    let gui = GuiProcess::spawn_with_config(&config_path);
    let port = gui.port;

    let source = "module m;\nwire a;\nendmodule\n";
    let formatted_2 = "module m;\n  wire a;\nendmodule\n";
    let tabbed = "module m;\n\twire a;\nendmodule\n";

    // formatted
    let reply = preview(port, &preview_body(source, 2, false, "auto"));
    assert_eq!(reply.status, 200, "{}", reply.text());
    let body = reply.json();
    assert_eq!(body["status"], "formatted");
    assert_eq!(body["changed"], true);
    assert_eq!(body["aborted"], false);
    assert_eq!(body["formatted"], formatted_2);
    assert!(!config_path.exists(), "preview must not write disk");

    // unchanged
    let reply = preview(port, &preview_body(formatted_2, 2, false, "auto"));
    assert_eq!(reply.status, 200);
    let body = reply.json();
    assert_eq!(body["status"], "unchanged");
    assert_eq!(body["changed"], false);
    assert_eq!(body["aborted"], false);
    assert_eq!(body["formatted"], formatted_2);

    // unchanged on empty input
    let reply = preview(port, &preview_body("", 4, false, "auto"));
    assert_eq!(reply.status, 200);
    let body = reply.json();
    assert_eq!(body["status"], "unchanged");
    assert_eq!(body["changed"], false);
    assert_eq!(body["aborted"], false);
    assert_eq!(body["formatted"], "");

    // formatted with tabs
    let reply = preview(port, &preview_body(source, 6, true, "systemverilog"));
    assert_eq!(reply.status, 200);
    let body = reply.json();
    assert_eq!(body["status"], "formatted");
    assert_eq!(body["changed"], true);
    assert_eq!(body["aborted"], false);
    assert_eq!(body["formatted"], tabbed);

    // aborted: unbalanced blocks, conditional directives, unclosed comments
    for bad in [
        "module m;\nbegin\nendmodule\n",
        "module m;\n`ifdef FOO\nwire a;\n`endif\nendmodule\n",
        "module m;\n/* unclosed\nendmodule\n",
    ] {
        for mode in ["auto", "verilog", "systemverilog"] {
            let reply = preview(port, &preview_body(bad, 4, false, mode));
            assert_eq!(reply.status, 200, "mode {mode}: {}", reply.text());
            let body = reply.json();
            assert_eq!(body["status"], "aborted", "bad {bad:?} mode {mode}");
            assert_eq!(body["changed"], false);
            assert_eq!(body["aborted"], true);
            assert_eq!(body["formatted"], bad);
        }
    }
    assert!(!config_path.exists(), "preview must never write disk");

    // Auto context via filename / languageId is accepted and deterministic.
    for body in [
        json!({
            "code": source,
            "format": { "indentWidth": 2, "useTabs": false },
            "dialect": { "mode": "auto" },
            "filename": "top.v",
            "languageId": ""
        }),
        json!({
            "code": source,
            "format": { "indentWidth": 2, "useTabs": false },
            "dialect": { "mode": "auto" },
            "filename": "top.v",
            "languageId": "systemverilog"
        }),
        json!({
            "code": source,
            "format": { "indentWidth": 2, "useTabs": false },
            "dialect": { "mode": "verilog" },
            "filename": "top.sv",
            "languageId": "systemverilog"
        }),
    ] {
        let reply = preview(port, &body);
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert_eq!(reply.json()["formatted"], formatted_2);
    }

    // Invalid preview payloads -> 400 (never 500, no disk writes).
    let invalid: Vec<Vec<u8>> = vec![
        b"".to_vec(),
        b"{broken".to_vec(),
        b"[]".to_vec(),
        serde_json::to_vec(&json!({ "format": { "indentWidth": 2, "useTabs": false }, "dialect": { "mode": "auto" } })).unwrap(),
        serde_json::to_vec(&json!({ "code": 1, "format": { "indentWidth": 2, "useTabs": false }, "dialect": { "mode": "auto" } })).unwrap(),
        serde_json::to_vec(&json!({ "code": "x", "dialect": { "mode": "auto" } })).unwrap(),
        serde_json::to_vec(&json!({ "code": "x", "format": { "indentWidth": 2, "useTabs": false } })).unwrap(),
        serde_json::to_vec(&preview_body("x", 0, false, "auto")).unwrap(),
        serde_json::to_vec(&preview_body("x", 9, false, "auto")).unwrap(),
        serde_json::to_vec(&preview_body("x", 4, false, "bogus")).unwrap(),
        serde_json::to_vec(&json!({ "code": "x", "format": { "indentWidth": 2.5, "useTabs": false }, "dialect": { "mode": "auto" } })).unwrap(),
        serde_json::to_vec(&json!({ "code": "x", "format": { "indentWidth": 2, "useTabs": "no" }, "dialect": { "mode": "auto" } })).unwrap(),
        serde_json::to_vec(&json!({ "code": "x", "format": { "indentWidth": 2, "useTabs": false, "extra": 1 }, "dialect": { "mode": "auto" } })).unwrap(),
        serde_json::to_vec(&json!({ "code": "x", "format": { "indentWidth": 2, "useTabs": false }, "dialect": { "mode": "auto" }, "filename": 5 })).unwrap(),
        serde_json::to_vec(&json!({ "code": "x", "format": { "indentWidth": 2, "useTabs": false }, "dialect": { "mode": "auto" }, "languageId": 5 })).unwrap(),
        serde_json::to_vec(&json!({ "code": "x", "format": { "indentWidth": 2, "useTabs": false }, "dialect": { "mode": "auto" }, "extra": true })).unwrap(),
    ];
    for payload in invalid {
        let reply = preview(port, &serde_json::from_slice::<Value>(&payload).unwrap_or(Value::Null));
        if serde_json::from_slice::<Value>(&payload).is_err() {
            // Build raw request for malformed / empty payloads.
            let host = host_ip(port);
            let origin = origin_for(&host);
            let raw = RequestBuilder::new(port, "POST", "/api/preview")
                .header("Origin", &origin)
                .body(payload)
                .build();
            let reply = raw_exchange(port, &raw);
            assert_eq!(reply.status, 400, "{}", reply.text());
        } else {
            assert_eq!(reply.status, 400, "payload: {}", reply.text());
        }
        assert!(!config_path.exists());
    }

    // resolve_preview_dialect exact rules.
    assert_eq!(
        resolve_preview_dialect(DialectMode::Auto, "", "preview.sv"),
        Dialect::SystemVerilog
    );
    assert_eq!(
        resolve_preview_dialect(DialectMode::Auto, "", "top.v"),
        Dialect::Verilog
    );
    assert_eq!(
        resolve_preview_dialect(DialectMode::Auto, "verilog", "top.sv"),
        Dialect::Verilog
    );
    assert_eq!(
        resolve_preview_dialect(DialectMode::Auto, "systemverilog", "top.v"),
        Dialect::SystemVerilog
    );
    assert_eq!(
        resolve_preview_dialect(DialectMode::Verilog, "systemverilog", "top.sv"),
        Dialect::Verilog
    );
    assert_eq!(
        resolve_preview_dialect(DialectMode::SystemVerilog, "verilog", "top.v"),
        Dialect::SystemVerilog
    );
    assert_eq!(
        resolve_preview_dialect(DialectMode::Auto, "unknown", "top.vh"),
        Dialect::Verilog
    );
    assert_eq!(
        resolve_preview_dialect(DialectMode::Auto, "unknown", "top.svh"),
        Dialect::SystemVerilog
    );

    // Preview-only operations keep the config file absent.
    assert_eq!(
        http(port, "GET", "/api/config", &host_ip(port), &[], &[]).json()["persisted"],
        false
    );
}
