mod common;

use std::ffi::OsString;
use std::io::Read;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use common::{bin_path, http, run_binary, GuiProcess, TempDir};

fn os_args(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

fn launch_gui(args: &[&str], config: Option<&Path>, envs: &[(&str, &Path)]) -> GuiProcess {
    let mut cmd = Command::new(bin_path());
    cmd.args(args);
    if let Some(path) = config {
        cmd.arg("--config").arg(path);
    }
    cmd.env_remove("VERILOG_LS_CONFIG");
    for (name, value) in envs {
        cmd.env(name, value);
    }
    GuiProcess::launch(cmd)
}

fn config_path_of(port: u16) -> String {
    let host = format!("127.0.0.1:{port}");
    let reply = http(port, "GET", "/api/config", &host, &[], &[]);
    assert_eq!(reply.status, 200, "{}", reply.text());
    reply.json()["configPath"]
        .as_str()
        .expect("configPath string")
        .to_string()
}

#[test]
fn test_help_and_cli_error_contracts() {
    for help_arg in ["--help", "-h"] {
        let out = run_binary(&os_args(&[help_arg]), &[], &[]);
        assert!(out.status.success(), "{help_arg} should exit 0");
        assert_eq!(out.status.code(), Some(0));
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("USAGE"), "usage missing: {stdout}");
        assert!(stdout.contains("--gui"));
        assert!(stdout.contains("--config"));
        assert!(stdout.contains("--port"));
        assert!(stdout.contains("--no-open"));
        assert!(stdout.contains("VERILOG_LS_CONFIG"));
    }

    let failure_cases: Vec<(&str, Vec<&str>)> = vec![
        ("--port without --gui", vec!["--port", "0"]),
        ("--no-open without --gui", vec!["--no-open"]),
        ("both GUI-only options without GUI", vec!["--port", "0", "--no-open"]),
        ("unknown option", vec!["--unknown"]),
        ("unknown positional", vec!["not-a-mode"]),
        ("--gui unknown option", vec!["--gui", "--bogus"]),
        ("--config missing value", vec!["--config"]),
        ("--config missing value before option", vec!["--gui", "--config", "--no-open"]),
        ("--config empty value", vec!["--gui", "--config="]),
        ("--port missing value", vec!["--gui", "--port"]),
        ("--port non numeric", vec!["--gui", "--port", "abc"]),
        ("--port negative", vec!["--gui", "--port", "-1"]),
        ("--port too large", vec!["--gui", "--port", "65536"]),
        ("--port empty equals", vec!["--gui", "--port="]),
        ("gui alias unknown option", vec!["gui", "--what"]),
    ];

    for (label, args) in failure_cases {
        let out = run_binary(&os_args(&args), &[], &[]);
        assert!(
            !out.status.success(),
            "{label} should exit non-zero, args={args:?}"
        );
        assert_ne!(out.status.code(), Some(0));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.trim().is_empty(),
            "{label} should print a readable error to stderr"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("http://"),
            "{label} must not start GUI: {stdout}"
        );
    }
}

#[test]
fn test_port_occupied_fails_with_readable_error() {
    let dir = TempDir::new("cli-port-busy");
    let config = dir.join("config.json");
    let holder = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = holder.local_addr().unwrap().port();

    let mut child = Command::new(bin_path())
        .args(["--gui", "--port", &port.to_string(), "--no-open", "--config"])
        .arg(&config)
        .env("VERILOG_LS_CONFIG", &config)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn GUI with busy port");

    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("GUI process unexpectedly stayed alive on occupied port {port}");
            }
            None => thread::sleep(Duration::from_millis(20)),
        }
    };

    let mut stdout = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout);
    }
    let mut stderr = String::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut stderr);
    }
    drop(holder);

    assert!(!status.success(), "busy port must exit non-zero");
    assert!(
        !stderr.trim().is_empty(),
        "busy port must print readable stderr error"
    );
    assert!(
        !stdout.contains("http://"),
        "busy port must not print a URL: {stdout}"
    );
    assert!(
        stderr.contains(&port.to_string()) || stderr.to_ascii_lowercase().contains("bind"),
        "stderr should explain bind failure: {stderr}"
    );
}

#[test]
fn test_gui_alias_and_config_path_precedence() {
    let dir = TempDir::new("cli-precedence");
    let fake_config_root = dir.join("fake-config-root");
    let cli_config = dir.join("cli.json");
    let env_config = dir.join("env.json");
    let default_config = fake_config_root
        .join("verilog-lang-server")
        .join("config.json");

    // 1. `gui` subcommand alias starts the GUI and prints full URL.
    let alias_gui = {
        let mut cmd = Command::new(bin_path());
        cmd.args(["gui", "--port", "0", "--no-open", "--config"])
            .arg(&cli_config)
            .env_remove("VERILOG_LS_CONFIG");
        GuiProcess::launch(cmd)
    };
    assert!(alias_gui.url.starts_with("http://127.0.0.1:"));
    assert!(alias_gui.url.ends_with('/'));
    assert_eq!(config_path_of(alias_gui.port), cli_config.to_string_lossy());

    // Environment override shared by both OS variants.
    let simulated_default_envs: Vec<(&str, &Path)> = if cfg!(windows) {
        vec![("APPDATA", &fake_config_root), ("USERPROFILE", &fake_config_root)]
    } else {
        vec![("XDG_CONFIG_HOME", &fake_config_root), ("HOME", &fake_config_root)]
    };

    // 2. No CLI --config, no VERILOG_LS_CONFIG -> config.json next to the executable.
    let exe_default_config = Path::new(bin_path()).parent().unwrap().join("config.json");
    let default_gui = launch_gui(
        &["--gui", "--port", "0", "--no-open"],
        None,
        &simulated_default_envs,
    );
    assert_eq!(
        config_path_of(default_gui.port),
        exe_default_config.to_string_lossy(),
        "default config path should sit next to the running executable"
    );

    // 3. VERILOG_LS_CONFIG overrides the simulated OS default dir.
    let mut env_with_config = simulated_default_envs.clone();
    env_with_config.push(("VERILOG_LS_CONFIG", &env_config));
    let env_gui = launch_gui(
        &["--gui", "--port", "0", "--no-open"],
        None,
        &env_with_config,
    );
    assert_eq!(
        config_path_of(env_gui.port),
        env_config.to_string_lossy(),
        "VERILOG_LS_CONFIG should override default directory"
    );

    // 4. CLI --config overrides both VERILOG_LS_CONFIG and default directory.
    let cli_gui = launch_gui(
        &["--gui", "--port", "0", "--no-open"],
        Some(&cli_config),
        &env_with_config,
    );
    assert_eq!(
        config_path_of(cli_gui.port),
        cli_config.to_string_lossy(),
        "--config should win over VERILOG_LS_CONFIG"
    );

    // 5. --port=<u16> equals form also works (bind a specific free port).
    let probe = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let free_port = probe.local_addr().unwrap().port();
    drop(probe);
    let port_arg = format!("--port={free_port}");
    let mut cmd = Command::new(bin_path());
    cmd.args(["--gui", &port_arg, "--no-open", "--config"])
        .arg(&cli_config)
        .env_remove("VERILOG_LS_CONFIG");
    let fixed_port_gui = GuiProcess::launch(cmd);
    assert_eq!(fixed_port_gui.port, free_port);
    assert!(fixed_port_gui
        .url
        .contains(&format!("http://127.0.0.1:{free_port}/")));
    assert_eq!(
        config_path_of(fixed_port_gui.port),
        cli_config.to_string_lossy()
    );

    // None of these launches touched the real host config location.
    assert!(!default_config.exists());
}

#[test]
fn test_lsp_mode_uses_config_path_priority_without_gui() {
    // Spawn the LSP with only VERILOG_LS_CONFIG pointing into a temp dir,
    // initialize with indentWidth 4, then write indentWidth 2 through the
    // filesystem (no GUI) and verify the next request picks it up.
    use common::LspClient;
    use serde_json::json;

    let dir = TempDir::new("cli-lsp-env");
    let env_config = dir.join("env-config.json");
    let default_config = dir.join("fake-default").join("config.json");

    // LspClient passes --config; verify CLI config isolation first via helper.
    let cli_config = dir.join("cli-config.json");
    std::fs::write(
        &cli_config,
        serde_json::to_vec(&common::config_value(2, false, true, true, true, "auto")).unwrap(),
    )
    .unwrap();
    let mut lsp = LspClient::spawn(&cli_config);
    lsp.initialize(json!({ "format": { "indentWidth": 4, "useTabs": false } }));
    let uri = "file:///workspace/cli.v";
    lsp.open(uri, "verilog", "module m;\nwire a;\nendmodule\n");
    assert_eq!(
        lsp.format_new_text(uri, 4, true).as_deref(),
        Some("module m;\n  wire a;\nendmodule\n")
    );
    lsp.shutdown();

    // Now spawn without CLI --config but with VERILOG_LS_CONFIG and simulated
    // default OS config directory pointing elsewhere; env config must win.
    let mut cmd = Command::new(bin_path());
    cmd.env_remove("VERILOG_LS_CONFIG");
    cmd.env("VERILOG_LS_CONFIG", &env_config);
    if cfg!(windows) {
        let fake_root = dir.join("fake-default");
        cmd.env("APPDATA", &fake_root);
        cmd.env("USERPROFILE", &fake_root);
    } else {
        let fake_xdg = dir.join("fake-default");
        cmd.env("XDG_CONFIG_HOME", &fake_xdg);
        cmd.env("HOME", &fake_xdg);
    }
    assert!(!default_config.exists());

    // Use a minimal inline LSP exchange to avoid LspClient's forced --config.
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::Stdio;
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let send = |stdin: &mut std::process::ChildStdin, msg: serde_json::Value| {
        let body = serde_json::to_string(&msg).unwrap();
        write!(stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
        stdin.flush().unwrap();
    };
    let read_msg = |stdout: &mut BufReader<std::process::ChildStdout>| -> serde_json::Value {
        loop {
            let mut len = None;
            loop {
                let mut line = String::new();
                let n = stdout.read_line(&mut line).unwrap();
                assert!(n > 0, "unexpected EOF from LSP");
                let t = line.trim_end_matches(['\r', '\n']);
                if t.is_empty() {
                    break;
                }
                if let Some(rest) = t.strip_prefix("Content-Length:") {
                    len = Some(rest.trim().parse::<usize>().unwrap());
                }
            }
            let mut buf = vec![0u8; len.unwrap()];
            stdout.read_exact(&mut buf).unwrap();
            let msg: serde_json::Value = serde_json::from_slice(&buf).unwrap();
            if msg.get("id").is_some() && msg.get("method").is_none() {
                return msg;
            }
            // Skip server-to-client notifications such as publishDiagnostics.
        }
    };

    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "processId": null, "rootUri": null, "capabilities": {},
                "initializationOptions": { "format": { "indentWidth": 4, "useTabs": false } }
            }
        }),
    );
    let init = read_msg(&mut stdout);
    assert_eq!(init["id"], 1);
    send(
        &mut stdin,
        json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
    );
    let uri = "file:///workspace/env.v";
    let text = "module m;\nwire a;\nendmodule\n";
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0", "method": "textDocument/didOpen",
            "params": { "textDocument": {
                "uri": uri, "languageId": "verilog", "version": 1, "text": text
            }}
        }),
    );
    let format_request = |id: i64| {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "textDocument/formatting",
            "params": {
                "textDocument": { "uri": uri },
                "options": { "tabSize": 4, "insertSpaces": true }
            }
        })
    };
    send(&mut stdin, format_request(2));
    let resp = read_msg(&mut stdout);
    assert_eq!(resp["id"], 2);
    assert_eq!(resp["result"][0]["newText"], "module m;\n    wire a;\nendmodule\n");

    // Write env config file externally (no GUI); next request sees 2 spaces.
    std::fs::write(
        &env_config,
        serde_json::to_vec(&common::config_value(2, false, true, true, true, "auto")).unwrap(),
    )
    .unwrap();
    send(&mut stdin, format_request(3));
    let resp = read_msg(&mut stdout);
    assert_eq!(resp["id"], 3);
    assert_eq!(resp["result"][0]["newText"], "module m;\n  wire a;\nendmodule\n");
    assert!(!default_config.exists(), "default dir must not be written/read");

    send(
        &mut stdin,
        json!({ "jsonrpc": "2.0", "id": 4, "method": "shutdown", "params": null }),
    );
    let shut = read_msg(&mut stdout);
    assert_eq!(shut["id"], 4);
    send(
        &mut stdin,
        json!({ "jsonrpc": "2.0", "method": "exit", "params": null }),
    );
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "clean LSP shutdown exit code: {status}");
}
