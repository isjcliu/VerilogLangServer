use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, Exit, Notification as _,
    PublishDiagnostics,
};
use lsp_types::request::{
    CodeActionRequest, Completion, DocumentSymbolRequest, FoldingRangeRequest, Formatting,
    GotoDefinition, HoverRequest, Initialize, InlayHintRequest, PrepareRenameRequest,
    RangeFormatting, References, Rename, Request as _, SemanticTokensFullRequest, Shutdown,
    WorkspaceSymbolRequest,
};
use lsp_types::{
    CodeActionKind, CodeActionOptions, CodeActionOrCommand, CodeActionParams,
    CodeActionProviderCapability, CompletionOptions, CompletionResponse, Diagnostic,
    DocumentSymbolParams, FoldingRangeParams, FoldingRangeProviderCapability, GotoDefinitionParams,
    HoverParams, HoverProviderCapability, InitializeParams, InitializeResult, InlayHintParams,
    OneOf, PositionEncodingKind, PublishDiagnosticsParams, ReferenceParams, RenameOptions,
    RenameParams, SemanticTokens, SemanticTokensFullOptions, SemanticTokensOptions,
    SemanticTokensResult, SemanticTokensServerCapabilities, ServerCapabilities, ServerInfo,
    TextDocumentSyncCapability, TextDocumentSyncKind, Uri, WorkspaceEdit, WorkspaceSymbolParams,
};

use crate::completion::{
    complete_with_workspace, CompletionError, CompletionFormat, WorkspaceCompletionContext,
};
use crate::config::{
    load_persisted_config, resolve_config_path, DialectMode, InitFormatOptions, PersistedConfig,
};
use crate::dialect::Dialect;
use crate::diagnostics::diagnostics_with_workspace;
use crate::folding::folding_ranges;
use crate::formatter::{format_document_extended, format_range_extended};
use crate::inlay_hints::inlay_hints;
use crate::navigation::{
    definition, document_symbols, hover, references, workspace_symbols, NavCache, OpenDocInput,
};
use crate::parser::instantiated_modules;
use crate::position::LineIndex;
use crate::semantic_tokens::{legend, semantic_tokens_full, semantic_tokens_full_enhanced};
use crate::workspace::{
    changed_modules, key_to_uri, uri_to_key, ModuleTable, WorkspaceIndex,
};

#[derive(Debug, Clone)]
struct DocumentState {
    text: String,
    version: i32,
    /// Dialect derived from the document's `languageId` and URI at `didOpen`.
    /// The effective dialect per request combines this with the latest
    /// persisted `dialect.mode` (so forcing verilog/systemverilog/auto applies
    /// immediately without reopening the document or restarting the server).
    auto_dialect: Dialect,
    /// Cached line index, rebuilt only when `text` is updated at open/change.
    line_index: LineIndex,
    /// Internal per-document revision incremented for each accepted lifecycle
    /// event (never the client-supplied LSP version).
    rev: u64,
}

#[derive(Debug)]
struct ServerState {
    /// Open documents keyed by normalized path key.
    docs: HashMap<String, DocumentState>,
    workspace_roots: Vec<String>,
    workspace_index: WorkspaceIndex,
    workspace_table: ModuleTable,
    init_format: InitFormatOptions,
    config_path: PathBuf,
    shutdown_requested: bool,
    /// Strictly monotonic internal document generation counter.
    doc_rev: u64,
    /// Strictly monotonic workspace-index rebuild generation counter.
    ws_rev: u64,
    /// Persistent navigation / per-file parse caches.
    cache: NavCache,
}

impl ServerState {
    fn new(config_path: PathBuf) -> Self {
        Self {
            docs: HashMap::new(),
            workspace_roots: Vec::new(),
            workspace_index: WorkspaceIndex::default(),
            workspace_table: ModuleTable::default(),
            init_format: InitFormatOptions::default(),
            config_path,
            shutdown_requested: false,
            doc_rev: 0,
            ws_rev: 0,
            cache: NavCache::new(),
        }
    }
}

/// Build the advertised LSP server capabilities.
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
            trigger_characters: Some(vec!["`".to_string(), ".".to_string()]),
            ..Default::default()
        }),
        document_formatting_provider: Some(OneOf::Left(true)),
        document_range_formatting_provider: Some(OneOf::Left(true)),
        folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),
        inlay_hint_provider: Some(OneOf::Left(true)),
        document_symbol_provider: Some(OneOf::Left(true)),
        workspace_symbol_provider: Some(OneOf::Left(true)),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: Default::default(),
        })),
        code_action_provider: Some(CodeActionProviderCapability::Options(CodeActionOptions {
            code_action_kinds: Some(vec![CodeActionKind::QUICKFIX]),
            resolve_provider: None,
            work_done_progress_options: Default::default(),
        })),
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
/// completion, formatting, diagnostics, and navigation request so edits take
/// effect on the next request with no caching (including same-length rewrites).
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
                handle_request(connection, &mut state, req)?;
            }
            Message::Notification(notif) => {
                if notif.method == Exit::METHOD {
                    return Ok(if state.shutdown_requested { 0 } else { 1 });
                }
                handle_notification(connection, &mut state, notif)?;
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

    let mut roots: Vec<String> = Vec::new();
    if let Some(folders) = params.workspace_folders.as_ref() {
        for folder in folders {
            if let Some(key) = uri_to_key(&folder.uri) {
                roots.push(key);
            }
        }
    }
    let root_uri = {
        #[allow(deprecated)]
        params.root_uri.as_ref()
    };
    if roots.is_empty() {
        if let Some(root_uri) = root_uri {
            if let Some(key) = uri_to_key(root_uri) {
                roots.push(key);
            }
        }
    }
    state.workspace_roots = roots;

    let persisted = load_persisted_config(&state.config_path);
    state.workspace_index =
        WorkspaceIndex::build(state.workspace_roots.clone(), persisted.effective_workspace());
    state.ws_rev = state.ws_rev.saturating_add(1);
    state.workspace_table = compute_current_table(state, &persisted);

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

fn handle_notification(
    connection: &Connection,
    state: &mut ServerState,
    notif: Notification,
) -> Result<(), Box<dyn std::error::Error>> {
    match notif.method.as_str() {
        DidOpenTextDocument::METHOD => {
            if let Ok(params) =
                serde_json::from_value::<lsp_types::DidOpenTextDocumentParams>(notif.params)
            {
                let td = params.text_document;
                let auto_dialect = Dialect::detect(&td.language_id, td.uri.as_str());
                let key = uri_to_key(&td.uri).unwrap_or_else(|| td.uri.as_str().to_string());
                let version = td.version;
                let text = td.text;
                let line_index = LineIndex::new(&text);
                state.doc_rev = state.doc_rev.saturating_add(1);
                let rev = state.doc_rev;
                state.docs.insert(
                    key.clone(),
                    DocumentState {
                        text,
                        version,
                        auto_dialect,
                        line_index,
                        rev,
                    },
                );
                let persisted = load_persisted_config(&state.config_path);
                refresh_workspace_table(connection, state, &persisted, Some(&key))?;
                let diag_text = state
                    .docs
                    .get(&key)
                    .map(|doc| doc.text.clone())
                    .unwrap_or_default();
                let doc_auto = state
                    .docs
                    .get(&key)
                    .map(|doc| doc.auto_dialect)
                    .unwrap_or(auto_dialect);
                let dialect = persisted.effective_dialect(doc_auto);
                let diags = compute_diagnostics(
                    &diag_text,
                    dialect,
                    persisted.diagnostics_enabled(),
                    state.workspace_table.trusted_map(),
                );
                publish_diagnostics(connection, key_to_uri(&key), Some(version), diags)?;
            }
        }
        DidChangeTextDocument::METHOD => {
            if let Ok(params) =
                serde_json::from_value::<lsp_types::DidChangeTextDocumentParams>(notif.params)
            {
                let uri = params.text_document.uri;
                let version = params.text_document.version;
                let last_text = params
                    .content_changes
                    .into_iter()
                    .last()
                    .map(|change| change.text);
                let key = uri_to_key(&uri).unwrap_or_else(|| uri.as_str().to_string());
                let next_rev = state.doc_rev.saturating_add(1);
                let accepted = if let Some(doc) = state.docs.get_mut(&key) {
                    // Ignore stale/out-of-order versions silently (no diagnostics push).
                    if version < doc.version {
                        return Ok(());
                    }
                    // Equal or newer versions are valid updates.
                    if let Some(text) = last_text {
                        doc.text = text;
                        doc.line_index = LineIndex::new(&doc.text);
                    }
                    doc.version = version;
                    doc.rev = next_rev;
                    true
                } else {
                    false
                };
                if accepted {
                    state.doc_rev = next_rev;
                    let persisted = load_persisted_config(&state.config_path);
                    refresh_workspace_table(connection, state, &persisted, Some(&key))?;
                    let Some((diag_text, auto_dialect)) = state
                        .docs
                        .get(&key)
                        .map(|doc| (doc.text.clone(), doc.auto_dialect))
                    else {
                        return Ok(());
                    };
                    let dialect = persisted.effective_dialect(auto_dialect);
                    let diags = compute_diagnostics(
                        &diag_text,
                        dialect,
                        persisted.diagnostics_enabled(),
                        state.workspace_table.trusted_map(),
                    );
                    publish_diagnostics(connection, key_to_uri(&key), Some(version), diags)?;
                }
            }
        }
        DidCloseTextDocument::METHOD => {
            if let Ok(params) =
                serde_json::from_value::<lsp_types::DidCloseTextDocumentParams>(notif.params)
            {
                let uri = params.text_document.uri;
                let key = uri_to_key(&uri).unwrap_or_else(|| uri.as_str().to_string());
                state.docs.remove(&key);
                state.doc_rev = state.doc_rev.saturating_add(1);
                let persisted = load_persisted_config(&state.config_path);
                refresh_workspace_table(connection, state, &persisted, Some(&key))?;
                publish_diagnostics(connection, key_to_uri(&key), None, Vec::new())?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn compute_diagnostics(
    text: &str,
    dialect: Dialect,
    enabled: bool,
    trusted: &HashMap<String, crate::parser::ModuleSignature>,
) -> Vec<Diagnostic> {
    if enabled {
        diagnostics_with_workspace(text, dialect, trusted)
    } else {
        Vec::new()
    }
}

fn publish_diagnostics(
    connection: &Connection,
    uri: Uri,
    version: Option<i32>,
    diagnostics: Vec<Diagnostic>,
) -> Result<(), Box<dyn std::error::Error>> {
    let params = PublishDiagnosticsParams {
        uri,
        diagnostics,
        version,
    };
    let notification = Notification {
        method: PublishDiagnostics::METHOD.to_string(),
        params: serde_json::to_value(params)?,
    };
    connection
        .sender
        .send(Message::Notification(notification))?;
    Ok(())
}

fn open_docs_map(
    state: &ServerState,
    persisted: &PersistedConfig,
) -> BTreeMap<String, OpenDocInput> {
    state
        .docs
        .iter()
        .map(|(key, doc)| {
            (
                key.clone(),
                OpenDocInput {
                    text: doc.text.clone(),
                    dialect: persisted.effective_dialect(doc.auto_dialect),
                    rev: doc.rev,
                },
            )
        })
        .collect()
}

fn compute_current_table(state: &mut ServerState, persisted: &PersistedConfig) -> ModuleTable {
    let open_docs = open_docs_map(state, persisted);
    let disk_mode = persisted.dialect_mode.unwrap_or(DialectMode::Auto);
    let ws_rev = state.ws_rev;
    let index = &state.workspace_index;
    let cache = &mut state.cache;
    cache.compute_module_table(index, &open_docs, disk_mode, ws_rev)
}

/// Rebuild the disk index when `workspace` config changed, recompute the module
/// table, and refresh diagnostics for other open files that instantiate a
/// module whose semantic signature/availability changed.
fn refresh_workspace_table(
    connection: &Connection,
    state: &mut ServerState,
    persisted: &PersistedConfig,
    skip_key: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let new_ws = persisted.effective_workspace();
    let mut rebuilt = false;
    if state.workspace_index.config != new_ws {
        state.workspace_index =
            WorkspaceIndex::build(state.workspace_roots.clone(), new_ws);
        state.ws_rev = state.ws_rev.saturating_add(1);
        state.cache.drop_disk_caches();
        rebuilt = true;
    }
    let changed = if !rebuilt {
        if let Some(changed_key) = skip_key {
            let open_docs = open_docs_map(state, persisted);
            let disk_mode = persisted.dialect_mode.unwrap_or(DialectMode::Auto);
            let ws_rev = state.ws_rev;
            let index = &state.workspace_index;
            let cache = &mut state.cache;
            let table = &mut state.workspace_table;
            if let Some(changed) = cache.refresh_module_table_for_doc(
                index,
                &open_docs,
                disk_mode,
                ws_rev,
                changed_key,
                table,
            ) {
                changed
            } else {
                let old_table = state.workspace_table.clone();
                let new_table = compute_current_table(state, persisted);
                let changed = changed_modules(&old_table, &new_table);
                state.workspace_table = new_table;
                changed
            }
        } else {
            let old_table = state.workspace_table.clone();
            let new_table = compute_current_table(state, persisted);
            let changed = changed_modules(&old_table, &new_table);
            state.workspace_table = new_table;
            changed
        }
    } else {
        let old_table = state.workspace_table.clone();
        let new_table = compute_current_table(state, persisted);
        let changed = changed_modules(&old_table, &new_table);
        state.workspace_table = new_table;
        changed
    };
    if changed.is_empty() {
        return Ok(());
    }

    for (key, doc) in &state.docs {
        if skip_key == Some(key.as_str()) {
            continue;
        }
        let dialect = persisted.effective_dialect(doc.auto_dialect);
        let instantiates = instantiated_modules(&doc.text, dialect)
            .iter()
            .any(|name| changed.contains(name));
        if !instantiates {
            continue;
        }
        let diags = compute_diagnostics(
            &doc.text,
            dialect,
            persisted.diagnostics_enabled(),
            state.workspace_table.trusted_map(),
        );
        publish_diagnostics(
            connection,
            key_to_uri(key),
            Some(doc.version),
            diags,
        )?;
    }
    Ok(())
}

fn sync_workspace_for_request(
    connection: &Connection,
    state: &mut ServerState,
    persisted: &PersistedConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    if state.workspace_index.config != persisted.effective_workspace() {
        refresh_workspace_table(connection, state, persisted, None)?;
    }
    Ok(())
}

/// Ensure the persistent navigation workspace is valid for the current state.
fn ensure_nav_workspace(state: &mut ServerState, persisted: &PersistedConfig) {
    let disk_mode = persisted.dialect_mode.unwrap_or(DialectMode::Auto);
    if state.cache.fast_hit(state.doc_rev, state.ws_rev, disk_mode) {
        return;
    }
    let open_docs = open_docs_map(state, persisted);
    let doc_rev = state.doc_rev;
    let ws_rev = state.ws_rev;
    let index = &state.workspace_index;
    let cache = &mut state.cache;
    cache.ensure_workspace(index, &open_docs, disk_mode, doc_rev, ws_rev);
}

fn send_result<T: serde::Serialize>(
    connection: &Connection,
    id: RequestId,
    result: T,
) -> Result<(), Box<dyn std::error::Error>> {
    connection
        .sender
        .send(Message::Response(Response::new_ok(id, result)))?;
    Ok(())
}

fn handle_request(
    connection: &Connection,
    state: &mut ServerState,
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
            let key = uri_to_key(&params.text_document.uri)
                .unwrap_or_else(|| params.text_document.uri.as_str().to_string());
            let result = if !persisted.semantic_tokens_enabled() {
                SemanticTokensResult::Tokens(SemanticTokens {
                    result_id: None,
                    data: Vec::new(),
                })
            } else {
                match state.docs.get(&key) {
                    Some(doc) => {
                        let dialect = persisted.effective_dialect(doc.auto_dialect);
                        let tokens = if persisted.semantic_tokens_enhanced_enabled() {
                            semantic_tokens_full_enhanced(&doc.text, dialect)
                        } else {
                            semantic_tokens_full(&doc.text, dialect)
                        };
                        SemanticTokensResult::Tokens(tokens)
                    }
                    None => SemanticTokensResult::Tokens(SemanticTokens {
                        result_id: None,
                        data: Vec::new(),
                    }),
                }
            };
            send_result(connection, req.id, result)?;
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
            let key = uri_to_key(uri).unwrap_or_else(|| uri.as_str().to_string());
            let pos = params.text_document_position.position;
            let persisted = load_persisted_config(&state.config_path);
            if !persisted.completion_enabled() {
                send_result(connection, req.id, CompletionResponse::Array(Vec::new()))?;
                return Ok(());
            }
            let (auto_dialect, valid_pos) = match state.docs.get(&key) {
                Some(doc) => (
                    doc.auto_dialect,
                    doc.line_index.position_to_byte(&doc.text, pos).is_some(),
                ),
                None => {
                    send_result(connection, req.id, CompletionResponse::Array(Vec::new()))?;
                    return Ok(());
                }
            };
            if !valid_pos {
                send_error(
                    connection,
                    req.id,
                    ErrorCode::InvalidParams,
                    format!(
                        "Invalid cursor position: line {}, character {}",
                        pos.line, pos.character
                    ),
                )?;
                return Ok(());
            }
            sync_workspace_for_request(connection, state, &persisted)?;
            let dialect = persisted.effective_dialect(auto_dialect);
            let format = persisted.apply_to_format(state.init_format.resolve_default());
            let completion_format = CompletionFormat {
                indent_width: format.indent_width,
                use_tabs: format.use_tabs,
            };
            ensure_nav_workspace(state, &persisted);
            let text = state
                .docs
                .get(&key)
                .map(|doc| doc.text.clone())
                .unwrap_or_default();
            let nav = state.cache.current().expect("navigation cache initialized");
            let ctx = WorkspaceCompletionContext {
                nav,
                trusted_modules: state.workspace_table.trusted_map(),
                file_key: &key,
                format: completion_format,
            };
            match complete_with_workspace(&text, dialect, pos, &ctx) {
                Ok(items) => {
                    send_result(connection, req.id, CompletionResponse::Array(items))?;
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
            let key = uri_to_key(&params.text_document.uri)
                .unwrap_or_else(|| params.text_document.uri.as_str().to_string());
            let edits = if !persisted.formatting_enabled() {
                Vec::new()
            } else {
                match state.docs.get(&key) {
                    Some(doc) => {
                        let baseline = state.init_format.resolve_extended(&params.options);
                        let cfg = persisted.apply_to_extended_format(baseline);
                        let dialect = persisted.effective_dialect(doc.auto_dialect);
                        format_document_extended(&doc.text, dialect, cfg)
                    }
                    None => Vec::new(),
                }
            };
            send_result(connection, req.id, edits)?;
        }
        RangeFormatting::METHOD => {
            let params: lsp_types::DocumentRangeFormattingParams =
                match serde_json::from_value(req.params) {
                    Ok(p) => p,
                    Err(e) => {
                        send_error(
                            connection,
                            req.id,
                            ErrorCode::InvalidParams,
                            format!("Invalid rangeFormatting params: {e}"),
                        )?;
                        return Ok(());
                    }
                };
            let key = uri_to_key(&params.text_document.uri)
                .unwrap_or_else(|| params.text_document.uri.as_str().to_string());
            let Some(doc) = state.docs.get(&key) else {
                send_result(connection, req.id, Vec::<lsp_types::TextEdit>::new())?;
                return Ok(());
            };
            // Validate the requested UTF-16 range before feature switches.
            let index = &doc.line_index;
            let valid_range = index
                .position_to_byte(&doc.text, params.range.start)
                .is_some()
                && index
                    .position_to_byte(&doc.text, params.range.end)
                    .is_some()
                && (params.range.start.line < params.range.end.line
                    || (params.range.start.line == params.range.end.line
                        && params.range.start.character <= params.range.end.character));
            if !valid_range {
                send_error(
                    connection,
                    req.id,
                    ErrorCode::InvalidParams,
                    "Invalid range formatting range".to_string(),
                )?;
                return Ok(());
            }
            let persisted = load_persisted_config(&state.config_path);
            if !persisted.formatting_enabled() {
                send_result(connection, req.id, Vec::<lsp_types::TextEdit>::new())?;
                return Ok(());
            }
            let baseline = state.init_format.resolve_extended(&params.options);
            let cfg = persisted.apply_to_extended_format(baseline);
            let dialect = persisted.effective_dialect(doc.auto_dialect);
            let edits = format_range_extended(&doc.text, dialect, cfg, params.range);
            send_result(connection, req.id, edits)?;
        }
        FoldingRangeRequest::METHOD => {
            let params: FoldingRangeParams = match serde_json::from_value(req.params) {
                Ok(p) => p,
                Err(e) => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!("Invalid foldingRange params: {e}"),
                    )?;
                    return Ok(());
                }
            };
            let key = uri_to_key(&params.text_document.uri)
                .unwrap_or_else(|| params.text_document.uri.as_str().to_string());
            let Some(doc) = state.docs.get(&key) else {
                send_result(connection, req.id, Vec::<lsp_types::FoldingRange>::new())?;
                return Ok(());
            };
            let persisted = load_persisted_config(&state.config_path);
            let dialect = persisted.effective_dialect(doc.auto_dialect);
            let ranges = folding_ranges(&doc.text, dialect);
            send_result(connection, req.id, ranges)?;
        }
        InlayHintRequest::METHOD => {
            let params: InlayHintParams = match serde_json::from_value(req.params) {
                Ok(p) => p,
                Err(e) => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!("Invalid inlayHint params: {e}"),
                    )?;
                    return Ok(());
                }
            };
            let key = uri_to_key(&params.text_document.uri)
                .unwrap_or_else(|| params.text_document.uri.as_str().to_string());
            if !state.docs.contains_key(&key) {
                send_result(connection, req.id, Vec::<lsp_types::InlayHint>::new())?;
                return Ok(());
            }
            let persisted = load_persisted_config(&state.config_path);
            sync_workspace_for_request(connection, state, &persisted)?;
            let Some(doc) = state.docs.get(&key) else {
                send_result(connection, req.id, Vec::<lsp_types::InlayHint>::new())?;
                return Ok(());
            };
            let dialect = persisted.effective_dialect(doc.auto_dialect);
            let hints = inlay_hints(
                &doc.text,
                dialect,
                params.range,
                state.workspace_table.trusted_map(),
            );
            send_result(connection, req.id, hints)?;
        }
        DocumentSymbolRequest::METHOD => {
            let params: DocumentSymbolParams = match serde_json::from_value(req.params) {
                Ok(p) => p,
                Err(e) => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!("Invalid documentSymbol params: {e}"),
                    )?;
                    return Ok(());
                }
            };
            let persisted = load_persisted_config(&state.config_path);
            if !persisted.navigation_enabled() {
                send_result(connection, req.id, Vec::<lsp_types::DocumentSymbol>::new())?;
                return Ok(());
            }
            let key = uri_to_key(&params.text_document.uri)
                .unwrap_or_else(|| params.text_document.uri.as_str().to_string());
            if !state.docs.contains_key(&key) {
                send_result(connection, req.id, Vec::<lsp_types::DocumentSymbol>::new())?;
                return Ok(());
            }
            sync_workspace_for_request(connection, state, &persisted)?;
            ensure_nav_workspace(state, &persisted);
            let ws = state.cache.current().expect("navigation cache initialized");
            let symbols = document_symbols(ws, &key);
            send_result(connection, req.id, symbols)?;
        }
        WorkspaceSymbolRequest::METHOD => {
            let params: WorkspaceSymbolParams = match serde_json::from_value(req.params) {
                Ok(p) => p,
                Err(e) => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!("Invalid workspace/symbol params: {e}"),
                    )?;
                    return Ok(());
                }
            };
            let persisted = load_persisted_config(&state.config_path);
            if !persisted.navigation_enabled() {
                send_result(connection, req.id, Vec::<lsp_types::WorkspaceSymbol>::new())?;
                return Ok(());
            }
            sync_workspace_for_request(connection, state, &persisted)?;
            ensure_nav_workspace(state, &persisted);
            let ws = state.cache.current().expect("navigation cache initialized");
            let symbols = workspace_symbols(ws, &params.query);
            send_result(connection, req.id, symbols)?;
        }
        HoverRequest::METHOD => {
            let params: HoverParams = match serde_json::from_value(req.params) {
                Ok(p) => p,
                Err(e) => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!("Invalid hover params: {e}"),
                    )?;
                    return Ok(());
                }
            };
            let persisted = load_persisted_config(&state.config_path);
            if !persisted.navigation_enabled() {
                send_result(connection, req.id, Option::<lsp_types::Hover>::None)?;
                return Ok(());
            }
            let pos_params = params.text_document_position_params;
            let uri = &pos_params.text_document.uri;
            let key = uri_to_key(uri).unwrap_or_else(|| uri.as_str().to_string());
            let Some(doc) = state.docs.get(&key) else {
                send_result(connection, req.id, Option::<lsp_types::Hover>::None)?;
                return Ok(());
            };
            let offset = match doc.line_index.position_to_byte(&doc.text, pos_params.position)
            {
                Some(o) => o,
                None => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!(
                            "Invalid cursor position: line {}, character {}",
                            pos_params.position.line, pos_params.position.character
                        ),
                    )?;
                    return Ok(());
                }
            };
            sync_workspace_for_request(connection, state, &persisted)?;
            ensure_nav_workspace(state, &persisted);
            let ws = state.cache.current().expect("navigation cache initialized");
            let result = hover(ws, &key, offset);
            send_result(connection, req.id, result)?;
        }
        GotoDefinition::METHOD => {
            let params: GotoDefinitionParams = match serde_json::from_value(req.params) {
                Ok(p) => p,
                Err(e) => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!("Invalid definition params: {e}"),
                    )?;
                    return Ok(());
                }
            };
            let persisted = load_persisted_config(&state.config_path);
            if !persisted.navigation_enabled() {
                send_result(connection, req.id, Vec::<lsp_types::Location>::new())?;
                return Ok(());
            }
            let pos_params = params.text_document_position_params;
            let uri = &pos_params.text_document.uri;
            let key = uri_to_key(uri).unwrap_or_else(|| uri.as_str().to_string());
            let Some(doc) = state.docs.get(&key) else {
                send_result(connection, req.id, Vec::<lsp_types::Location>::new())?;
                return Ok(());
            };
            let offset = match doc.line_index.position_to_byte(&doc.text, pos_params.position)
            {
                Some(o) => o,
                None => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!(
                            "Invalid cursor position: line {}, character {}",
                            pos_params.position.line, pos_params.position.character
                        ),
                    )?;
                    return Ok(());
                }
            };
            sync_workspace_for_request(connection, state, &persisted)?;
            ensure_nav_workspace(state, &persisted);
            let ws = state.cache.current().expect("navigation cache initialized");
            let result = definition(ws, &key, offset);
            send_result(connection, req.id, result)?;
        }
        References::METHOD => {
            let params: ReferenceParams = match serde_json::from_value(req.params) {
                Ok(p) => p,
                Err(e) => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!("Invalid references params: {e}"),
                    )?;
                    return Ok(());
                }
            };
            let persisted = load_persisted_config(&state.config_path);
            if !persisted.navigation_enabled() {
                send_result(connection, req.id, Vec::<lsp_types::Location>::new())?;
                return Ok(());
            }
            let pos_params = params.text_document_position;
            let uri = &pos_params.text_document.uri;
            let key = uri_to_key(uri).unwrap_or_else(|| uri.as_str().to_string());
            let Some(doc) = state.docs.get(&key) else {
                send_result(connection, req.id, Vec::<lsp_types::Location>::new())?;
                return Ok(());
            };
            let offset = match doc.line_index.position_to_byte(&doc.text, pos_params.position)
            {
                Some(o) => o,
                None => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!(
                            "Invalid cursor position: line {}, character {}",
                            pos_params.position.line, pos_params.position.character
                        ),
                    )?;
                    return Ok(());
                }
            };
            sync_workspace_for_request(connection, state, &persisted)?;
            ensure_nav_workspace(state, &persisted);
            let ws = state.cache.current().expect("navigation cache initialized");
            let result = references(ws, &key, offset, params.context.include_declaration);
            send_result(connection, req.id, result)?;
        }
        PrepareRenameRequest::METHOD => {
            let params: lsp_types::TextDocumentPositionParams =
                match serde_json::from_value(req.params) {
                    Ok(p) => p,
                    Err(e) => {
                        send_error(
                            connection,
                            req.id,
                            ErrorCode::InvalidParams,
                            format!("Invalid prepareRename params: {e}"),
                        )?;
                        return Ok(());
                    }
                };
            let persisted = load_persisted_config(&state.config_path);
            if !persisted.refactor_enabled() {
                send_result(
                    connection,
                    req.id,
                    Option::<lsp_types::PrepareRenameResponse>::None,
                )?;
                return Ok(());
            }
            let key = uri_to_key(&params.text_document.uri)
                .unwrap_or_else(|| params.text_document.uri.as_str().to_string());
            let Some(doc) = state.docs.get(&key) else {
                send_result(
                    connection,
                    req.id,
                    Option::<lsp_types::PrepareRenameResponse>::None,
                )?;
                return Ok(());
            };
            let Some(offset) = doc.line_index.position_to_byte(&doc.text, params.position) else {
                send_error(
                    connection,
                    req.id,
                    ErrorCode::InvalidParams,
                    format!(
                        "Invalid cursor position: line {}, character {}",
                        params.position.line, params.position.character
                    ),
                )?;
                return Ok(());
            };
            sync_workspace_for_request(connection, state, &persisted)?;
            ensure_nav_workspace(state, &persisted);
            let nav = state.cache.current().expect("navigation cache initialized");
            let result = crate::refactor::prepare_rename(nav, &key, offset);
            send_result(connection, req.id, result)?;
        }
        Rename::METHOD => {
            let params: RenameParams = match serde_json::from_value(req.params) {
                Ok(p) => p,
                Err(e) => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!("Invalid rename params: {e}"),
                    )?;
                    return Ok(());
                }
            };
            let persisted = load_persisted_config(&state.config_path);
            if !persisted.refactor_enabled() {
                send_result(connection, req.id, Option::<WorkspaceEdit>::None)?;
                return Ok(());
            }
            let uri = &params.text_document_position.text_document.uri;
            let key = uri_to_key(uri).unwrap_or_else(|| uri.as_str().to_string());
            let Some(doc) = state.docs.get(&key) else {
                send_result(connection, req.id, Option::<WorkspaceEdit>::None)?;
                return Ok(());
            };
            let Some(offset) = doc
                .line_index
                .position_to_byte(&doc.text, params.text_document_position.position)
            else {
                send_error(
                    connection,
                    req.id,
                    ErrorCode::InvalidParams,
                    format!(
                        "Invalid cursor position: line {}, character {}",
                        params.text_document_position.position.line,
                        params.text_document_position.position.character
                    ),
                )?;
                return Ok(());
            };
            sync_workspace_for_request(connection, state, &persisted)?;
            ensure_nav_workspace(state, &persisted);
            let nav = state.cache.current().expect("navigation cache initialized");
            match crate::refactor::rename(nav, &key, offset, &params.new_name) {
                Ok(edit) => send_result(connection, req.id, Some(edit))?,
                Err(crate::refactor::RenameError::InvalidName(msg)) => {
                    send_error(connection, req.id, ErrorCode::InvalidParams, msg)?;
                }
            }
        }
        CodeActionRequest::METHOD => {
            let params: CodeActionParams = match serde_json::from_value(req.params) {
                Ok(p) => p,
                Err(e) => {
                    send_error(
                        connection,
                        req.id,
                        ErrorCode::InvalidParams,
                        format!("Invalid codeAction params: {e}"),
                    )?;
                    return Ok(());
                }
            };
            let persisted = load_persisted_config(&state.config_path);
            if !persisted.refactor_enabled() {
                send_result(connection, req.id, Vec::<CodeActionOrCommand>::new())?;
                return Ok(());
            }
            let key = uri_to_key(&params.text_document.uri)
                .unwrap_or_else(|| params.text_document.uri.as_str().to_string());
            let Some(doc) = state.docs.get(&key) else {
                send_result(connection, req.id, Vec::<CodeActionOrCommand>::new())?;
                return Ok(());
            };
            let li = &doc.line_index;
            let start_byte = li.position_to_byte(&doc.text, params.range.start);
            let end_byte = li.position_to_byte(&doc.text, params.range.end);
            let (Some(start_byte), Some(end_byte)) = (start_byte, end_byte) else {
                send_error(
                    connection,
                    req.id,
                    ErrorCode::InvalidParams,
                    format!(
                        "Invalid range: ({},{})..({},{})",
                        params.range.start.line,
                        params.range.start.character,
                        params.range.end.line,
                        params.range.end.character
                    ),
                )?;
                return Ok(());
            };
            if start_byte > end_byte {
                send_error(
                    connection,
                    req.id,
                    ErrorCode::InvalidParams,
                    "Invalid range: start is after end".to_string(),
                )?;
                return Ok(());
            }
            sync_workspace_for_request(connection, state, &persisted)?;
            ensure_nav_workspace(state, &persisted);
            let nav = state.cache.current().expect("navigation cache initialized");
            let actions = crate::refactor::code_actions(
                nav,
                &key,
                state.workspace_table.trusted_map(),
                start_byte,
                end_byte,
                params.context.only.as_deref(),
            );
            let result: Vec<CodeActionOrCommand> = actions
                .into_iter()
                .map(CodeActionOrCommand::CodeAction)
                .collect();
            send_result(connection, req.id, result)?;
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
