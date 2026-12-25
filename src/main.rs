use std::io::Write;

use lsp_server::Connection;
use verilog_lang_server::cli::{parse_args, CliAction, USAGE};
use verilog_lang_server::config::resolve_config_path;
use verilog_lang_server::gui::{run_gui, GuiOptions};
use verilog_lang_server::server::run_server_with_config_path;

fn main() {
    let action = match parse_args(std::env::args_os().skip(1)) {
        Ok(action) => action,
        Err(message) => {
            eprintln!("verilog-lang-server: 参数错误: {message}");
            eprintln!();
            eprint!("{USAGE}");
            std::process::exit(2);
        }
    };

    match action {
        CliAction::Help => {
            print!("{USAGE}");
            let _ = std::io::stdout().flush();
            std::process::exit(0);
        }
        CliAction::Gui {
            config,
            port,
            no_open,
        } => {
            let config_path = resolve_config_path(config.as_deref());
            let options = GuiOptions {
                config_path,
                port,
                open_browser: !no_open,
            };
            match run_gui(options) {
                Ok(code) => std::process::exit(code),
                Err(message) => {
                    eprintln!("verilog-lang-server error: {message}");
                    std::process::exit(1);
                }
            }
        }
        CliAction::Lsp { config } => {
            let config_path = resolve_config_path(config.as_deref());
            let (connection, io_threads) = Connection::stdio();
            let exit_code = match run_server_with_config_path(&connection, config_path) {
                Ok(code) => code,
                Err(err) => {
                    eprintln!("verilog-lang-server error: {err}");
                    1
                }
            };
            drop(connection);
            let _ = io_threads.join();
            std::process::exit(exit_code);
        }
    }
}
