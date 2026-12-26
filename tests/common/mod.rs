#![allow(dead_code)]

use std::ffi::OsString;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Value};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_verilog-lang-server")
}

/// Self-cleaning unique temporary directory.
pub struct TempDir {
    pub path: PathBuf,
}

impl TempDir {
    pub fn new(label: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "vls-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub fn config_value(
    indent_width: u32,
    use_tabs: bool,
    semantic_tokens: bool,
    completion: bool,
    formatting: bool,
    mode: &str,
) -> Value {
    config_value_with_diagnostics(
        indent_width,
        use_tabs,
        semantic_tokens,
        completion,
        formatting,
        true,
        mode,
    )
}

pub fn config_value_with_diagnostics(
    indent_width: u32,
    use_tabs: bool,
    semantic_tokens: bool,
    completion: bool,
    formatting: bool,
    diagnostics: bool,
    mode: &str,
) -> Value {
    json!({
        "format": {
            "indentWidth": indent_width,
            "useTabs": use_tabs,
            "alignPorts": false,
            "alignAssignments": false,
            "spaceAroundOperators": false,
            "indentComments": false,
            "alignComments": false
        },
        "features": {
            "semanticTokens": semantic_tokens,
            "semanticTokensEnhanced": false,
            "completion": completion,
            "formatting": formatting,
            "diagnostics": diagnostics,
            "navigation": true,
            "refactor": true
        },
        "dialect": { "mode": mode },
        "workspace": {
            "includePaths": [],
            "filelist": ""
        }
    })
}

/// Legacy three-switch config payload without `features.diagnostics`.
pub fn legacy_config_value(
    indent_width: u32,
    use_tabs: bool,
    semantic_tokens: bool,
    completion: bool,
    formatting: bool,
    mode: &str,
) -> Value {
    json!({
        "format": { "indentWidth": indent_width, "useTabs": use_tabs },
        "features": {
            "semanticTokens": semantic_tokens,
            "completion": completion,
            "formatting": formatting
        },
        "dialect": { "mode": mode }
    })
}

pub fn default_config() -> Value {
    config_value(4, false, true, true, true, "auto")
}

/// Start a GUI child process and wait for its stdout URL line.
pub struct GuiProcess {
    pub child: Child,
    pub url: String,
    pub port: u16,
}

impl GuiProcess {
    pub fn spawn_with_config(config_path: &Path) -> Self {
        let mut cmd = Command::new(bin_path());
        cmd.args(["--gui", "--port", "0", "--no-open", "--config"])
            .arg(config_path)
            .env("VERILOG_LS_CONFIG", config_path);
        Self::launch(cmd)
    }

    pub fn launch(mut cmd: Command) -> Self {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn GUI process");
        let mut stdout = BufReader::new(child.stdout.take().expect("child stdout"));
        let mut line = String::new();
        loop {
            line.clear();
            let n = stdout.read_line(&mut line).expect("read GUI stdout");
            if n == 0 {
                let mut stderr_text = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut stderr_text);
                }
                let _ = child.wait();
                panic!("GUI process exited before printing URL; stderr: {stderr_text}");
            }
            if let Some((url, port)) = parse_url_from_line(&line) {
                return Self { child, url, port };
            }
        }
    }
}

impl Drop for GuiProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn parse_url_from_line(line: &str) -> Option<(String, u16)> {
    let prefix = "http://127.0.0.1:";
    let start = line.find(prefix)?;
    let rest = &line[start..];
    let end = rest
        .find(|c: char| c.is_whitespace())
        .unwrap_or(rest.len());
    let url = &rest[..end];
    let after_scheme = url.strip_prefix(prefix)?;
    let port_str = after_scheme.strip_suffix('/').unwrap_or(after_scheme);
    let port = port_str.parse::<u16>().ok()?;
    Some((url.to_string(), port))
}

/// Fluent raw HTTP/1.1 request builder for exercising the server directly.
pub struct RequestBuilder {
    method: String,
    target: String,
    host: Option<String>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    content_length: Option<usize>,
}

impl RequestBuilder {
    pub fn new(port: u16, method: &str, target: &str) -> Self {
        Self {
            method: method.to_string(),
            target: target.to_string(),
            host: Some(format!("127.0.0.1:{port}")),
            headers: Vec::new(),
            body: Vec::new(),
            content_length: None,
        }
    }

    pub fn host(mut self, host: impl Into<String>) -> Self {
        self.host = Some(host.into());
        self
    }

    pub fn no_host(mut self) -> Self {
        self.host = None;
        self
    }

    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_string(), value.into()));
        self
    }

    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    pub fn content_length(mut self, len: usize) -> Self {
        self.content_length = Some(len);
        self
    }

    pub fn build(self) -> Vec<u8> {
        let mut raw = format!("{} {} HTTP/1.1\r\n", self.method, self.target);
        if let Some(host) = &self.host {
            raw.push_str(&format!("Host: {host}\r\n"));
        }
        for (name, value) in &self.headers {
            raw.push_str(&format!("{name}: {value}\r\n"));
        }
        let len = self
            .content_length
            .unwrap_or_else(|| self.body.len());
        if len > 0 || !self.body.is_empty() {
            raw.push_str(&format!("Content-Length: {len}\r\n"));
        }
        raw.push_str("Connection: close\r\n\r\n");
        let mut bytes = raw.into_bytes();
        bytes.extend_from_slice(&self.body);
        bytes
    }
}

pub fn api_headers(port: u16, origin: bool) -> Vec<(String, String)> {
    let host = format!("127.0.0.1:{port}");
    let mut headers = vec![("Sec-Fetch-Site".to_string(), "same-origin".to_string())];
    if origin {
        headers.push(("Origin".to_string(), format!("http://{host}")));
    }
    headers
}

pub struct HttpReply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpReply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

pub fn raw_exchange(port: u16, raw: &[u8]) -> HttpReply {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to GUI");
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let _ = stream.write_all(raw);
    let _ = stream.flush();
    read_http_reply(&mut stream)
}

pub fn read_http_reply(stream: &mut TcpStream) -> HttpReply {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => panic!("failed reading HTTP reply: {e}"),
        }
    }
    parse_http_reply(&buf)
}

pub fn parse_http_reply(buf: &[u8]) -> HttpReply {
    let head_end = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or_else(|| panic!("no HTTP head terminator in reply: {:?}", String::from_utf8_lossy(buf)));
    let head = String::from_utf8_lossy(&buf[..head_end]);
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut status_parts = status_line.split(' ');
    let version = status_parts.next().unwrap_or("");
    assert!(version.starts_with("HTTP/1."), "bad status line: {status_line}");
    let status: u16 = status_parts
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("bad status line: {status_line}"));
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| {
            line.split_once(':')
                .map(|(k, v)| (k.to_string(), v.trim().to_string()))
        })
        .collect();
    let body = buf[head_end + 4..].to_vec();
    HttpReply {
        status,
        headers,
        body,
    }
}

/// Perform a simple request with explicit Host, extra headers, and body.
pub fn http(
    port: u16,
    method: &str,
    target: &str,
    host: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> HttpReply {
    let mut builder = RequestBuilder::new(port, method, target)
        .host(host)
        .body(body.to_vec());
    for (name, value) in headers {
        builder = builder.header(name, *value);
    }
    raw_exchange(port, &builder.build())
}

pub fn get_token(port: u16) -> String {
    let host = format!("127.0.0.1:{port}");
    let reply = http(port, "GET", "/api/config", &host, &[], &[]);
    assert_eq!(reply.status, 200, "GET /api/config failed: {}", reply.text());
    reply
        .header("X-Vls-Token")
        .expect("missing X-Vls-Token header")
        .to_string()
}

pub fn put_config(port: u16, token: &str, config: &Value) -> HttpReply {
    let host = format!("127.0.0.1:{port}");
    let origin = format!("http://{host}");
    let body = serde_json::to_vec(config).unwrap();
    http(
        port,
        "PUT",
        "/api/config",
        &host,
        &[
            ("Origin", &origin),
            ("Sec-Fetch-Site", "same-origin"),
            ("X-Vls-Token", token),
            ("Content-Type", "application/json"),
        ],
        &body,
    )
}

pub fn post_config(port: u16, token: &str, config: &Value) -> HttpReply {
    let host = format!("127.0.0.1:{port}");
    let origin = format!("http://{host}");
    let body = serde_json::to_vec(config).unwrap();
    http(
        port,
        "POST",
        "/api/config",
        &host,
        &[
            ("Origin", &origin),
            ("Sec-Fetch-Site", "same-origin"),
            ("X-Vls-Token", token),
            ("Content-Type", "application/json"),
        ],
        &body,
    )
}

pub fn reset_config(port: u16, token: &str) -> HttpReply {
    let host = format!("127.0.0.1:{port}");
    let origin = format!("http://{host}");
    http(
        port,
        "POST",
        "/api/config/reset",
        &host,
        &[
            ("Origin", &origin),
            ("Sec-Fetch-Site", "same-origin"),
            ("X-Vls-Token", token),
        ],
        &[],
    )
}

pub fn preview(port: u16, body: &Value) -> HttpReply {
    let host = format!("127.0.0.1:{port}");
    let origin = format!("http://{host}");
    let bytes = serde_json::to_vec(body).unwrap();
    http(
        port,
        "POST",
        "/api/preview",
        &host,
        &[
            ("Origin", &origin),
            ("Sec-Fetch-Site", "same-origin"),
            ("Content-Type", "application/json"),
        ],
        &bytes,
    )
}

/// Run the binary to completion with controlled environment.
pub fn run_binary(args: &[OsString], envs: &[(&str, OsString)], remove_envs: &[&str]) -> Output {
    let mut cmd = Command::new(bin_path());
    cmd.args(args);
    cmd.env_remove("VERILOG_LS_CONFIG");
    for name in remove_envs {
        cmd.env_remove(name);
    }
    for (name, value) in envs {
        cmd.env(name, value);
    }
    cmd.stdin(Stdio::null())
        .output()
        .expect("run verilog-lang-server")
}

/// Minimal stdio LSP client used by live GUI+LSP integration tests.
pub struct LspClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    notifications: Vec<Value>,
}

impl LspClient {
    pub fn spawn(config_path: &Path) -> Self {
        let mut child = Command::new(bin_path())
            .arg("--config")
            .arg(config_path)
            .env("VERILOG_LS_CONFIG", config_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn LSP server");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
            notifications: Vec::new(),
        }
    }

    pub fn send_raw(&mut self, msg: &Value) {
        let body = serde_json::to_string(msg).unwrap();
        let frame = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        self.stdin.write_all(frame.as_bytes()).unwrap();
        self.stdin.flush().unwrap();
    }

    pub fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send_raw(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
        loop {
            let response = self.read_message();
            if response.get("id").and_then(|v| v.as_i64()) == Some(id)
                && response.get("method").is_none()
            {
                return response;
            }
            if response.get("id").is_none() && response.get("method").is_some() {
                // Server-to-client notification (e.g. publishDiagnostics).
                self.notifications.push(response);
                continue;
            }
            panic!("unexpected LSP message while waiting for response id {id}: {response}");
        }
    }

    pub fn notify(&mut self, method: &str, params: Value) {
        self.send_raw(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }));
    }

    pub fn change(&mut self, uri: &str, version: i64, text: &str) {
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": uri, "version": version },
                "contentChanges": [{ "text": text }]
            }),
        );
    }

    pub fn close(&mut self, uri: &str) {
        self.notify(
            "textDocument/didClose",
            json!({ "textDocument": { "uri": uri } }),
        );
    }

    pub fn read_message(&mut self) -> Value {
        let mut content_length: Option<usize> = None;
        loop {
            let mut line = String::new();
            let n = self.stdout.read_line(&mut line).unwrap();
            assert!(n > 0, "unexpected EOF reading LSP headers");
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
                content_length = Some(rest.trim().parse().unwrap());
            }
        }
        let len = content_length.expect("missing Content-Length header");
        let mut buf = vec![0u8; len];
        self.stdout.read_exact(&mut buf).unwrap();
        serde_json::from_slice(&buf).unwrap()
    }

    pub fn take_notifications(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.notifications)
    }

    pub fn notifications(&self) -> &[Value] {
        &self.notifications
    }

    pub fn initialize_with_params(&mut self, params: Value) {
        let resp = self.request("initialize", params);
        assert!(resp.get("error").is_none(), "initialize failed: {resp}");
        self.notify("initialized", json!({}));
    }

    pub fn initialize(&mut self, initialization_options: Value) {
        self.initialize_with_params(json!({
            "processId": null,
            "rootUri": null,
            "capabilities": {},
            "initializationOptions": initialization_options
        }));
    }

    pub fn initialize_with_root(
        &mut self,
        root_uri: Option<&str>,
        initialization_options: Value,
    ) {
        self.initialize_with_params(json!({
            "processId": null,
            "rootUri": root_uri,
            "workspaceFolders": root_uri.map(|r| vec![json!({ "uri": r, "name": "ws" })]),
            "capabilities": {},
            "initializationOptions": initialization_options
        }));
    }

    pub fn open(&mut self, uri: &str, language_id: &str, text: &str) {
        self.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": language_id,
                    "version": 1,
                    "text": text
                }
            }),
        );
    }

    pub fn semantic_tokens_data(&mut self, uri: &str) -> Vec<Value> {
        let resp = self.request(
            "textDocument/semanticTokens/full",
            json!({ "textDocument": { "uri": uri } }),
        );
        assert!(resp.get("error").is_none(), "semantic tokens failed: {resp}");
        resp["result"]["data"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    pub fn completion_labels(&mut self, uri: &str, line: u32, character: u32) -> Vec<String> {
        let resp = self.request(
            "textDocument/completion",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character }
            }),
        );
        assert!(resp.get("error").is_none(), "completion failed: {resp}");
        resp["result"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| item["label"].as_str().unwrap_or("").to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn formatting_edits(&mut self, uri: &str, tab_size: u32, insert_spaces: bool) -> Vec<Value> {
        let resp = self.request(
            "textDocument/formatting",
            json!({
                "textDocument": { "uri": uri },
                "options": { "tabSize": tab_size, "insertSpaces": insert_spaces }
            }),
        );
        assert!(resp.get("error").is_none(), "formatting failed: {resp}");
        resp["result"].as_array().cloned().unwrap_or_default()
    }

    pub fn format_new_text(&mut self, uri: &str, tab_size: u32, insert_spaces: bool) -> Option<String> {
        let edits = self.formatting_edits(uri, tab_size, insert_spaces);
        edits.first().map(|edit| edit["newText"].as_str().unwrap().to_string())
    }

    pub fn shutdown(mut self) {
        let resp = self.request("shutdown", Value::Null);
        assert!(resp.get("error").is_none(), "shutdown failed: {resp}");
        self.notify("exit", Value::Null);
        let _ = self.child.wait();
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
