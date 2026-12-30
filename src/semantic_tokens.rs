use std::collections::{HashMap, HashSet};

use lsp_types::{SemanticToken, SemanticTokenType, SemanticTokens, SemanticTokensLegend};

use crate::dialect::Dialect;
use crate::lexer::{lex, TokenKind};
use crate::parser::{
    analyze_document, is_standard_compiler_directive, make_sig_tokens, module_definitions, SigToken,
};
use crate::position::{utf16_len, LineIndex};

pub const TOKEN_TYPE_KEYWORD: u32 = 0;
pub const TOKEN_TYPE_TYPE: u32 = 1;
pub const TOKEN_TYPE_PARAMETER: u32 = 2;
pub const TOKEN_TYPE_VARIABLE: u32 = 3;
pub const TOKEN_TYPE_PROPERTY: u32 = 4;
pub const TOKEN_TYPE_MACRO: u32 = 5;
pub const TOKEN_TYPE_FUNCTION: u32 = 6;
pub const TOKEN_TYPE_CLASS: u32 = 7;

/// Semantic tokens legend advertised during LSP initialization.
pub fn legend() -> SemanticTokensLegend {
    SemanticTokensLegend {
        token_types: vec![
            SemanticTokenType::KEYWORD,
            SemanticTokenType::TYPE,
            SemanticTokenType::PARAMETER,
            SemanticTokenType::VARIABLE,
            SemanticTokenType::PROPERTY,
            SemanticTokenType::MACRO,
            SemanticTokenType::FUNCTION,
            SemanticTokenType::CLASS,
        ],
        token_modifiers: vec![],
    }
}

/// Compute full-document semantic tokens (keywords only) with LSP delta encoding in UTF-16 units.
pub fn semantic_tokens_full(text: &str, dialect: Dialect) -> SemanticTokens {
    if text.is_empty() {
        return SemanticTokens {
            result_id: None,
            data: Vec::new(),
        };
    }

    let line_index = LineIndex::new(text);
    let tokens = lex(text, dialect);
    let mut data = Vec::new();

    let mut prev_line = 0u32;
    let mut prev_start = 0u32;

    for tok in tokens {
        if tok.kind != TokenKind::Keyword {
            continue;
        }
        let pos = line_index.byte_to_position(text, tok.start);
        let length = utf16_len(tok.slice(text));
        if length == 0 {
            continue;
        }

        let delta_line = pos.line - prev_line;
        let delta_start = if delta_line == 0 {
            pos.character - prev_start
        } else {
            pos.character
        };

        data.push(SemanticToken {
            delta_line,
            delta_start,
            length,
            token_type: TOKEN_TYPE_KEYWORD,
            token_modifiers_bitset: 0,
        });

        prev_line = pos.line;
        prev_start = pos.character;
    }

    SemanticTokens {
        result_id: None,
        data,
    }
}

// ---------------------------------------------------------------------------
// Enhanced 8-class semantic tokens
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenClass {
    Keyword,
    Type,
    Parameter,
    Variable,
    Property,
    Macro,
    Function,
    Class,
}

fn class_rank(class: TokenClass) -> u8 {
    match class {
        TokenClass::Macro => 0,
        TokenClass::Type | TokenClass::Keyword => 1,
        TokenClass::Class => 2,
        TokenClass::Function => 3,
        TokenClass::Parameter => 4,
        TokenClass::Property => 5,
        TokenClass::Variable => 6,
    }
}

fn class_token_type(class: TokenClass) -> u32 {
    match class {
        TokenClass::Keyword => TOKEN_TYPE_KEYWORD,
        TokenClass::Type => TOKEN_TYPE_TYPE,
        TokenClass::Parameter => TOKEN_TYPE_PARAMETER,
        TokenClass::Variable => TOKEN_TYPE_VARIABLE,
        TokenClass::Property => TOKEN_TYPE_PROPERTY,
        TokenClass::Macro => TOKEN_TYPE_MACRO,
        TokenClass::Function => TOKEN_TYPE_FUNCTION,
        TokenClass::Class => TOKEN_TYPE_CLASS,
    }
}

#[derive(Debug, Clone, Copy)]
struct SemanticSpan {
    start: usize,
    end: usize,
    class: TokenClass,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    Module,
    Interface,
    Package,
}

#[derive(Debug, Clone)]
struct Scope {
    kind: ScopeKind,
    start_idx: usize,
    end_exclusive: usize,
    start_byte: usize,
    name_idx: Option<usize>,
    ports: HashSet<String>,
    params: HashSet<String>,
    vars: HashSet<String>,
}

struct ProcInfo {
    start_idx: usize,
    end_exclusive: usize,
    name_idx: usize,
    locals: HashSet<String>,
    params: HashSet<String>,
}

fn is_builtin_type_name(word: &str) -> bool {
    matches!(
        word,
        "wire"
            | "reg"
            | "logic"
            | "bit"
            | "byte"
            | "shortint"
            | "int"
            | "longint"
            | "integer"
            | "real"
            | "shortreal"
            | "realtime"
            | "time"
            | "string"
            | "chandle"
            | "event"
            | "tri"
            | "wand"
            | "wor"
            | "supply0"
            | "supply1"
    )
}

fn is_port_direction(word: &str) -> bool {
    matches!(word, "input" | "output" | "inout")
}

fn is_proc_direction(word: &str) -> bool {
    matches!(word, "input" | "output" | "inout" | "ref")
}

fn is_name_token(tok: &SigToken<'_>) -> bool {
    matches!(tok.kind, TokenKind::Identifier | TokenKind::EscapedIdentifier)
}

fn set_best(slots: &mut [Option<TokenClass>], idx: usize, class: TokenClass) {
    if idx >= slots.len() {
        return;
    }
    match slots[idx] {
        Some(existing) if class_rank(existing) <= class_rank(class) => {}
        _ => slots[idx] = Some(class),
    }
}

fn find_matching_token(
    toks: &[SigToken<'_>],
    open_idx: usize,
    open: &str,
    close: &str,
) -> Option<usize> {
    if open_idx >= toks.len() || toks[open_idx].text != open {
        return None;
    }
    let mut depth = 0usize;
    for (idx, tok) in toks.iter().enumerate().skip(open_idx) {
        if tok.text == open {
            depth += 1;
        } else if tok.text == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn parse_decl_segment(
    toks: &[SigToken<'_>],
    start: usize,
    end: usize,
    out: &mut Vec<usize>,
) {
    let mut dp = 0i32;
    let mut db = 0i32;
    let mut dc = 0i32;
    let mut limit = end;
    for (idx, tok) in toks.iter().enumerate().take(end).skip(start) {
        if dp == 0 && db == 0 && dc == 0 && tok.text == "=" {
            limit = idx;
            break;
        }
        match tok.text {
            "(" => dp += 1,
            ")" => dp -= 1,
            "[" => db += 1,
            "]" => db -= 1,
            "{" => dc += 1,
            "}" => dc -= 1,
            _ => {}
        }
    }
    let mut dp = 0i32;
    let mut db = 0i32;
    let mut dc = 0i32;
    let mut last_name = None;
    for (idx, tok) in toks.iter().enumerate().take(limit).skip(start) {
        if dp == 0 && db == 0 && dc == 0 && is_name_token(tok) {
            last_name = Some(idx);
        }
        match tok.text {
            "(" => dp += 1,
            ")" => dp -= 1,
            "[" => db += 1,
            "]" => db -= 1,
            "{" => dc += 1,
            "}" => dc -= 1,
            _ => {}
        }
    }
    if let Some(idx) = last_name {
        out.push(idx);
    }
}

fn declarator_name_indices(
    toks: &[SigToken<'_>],
    start: usize,
    end: usize,
) -> Vec<usize> {
    let end = end.min(toks.len());
    let mut out = Vec::new();
    if start >= end {
        return out;
    }
    let mut dp = 0i32;
    let mut db = 0i32;
    let mut dc = 0i32;
    let mut seg_start = start;
    let mut idx = start;
    while idx < end {
        let txt = toks[idx].text;
        if dp == 0 && db == 0 && dc == 0 && txt == "," {
            parse_decl_segment(toks, seg_start, idx, &mut out);
            seg_start = idx + 1;
            idx += 1;
            continue;
        }
        match txt {
            "(" => dp += 1,
            ")" => dp -= 1,
            "[" => db += 1,
            "]" => db -= 1,
            "{" => dc += 1,
            "}" => dc -= 1,
            _ => {}
        }
        idx += 1;
    }
    if seg_start < end {
        parse_decl_segment(toks, seg_start, end, &mut out);
    }
    out
}

/// Find the end of a declaration region started after a keyword. Returns
/// `(region_end_exclusive, stop_idx, stop_is_keyword)`.
fn find_decl_region_end(
    toks: &[SigToken<'_>],
    start: usize,
    limit: usize,
    stop_words: &[&str],
) -> (usize, usize, bool) {
    let limit = limit.min(toks.len());
    let mut dp = 0i32;
    let mut db = 0i32;
    let mut dc = 0i32;
    let mut idx = start;
    while idx < limit {
        let tok = &toks[idx];
        let txt = tok.text;
        if dp == 0 && db == 0 && dc == 0 {
            if txt == ";" || txt == ")" {
                return (idx, idx, false);
            }
            if idx > start && tok.kind == TokenKind::Keyword && stop_words.contains(&txt) {
                return (idx, idx, true);
            }
        }
        match txt {
            "(" => dp += 1,
            ")" => dp -= 1,
            "[" => db += 1,
            "]" => db -= 1,
            "{" => dc += 1,
            "}" => dc -= 1,
            _ => {}
        }
        idx += 1;
    }
    (limit, limit, false)
}

fn next_after_region(stop_idx: usize, stop_is_keyword: bool, limit: usize) -> usize {
    if stop_idx >= limit {
        limit
    } else if stop_is_keyword {
        stop_idx
    } else {
        stop_idx + 1
    }
}

fn is_cast_type_token(toks: &[SigToken<'_>], idx: usize) -> bool {
    idx + 1 < toks.len() && toks[idx + 1].text == "'"
}

fn is_custom_type_decl_start(toks: &[SigToken<'_>], idx: usize) -> bool {
    let mut j = idx + 1;
    while j < toks.len() && toks[j].text == "[" {
        match find_matching_token(toks, j, "[", "]") {
            Some(close) => j = close + 1,
            None => return false,
        }
    }
    j < toks.len() && is_name_token(&toks[j])
}

fn looks_like_type_use(toks: &[SigToken<'_>], idx: usize) -> bool {
    if idx > 0 && toks[idx - 1].text == "." {
        return false;
    }
    let mut j = idx + 1;
    while j < toks.len() && toks[j].text == "[" {
        match find_matching_token(toks, j, "[", "]") {
            Some(close) => j = close + 1,
            None => return false,
        }
    }
    if j >= toks.len() {
        return false;
    }
    is_name_token(&toks[j]) || toks[j].text == "'"
}

fn looks_like_instance_type(toks: &[SigToken<'_>], idx: usize) -> bool {
    let n = toks.len();
    let skip_directives = |mut k: usize| -> usize {
        while k < n && toks[k].kind == TokenKind::DirectiveLine {
            k += 1;
        }
        k
    };
    let mut j = skip_directives(idx + 1);
    if j >= n {
        return false;
    }
    if toks[j].text == "#" {
        j = skip_directives(j + 1);
        if j >= n {
            return false;
        }
        if toks[j].text == "(" {
            match find_matching_token(toks, j, "(", ")") {
                Some(close) => j = skip_directives(close + 1),
                None => return false,
            }
        } else {
            j = skip_directives(j + 1);
        }
    }
    if j >= n || !is_name_token(&toks[j]) {
        return false;
    }
    j = skip_directives(j + 1);
    while j < n && toks[j].text == "[" {
        match find_matching_token(toks, j, "[", "]") {
            Some(close) => j = skip_directives(close + 1),
            None => return false,
        }
    }
    j < n && toks[j].text == "("
}

/// Scan a compiler directive token (which may span backslash continuations)
/// for `define NAME` declaration names and all non-reserved backtick macro
/// references, skipping comments and string literals.
fn scan_directive_macros(text: &str, start: usize, end: usize) -> Vec<SemanticSpan> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = start;
    let len = end.min(bytes.len());
    while i < len {
        let b = bytes[i];
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                if bytes[i] == b'\r' && i + 1 < len && bytes[i + 1] == b'\n' {
                    break;
                }
                i += 1;
            }
            if i < len && bytes[i] == b'\r' {
                i += 1;
            }
            if i < len && bytes[i] == b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut closed = false;
            while i + 1 < len {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                i = len;
            }
            continue;
        }
        if b == b'"' {
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    if i + 1 < len {
                        if bytes[i + 1] == b'\r' && i + 2 < len && bytes[i + 2] == b'\n' {
                            i += 3;
                        } else {
                            i += 2;
                        }
                    } else {
                        i = len;
                    }
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' {
                    break;
                }
                i += text[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            }
            continue;
        }
        if b == b'`' {
            i += 1;
            let name_start = i;
            if i < len && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
                i += 1;
                while i < len
                    && (bytes[i].is_ascii_alphanumeric()
                        || bytes[i] == b'_'
                        || bytes[i] == b'$')
                {
                    i += 1;
                }
                let name = &text[name_start..i];
                if name == "define" {
                    let mut p = i;
                    loop {
                        while p < len && matches!(bytes[p], b' ' | b'\t' | b'\r' | b'\n') {
                            p += 1;
                        }
                        if p < len && bytes[p] == b'\\' {
                            p += 1;
                            if p < len && bytes[p] == b'\r' {
                                p += 1;
                            }
                            if p < len && bytes[p] == b'\n' {
                                p += 1;
                            }
                            continue;
                        }
                        if p + 1 < len && bytes[p] == b'/' && bytes[p + 1] == b'*' {
                            p += 2;
                            let mut closed = false;
                            while p + 1 < len {
                                if bytes[p] == b'*' && bytes[p + 1] == b'/' {
                                    p += 2;
                                    closed = true;
                                    break;
                                }
                                p += 1;
                            }
                            if !closed {
                                p = len;
                            }
                            continue;
                        }
                        break;
                    }
                    if p < len && (bytes[p].is_ascii_alphabetic() || bytes[p] == b'_') {
                        let defined_start = p;
                        p += 1;
                        while p < len
                            && (bytes[p].is_ascii_alphanumeric()
                                || bytes[p] == b'_'
                                || bytes[p] == b'$')
                        {
                            p += 1;
                        }
                        spans.push(SemanticSpan {
                            start: defined_start,
                            end: p,
                            class: TokenClass::Macro,
                        });
                        i = p;
                        continue;
                    }
                } else if !name.is_empty() && !is_standard_compiler_directive(name) {
                    spans.push(SemanticSpan {
                        start: name_start,
                        end: i,
                        class: TokenClass::Macro,
                    });
                }
                continue;
            }
            // Lone backtick: nothing to classify.
            continue;
        }
        i += text[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
    }
    spans
}

fn collect_typedefs(
    toks: &[SigToken<'_>],
    in_typedef: &mut [bool],
    decl_class: &mut [Option<TokenClass>],
    custom_types: &mut HashSet<String>,
) {
    let n = toks.len();
    let mut i = 0usize;
    while i < n {
        if toks[i].kind != TokenKind::Keyword || toks[i].text != "typedef" {
            i += 1;
            continue;
        }
        let start = i;
        let mut dp = 0i32;
        let mut db = 0i32;
        let mut dc = 0i32;
        let mut semi = None;
        let mut k = i + 1;
        while k < n {
            let txt = toks[k].text;
            if dp == 0 && db == 0 && dc == 0 && txt == ";" {
                semi = Some(k);
                break;
            }
            match txt {
                "(" => dp += 1,
                ")" => dp -= 1,
                "[" => db += 1,
                "]" => db -= 1,
                "{" => dc += 1,
                "}" => dc -= 1,
                _ => {}
            }
            k += 1;
        }
        let end_exclusive = semi.map(|x| x + 1).unwrap_or(n);
        for flag in in_typedef.iter_mut().take(end_exclusive).skip(start) {
            *flag = true;
        }
        let search_end = semi.unwrap_or(n);
        let mut dp = 0i32;
        let mut db = 0i32;
        let mut dc = 0i32;
        let mut last_name = None;
        for (k, tok) in toks.iter().enumerate().take(search_end).skip(i + 1) {
            if dp == 0 && db == 0 && dc == 0 && is_name_token(tok) {
                last_name = Some(k);
            }
            match tok.text {
                "(" => dp += 1,
                ")" => dp -= 1,
                "[" => db += 1,
                "]" => db -= 1,
                "{" => dc += 1,
                "}" => dc -= 1,
                _ => {}
            }
        }
        if let Some(name_idx) = last_name {
            let name = toks[name_idx].text.to_string();
            custom_types.insert(name);
            set_best(decl_class, name_idx, TokenClass::Type);
        }
        i = end_exclusive.max(i + 1);
    }
}

fn collect_scopes(toks: &[SigToken<'_>]) -> Vec<Scope> {
    let n = toks.len();
    let mut scopes = Vec::new();
    let mut i = 0usize;
    while i < n {
        let tok = &toks[i];
        if tok.kind != TokenKind::Keyword {
            i += 1;
            continue;
        }
        let (kind, end_kw): (ScopeKind, &str) = match tok.text {
            "module" | "macromodule" => (ScopeKind::Module, "endmodule"),
            "interface" => (ScopeKind::Interface, "endinterface"),
            "package" => (ScopeKind::Package, "endpackage"),
            _ => {
                i += 1;
                continue;
            }
        };
        if i + 1 >= n || !is_name_token(&toks[i + 1]) {
            i += 1;
            continue;
        }
        if i + 2 < n {
            let after = toks[i + 2].text;
            if !matches!(after, ";" | "#" | "(" | "import" | "extends" | "export") {
                i += 1;
                continue;
            }
        }
        let mut depth = 1usize;
        let mut j = i + 2;
        let mut end_inclusive = None;
        while j < n {
            let txt = toks[j].text;
            if toks[j].kind == TokenKind::Keyword {
                let opens_same = match kind {
                    ScopeKind::Module => matches!(txt, "module" | "macromodule"),
                    ScopeKind::Interface => txt == "interface",
                    ScopeKind::Package => txt == "package",
                };
                if opens_same {
                    depth += 1;
                } else if txt == end_kw {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end_inclusive = Some(j);
                        break;
                    }
                }
            }
            j += 1;
        }
        let end_exclusive = end_inclusive.map(|x| x + 1).unwrap_or(n);
        scopes.push(Scope {
            kind,
            start_idx: i,
            end_exclusive,
            start_byte: tok.start,
            name_idx: Some(i + 1),
            ports: HashSet::new(),
            params: HashSet::new(),
            vars: HashSet::new(),
        });
        i += 2;
    }
    scopes
}

fn collect_procs(
    toks: &[SigToken<'_>],
    custom_types: &HashSet<String>,
    decl_class: &mut [Option<TokenClass>],
) -> Vec<ProcInfo> {
    let n = toks.len();
    let mut procs = Vec::new();
    let mut i = 0usize;
    while i < n {
        let tok = &toks[i];
        if tok.kind != TokenKind::Keyword || !matches!(tok.text, "function" | "task") {
            i += 1;
            continue;
        }
        let end_kw = if tok.text == "function" {
            "endfunction"
        } else {
            "endtask"
        };
        let mut end_inclusive = None;
        let mut j = i + 1;
        while j < n {
            if toks[j].kind == TokenKind::Keyword && toks[j].text == end_kw {
                end_inclusive = Some(j);
                break;
            }
            j += 1;
        }
        let end_exclusive = end_inclusive.map(|x| x + 1).unwrap_or(n);
        let body_search_end = end_inclusive.unwrap_or(n);
        let mut name_idx = None;
        let mut k = i + 1;
        while k < body_search_end && k < n {
            if is_name_token(&toks[k])
                && k + 1 < end_exclusive
                && matches!(toks[k + 1].text, "(" | ";")
            {
                name_idx = Some(k);
                break;
            }
            k += 1;
        }
        let Some(name_idx) = name_idx else {
            i = end_exclusive.max(i + 1);
            continue;
        };
        let mut body_start = body_search_end;
        let mut s = name_idx + 1;
        while s < body_search_end && s < n {
            if toks[s].text == ";" {
                body_start = s + 1;
                break;
            }
            s += 1;
        }
        let mut locals = HashSet::new();
        let mut proc_params = HashSet::new();
        // Formal argument list.
        if name_idx + 1 < n && toks[name_idx + 1].text == "(" {
            if let Some(close) = find_matching_token(toks, name_idx + 1, "(", ")") {
                for ni in declarator_name_indices(toks, name_idx + 2, close) {
                    locals.insert(toks[ni].text.to_string());
                }
            }
        }
        // Body local declarations and old-style direction declarations.
        let mut b = body_start;
        let body_limit = body_search_end;
        while b < body_limit && b < n {
            let t = &toks[b];
            if t.kind == TokenKind::Keyword && is_proc_direction(t.text) {
                let stop_words = ["input", "output", "inout", "ref"];
                let (region_end, stop_idx, stop_is_kw) =
                    find_decl_region_end(toks, b + 1, body_limit, &stop_words);
                for ni in declarator_name_indices(toks, b + 1, region_end) {
                    locals.insert(toks[ni].text.to_string());
                }
                b = next_after_region(stop_idx, stop_is_kw, body_limit);
                continue;
            }
            if t.kind == TokenKind::Keyword
                && matches!(t.text, "parameter" | "localparam")
            {
                let stop_words = ["parameter", "localparam"];
                let (region_end, stop_idx, stop_is_kw) =
                    find_decl_region_end(toks, b + 1, body_limit, &stop_words);
                for ni in declarator_name_indices(toks, b + 1, region_end) {
                    proc_params.insert(toks[ni].text.to_string());
                }
                b = next_after_region(stop_idx, stop_is_kw, body_limit);
                continue;
            }
            if t.kind == TokenKind::Keyword
                && is_builtin_type_name(t.text)
                && !is_cast_type_token(toks, b)
            {
                let stop_words = [
                    "input",
                    "output",
                    "inout",
                    "ref",
                    "parameter",
                    "localparam",
                ];
                let (region_end, stop_idx, stop_is_kw) =
                    find_decl_region_end(toks, b + 1, body_limit, &stop_words);
                for ni in declarator_name_indices(toks, b, region_end) {
                    locals.insert(toks[ni].text.to_string());
                }
                b = next_after_region(stop_idx, stop_is_kw, body_limit);
                continue;
            }
            if is_name_token(t)
                && custom_types.contains(t.text)
                && is_custom_type_decl_start(toks, b)
            {
                let stop_words = [
                    "input",
                    "output",
                    "inout",
                    "ref",
                    "parameter",
                    "localparam",
                ];
                let (region_end, stop_idx, stop_is_kw) =
                    find_decl_region_end(toks, b + 1, body_limit, &stop_words);
                for ni in declarator_name_indices(toks, b, region_end) {
                    locals.insert(toks[ni].text.to_string());
                }
                b = next_after_region(stop_idx, stop_is_kw, body_limit);
                continue;
            }
            b += 1;
        }
        set_best(decl_class, name_idx, TokenClass::Function);
        procs.push(ProcInfo {
            start_idx: i,
            end_exclusive,
            name_idx,
            locals,
            params: proc_params,
        });
        i = end_exclusive.max(i + 1);
    }
    procs
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParenContext {
    Parameter,
    InstancePorts,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingInstance {
    None,
    SawType,
    SawTypeName,
}

struct InstanceContextScanner {
    stack: Vec<ParenContext>,
    pending: PendingInstance,
    bracket_depth: i32,
    prev_hash: bool,
    after_instance_close: bool,
}

impl InstanceContextScanner {
    fn new() -> Self {
        Self {
            stack: Vec::new(),
            pending: PendingInstance::None,
            bracket_depth: 0,
            prev_hash: false,
            after_instance_close: false,
        }
    }

    fn scan_token(&mut self, tok: &SigToken<'_>) -> Option<ParenContext> {
        let context = self.stack.last().copied();
        if matches!(
            tok.kind,
            TokenKind::StringLiteral { .. }
                | TokenKind::DirectiveLine
                | TokenKind::MacroName
                | TokenKind::LineComment
                | TokenKind::BlockComment { .. }
                | TokenKind::Whitespace
                | TokenKind::Newline
        ) {
            return context;
        }
        let text = tok.text;
        let is_hash = text == "#";
        let is_ident = matches!(
            tok.kind,
            TokenKind::Identifier | TokenKind::EscapedIdentifier
        );
        let is_keyword = tok.kind == TokenKind::Keyword;

        if text == "[" {
            self.bracket_depth += 1;
            self.prev_hash = false;
            return context;
        }
        if text == "]" {
            self.bracket_depth -= 1;
            self.prev_hash = false;
            return context;
        }
        if text == ")" {
            if let Some(popped) = self.stack.pop() {
                if popped == ParenContext::InstancePorts {
                    self.after_instance_close = true;
                }
            }
            self.prev_hash = false;
            return context;
        }
        if text == "(" {
            self.after_instance_close = false;
            let kind = if !self.stack.is_empty() {
                // Nested parentheses inside parameter overrides, port lists
                // or expressions keep the enclosing context intact.
                ParenContext::Other
            } else if self.prev_hash {
                ParenContext::Parameter
            } else if self.pending == PendingInstance::SawTypeName {
                self.pending = PendingInstance::None;
                ParenContext::InstancePorts
            } else {
                self.pending = PendingInstance::None;
                ParenContext::Other
            };
            self.stack.push(kind);
            self.prev_hash = false;
            return context;
        }

        if self.stack.is_empty() && self.bracket_depth == 0 {
            if self.after_instance_close {
                self.after_instance_close = false;
                if text == "," {
                    // `mod u1(...), u2(...)` inherits the module type for the
                    // next instance in the same declaration.
                    self.pending = PendingInstance::SawType;
                    self.prev_hash = false;
                    return context;
                }
            }
            if text == ";" || text == "," || is_keyword {
                self.pending = PendingInstance::None;
            } else if is_ident {
                if !self.prev_hash {
                    self.pending = match self.pending {
                        PendingInstance::None => PendingInstance::SawType,
                        PendingInstance::SawType => PendingInstance::SawTypeName,
                        PendingInstance::SawTypeName => PendingInstance::SawType,
                    };
                }
            } else if !is_hash && !self.prev_hash {
                self.pending = PendingInstance::None;
            }
        }
        self.prev_hash = is_hash;
        context
    }
}

fn scan_instance_port_contexts(toks: &[SigToken<'_>]) -> Vec<Option<ParenContext>> {
    let mut scanner = InstanceContextScanner::new();
    let mut contexts = Vec::with_capacity(toks.len());
    for tok in toks {
        contexts.push(scanner.scan_token(tok));
    }
    contexts
}

/// Compute full-document enhanced semantic tokens with the 8 fixed classes.
pub fn semantic_tokens_full_enhanced(text: &str, dialect: Dialect) -> SemanticTokens {
    if text.is_empty() {
        return SemanticTokens {
            result_id: None,
            data: Vec::new(),
        };
    }

    let toks = make_sig_tokens(text, dialect);
    let n = toks.len();
    let mut spans: Vec<SemanticSpan> = Vec::new();

    // Macro declarations and invocations.
    for tok in &toks {
        if tok.kind == TokenKind::DirectiveLine {
            spans.extend(scan_directive_macros(text, tok.start, tok.end));
        } else if tok.kind == TokenKind::MacroName
            && tok.text.starts_with('`')
            && tok.text.len() > 1
        {
            let name = &tok.text[1..];
            if !name.is_empty() && !is_standard_compiler_directive(name) {
                spans.push(SemanticSpan {
                    start: tok.start + 1,
                    end: tok.end,
                    class: TokenClass::Macro,
                });
            }
        }
    }

    let mut decl_class: Vec<Option<TokenClass>> = vec![None; n];
    let mut in_typedef = vec![false; n];
    let mut custom_types: HashSet<String> = HashSet::new();
    collect_typedefs(&toks, &mut in_typedef, &mut decl_class, &mut custom_types);

    let mut scopes = collect_scopes(&toks);
    for scope in &scopes {
        if let Some(name_idx) = scope.name_idx {
            set_best(&mut decl_class, name_idx, TokenClass::Class);
        }
    }

    let mut token_scope: Vec<Option<usize>> = vec![None; n];
    for (sid, scope) in scopes.iter().enumerate() {
        for slot in token_scope
            .iter_mut()
            .take(scope.end_exclusive.min(n))
            .skip(scope.start_idx)
        {
            *slot = Some(sid);
        }
    }

    let procs = collect_procs(&toks, &custom_types, &mut decl_class);
    let mut proc_names_by_scope: Vec<HashSet<String>> = vec![HashSet::new(); scopes.len()];
    let mut top_proc_names: HashSet<String> = HashSet::new();
    for proc in &procs {
        let name = toks[proc.name_idx].text.to_string();
        match token_scope[proc.name_idx] {
            Some(sid) => {
                proc_names_by_scope[sid].insert(name);
            }
            None => {
                top_proc_names.insert(name);
            }
        }
    }
    let mut proc_for: Vec<Option<usize>> = vec![None; n];
    for (pi, proc) in procs.iter().enumerate() {
        for slot in proc_for
            .iter_mut()
            .take(proc.end_exclusive.min(n))
            .skip(proc.start_idx)
        {
            if slot.is_none() {
                *slot = Some(pi);
            }
        }
    }
    let mut is_proc_token = vec![false; n];
    for proc in &procs {
        for flag in is_proc_token
            .iter_mut()
            .take(proc.end_exclusive.min(n))
            .skip(proc.start_idx)
        {
            *flag = true;
        }
    }

    // Merge parser analysis results for modules (ports/parameters/signals).
    let analysis = analyze_document(text, dialect);
    let defs = module_definitions(text, dialect);
    let mut token_by_range: HashMap<(usize, usize), usize> = HashMap::new();
    for (idx, tok) in toks.iter().enumerate() {
        token_by_range.entry((tok.start, tok.end)).or_insert(idx);
    }
    for (di, def) in defs.iter().enumerate() {
        let Some(module_analysis) = analysis.modules.get(di) else {
            continue;
        };
        let Some(sid) = scopes.iter().position(|scope| {
            scope.kind == ScopeKind::Module && scope.start_byte == def.module_range.0
        }) else {
            continue;
        };
        for sig in &module_analysis.signals {
            let (class, in_ports, in_params, in_vars) = if sig.is_port {
                (TokenClass::Property, true, false, false)
            } else if sig.is_parameter {
                (TokenClass::Parameter, false, true, false)
            } else {
                (TokenClass::Variable, false, false, true)
            };
            if in_ports {
                scopes[sid].ports.insert(sig.name.clone());
            } else if in_params {
                scopes[sid].params.insert(sig.name.clone());
            } else if in_vars {
                scopes[sid].vars.insert(sig.name.clone());
            }
            if let Some(&ti) = token_by_range.get(&sig.decl_range) {
                set_best(&mut decl_class, ti, class);
            }
        }
    }

    // Lightweight scope symbol collection for modules/interfaces/packages.
    for (sid, scope) in scopes.iter_mut().enumerate() {
        let scope_start = scope.start_idx;
        let scope_end = scope.end_exclusive.min(n);
        let mut idx = scope_start;
        while idx < scope_end {
            if token_scope[idx] != Some(sid) || is_proc_token[idx] || in_typedef[idx] {
                idx += 1;
                continue;
            }
            let tok = &toks[idx];
            if tok.kind == TokenKind::Keyword && is_port_direction(tok.text) {
                let stop_words = [
                    "input",
                    "output",
                    "inout",
                    "parameter",
                    "localparam",
                ];
                let (region_end, stop_idx, stop_is_kw) =
                    find_decl_region_end(&toks, idx + 1, scope_end, &stop_words);
                let names = declarator_name_indices(&toks, idx + 1, region_end);
                for ni in names {
                    let name = toks[ni].text.to_string();
                    if token_scope[ni] == Some(sid) {
                        scope.ports.insert(name);
                        set_best(&mut decl_class, ni, TokenClass::Property);
                    }
                }
                idx = next_after_region(stop_idx, stop_is_kw, scope_end);
                continue;
            }
            if tok.kind == TokenKind::Keyword
                && matches!(tok.text, "parameter" | "localparam")
            {
                let stop_words = ["parameter", "localparam"];
                let (region_end, stop_idx, stop_is_kw) =
                    find_decl_region_end(&toks, idx + 1, scope_end, &stop_words);
                let names = declarator_name_indices(&toks, idx + 1, region_end);
                for ni in names {
                    let name = toks[ni].text.to_string();
                    if token_scope[ni] == Some(sid) {
                        scope.params.insert(name);
                        set_best(&mut decl_class, ni, TokenClass::Parameter);
                    }
                }
                idx = next_after_region(stop_idx, stop_is_kw, scope_end);
                continue;
            }
            let is_builtin_decl = tok.kind == TokenKind::Keyword
                && is_builtin_type_name(tok.text)
                && !is_cast_type_token(&toks, idx);
            let is_custom_decl = is_name_token(tok)
                && custom_types.contains(tok.text)
                && is_custom_type_decl_start(&toks, idx);
            if is_builtin_decl || is_custom_decl {
                let stop_words = [
                    "input",
                    "output",
                    "inout",
                    "parameter",
                    "localparam",
                ];
                let (region_end, stop_idx, stop_is_kw) =
                    find_decl_region_end(&toks, idx + 1, scope_end, &stop_words);
                let names = declarator_name_indices(&toks, idx, region_end);
                for ni in names {
                    let name = toks[ni].text.to_string();
                    if token_scope[ni] == Some(sid) {
                        scope.vars.insert(name);
                        set_best(&mut decl_class, ni, TokenClass::Variable);
                    }
                }
                idx = next_after_region(stop_idx, stop_is_kw, scope_end);
                continue;
            }
            idx += 1;
        }
    }

    // Instantiations: mark syntactic module/interface type names as CLASS.
    for idx in 0..n {
        if is_proc_token[idx] || in_typedef[idx] {
            continue;
        }
        if is_name_token(&toks[idx]) && looks_like_instance_type(&toks, idx) {
            set_best(&mut decl_class, idx, TokenClass::Class);
        }
    }

    // Resolve every name token to one or more candidate classes.
    let instance_port_contexts = scan_instance_port_contexts(&toks);
    for idx in 0..n {
        let tok = toks[idx];
        match tok.kind {
            TokenKind::DirectiveLine
            | TokenKind::MacroName
            | TokenKind::StringLiteral { .. }
            | TokenKind::LineComment
            | TokenKind::BlockComment { .. }
            | TokenKind::Whitespace
            | TokenKind::Newline => continue,
            _ => {}
        }

        if tok.kind == TokenKind::Keyword {
            let class = if is_builtin_type_name(tok.text) {
                TokenClass::Type
            } else {
                TokenClass::Keyword
            };
            spans.push(SemanticSpan {
                start: tok.start,
                end: tok.end,
                class,
            });
            continue;
        }
        if tok.kind == TokenKind::SystemIdentifier {
            spans.push(SemanticSpan {
                start: tok.start,
                end: tok.end,
                class: TokenClass::Function,
            });
            continue;
        }
        if !is_name_token(&tok) {
            continue;
        }

        let mut candidates: Vec<TokenClass> = Vec::new();
        let after_dot = idx > 0 && toks[idx - 1].text == ".";
        let is_named_port = after_dot
            && idx + 1 < n
            && toks[idx + 1].text == "("
            && instance_port_contexts[idx] == Some(ParenContext::InstancePorts);
        if is_named_port {
            candidates.push(TokenClass::Property);
        } else if !after_dot {
            if let Some(class) = decl_class[idx] {
                candidates.push(class);
            }
            if custom_types.contains(tok.text) && looks_like_type_use(&toks, idx) {
                candidates.push(TokenClass::Type);
            }
            let shadowed = proc_for[idx]
                .map(|pi| procs[pi].locals.contains(tok.text))
                .unwrap_or(false);
            if shadowed {
                candidates.push(TokenClass::Variable);
            } else if proc_for[idx]
                .map(|pi| procs[pi].params.contains(tok.text))
                .unwrap_or(false)
            {
                candidates.push(TokenClass::Parameter);
            }
            let is_proc_name = match token_scope[idx] {
                Some(sid) => proc_names_by_scope[sid].contains(tok.text),
                None => top_proc_names.contains(tok.text),
            };
            if is_proc_name {
                candidates.push(TokenClass::Function);
            }
            if let Some(sid) = token_scope[idx] {
                if !shadowed {
                    let scope = &scopes[sid];
                    if scope.params.contains(tok.text) {
                        candidates.push(TokenClass::Parameter);
                    }
                    if scope.ports.contains(tok.text) {
                        candidates.push(TokenClass::Property);
                    }
                    if scope.vars.contains(tok.text) {
                        candidates.push(TokenClass::Variable);
                    }
                }
            }
        }

        if let Some(best) = candidates
            .into_iter()
            .min_by_key(|class| class_rank(*class))
        {
            spans.push(SemanticSpan {
                start: tok.start,
                end: tok.end,
                class: best,
            });
        }
    }

    // Resolve overlapping spans with the specified class priority.
    spans.sort_by(|a, b| {
        a.start
            .cmp(&b.start)
            .then(class_rank(a.class).cmp(&class_rank(b.class)))
            .then(b.end.cmp(&a.end))
    });
    let mut chosen: Vec<SemanticSpan> = Vec::new();
    for span in spans {
        if span.end <= span.start {
            continue;
        }
        if let Some(last) = chosen.last() {
            if span.start < last.end {
                continue;
            }
        }
        chosen.push(span);
    }

    let line_index = LineIndex::new(text);
    let mut raw_tokens: Vec<(u32, u32, u32, u32)> = Vec::new();
    for span in chosen {
        let start_pos = line_index.byte_to_position(text, span.start);
        let end_pos = line_index.byte_to_position(text, span.end);
        if start_pos.line != end_pos.line {
            continue;
        }
        let length = end_pos.character.saturating_sub(start_pos.character);
        if length == 0 {
            continue;
        }
        // Guard against any end-outside-line weirdness from multi-line tokens.
        if let Some((line_start, line_end)) = line_index.line_content_range(text, start_pos.line as usize) {
            if span.end > line_end || span.start < line_start {
                continue;
            }
        }
        raw_tokens.push((
            start_pos.line,
            start_pos.character,
            length,
            class_token_type(span.class),
        ));
    }
    raw_tokens.sort_by_key(|&(line, col, _, _)| (line, col));

    let mut data = Vec::new();
    let mut prev_line = 0u32;
    let mut prev_start = 0u32;
    let mut last_line = None;
    let mut last_col = 0u32;
    for (line, col, length, token_type) in raw_tokens {
        if last_line == Some(line) && col <= last_col {
            continue;
        }
        let delta_line = line - prev_line;
        let delta_start = if delta_line == 0 {
            col - prev_start
        } else {
            col
        };
        data.push(SemanticToken {
            delta_line,
            delta_start,
            length,
            token_type,
            token_modifiers_bitset: 0,
        });
        prev_line = line;
        prev_start = col;
        last_line = Some(line);
        last_col = col;
    }

    SemanticTokens {
        result_id: None,
        data,
    }
}
