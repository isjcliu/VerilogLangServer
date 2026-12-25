use std::ffi::OsString;
use std::path::PathBuf;

/// Parsed command-line action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    /// `--help` / `-h`: print usage and exit with code 0.
    Help,
    /// Default mode: run the stdio LSP server, optionally with an explicit config path.
    Lsp { config: Option<PathBuf> },
    /// `--gui` / `gui`: run the local HTTP configuration GUI.
    Gui {
        config: Option<PathBuf>,
        port: u16,
        no_open: bool,
    },
}

/// Usage text printed for `--help` / `-h`.
pub const USAGE: &str = "\
verilog-lang-server - Verilog / SystemVerilog language server

USAGE:
    verilog-lang-server [OPTIONS]
    verilog-lang-server gui [OPTIONS]

MODES:
    (default)             Run the stdio LSP server
    --gui, gui            Run the local HTTP configuration GUI (binds 127.0.0.1 only)

OPTIONS:
    --config <path>       Config file path (default: VERILOG_LS_CONFIG or OS config dir)
    --port <u16>          GUI listen port, 0 = auto-select a free port (default: 0; GUI only)
    --no-open             Do not open the default browser (GUI only)
    -h, --help            Print this help and exit

ENVIRONMENT:
    VERILOG_LS_CONFIG     Config file path used when --config is not given

CONFIG PATH PRECEDENCE:
    --config > VERILOG_LS_CONFIG > OS default config directory
";

/// Parse CLI arguments (without the program name) into a [`CliAction`].
///
/// Errors are human-readable messages written to stderr by `main` before
/// exiting with a non-zero status.
pub fn parse_args<I>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = OsString>,
{
    let args: Vec<OsString> = args.into_iter().collect();
    let mut gui = false;
    let mut port: Option<u16> = None;
    let mut no_open = false;
    let mut config: Option<PathBuf> = None;
    let mut i = 0usize;

    while i < args.len() {
        let arg = &args[i];
        let s = arg
            .to_str()
            .ok_or_else(|| format!("不支持的参数（非 UTF-8 文本）: {}", arg.to_string_lossy()))?;

        if s == "--help" || s == "-h" {
            return Ok(CliAction::Help);
        } else if s == "--gui" || s == "gui" {
            gui = true;
        } else if s == "--no-open" {
            no_open = true;
        } else if s == "--port" {
            let value = next_value(&args, &mut i, "--port")?;
            port = Some(parse_port(&value)?);
        } else if let Some(value) = s.strip_prefix("--port=") {
            port = Some(parse_port_str(value)?);
        } else if s == "--config" {
            let value = next_config_value(&args, &mut i)?;
            config = Some(value);
        } else if let Some(value) = s.strip_prefix("--config=") {
            if value.is_empty() {
                return Err("--config 需要一个非空的路径值".to_string());
            }
            config = Some(PathBuf::from(value));
        } else if s.starts_with('-') {
            return Err(format!("未知参数: {s}（使用 --help 查看用法）"));
        } else {
            return Err(format!("未知参数: {s}（使用 --help 查看用法）"));
        }
        i += 1;
    }

    if !gui && (port.is_some() || no_open) {
        return Err(
            "--port 与 --no-open 仅在 GUI 模式下有效，请同时使用 --gui 或 gui 子命令".to_string(),
        );
    }

    if gui {
        Ok(CliAction::Gui {
            config,
            port: port.unwrap_or(0),
            no_open,
        })
    } else {
        Ok(CliAction::Lsp { config })
    }
}

fn next_value(args: &[OsString], i: &mut usize, option: &str) -> Result<OsString, String> {
    let next_idx = *i + 1;
    if next_idx >= args.len() {
        return Err(format!("参数 {option} 缺少值"));
    }
    *i = next_idx;
    Ok(args[next_idx].clone())
}

fn next_config_value(args: &[OsString], i: &mut usize) -> Result<PathBuf, String> {
    let next_idx = *i + 1;
    if next_idx >= args.len() {
        return Err("参数 --config 缺少值".to_string());
    }
    let raw = &args[next_idx];
    if raw.is_empty() {
        return Err("--config 需要一个非空的路径值".to_string());
    }
    if let Some(s) = raw.to_str() {
        if s.starts_with('-') && s.len() > 1 {
            return Err("参数 --config 缺少值".to_string());
        }
    }
    *i = next_idx;
    Ok(PathBuf::from(raw))
}

fn parse_port(value: &OsString) -> Result<u16, String> {
    let s = value
        .to_str()
        .ok_or_else(|| "端口值不是合法的 UTF-8 文本".to_string())?;
    parse_port_str(s)
}

fn parse_port_str(s: &str) -> Result<u16, String> {
    if s.is_empty() {
        return Err("--port 需要一个 0..=65535 的端口号".to_string());
    }
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "非法端口值 {s:?}：端口必须是 0..=65535 的十进制整数"
        ));
    }
    s.parse::<u16>()
        .map_err(|_| format!("非法端口值 {s:?}：端口超出 u16 范围 (0..=65535)"))
}
