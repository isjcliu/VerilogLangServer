use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::config::{
    config_response_json, load_config_report, parse_valid_indent_width, reset_config_file,
    save_config_atomic, AppConfig, ConfigValidationError, DialectMode,
};
use crate::dialect::Dialect;
use crate::formatter::{format_text_detailed_extended, ExtendedFormatConfig};

/// Maximum total HTTP request head size (request line + headers + CRLFCRLF).
pub const MAX_HEADER_BYTES: usize = 8192;
/// Maximum accepted HTTP request body size.
pub const MAX_BODY_BYTES: usize = 65536;
/// Maximum concurrently handled TCP connections.
pub const MAX_CONNECTIONS: usize = 16;
/// Per-connection read/write timeout.
pub const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);

const GUI_PAGE_TEMPLATE: &str = include_str!("gui_page.html");
const TOKEN_PLACEHOLDER: &str = "__VLS_TOKEN__";

/// Options for launching the local GUI HTTP server.
#[derive(Debug, Clone)]
pub struct GuiOptions {
    /// Absolute path of the persisted config JSON file.
    pub config_path: PathBuf,
    /// Listen port on `127.0.0.1`; `0` selects a free port automatically.
    pub port: u16,
    /// Attempt to open the system default browser after startup.
    pub open_browser: bool,
}

/// Bind and serve the local configuration GUI forever.
///
/// Startup failures (port occupied, invalid bind address, etc.) return
/// `Err(message)` before any output is printed. On success, prints a line with
/// the full URL to stdout, flushes it, optionally opens the browser (failures
/// only warn on stderr), and then runs the accept loop.
pub fn run_gui(options: GuiOptions) -> Result<i32, String> {
    let listener = TcpListener::bind(("127.0.0.1", options.port))
        .map_err(|e| format!("无法绑定 127.0.0.1:{}: {e}", options.port))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("无法获取监听端口: {e}"))?
        .port();
    let token = generate_token();
    let url = format!("http://127.0.0.1:{port}/");

    println!("Verilog Language Server GUI: {url}");
    let _ = std::io::stdout().flush();

    if options.open_browser {
        if let Err(err) = open_browser(&url) {
            eprintln!("verilog-lang-server: warning: 无法启动浏览器 ({err}); 请手动打开 {url}");
        }
    }

    let state = Arc::new(GuiState {
        port,
        token,
        config_path: options.config_path,
        write_lock: Mutex::new(()),
        active_connections: AtomicUsize::new(0),
    });

    serve(listener, state);
    Ok(0)
}

struct GuiState {
    port: u16,
    token: String,
    config_path: PathBuf,
    /// Serializes config file write/reset (and read) operations.
    write_lock: Mutex<()>,
    active_connections: AtomicUsize,
}

struct ActiveGuard<'a>(&'a AtomicUsize);

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn serve(listener: TcpListener, state: Arc<GuiState>) {
    for incoming in listener.incoming() {
        let stream = match incoming {
            Ok(s) => s,
            Err(e) => {
                eprintln!("verilog-lang-server: HTTP accept error: {e}");
                thread::sleep(Duration::from_millis(10));
                continue;
            }
        };

        let previous = state.active_connections.fetch_add(1, Ordering::SeqCst);
        if previous >= MAX_CONNECTIONS {
            state.active_connections.fetch_sub(1, Ordering::SeqCst);
            let mut stream = stream;
            let response = HttpResponse::json(
                503,
                json!({ "error": "too many concurrent connections" }),
            );
            // Never drain or wait on overloaded clients inside the accept loop;
            // use a short write timeout and close immediately.
            write_overload_response_and_close(&mut stream, &response);
            continue;
        }

        let thread_state = Arc::clone(&state);
        let spawn_result = thread::Builder::new()
            .name("vls-http".to_string())
            .spawn(move || {
                let _guard = ActiveGuard(&thread_state.active_connections);
                handle_connection(stream, &thread_state);
            });
        if let Err(e) = spawn_result {
            state.active_connections.fetch_sub(1, Ordering::SeqCst);
            eprintln!("verilog-lang-server: 无法启动 HTTP 连接线程: {e}");
        }
    }
}

fn handle_connection(mut stream: TcpStream, state: &GuiState) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(CONNECTION_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CONNECTION_TIMEOUT));

    let head = match read_head(&mut stream) {
        Ok(head) => head,
        Err(HeadReadError::TooLarge) => {
            let response = error_response(431, "request header fields exceed 8192 bytes");
            write_response_and_close(&mut stream, &response);
            return;
        }
        Err(HeadReadError::Eof { partial }) => {
            if partial {
                let response = error_response(400, "malformed or truncated HTTP request");
                write_response_and_close(&mut stream, &response);
            }
            return;
        }
        Err(HeadReadError::Timeout) | Err(HeadReadError::Io) => {
            // Close silently on timeout/IO error; the accept loop stays healthy.
            return;
        }
    };

    let request = match parse_head(&head.head) {
        Ok(request) => request,
        Err(message) => {
            let response = error_response(400, &message);
            write_response_and_close(&mut stream, &response);
            return;
        }
    };

    let response = handle_request(&mut stream, state, &request, &head.leftover);
    write_response_and_close(&mut stream, &response);
}

struct HeadData {
    head: Vec<u8>,
    /// Bytes already read past the head terminator (may contain the start of the body).
    leftover: Vec<u8>,
}

enum HeadReadError {
    TooLarge,
    Eof { partial: bool },
    Timeout,
    Io,
}

fn read_head(stream: &mut TcpStream) -> Result<HeadData, HeadReadError> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = find_head_end(&buf) {
            let total = end + 4;
            if total > MAX_HEADER_BYTES {
                return Err(HeadReadError::TooLarge);
            }
            let leftover = buf[total..].to_vec();
            buf.truncate(total);
            return Ok(HeadData {
                head: buf,
                leftover,
            });
        }
        if buf.len() >= MAX_HEADER_BYTES {
            // Any completion of the terminator would push the head past the limit.
            return Err(HeadReadError::TooLarge);
        }
        match stream.read(&mut chunk) {
            Ok(0) => {
                return Err(HeadReadError::Eof {
                    partial: !buf.is_empty(),
                })
            }
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Err(HeadReadError::Timeout)
            }
            Err(_) => return Err(HeadReadError::Io),
        }
    }
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

struct HttpRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    content_length: usize,
}

impl HttpRequest {
    fn header_values(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .collect()
    }

    fn token_matches(&self, expected: &str) -> bool {
        let values = self.header_values("x-vls-token");
        if values.len() != 1 {
            return false;
        }
        constant_time_eq(values[0].as_bytes(), expected.as_bytes())
    }
}

fn parse_head(head: &[u8]) -> Result<HttpRequest, String> {
    let text = std::str::from_utf8(head).map_err(|_| "HTTP 请求头不是合法 UTF-8".to_string())?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().ok_or_else(|| "缺少 HTTP 请求行".to_string())?;
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or("");
    let target = parts.next().ok_or_else(|| "HTTP 请求行格式错误".to_string())?;
    let version = parts.next().ok_or_else(|| "HTTP 请求行格式错误".to_string())?;
    if parts.next().is_some() {
        return Err("HTTP 请求行字段过多".to_string());
    }
    if method.is_empty() || !method.bytes().all(is_token_char) {
        return Err("非法 HTTP 方法".to_string());
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(format!("不支持的 HTTP 版本: {version}"));
    }
    if !target.starts_with('/') {
        return Err("请求目标必须为以 / 开头的路径".to_string());
    }
    if target.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("请求目标包含控制字符".to_string());
    }
    let path = target
        .split(['?', '#'])
        .next()
        .unwrap_or(target)
        .to_string();

    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err("不支持折叠的 HTTP 头".to_string());
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err("HTTP 头缺少冒号".to_string());
        };
        if name.is_empty() || !name.bytes().all(is_token_char) {
            return Err("非法 HTTP 头名称".to_string());
        }
        let value = value.trim_matches(|c| c == ' ' || c == '\t');
        if value
            .bytes()
            .any(|b| (b < 0x20 && b != b'\t') || b == 0x7f)
        {
            return Err("HTTP 头值包含控制字符".to_string());
        }
        headers.push((name.to_ascii_lowercase(), value.to_string()));
    }

    let mut content_length: Option<usize> = None;
    for (name, value) in &headers {
        if name == "content-length" {
            let parsed = parse_content_length(value)?;
            match content_length {
                Some(existing) if existing != parsed => {
                    return Err("冲突的 Content-Length".to_string());
                }
                _ => content_length = Some(parsed),
            }
        } else if name == "transfer-encoding" {
            return Err("不支持 Transfer-Encoding 请求".to_string());
        }
    }

    Ok(HttpRequest {
        method: method.to_string(),
        path,
        headers,
        content_length: content_length.unwrap_or(0),
    })
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn parse_content_length(value: &str) -> Result<usize, String> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err("非法 Content-Length".to_string());
    }
    value
        .parse::<usize>()
        .map_err(|_| "Content-Length 数值溢出".to_string())
}

fn host_allowed(host: &str, port: u16) -> bool {
    let ip_host = format!("127.0.0.1:{port}");
    let local_host = format!("localhost:{port}");
    host.eq_ignore_ascii_case(&ip_host) || host.eq_ignore_ascii_case(&local_host)
}

fn validate_origin_and_fetch_site(req: &HttpRequest, actual_host: &str) -> Result<(), String> {
    let origins = req.header_values("origin");
    if origins.len() > 1 {
        return Err("重复的 Origin 请求头".to_string());
    }
    if let Some(origin) = origins.first() {
        let expected = format!("http://{actual_host}");
        if !origin.eq_ignore_ascii_case(&expected) {
            return Err("Origin 与当前 Host 不同源".to_string());
        }
    }
    for site in req.header_values("sec-fetch-site") {
        if !site.eq_ignore_ascii_case("same-origin") && !site.eq_ignore_ascii_case("none") {
            return Err("Sec-Fetch-Site 表明请求来自跨站来源".to_string());
        }
    }
    Ok(())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn lock_write(state: &GuiState) -> MutexGuard<'_, ()> {
    state
        .write_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn handle_request(
    stream: &mut TcpStream,
    state: &GuiState,
    req: &HttpRequest,
    leftover: &[u8],
) -> HttpResponse {
    // 1. Every request must carry a valid Host matching the bound loopback endpoint.
    let hosts = req.header_values("host");
    if hosts.len() != 1 || !host_allowed(hosts[0], state.port) {
        return error_response(403, "Host 请求头缺失或非法");
    }
    let actual_host = hosts[0];

    // 2. All /api/* requests (and cross-site OPTIONS preflights) must be same-origin.
    let requires_origin_check = req.path.starts_with("/api/")
        || req.path == "/api"
        || req.method == "OPTIONS";
    if requires_origin_check {
        if let Err(message) = validate_origin_and_fetch_site(req, actual_host) {
            return error_response(403, &message);
        }
    }

    // 3. Fixed body-size limit (checked before reading/writing anything).
    if req.content_length > MAX_BODY_BYTES {
        return error_response(413, "请求体超过 65536 字节上限");
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => HttpResponse::html(200, render_page(&state.token)),
        ("GET", "/api/config") => {
            let _guard = lock_write(state);
            let report = load_config_report(&state.config_path);
            let mut response = HttpResponse::json(200, report.to_response_json());
            response
                .extra_headers
                .push(("X-Vls-Token".to_string(), state.token.clone()));
            response
        }
        ("PUT", "/api/config") | ("POST", "/api/config") => {
            if !req.token_matches(&state.token) {
                return error_response(403, "X-Vls-Token 缺失或不匹配");
            }
            let body = match read_body(stream, req.content_length, leftover) {
                Ok(body) => body,
                Err(message) => return error_response(400, &message),
            };
            let config = match AppConfig::parse_strict_json(&body) {
                Ok(config) => config,
                Err(err) => return validation_error_response(err),
            };
            let _guard = lock_write(state);
            match save_config_atomic(&state.config_path, &config) {
                Ok(()) => HttpResponse::json(
                    200,
                    config_response_json(&state.config_path, true, &config, None),
                ),
                Err(message) => error_response(500, &message),
            }
        }
        ("POST", "/api/config/reset") => {
            if !req.token_matches(&state.token) {
                return error_response(403, "X-Vls-Token 缺失或不匹配");
            }
            // Reset only accepts an empty request body. Fully read the declared
            // body (bounded by the 65536-byte limit) and reject truncated,
            // non-empty, or undeclared trailing bytes before touching disk.
            let body = match read_body(stream, req.content_length, leftover) {
                Ok(body) => body,
                Err(message) => return error_response(400, &message),
            };
            if !body.is_empty() || !leftover.is_empty() {
                return error_response(400, "POST /api/config/reset 仅接受空请求体");
            }
            let _guard = lock_write(state);
            match reset_config_file(&state.config_path) {
                Ok(_) => HttpResponse::json(
                    200,
                    config_response_json(
                        &state.config_path,
                        false,
                        &AppConfig::default(),
                        None,
                    ),
                ),
                Err(message) => error_response(500, &message),
            }
        }
        ("POST", "/api/preview") => {
            let body = match read_body(stream, req.content_length, leftover) {
                Ok(body) => body,
                Err(message) => return error_response(400, &message),
            };
            match parse_preview_request(&body) {
                Ok(params) => HttpResponse::json(200, evaluate_preview(&params)),
                Err(message) => error_response(400, &message),
            }
        }
        _ => {
            if is_known_path(&req.path) {
                error_response(405, "Method Not Allowed")
            } else {
                error_response(404, "Not Found")
            }
        }
    }
}

fn is_known_path(path: &str) -> bool {
    matches!(
        path,
        "/" | "/api/config" | "/api/config/reset" | "/api/preview"
    )
}

fn read_body(stream: &mut TcpStream, len: usize, leftover: &[u8]) -> Result<Vec<u8>, String> {
    if len > MAX_BODY_BYTES {
        return Err("请求体超过 65536 字节上限".to_string());
    }
    let mut buf = vec![0u8; len];
    let prefilled = leftover.len().min(len);
    buf[..prefilled].copy_from_slice(&leftover[..prefilled]);
    let mut filled = prefilled;
    while filled < len {
        match stream.read(&mut buf[filled..]) {
            Ok(0) => return Err("请求体不完整（连接提前关闭）".to_string()),
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("读取请求体失败: {e}")),
        }
    }
    Ok(buf)
}

struct PreviewParams {
    code: String,
    format: ExtendedFormatConfig,
    dialect_mode: DialectMode,
    filename: String,
    language_id: String,
}

fn parse_preview_request(body: &[u8]) -> Result<PreviewParams, String> {
    let value: Value =
        serde_json::from_slice(body).map_err(|e| format!("请求体不是合法 JSON: {e}"))?;
    let Some(root) = value.as_object() else {
        return Err("请求体必须是 JSON 对象".to_string());
    };
    for key in root.keys() {
        if !matches!(
            key.as_str(),
            "code" | "format" | "dialect" | "filename" | "languageId"
        ) {
            return Err(format!("未知字段: {key}"));
        }
    }

    let code = match root.get("code") {
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err("code 必须是字符串".to_string()),
        None => return Err("缺少字段: code".to_string()),
    };

    let format_obj = root
        .get("format")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "缺少或非法字段: format".to_string())?;
    for key in format_obj.keys() {
        if !matches!(
            key.as_str(),
            "indentWidth"
                | "useTabs"
                | "alignPorts"
                | "alignAssignments"
                | "spaceAroundOperators"
                | "indentComments"
                | "alignComments"
        ) {
            return Err(format!("未知字段: format.{key}"));
        }
    }
    let indent_width = match format_obj.get("indentWidth") {
        Some(v) => parse_valid_indent_width(v)
            .ok_or_else(|| "format.indentWidth 必须是 1..=8 的整数".to_string())?,
        None => return Err("缺少字段: format.indentWidth".to_string()),
    };
    let use_tabs = match format_obj.get("useTabs") {
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("format.useTabs 必须是布尔值".to_string()),
        None => return Err("缺少字段: format.useTabs".to_string()),
    };
    let parse_optional_bool = |key: &str| -> Result<bool, String> {
        match format_obj.get(key) {
            None => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(format!("format.{key} 必须是布尔值")),
        }
    };
    let align_ports = parse_optional_bool("alignPorts")?;
    let align_assignments = parse_optional_bool("alignAssignments")?;
    let space_around_operators = parse_optional_bool("spaceAroundOperators")?;
    let indent_comments = parse_optional_bool("indentComments")?;
    let align_comments = parse_optional_bool("alignComments")?;

    let dialect_obj = root
        .get("dialect")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "缺少或非法字段: dialect".to_string())?;
    for key in dialect_obj.keys() {
        if key != "mode" {
            return Err(format!("未知字段: dialect.{key}"));
        }
    }
    let dialect_mode = match dialect_obj.get("mode") {
        Some(Value::String(s)) => DialectMode::parse_exact(s)
            .ok_or_else(|| "dialect.mode 必须是 auto|verilog|systemverilog".to_string())?,
        Some(_) => return Err("dialect.mode 必须是字符串".to_string()),
        None => return Err("缺少字段: dialect.mode".to_string()),
    };

    let filename = match root.get("filename") {
        None => "preview.sv".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err("filename 必须是字符串".to_string()),
    };
    let language_id = match root.get("languageId") {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err("languageId 必须是字符串".to_string()),
    };

    Ok(PreviewParams {
        code,
        format: ExtendedFormatConfig {
            indent_width,
            use_tabs,
            align_ports,
            align_assignments,
            space_around_operators,
            indent_comments,
            align_comments,
        },
        dialect_mode,
        filename,
        language_id,
    })
}

/// Resolve the dialect used by preview for a given mode and auto-detect context.
pub fn resolve_preview_dialect(mode: DialectMode, language_id: &str, filename: &str) -> Dialect {
    mode.resolve(Dialect::detect(language_id, filename))
}

fn evaluate_preview(params: &PreviewParams) -> Value {
    let dialect = resolve_preview_dialect(
        params.dialect_mode,
        &params.language_id,
        &params.filename,
    );
    let result = format_text_detailed_extended(&params.code, dialect, params.format);
    json!({
        "status": result.status_str(),
        "formatted": result.formatted,
        "changed": result.changed,
        "aborted": result.aborted,
    })
}

fn render_page(token: &str) -> String {
    GUI_PAGE_TEMPLATE.replacen(TOKEN_PLACEHOLDER, token, 1)
}

struct HttpResponse {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    extra_headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(status: u16, value: Value) -> Self {
        let body = serde_json::to_vec(&value).unwrap_or_else(|_| b"{}".to_vec());
        Self {
            status,
            reason: reason_phrase(status),
            content_type: "application/json; charset=utf-8",
            extra_headers: Vec::new(),
            body,
        }
    }

    fn html(status: u16, body: String) -> Self {
        Self {
            status,
            reason: reason_phrase(status),
            content_type: "text/html; charset=utf-8",
            extra_headers: Vec::new(),
            body: body.into_bytes(),
        }
    }

    fn serialize(&self) -> Vec<u8> {
        let mut head = String::with_capacity(256);
        head.push_str(&format!("HTTP/1.1 {} {}\r\n", self.status, self.reason));
        head.push_str(&format!("Content-Type: {}\r\n", self.content_type));
        head.push_str(&format!("Content-Length: {}\r\n", self.body.len()));
        head.push_str("Cache-Control: no-store\r\n");
        head.push_str("X-Content-Type-Options: nosniff\r\n");
        head.push_str("Connection: close\r\n");
        for (name, value) in &self.extra_headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        let mut bytes = head.into_bytes();
        bytes.extend_from_slice(&self.body);
        bytes
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "OK",
    }
}

fn error_response(status: u16, message: &str) -> HttpResponse {
    HttpResponse::json(status, json!({ "error": message }))
}

fn validation_error_response(err: ConfigValidationError) -> HttpResponse {
    HttpResponse::json(
        400,
        json!({
            "error": err.error,
            "fields": err.fields,
        }),
    )
}

/// Best-effort 503 reply for connection-slot saturation.
///
/// Uses a short write timeout and does not drain unread bytes, so an overloaded
/// or slow client cannot stall the single-threaded accept loop.
fn write_overload_response_and_close(stream: &mut TcpStream, response: &HttpResponse) {
    let bytes = response.serialize();
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    let _ = stream.write_all(&bytes);
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

fn write_response_and_close(stream: &mut TcpStream, response: &HttpResponse) {
    let bytes = response.serialize();
    let write_ok = stream
        .set_write_timeout(Some(CONNECTION_TIMEOUT))
        .and_then(|_| stream.write_all(&bytes))
        .and_then(|_| stream.flush())
        .is_ok();
    if write_ok {
        let _ = stream.shutdown(Shutdown::Write);
        // Briefly drain unread request bytes so closing does not reset the
        // connection before the client has read the response (notably 413/431).
        let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
        let mut buf = [0u8; 4096];
        let mut drained = 0usize;
        while drained < 262_144 {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => drained += n,
                Err(_) => break,
            }
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
}

/// Generate a per-process random hex token (256 bits -> 64 lowercase hex chars).
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    if !fill_random(&mut bytes) {
        fill_pseudo_random(&mut bytes);
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(windows)]
fn fill_random(buf: &mut [u8]) -> bool {
    use std::ffi::c_void;

    type RtlGenRandomFn = unsafe extern "system" fn(*mut u8, u32) -> u8;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryA(lp_lib_file_name: *const u8) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
    }

    let lib_name = b"advapi32.dll\0";
    let proc_name = b"SystemFunction036\0";
    // SAFETY: names are static NUL-terminated buffers; the returned function
    // pointer is only invoked with a valid buffer and its exact byte length.
    unsafe {
        let module = LoadLibraryA(lib_name.as_ptr());
        if module.is_null() {
            return false;
        }
        let address = GetProcAddress(module, proc_name.as_ptr());
        if address.is_null() {
            return false;
        }
        let rtl_gen_random: RtlGenRandomFn = std::mem::transmute(address);
        rtl_gen_random(buf.as_mut_ptr(), buf.len() as u32) != 0
    }
}

#[cfg(unix)]
fn fill_random(buf: &mut [u8]) -> bool {
    use std::fs::File;

    match File::open("/dev/urandom").and_then(|mut f| f.read_exact(buf)) {
        Ok(()) => true,
        Err(_) => false,
    }
}

#[cfg(not(any(windows, unix)))]
fn fill_random(_buf: &mut [u8]) -> bool {
    false
}

fn fill_pseudo_random(out: &mut [u8]) {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};

    let mut offset = 0usize;
    let mut round = 0u64;
    while offset < out.len() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u128(now);
        hasher.write_u32(std::process::id());
        hasher.write_u64(round);
        let bytes = hasher.finish().to_le_bytes();
        let take = (out.len() - offset).min(bytes.len());
        out[offset..offset + take].copy_from_slice(&bytes[..take]);
        offset += take;
        round = round.wrapping_add(1);
    }
}

fn open_browser(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    let mut command = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };

    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;

    thread::spawn(move || {
        if let Ok(status) = child.wait() {
            if !status.success() {
                eprintln!("verilog-lang-server: warning: 浏览器启动命令退出状态 {status}");
            }
        }
    });
    Ok(())
}
