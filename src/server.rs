use std::collections::HashMap;
use std::path::PathBuf;

use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, Exit, Notification as _,
};
use lsp_types::request::{
    Completion, Formatting, Initialize, Request as _, SemanticTokensFullRequest, Shutdown,
};
use lsp_types::{
    CompletionOptions, CompletionResponse, InitializeParams, InitializeResult, OneOf,
    PositionEncodingKind, SemanticTokens, SemanticTokensFullOptions, SemanticTokensOptions,
    SemanticTokensResult, SemanticTokensServerCapabilities, ServerCapabilities, ServerInfo,
    TextDocumentSyncCapability, TextDocumentSyncKind, Uri,
};

use crate::completion::{complete, CompletionError};
use crate::config::{load_persisted_config, resolve_config_path, InitFormatOptions};
use crate::dialect::Dialect;
use crate::formatter::format_document;
use crate::semantic_tokens::{legend, semantic_tokens_full};

#[derive(Debug, Clone)]
struct DocumentState {
    text: String,
    version: i32,
    /// Dialect derived from the document's `languageId` and URI at `didOpen`.
    /// The effective dialect per request combines this with the latest
    /// persisted `dialect.mode` (so forcing verilog/systemverilog/auto applies
    /// immediately without reopening the document or restarting the server).
    auto_dialect: Dialect,
}

#[derive(Debug)]
struct ServerState {
    docs: HashMap<Uri, DocumentState>,
    init_format: InitFormatOptions,
    config_path: PathBuf,
    shutdown_requested: bool,
}

impl ServerState {
    fn new(config_path: PathBuf) -> Self {
        Self {
            docs: HashMap::new(),
            init_format: InitFormatOptions::default(),
            config_path,
            shutdown_requested: false,
        }
    }
}

/// Build the advertised LSP server capabilities for R1.
pub fn server_capabilities() -> ServerCapabilities {
    ServerCapabilities {
        position_encoding: Some(PositionEncodingKind::UTF16),
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        semantic_tokens_provider: Some(
            SemanticTokensServerCapabilities::SemanticTokensOptions(SemanticTokensOptions {
                legend: legend(),
                full: Some(SemanticTokensFullOptions::Bool(true)),
                range: None,
                ..Default::default()
            }),
        ),
        completion_provider: Some(CompletionOptions {
            trigger_characters: None,
            ..Default::default()
        }),
        document_formatting_provider: Some(OneOf::Left(true)),
        ..Default::default()
    }
}

/// Run the LSP server loop over `connection` using the default config path
/// resolution (`VERILOG_LS_CONFIG` or OS default directory).
/// Returns exit code: `0` after clean `shutdown` + `exit`, `1` if `exit` arrived without `shutdown`.
pub fn run_server(connection: &Connection) -> Result<i32, Box<dyn std::error::Error>> {
    let config_path = resolve_config_path(None);
    run_server_with_config_path(connection, config_path)
}

/// Run the LSP server loop over `connection` with an explicit config file path.
///
/// The persisted config file is re-read directly on every semantic tokens,
/// completion, and formatting request so edits take effect on the next request
/// with no caching (including same-length rewrites).
pub fn run_server_with_config_path(
    connection: &Connection,
    config_path: PathBuf,
) -> Result<i32, Box<dyn std::error::Error>> {
    let mut state = ServerState::new(config_path);

    for msg in &connection.receiver {
        match msg {
            Message::Request(req) => {
                if req.method == Initialize::METHOD {
                    handle_initialize(connection, &mut state, req)?;
                    continue;
                }
                if req.method == Shutdown::METHOD {
                    state.shutdown_requested = true;
                    let resp = Response::new_ok(req.id, serde_json::Value::Null);
                    connection.sender.send(Message::Response(resp))?;
                    continue;
                }
                handle_request(connection, &state, req)?;
            }
            Message::Notification(notif) => {
                if notif.method == Exit::METHOD {
                    return Ok(if state.shutdown_requested { 0 } else { 1 });
                }
                handle_notification(&mut state, notif);
            }
            Message::Response(_) => {}
        }
    }

    Ok(if state.shutdown_requested { 0 } else { 1 })
}

fn handle_initialize(
    connection: &Connection,
    state: &mut ServerState,
    req: Request,
) -> Result<(), Box<dyn std::error::Error>> {
    let params: InitializeParams = match serde_json::from_value(req.params) {
        Ok(p) => p,
        Err(e) => {
            send_error(
                connection,
                req.id,
                ErrorCode::InvalidParams,
                format!("Invalid initialize params: {e}"),
            )?;
            return Ok(());
        }
    };

    state.init_format = InitFormatOptions::from_init_options(params.initialization_options.as_ref());

    let result = InitializeResult {
        capabilities: server_capabilities(),
        server_info: Some(ServerInfo {
            name: "verilog-lang-server".to_string(),
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
        }),
    };

    let resp = Response::new_ok(req.id, result);
    connection.sender.send(Message::Response(resp))?;
    Ok(())
}

fn handle_notification(state: &mut ServerState, notif: Notification) {
    match notif.method.as_str() {
        DidOpenTextDocument::METHOD => {
            if let Ok(params) =
                serde_json::from_value::<lsp_types::DidOpenTextDocumentParams>(notif.params)
            {
                let td = params.text_document;
                let auto_dialect = Dialect::detect(&td.language_id, td.uri.as_str());
                state.docs.insert(
                    td.uri,
                    DocumentState {
                        text: td.text,
                        version: td.version,
                        auto_dialect,
                    },
                );
            }
        }
        DidChangeTextDocument::METHOD => {
            if let Ok(params) =
                serde_json::from_value::<lsp_types::DidChangeTextDocumentParams>(notif.params)
            {
                if let Some(doc) = state.docs.get_mut(&params.text_document.uri) {
                    // Ignore stale/out-of-order versions
                    if params.text_document.version < doc.version {
                        return;
                    }
                    if let Some(last_change) = params.content_changes.into_iter().last() {
                        doc.text = last_change.text;
                        doc.version = params.text_document.version;
                    }
                }
            }
        }
        DidCloseTextDocument::METHOD => {
            if let Ok(params) =
                serde_json::from_value::<lsp_types::DidCloseTextDocumentParams>(notif.params)
            {
                state.docs.remove(&params.text_document.uri);
            }
        }
        _ => {}
    }
}

fn handle_request(
    connection: &Connection,
    state: &ServerState,
    req: Request,
) -> Result<(), Box<dyn std::error::Error>> {
    match req.method.as_str() {
        SemanticTokensFullRequest::METHOD => {
            let params: lsp_types::SemanticTokensParams = match serde_json::from_value(req.params) {
                Ok(p) => p,
                Err(e) => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!("Invalid semanticTokens/full params: {e}"),
                    )?;
                    return Ok(());
                }
            };
            // Re-read persisted config on every request so edits take effect immediately.
            let persisted = load_persisted_config(&state.config_path);
            let result = if !persisted.semantic_tokens_enabled() {
                SemanticTokensResult::Tokens(SemanticTokens {
                    result_id: None,
                    data: Vec::new(),
                })
            } else {
                match state.docs.get(&params.text_document.uri) {
                    Some(doc) => {
                        let dialect = persisted.effective_dialect(doc.auto_dialect);
                        SemanticTokensResult::Tokens(semantic_tokens_full(&doc.text, dialect))
                    }
                    None => SemanticTokensResult::Tokens(SemanticTokens {
                        result_id: None,
                        data: Vec::new(),
                    }),
                }
            };
            connection
                .sender
                .send(Message::Response(Response::new_ok(req.id, result)))?;
        }
        Completion::METHOD => {
            let params: lsp_types::CompletionParams = match serde_json::from_value(req.params) {
                Ok(p) => p,
                Err(e) => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!("Invalid completion params: {e}"),
                    )?;
                    return Ok(());
                }
            };
            let uri = &params.text_document_position.text_document.uri;
            let pos = params.text_document_position.position;
            let persisted = load_persisted_config(&state.config_path);
            if !persisted.completion_enabled() {
                let empty = CompletionResponse::Array(Vec::new());
                connection
                    .sender
                    .send(Message::Response(Response::new_ok(req.id, empty)))?;
                return Ok(());
            }
            let Some(doc) = state.docs.get(uri) else {
                let empty = CompletionResponse::Array(Vec::new());
                connection
                    .sender
                    .send(Message::Response(Response::new_ok(req.id, empty)))?;
                return Ok(());
            };
            let dialect = persisted.effective_dialect(doc.auto_dialect);
            match complete(&doc.text, dialect, pos) {
                Ok(items) => {
                    let resp = CompletionResponse::Array(items);
                    connection
                        .sender
                        .send(Message::Response(Response::new_ok(req.id, resp)))?;
                }
                Err(CompletionError::InvalidPosition) => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!(
                            "Invalid cursor position: line {}, character {}",
                            pos.line, pos.character
                        ),
                    )?;
                }
            }
        }
        Formatting::METHOD => {
            let params: lsp_types::DocumentFormattingParams =
                match serde_json::from_value(req.params) {
                    Ok(p) => p,
                    Err(e) => {
                        send_error(
                            connection,
                            req.id,
                            ErrorCode::InvalidParams,
                            format!("Invalid formatting params: {e}"),
                        )?;
                        return Ok(());
                    }
                };
            let persisted = load_persisted_config(&state.config_path);
            let edits = if !persisted.formatting_enabled() {
                Vec::new()
            } else {
                match state.docs.get(&params.text_document.uri) {
                    Some(doc) => {
                        let baseline = state.init_format.resolve(&params.options);
                        let cfg = persisted.apply_to_format(baseline);
                        let dialect = persisted.effective_dialect(doc.auto_dialect);
                        format_document(&doc.text, dialect, cfg)
                    }
                    None => Vec::new(),
                }
            };
            connection
                .sender
                .send(Message::Response(Response::new_ok(req.id, edits)))?;
        }
        _ => {
            send_error(
                connection,
                req.id,
                ErrorCode::MethodNotFound,
                format!("Unsupported method: {}", req.method),
            )?;
        }
    }
    Ok(())
}

fn send_error(
    connection: &Connection,
    id: RequestId,
    code: ErrorCode,
    message: String,
) -> Result<(), Box<dyn std::error::Error>> {
    let resp = Response::new_err(id, code as i32, message);
    connection.sender.send(Message::Response(resp))?;
    Ok(())
}
