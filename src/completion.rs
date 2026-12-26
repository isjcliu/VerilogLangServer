use std::collections::{HashMap, HashSet};

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionTextEdit, Position, Range, TextEdit,
};

use crate::dialect::Dialect;
use crate::keywords::{keywords_for, is_keyword};
use crate::lexer::{lex, Token, TokenKind};
use crate::navigation::{DeclKind, NavWorkspace};
use crate::parser::{make_sig_tokens, ModuleSignature, NetType, PackedDims};
use crate::position::LineIndex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletionFormat {
    pub indent_width: u32,
    pub use_tabs: bool,
}

impl Default for CompletionFormat {
    fn default() -> Self {
        Self {
            indent_width: 4,
            use_tabs: false,
        }
    }
}

pub struct WorkspaceCompletionContext<'a> {
    pub nav: &'a NavWorkspace,
    pub trusted_modules: &'a HashMap<String, ModuleSignature>,
    pub file_key: &'a str,
    pub format: CompletionFormat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletionError {
    InvalidPosition,
}

/// Compute keyword completions at `position` in `text` for `dialect`.
///
/// Returns `Err(CompletionError::InvalidPosition)` if `position` is outside the document
/// or splits a UTF-16 surrogate pair.
pub fn complete(
    text: &str,
    dialect: Dialect,
    position: Position,
) -> Result<Vec<CompletionItem>, CompletionError> {
    let line_index = LineIndex::new(text);
    let cursor = line_index
        .position_to_byte(text, position)
        .ok_or(CompletionError::InvalidPosition)?;

    let tokens = lex(text, dialect);
    let Some((prefix, replace_start, replace_end)) =
        find_completion_context(text, &tokens, cursor)
    else {
        return Ok(Vec::new());
    };

    let replace_range = Range::new(
        line_index.byte_to_position(text, replace_start),
        line_index.byte_to_position(text, replace_end),
    );

    let items = keywords_for(dialect)
        .iter()
        .filter(|kw| kw.starts_with(prefix))
        .map(|&kw| CompletionItem {
            label: kw.to_string(),
            kind: Some(CompletionItemKind::KEYWORD),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                range: replace_range,
                new_text: kw.to_string(),
            })),
            ..Default::default()
        })
        .collect();

    Ok(items)
}

/// Returns `Some((prefix, replace_start, replace_end))` if completion is allowed at `cursor`,
/// or `None` if `cursor` is inside a comment, string, directive, macro name, escaped identifier,
/// or system identifier.
fn find_completion_context<'a>(
    text: &'a str,
    tokens: &[Token],
    cursor: usize,
) -> Option<(&'a str, usize, usize)> {
    if tokens.is_empty() {
        return Some(("", cursor, cursor));
    }

    // Check if cursor falls strictly inside a token or right at its end boundary.
    for (idx, tok) in tokens.iter().enumerate() {
        if cursor > tok.start && cursor < tok.end {
            // Strictly inside `tok`
            return match tok.kind {
                TokenKind::Keyword | TokenKind::Identifier => {
                    Some((&text[tok.start..cursor], tok.start, tok.end))
                }
                TokenKind::Whitespace | TokenKind::Newline | TokenKind::Other => {
                    Some(("", cursor, cursor))
                }
                TokenKind::LineComment
                | TokenKind::BlockComment { .. }
                | TokenKind::StringLiteral { .. }
                | TokenKind::DirectiveLine
                | TokenKind::MacroName
                | TokenKind::EscapedIdentifier
                | TokenKind::SystemIdentifier => None,
            };
        }

        if cursor == tok.end {
            match tok.kind {
                TokenKind::Keyword | TokenKind::Identifier => {
                    return Some((&text[tok.start..tok.end], tok.start, tok.end));
                }
                TokenKind::LineComment
                | TokenKind::DirectiveLine
                | TokenKind::MacroName
                | TokenKind::EscapedIdentifier
                | TokenKind::SystemIdentifier
                | TokenKind::BlockComment { closed: false }
                | TokenKind::StringLiteral { closed: false } => {
                    return None;
                }
                TokenKind::BlockComment { closed: true }
                | TokenKind::StringLiteral { closed: true }
                | TokenKind::Whitespace
                | TokenKind::Newline
                | TokenKind::Other => {
                    // Check if the immediately following token is a word (`|always`)
                    if let Some(next) = tokens.get(idx + 1) {
                        if matches!(next.kind, TokenKind::Keyword | TokenKind::Identifier) {
                            return Some(("", next.start, next.end));
                        }
                    }
                    return Some(("", cursor, cursor));
                }
            }
        }
    }

    // Cursor == 0 (before the very first token)
    if cursor == 0 {
        if let Some(first) = tokens.first() {
            if matches!(first.kind, TokenKind::Keyword | TokenKind::Identifier) {
                return Some(("", first.start, first.end));
            }
        }
        return Some(("", 0, 0));
    }

    Some(("", cursor, cursor))
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn ident_bounds_around(text: &str, cursor: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let mut start = cursor.min(bytes.len());
    while start > 0 && is_ident_byte(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = cursor.min(bytes.len());
    while end < bytes.len() && is_ident_byte(bytes[end]) {
        end += 1;
    }
    (start, end)
}

fn has_protected_token(text: &str, dialect: Dialect, cursor: usize) -> bool {
    let raw = lex(text, dialect);
    for tok in &raw {
        if cursor >= tok.start
            && cursor <= tok.end
            && matches!(
                tok.kind,
                TokenKind::LineComment
                    | TokenKind::BlockComment { .. }
                    | TokenKind::StringLiteral { .. }
                    | TokenKind::DirectiveLine
                    | TokenKind::EscapedIdentifier
                    | TokenKind::SystemIdentifier
            )
        {
            return true;
        }
    }
    let sig = make_sig_tokens(text, dialect);
    for tok in &sig {
        if cursor >= tok.start && cursor <= tok.end && tok.kind == TokenKind::Other {
            let bytes = tok.text.as_bytes();
            if let Some(&first) = bytes.first() {
                if first.is_ascii_digit() || (first == b'\'' && bytes.len() > 1) {
                    return true;
                }
            }
        }
    }
    false
}

fn range_from_bytes(line_index: &LineIndex, text: &str, start: usize, end: usize) -> Range {
    Range::new(
        line_index.byte_to_position(text, start),
        line_index.byte_to_position(text, end),
    )
}

fn completion_item(
    label: &str,
    kind: CompletionItemKind,
    sort_text: String,
    detail: Option<String>,
    range: Range,
    new_text: String,
) -> CompletionItem {
    CompletionItem {
        label: label.to_string(),
        kind: Some(kind),
        detail,
        sort_text: Some(sort_text),
        text_edit: Some(CompletionTextEdit::Edit(TextEdit { range, new_text })),
        ..Default::default()
    }
}

fn net_type_label(nt: NetType) -> Option<&'static str> {
    match nt {
        NetType::Wire => Some("wire"),
        NetType::Reg => Some("reg"),
        NetType::Logic => Some("logic"),
        NetType::Other => None,
        NetType::None => None,
    }
}

fn packed_label(packed: PackedDims) -> Option<String> {
    match packed {
        PackedDims::Scalar => None,
        PackedDims::ConstRange { hi, lo } => Some(format!("[{hi}:{lo}]")),
        PackedDims::Unknown => Some("[]".to_string()),
    }
}

fn port_detail(port: &crate::parser::PortInfo) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(dir) = port.direction {
        parts.push(dir.word().to_string());
    }
    if let Some(nt) = net_type_label(port.net_type) {
        parts.push(nt.to_string());
    }
    if let Some(p) = packed_label(port.packed) {
        parts.push(p);
    }
    parts.push(port.name.clone());
    parts.join(" ")
}

fn completion_kind_key(kind: Option<CompletionItemKind>) -> String {
    format!("{kind:?}")
}

fn dedup_sort_items(mut items: Vec<CompletionItem>) -> Vec<CompletionItem> {
    items.sort_by(|a, b| {
        (
            a.sort_text.as_deref().unwrap_or(""),
            completion_kind_key(a.kind),
            a.label.as_str(),
        )
            .cmp(&(
                b.sort_text.as_deref().unwrap_or(""),
                completion_kind_key(b.kind),
                b.label.as_str(),
            ))
    });
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for item in items {
        let key = (item.label.clone(), completion_kind_key(item.kind));
        if seen.insert(key) {
            out.push(item);
        }
    }
    out
}

fn macro_fragment_at(text: &str, cursor: usize) -> Option<(usize, usize, usize)> {
    let (start, end) = ident_bounds_around(text, cursor);
    if start == 0 || text.as_bytes()[start - 1] != b'`' {
        return None;
    }
    let backtick = start - 1;
    let line_start = text[..backtick].rfind('\n').map(|i| i + 1).unwrap_or(0);
    if text[line_start..backtick].trim().is_empty() {
        // Line-start backtick is a compiler directive line.
        return None;
    }
    Some((backtick, backtick + 1, end))
}

fn dot_fragment_at(text: &str, cursor: usize) -> Option<(usize, usize, usize)> {
    let (start, end) = ident_bounds_around(text, cursor);
    if start == 0 {
        return None;
    }
    if text.as_bytes()[start - 1] == b'.' {
        let dot = start - 1;
        // Do not treat numeric decimals as member access; they are protected
        // earlier, but keep this guard for partial input.
        if dot > 0 && text.as_bytes()[dot - 1].is_ascii_digit() {
            let before = &text[..dot];
            if before
                .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .map(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .unwrap_or(false)
            {
                return None;
            }
        }
        Some((dot, dot + 1, end))
    } else {
        None
    }
}

fn matching_open_back(toks: &[crate::parser::SigToken<'_>], close_idx: usize, open: &str, close: &str) -> Option<usize> {
    if close_idx >= toks.len() || toks[close_idx].text != close {
        return None;
    }
    let mut depth = 0i32;
    let mut i = close_idx as isize;
    while i >= 0 {
        let t = toks[i as usize].text;
        if t == close {
            depth += 1;
        } else if t == open {
            depth -= 1;
            if depth == 0 {
                return Some(i as usize);
            }
        }
        i -= 1;
    }
    None
}

/// If `open_idx` starts an instantiation port connection list, return the module
/// type name; otherwise None (parameter override list, function call, etc.).
fn instance_port_list_type(
    toks: &[crate::parser::SigToken<'_>],
    open_idx: usize,
    dialect: Dialect,
) -> Option<String> {
    if open_idx == 0 || toks.get(open_idx)?.text != "(" {
        return None;
    }
    let mut p = open_idx - 1;
    if toks.get(p)?.kind != TokenKind::Identifier || is_keyword(dialect, toks[p].text) {
        return None;
    }
    p = p.saturating_sub(0);
    if p == 0 {
        return None;
    }
    p -= 1;
    // Skip optional instance array dimensions after the instance name.
    while p < toks.len() && toks[p].text == "]" {
        let open_b = matching_open_back(toks, p, "[", "]")?;
        if open_b == 0 {
            return None;
        }
        p = open_b - 1;
    }
    // Skip optional #(...) parameter override before the instance name.
    if toks[p].text == ")" {
        let open_p = matching_open_back(toks, p, "(", ")")?;
        if open_p == 0 || toks[open_p - 1].text != "#" {
            return None;
        }
        if open_p < 2 {
            return None;
        }
        p = open_p - 2;
    }
    if toks[p].kind != TokenKind::Identifier || is_keyword(dialect, toks[p].text) {
        return None;
    }
    Some(toks[p].text.to_string())
}

enum ParenKind {
    InstancePort(String),
    Other,
}

struct PortCompletionPos {
    cursor: usize,
    dot: usize,
    frag_start: usize,
    frag_end: usize,
}

fn port_completion(
    text: &str,
    pos: PortCompletionPos,
    dialect: Dialect,
    line_index: &LineIndex,
    ctx: &WorkspaceCompletionContext<'_>,
) -> Option<Vec<CompletionItem>> {
    let PortCompletionPos {
        cursor,
        dot,
        frag_start,
        frag_end,
    } = pos;
    let toks = make_sig_tokens(text, dialect);
    let dot_idx = toks.iter().position(|t| t.start == dot && t.text == ".")?;
    if dot_idx == 0 {
        return None;
    }
    let prev = toks[dot_idx - 1].text;
    if prev != "(" && prev != "," {
        return None;
    }
    let mut stack: Vec<(usize, ParenKind)> = Vec::new();
    for (i, tok) in toks.iter().enumerate().take(dot_idx) {
        match tok.text {
            "(" => {
                let kind = match instance_port_list_type(&toks, i, dialect) {
                    Some(name) => ParenKind::InstancePort(name),
                    None => ParenKind::Other,
                };
                stack.push((i, kind));
            }
            ")" => {
                stack.pop();
            }
            _ => {}
        }
    }
    let (open_idx, kind) = stack.pop()?;
    let type_name = match kind {
        ParenKind::InstancePort(name) => name,
        ParenKind::Other => return None,
    };
    let sig = ctx.trusted_modules.get(&type_name)?;

    // Find the matching close parenthesis, if present (support unclosed instances).
    let mut depth = 0i32;
    let mut close_idx = toks.len();
    for (i, tok) in toks.iter().enumerate().skip(open_idx) {
        match tok.text {
            "(" => depth += 1,
            ")" => {
                depth -= 1;
                if depth == 0 {
                    close_idx = i;
                    break;
                }
            }
            _ => {}
        }
    }

    // Existing named port slots at top level, excluding the slot being edited.
    let mut connected: HashSet<String> = HashSet::new();
    let mut nested = 0i32;
    let mut i = open_idx + 1;
    while i < close_idx && i < toks.len() {
        let t = toks[i].text;
        match t {
            "(" | "[" | "{" => nested += 1,
            ")" | "]" | "}" => nested = (nested - 1).max(0),
            "." if nested == 0
                && i + 1 < close_idx
                && toks[i + 1].kind == TokenKind::Identifier =>
            {
                if toks[i].start != dot {
                    connected.insert(toks[i + 1].text.to_string());
                }
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }

    let prefix = &text[frag_start.min(cursor)..cursor.min(frag_end)];
    let replace = range_from_bytes(line_index, text, frag_start, frag_end);
    let mut items = Vec::new();
    for port in &sig.ports {
        if !port.name.starts_with(prefix) || connected.contains(&port.name) {
            continue;
        }
        items.push(completion_item(
            &port.name,
            CompletionItemKind::FIELD,
            format!("0_{}", port.name),
            Some(port_detail(port)),
            replace,
            port.name.clone(),
        ));
    }
    Some(dedup_sort_items(items))
}

fn completion_decl_detail(decl: &crate::navigation::NavDecl) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(dir) = decl.direction {
        parts.push(dir.word().to_string());
    }
    if !decl.type_text.is_empty() {
        parts.push(decl.type_text.clone());
    }
    if !decl.width_text.is_empty() {
        parts.push(decl.width_text.clone());
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn module_symbols_for_cursor(
    doc: &crate::navigation::NavDoc,
    cursor: usize,
    prefix: &str,
    replace: Range,
) -> Vec<CompletionItem> {
    // Find the module containing the cursor.
    let module_decl = doc.decls.iter().find(|d| {
        d.kind == DeclKind::Module
            && d.full_range.0 <= cursor
            && cursor <= d.full_range.1
    });
    let Some(module_decl) = module_decl else {
        return Vec::new();
    };
    let module_offset = module_decl.module_offset.unwrap_or(module_decl.full_range.0);

    let mut active_scopes: Vec<(usize, usize)> = doc
        .scopes
        .iter()
        .filter(|s| s.start >= module_decl.full_range.0 && s.end <= module_decl.full_range.1)
        .filter(|s| s.start <= cursor && cursor <= s.end)
        .map(|s| (s.id, s.end.saturating_sub(s.start)))
        .collect();
    active_scopes.sort_by_key(|&(_, len)| len);

    let mut ordered_scope_ids: Vec<usize> = active_scopes.into_iter().map(|(id, _)| id).collect();
    ordered_scope_ids.push(0);

    let mut seen: HashSet<String> = HashSet::new();
    let mut items = Vec::new();
    for scope_id in ordered_scope_ids {
        let mut candidates: Vec<&crate::navigation::NavDecl> = doc
            .decls
            .iter()
            .filter(|d| {
                d.module_offset == Some(module_offset)
                    && d.scope_id == scope_id
                    && matches!(
                        d.kind,
                        DeclKind::Port
                            | DeclKind::Parameter
                            | DeclKind::LocalParam
                            | DeclKind::Signal
                            | DeclKind::Local
                            | DeclKind::Function
                            | DeclKind::Task
                    )
            })
            .filter(|d| scope_id == 0 || d.name_range.0 <= cursor)
            .collect();
        candidates.sort_by_key(|d| std::cmp::Reverse(d.name_range.0));
        for d in candidates {
            if seen.contains(&d.name) || !d.name.starts_with(prefix) {
                continue;
            }
            seen.insert(d.name.clone());
            let kind = match d.kind {
                DeclKind::Port => CompletionItemKind::FIELD,
                DeclKind::Parameter | DeclKind::LocalParam => CompletionItemKind::CONSTANT,
                DeclKind::Signal | DeclKind::Local => CompletionItemKind::VARIABLE,
                DeclKind::Function | DeclKind::Task => CompletionItemKind::FUNCTION,
                _ => continue,
            };
            items.push(completion_item(
                &d.name,
                kind,
                format!("0_{}", d.name),
                completion_decl_detail(d),
                replace,
                d.name.clone(),
            ));
        }
    }
    items
}

fn is_module_item_start(
    text: &str,
    cursor: usize,
    doc: &crate::navigation::NavDoc,
    dialect: Dialect,
    module_decl: &crate::navigation::NavDecl,
) -> bool {
    if cursor < module_decl.full_range.0 || cursor > module_decl.full_range.1 {
        return false;
    }
    let header_end = module_decl.name_range.1;
    let Some(rel_semi) = text[header_end.min(text.len())..]
        .find(';')
    else {
        return false;
    };
    let header_semi = header_end + rel_semi;
    if cursor <= header_semi {
        return false;
    }
    // Must not be inside a local scope (function/task/begin/for process block).
    if doc.scopes.iter().any(|s| {
        s.start >= module_decl.full_range.0
            && s.end <= module_decl.full_range.1
            && s.start <= cursor
            && cursor <= s.end
    }) {
        return false;
    }
    let line_start = text[..cursor].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_prefix = &text[line_start..cursor];
    let without_indent = line_prefix.trim_start_matches([' ', '\t']);
    if !without_indent
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
    {
        return false;
    }
    // Previous significant token before the current line must be a module item
    // boundary (`;`, `end`, `endfunction : f`, `endtask : t`, etc.). Skip an
    // optional trailing end-label `: <ident>` before matching the boundary.
    let toks = make_sig_tokens(text, dialect);
    let Some(mut p) = toks.iter().rposition(|t| t.end <= line_start) else {
        return false;
    };
    while p >= 2
        && matches!(
            toks[p].kind,
            TokenKind::Identifier | TokenKind::EscapedIdentifier
        )
        && toks[p - 1].text == ":"
    {
        p -= 2;
    }
    matches!(
        toks[p].text,
        ";" | "end" | "endfunction" | "endtask" | "endgenerate" | "endcase" | "endclass"
    )
}

fn module_template(
    module_name: &str,
    sig: &ModuleSignature,
    base: &str,
    step: &str,
    eol: &str,
    omit_semicolon: bool,
) -> String {
    let semi = if omit_semicolon { "" } else { ";" };
    if sig.ports.is_empty() {
        return format!("{module_name} u_{module_name} (){semi}");
    }
    let mut out = format!("{module_name} u_{module_name} (");
    for (idx, port) in sig.ports.iter().enumerate() {
        out.push_str(eol);
        out.push_str(base);
        out.push_str(step);
        out.push_str(&format!(".{}({})", port.name, port.name));
        if idx + 1 < sig.ports.len() {
            out.push(',');
        }
    }
    out.push_str(eol);
    out.push_str(base);
    out.push(')');
    out.push_str(semi);
    out
}

/// Context-aware completion using workspace symbols/modules/macros.
pub fn complete_with_workspace(
    text: &str,
    dialect: Dialect,
    position: Position,
    ctx: &WorkspaceCompletionContext<'_>,
) -> Result<Vec<CompletionItem>, CompletionError> {
    let line_index = LineIndex::new(text);
    let cursor = line_index
        .position_to_byte(text, position)
        .ok_or(CompletionError::InvalidPosition)?;

    if has_protected_token(text, dialect, cursor) {
        return Ok(Vec::new());
    }

    // Mid-line macro name completion: ``` ` ``` or ``` `PREF| ```.
    if let Some((_backtick, frag_start, frag_end)) = macro_fragment_at(text, cursor) {
        let prefix = &text[frag_start..cursor];
        let replace = range_from_bytes(&line_index, text, frag_start, frag_end);
        let mut names: Vec<String> = Vec::new();
        for doc in &ctx.nav.docs {
            for decl in &doc.decls {
                if decl.kind == DeclKind::Define
                    && decl.name.starts_with(prefix)
                    && !names.contains(&decl.name)
                {
                    names.push(decl.name.clone());
                }
            }
        }
        names.sort();
        let items = names
            .into_iter()
            .map(|name| {
                completion_item(
                    &name,
                    CompletionItemKind::CONSTANT,
                    format!("0_{name}"),
                    Some(format!("`define {name}")),
                    replace,
                    name.clone(),
                )
            })
            .collect();
        return Ok(dedup_sort_items(items));
    }

    // Named port completion inside an instantiation connection list.
    if let Some((dot, frag_start, frag_end)) = dot_fragment_at(text, cursor) {
        return Ok(port_completion(
            text,
            PortCompletionPos {
                cursor,
                dot,
                frag_start,
                frag_end,
            },
            dialect,
            &line_index,
            ctx,
        )
        .unwrap_or_default());
    }

    let raw_tokens = lex(text, dialect);
    let Some((prefix, replace_start, replace_end)) =
        find_completion_context(text, &raw_tokens, cursor)
    else {
        return Ok(Vec::new());
    };
    let replace_range = range_from_bytes(&line_index, text, replace_start, replace_end);
    let mut items: Vec<CompletionItem> = Vec::new();

    if let Some(doc) = ctx.nav.doc(ctx.file_key) {
        items.extend(module_symbols_for_cursor(
            doc,
            cursor,
            prefix,
            replace_range,
        ));

        if let Some(module_decl) = doc.decls.iter().find(|d| {
            d.kind == DeclKind::Module
                && d.full_range.0 <= cursor
                && cursor <= d.full_range.1
        }) {
            if is_module_item_start(text, cursor, doc, dialect, module_decl) {
                let current_module = module_decl.name.as_str();
                let line_start = text[..cursor].rfind('\n').map(|i| i + 1).unwrap_or(0);
                let line_prefix = &text[line_start..cursor];
                let base: String = line_prefix
                    .chars()
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .collect();
                let step = if ctx.format.use_tabs {
                    "\t".to_string()
                } else {
                    " ".repeat(ctx.format.indent_width.max(1) as usize)
                };
                let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
                let after_word = &text[replace_end.min(text.len())..];
                let after_ws = after_word.trim_start_matches([' ', '\t']);
                let omit_semicolon = after_ws.starts_with(';');
                let mut module_names: Vec<&String> = ctx.trusted_modules.keys().collect();
                module_names.sort();
                for module_name in module_names {
                    if module_name == current_module || !module_name.starts_with(prefix) {
                        continue;
                    }
                    let Some(sig) = ctx.trusted_modules.get(module_name) else {
                        continue;
                    };
                    let new_text = module_template(
                        module_name,
                        sig,
                        &base,
                        &step,
                        eol,
                        omit_semicolon,
                    );
                    items.push(completion_item(
                        module_name,
                        CompletionItemKind::MODULE,
                        format!("1_{module_name}"),
                        Some("instantiate module".to_string()),
                        replace_range,
                        new_text,
                    ));
                }
            }
        }
    }

    for &kw in keywords_for(dialect) {
        if kw.starts_with(prefix) {
            items.push(completion_item(
                kw,
                CompletionItemKind::KEYWORD,
                format!("2_{kw}"),
                None,
                replace_range,
                kw.to_string(),
            ));
        }
    }

    Ok(dedup_sort_items(items))
}
