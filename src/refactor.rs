use std::collections::{HashMap, HashSet};

use lsp_types::{
    CodeAction, CodeActionKind, Diagnostic, NumberOrString, Position, PrepareRenameResponse,
    Range, TextEdit, WorkspaceEdit,
};

use crate::diagnostics::diagnostics_with_workspace;
use crate::keywords::is_keyword;
use crate::lexer::{lex, TokenKind};
use crate::navigation::{
    resolve_target_at, DeclKind, NavDecl, NavDoc, NavWorkspace, OccTarget, QueryTarget,
};
use crate::parser::{
    analyze_document_with_signatures, make_sig_tokens, module_definitions, ModuleDefinition,
    ModuleSignature, PackedDims, PortDirection,
};
use crate::position::LineIndex;
use crate::workspace::key_to_uri;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameError {
    InvalidName(String),
}

#[derive(Debug, Clone)]
struct InstanceScan {
    module_type: String,
    has_param_override: bool,
    param_override_range: Option<(usize, usize)>,
    wildcard: bool,
    host_module_offset: usize,
}

fn matching_forward(
    toks: &[crate::parser::SigToken<'_>],
    open_idx: usize,
    open: &str,
    close: &str,
    end: usize,
) -> Option<usize> {
    if open_idx >= end || toks.get(open_idx)?.text != open {
        return None;
    }
    let mut depth = 0i32;
    for (i, tok) in toks.iter().enumerate().take(end).skip(open_idx) {
        if tok.text == open {
            depth += 1;
        } else if tok.text == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

fn matching_backward(
    toks: &[crate::parser::SigToken<'_>],
    close_idx: usize,
    open: &str,
    close: &str,
) -> Option<usize> {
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

fn scan_doc_instances(doc: &NavDoc, defs: &[ModuleDefinition]) -> Vec<InstanceScan> {
    let toks = make_sig_tokens(&doc.text, doc.dialect);
    let mut out = Vec::new();
    for def in defs {
        let body_start_idx = toks
            .iter()
            .position(|t| t.start >= def.body_start)
            .unwrap_or(toks.len());
        let end_idx = toks
            .iter()
            .position(|t| t.start >= def.module_range.1)
            .unwrap_or(toks.len());
        let mut i = body_start_idx;
        while i < end_idx {
            let t = toks[i];
            if t.text == "function" || t.text == "task" {
                let end_kw = if t.text == "task" { "endtask" } else { "endfunction" };
                i += 1;
                while i < end_idx && toks[i].text != end_kw {
                    i += 1;
                }
                i = (i + 1).min(end_idx);
                continue;
            }
            if t.kind != TokenKind::Identifier || is_keyword(doc.dialect, t.text) {
                i += 1;
                continue;
            }
            let mut j = i + 1;
            let mut has_param_override = false;
            let mut param_override_range = None;
            if j < end_idx && toks[j].text == "#" {
                has_param_override = true;
                let hash_start = toks[j].start;
                j += 1;
                if j < end_idx && toks[j].text == "(" {
                    if let Some(c) = matching_forward(&toks, j, "(", ")", end_idx) {
                        param_override_range = Some((hash_start, toks[c].end));
                        j = c + 1;
                    } else {
                        i += 1;
                        continue;
                    }
                } else if j < end_idx {
                    param_override_range = Some((hash_start, toks[j].end));
                    j += 1;
                }
            }
            if j >= end_idx
                || toks[j].kind != TokenKind::Identifier
                || is_keyword(doc.dialect, toks[j].text)
            {
                i += 1;
                continue;
            }
            j += 1;
            while j < end_idx && toks[j].text == "[" {
                if let Some(c) = matching_forward(&toks, j, "[", "]", end_idx) {
                    j = c + 1;
                } else {
                    break;
                }
            }
            if j >= end_idx || toks[j].text != "(" {
                i += 1;
                continue;
            }
            let open_idx = j;
            let Some(close_idx) = matching_forward(&toks, open_idx, "(", ")", end_idx) else {
                i += 1;
                continue;
            };
            let mut wildcard = false;
            let mut depth = 0i32;
            let mut k = open_idx + 1;
            while k < close_idx {
                match toks[k].text {
                    "(" | "[" | "{" => depth += 1,
                    ")" | "]" | "}" => depth = (depth - 1).max(0),
                    "." if depth == 0
                        && k + 1 < close_idx
                        && toks[k + 1].text == "*" =>
                    {
                        wildcard = true;
                    }
                    _ => {}
                }
                k += 1;
            }
            out.push(InstanceScan {
                module_type: t.text.to_string(),
                has_param_override,
                param_override_range,
                wildcard,
                host_module_offset: def.module_range.0,
            });
            let mut p = close_idx + 1;
            while p < end_idx && toks[p].text == "," {
                p += 1;
                if p >= end_idx
                    || toks[p].kind != TokenKind::Identifier
                    || is_keyword(doc.dialect, toks[p].text)
                {
                    break;
                }
                p += 1;
                while p < end_idx && toks[p].text == "[" {
                    if let Some(c) = matching_forward(&toks, p, "[", "]", end_idx) {
                        p = c + 1;
                    } else {
                        break;
                    }
                }
                if p >= end_idx || toks[p].text != "(" {
                    break;
                }
                let Some(next_close) = matching_forward(&toks, p, "(", ")", end_idx) else {
                    break;
                };
                let mut next_wildcard = false;
                let mut ndepth = 0i32;
                let mut q = p + 1;
                while q < next_close {
                    match toks[q].text {
                        "(" | "[" | "{" => ndepth += 1,
                        ")" | "]" | "}" => ndepth = (ndepth - 1).max(0),
                        "." if ndepth == 0
                            && q + 1 < next_close
                            && toks[q + 1].text == "*" =>
                        {
                            next_wildcard = true;
                        }
                        _ => {}
                    }
                    q += 1;
                }
                out.push(InstanceScan {
                    module_type: t.text.to_string(),
                    has_param_override,
                    param_override_range,
                    wildcard: next_wildcard,
                    host_module_offset: def.module_range.0,
                });
                p = next_close + 1;
            }
            while p < end_idx && toks[p].text != ";" {
                p += 1;
            }
            i = if p > i { p + 1 } else { i + 1 };
        }
    }
    out
}

fn all_doc_defs(doc: &NavDoc) -> Vec<ModuleDefinition> {
    module_definitions(&doc.text, doc.dialect)
}

fn module_decl_at(doc: &NavDoc, pos: usize) -> Option<&NavDecl> {
    doc.decls.iter().find(|d| {
        d.kind == DeclKind::Module && d.full_range.0 <= pos && pos <= d.full_range.1
    })
}

fn module_def_at(defs: &[ModuleDefinition], pos: usize) -> Option<&ModuleDefinition> {
    defs.iter()
        .find(|d| d.module_range.0 <= pos && pos <= d.module_range.1)
}

fn module_is_conditional(doc: &NavDoc, module_offset: usize) -> bool {
    let defs = all_doc_defs(doc);
    defs.iter()
        .any(|d| d.module_range.0 == module_offset && d.has_conditional)
}

fn unique_module_definition<'a>(
    nav: &'a NavWorkspace,
    name: &str,
) -> Option<(&'a NavDoc, &'a NavDecl)> {
    let mut count = 0usize;
    for doc in &nav.docs {
        let defs = all_doc_defs(doc);
        for def in defs.iter().filter(|d| d.name == name) {
            count += 1;
            if count > 1 || def.has_conditional {
                return None;
            }
        }
    }
    if count != 1 {
        return None;
    }
    for doc in &nav.docs {
        let defs = all_doc_defs(doc);
        if let Some(def) = defs.iter().find(|d| d.name == name) {
            if let Some(decl) = doc.decls.iter().find(|d| {
                d.kind == DeclKind::Module
                    && d.name == name
                    && d.module_offset == Some(def.module_range.0)
            }) {
                return Some((doc, decl));
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
enum SiteKind {
    Name,
    MacroUse,
    ImplicitPortRename { old: String },
    ImplicitHostRename { old: String },
}

#[derive(Debug, Clone)]
struct RenameSite {
    key: String,
    start: usize,
    end: usize,
    kind: SiteKind,
}

fn push_site(
    sites: &mut Vec<RenameSite>,
    key: &str,
    range: (usize, usize),
    kind: SiteKind,
) {
    if range.0 >= range.1 {
        return;
    }
    sites.push(RenameSite {
        key: key.to_string(),
        start: range.0,
        end: range.1,
        kind,
    });
}

fn dedup_sites(sites: &mut Vec<RenameSite>) {
    sites.sort_by(|a, b| {
        (a.key.as_str(), a.start, a.end)
            .cmp(&(b.key.as_str(), b.start, b.end))
    });
    sites.dedup_by(|a, b| a.key == b.key && a.start == b.start && a.end == b.end);
}

struct RenameTargetData {
    sites: Vec<RenameSite>,
    /// Document keys whose dialect must be checked against the new name.
    affected_docs: HashSet<String>,
    target_range: (usize, usize),
    target_key: String,
}

fn is_macro_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// Mark bytes inside comments and string literals so directive scanning skips them.
fn directive_skip_mask(line: &str) -> Vec<bool> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut mask = vec![false; len];
    let mut i = 0usize;
    while i < len {
        match bytes[i] {
            b'"' => {
                mask[i] = true;
                i += 1;
                while i < len {
                    mask[i] = true;
                    if bytes[i] == b'\\' && i + 1 < len {
                        mask[i + 1] = true;
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'/' if i + 1 < len && bytes[i + 1] == b'/' => {
                while i < len {
                    mask[i] = true;
                    i += 1;
                }
            }
            b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                mask[i] = true;
                mask[i + 1] = true;
                i += 2;
                while i < len {
                    mask[i] = true;
                    if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                        mask[i + 1] = true;
                        i += 2;
                        break;
                    }
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    mask
}

fn parse_dir_ident(bytes: &[u8], mask: &[bool], i: usize, end: usize) -> Option<(usize, usize)> {
    if i >= end || mask[i] || !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        return None;
    }
    let mut j = i + 1;
    while j < end && !mask[j] && is_macro_ident_byte(bytes[j]) {
        j += 1;
    }
    Some((i, j))
}

fn directive_has_ident(bytes: &[u8], mask: &[bool], name: &str) -> bool {
    let nb = name.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if mask[i] || !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < bytes.len() && !mask[i] && is_macro_ident_byte(bytes[i]) {
            i += 1;
        }
        if &bytes[start..i] == nb {
            return true;
        }
    }
    false
}

fn directive_has_token_paste(bytes: &[u8], mask: &[bool]) -> bool {
    (0..bytes.len().saturating_sub(1)).any(|i| {
        !mask[i] && !mask[i + 1] && bytes[i] == b'`' && bytes[i + 1] == b'`'
    })
}

/// Scan all directive lines in `doc` for references to macro `target`.
/// Returns Ok(edit ranges of macro identifier fragments after backtick) or Err
/// if the directive uses conditional/undef semantics or token pasting that
/// cannot be safely rewritten.
fn is_compiler_directive_word(word: &str) -> bool {
    crate::parser::is_standard_compiler_directive(word)
}

fn directive_macro_refs(doc: &NavDoc, target: &str) -> Result<Vec<(usize, usize)>, ()> {
    let mut ranges = Vec::new();
    for tok in make_sig_tokens(&doc.text, doc.dialect) {
        if tok.kind != TokenKind::DirectiveLine {
            continue;
        }
        let line = &doc.text[tok.start..tok.end];
        let bytes = line.as_bytes();
        let mask = directive_skip_mask(line);
        let mut first = 0usize;
        while first < bytes.len() && (mask[first] || bytes[first] != b'`') {
            first += 1;
        }
        if first >= bytes.len() {
            continue;
        }
        let word_start = first + 1;
        let Some((ws, we)) = parse_dir_ident(bytes, &mask, word_start, bytes.len()) else {
            continue;
        };
        let directive = &line[ws..we];
        if matches!(directive, "ifdef" | "ifndef" | "elsif" | "undef")
            && directive_has_ident(bytes, &mask, target)
        {
            return Err(());
        }
        if directive_has_token_paste(bytes, &mask)
            && directive_has_ident(bytes, &mask, target)
        {
            return Err(());
        }

        // Scan every non-comment/non-string `macro occurrence on this
        // directive line: nested `define bodies and line-start or indented
        // macro calls (which the lexer also classifies as DirectiveLine).
        // The compiler directive keyword token itself is skipped so renaming a
        // macro can never rewrite a directive keyword.
        let skip_keyword_token = is_compiler_directive_word(directive);
        let mut i = 0usize;
        while i < bytes.len() {
            if mask[i] || bytes[i] != b'`' {
                i += 1;
                continue;
            }
            let name_start = i + 1;
            if let Some((ns, ne)) = parse_dir_ident(bytes, &mask, name_start, bytes.len()) {
                if !(i == first && skip_keyword_token) && &line[ns..ne] == target {
                    ranges.push((tok.start + ns, tok.start + ne));
                }
                i = ne;
            } else {
                i += 1;
            }
        }
    }
    Ok(ranges)
}

fn collect_plan(
    nav: &NavWorkspace,
    file_key: &str,
    offset: usize,
) -> Result<RenameTargetData, ()> {
    let doc = nav.doc(file_key).ok_or(())?;
    let (target, target_range) = resolve_target_at(nav, doc, offset).ok_or(())?;
    let target_key = file_key.to_string();
    let mut sites: Vec<RenameSite> = Vec::new();
    let mut affected_docs: HashSet<String> = HashSet::new();
    affected_docs.insert(target_key.clone());

    match target {
        QueryTarget::Module { name } => {
            let Some((m_doc, m_decl)) = unique_module_definition(nav, &name) else {
                return Err(());
            };
            if module_is_conditional(m_doc, m_decl.module_offset.unwrap_or(m_decl.full_range.0)) {
                return Err(());
            }
            // Any caller located in a conditional module rejects.
            for d in &nav.docs {
                let defs = all_doc_defs(d);
                for occ in &d.occs {
                    if let OccTarget::Module { name: n } = &occ.target {
                        if n == &name
                            && matches!(
                                module_def_at(&defs, occ.range.0),
                                Some(def) if def.has_conditional
                            )
                        {
                            return Err(());
                        }
                    }
                }
            }
            push_site(
                &mut sites,
                &m_doc.key,
                m_decl.name_range,
                SiteKind::Name,
            );
            for d in &nav.docs {
                for occ in &d.occs {
                    if let OccTarget::Module { name: n } = &occ.target {
                        if n == &name {
                            push_site(&mut sites, &d.key, occ.range, SiteKind::Name);
                            affected_docs.insert(d.key.clone());
                        }
                    }
                }
            }
            if sites.is_empty() {
                return Err(());
            }
            dedup_sites(&mut sites);
            Ok(RenameTargetData {
                sites,
                affected_docs,
                target_range,
                target_key,
            })
        }
        QueryTarget::Macro { name } => {
            let mut defs: Vec<(&NavDoc, &NavDecl)> = Vec::new();
            for d in &nav.docs {
                for decl in &d.decls {
                    if decl.kind == DeclKind::Define && decl.name == name {
                        defs.push((d, decl));
                    }
                }
            }
            if defs.len() != 1 {
                return Err(());
            }
            let (def_doc, def_decl) = defs[0];
            push_site(&mut sites, &def_doc.key, def_decl.name_range, SiteKind::Name);
            for d in &nav.docs {
                for occ in &d.occs {
                    if let OccTarget::Macro { name: n } = &occ.target {
                        if n == &name {
                            if occ.range.0 >= occ.range.1 {
                                return Err(());
                            }
                            if d.text.as_bytes().get(occ.range.0) != Some(&b'`') {
                                return Err(());
                            }
                            push_site(
                                &mut sites,
                                &d.key,
                                (occ.range.0 + 1, occ.range.1),
                                SiteKind::MacroUse,
                            );
                            affected_docs.insert(d.key.clone());
                        }
                    }
                }
                // DirectiveLine tokens are whole-line lexer tokens, so macro
                // references inside `define bodies/conditional directives are
                // handled separately.
                match directive_macro_refs(d, &name) {
                    Ok(refs) => {
                        for range in refs {
                            push_site(
                                &mut sites,
                                &d.key,
                                range,
                                SiteKind::MacroUse,
                            );
                            affected_docs.insert(d.key.clone());
                        }
                    }
                    Err(()) => return Err(()),
                }
            }
            dedup_sites(&mut sites);
            Ok(RenameTargetData {
                sites,
                affected_docs,
                target_range,
                target_key,
            })
        }
        QueryTarget::Port {
            file_key: port_file_key,
            module_name,
            port_name,
            origin_module_offset: _,
        } => {
            let Some((module_doc, module_decl)) =
                unique_module_definition(nav, &module_name)
            else {
                return Err(());
            };
            let module_offset = module_decl.module_offset.unwrap_or(module_decl.full_range.0);
            if module_is_conditional(module_doc, module_offset) {
                return Err(());
            }
            let port_decl_idx = module_doc.decls.iter().position(|d| {
                d.kind == DeclKind::Port
                    && d.module_name.as_deref() == Some(module_name.as_str())
                    && d.name == port_name
                    && d.module_offset == Some(module_offset)
            });
            let Some(port_decl_idx) = port_decl_idx else {
                return Err(());
            };
            let port_decl = &module_doc.decls[port_decl_idx];
            if port_file_key != module_doc.key {
                // Still safe: resolution points at the same module's port.
            }
            // Reject wildcard callers of this module and any wildcard in its own body.
            for d in &nav.docs {
                let defs = all_doc_defs(d);
                let scans = scan_doc_instances(d, &defs);
                if scans.iter().any(|s| s.module_type == module_name && s.wildcard) {
                    return Err(());
                }
                if d.key == module_doc.key
                    && scans
                        .iter()
                        .any(|s| s.host_module_offset == module_offset && s.wildcard)
                {
                    return Err(());
                }
                // Any caller inside a conditional-compilation module is unsafe.
                for occ in &d.occs {
                    if let OccTarget::PortConn {
                        submodule_name: s, ..
                    } = &occ.target
                    {
                        if s == &module_name
                            && module_def_at(&defs, occ.range.0)
                                .map(|def| def.has_conditional)
                                .unwrap_or(false)
                        {
                            return Err(());
                        }
                    }
                }
            }
            push_site(
                &mut sites,
                &module_doc.key,
                port_decl.name_range,
                SiteKind::Name,
            );
            // Internal references to the port declaration in the same module.
            for occ in &module_doc.occs {
                if let OccTarget::Decl(idx) = occ.target {
                    if idx == port_decl_idx {
                        push_site(&mut sites, &module_doc.key, occ.range, SiteKind::Name);
                    }
                }
                // Implicit `.p` inside the port's own module uses the port as a
                // host signal: expand to `.p(next_name)` rather than renaming
                // the submodule port name.
                if let OccTarget::PortConn {
                    host_module_offset,
                    port_name: p,
                    implicit: true,
                    ..
                } = &occ.target
                {
                    if *host_module_offset == module_offset && p == &port_name {
                        if occ.range.0 == 0
                            || module_doc.text.as_bytes().get(occ.range.0 - 1) != Some(&b'.')
                        {
                            return Err(());
                        }
                        push_site(
                            &mut sites,
                            &module_doc.key,
                            (occ.range.0 - 1, occ.range.1),
                            SiteKind::ImplicitHostRename {
                                old: port_name.clone(),
                            },
                        );
                    }
                }
            }
            // Connections across all workspace documents.
            for d in &nav.docs {
                for occ in &d.occs {
                    if let OccTarget::PortConn {
                        host_module_offset: _,
                        submodule_name,
                        port_name: p,
                        implicit,
                    } = &occ.target
                    {
                        if submodule_name == &module_name && p == &port_name {
                            if *implicit {
                                if occ.range.0 == 0
                                    || d.text.as_bytes().get(occ.range.0 - 1) != Some(&b'.')
                                {
                                    return Err(());
                                }
                                push_site(
                                    &mut sites,
                                    &d.key,
                                    (occ.range.0 - 1, occ.range.1),
                                    SiteKind::ImplicitPortRename {
                                        old: port_name.clone(),
                                    },
                                );
                            } else {
                                push_site(&mut sites, &d.key, occ.range, SiteKind::Name);
                            }
                            affected_docs.insert(d.key.clone());
                        }
                    }
                }
            }
            dedup_sites(&mut sites);
            Ok(RenameTargetData {
                sites,
                affected_docs,
                target_range,
                target_key,
            })
        }
        QueryTarget::PortConn {
            file_key: _,
            host_module_offset: _,
            submodule_name,
            port_name,
        } => {
            let Some((module_doc, module_decl)) =
                unique_module_definition(nav, &submodule_name)
            else {
                return Err(());
            };
            let module_offset = module_decl.module_offset.unwrap_or(module_decl.full_range.0);
            if module_is_conditional(module_doc, module_offset) {
                return Err(());
            }
            let port_decl_idx = module_doc.decls.iter().position(|d| {
                d.kind == DeclKind::Port
                    && d.module_name.as_deref() == Some(submodule_name.as_str())
                    && d.name == port_name
                    && d.module_offset == Some(module_offset)
            });
            let Some(port_decl_idx) = port_decl_idx else {
                return Err(());
            };
            let port_decl = &module_doc.decls[port_decl_idx];
            for d in &nav.docs {
                let defs = all_doc_defs(d);
                let scans = scan_doc_instances(d, &defs);
                if scans
                    .iter()
                    .any(|s| s.module_type == submodule_name && s.wildcard)
                {
                    return Err(());
                }
                if d.key == module_doc.key
                    && scans
                        .iter()
                        .any(|s| s.host_module_offset == module_offset && s.wildcard)
                {
                    return Err(());
                }
                for occ in &d.occs {
                    if let OccTarget::PortConn {
                        submodule_name: s, ..
                    } = &occ.target
                    {
                        if s == &submodule_name
                            && module_def_at(&defs, occ.range.0)
                                .map(|def| def.has_conditional)
                                .unwrap_or(false)
                        {
                            return Err(());
                        }
                    }
                }
            }
            push_site(
                &mut sites,
                &module_doc.key,
                port_decl.name_range,
                SiteKind::Name,
            );
            for occ in &module_doc.occs {
                if let OccTarget::Decl(idx) = occ.target {
                    if idx == port_decl_idx {
                        push_site(&mut sites, &module_doc.key, occ.range, SiteKind::Name);
                    }
                }
                // Implicit `.p` in the target module itself uses this port as a
                // host signal; expand to `.p(next_name)`.
                if let OccTarget::PortConn {
                    host_module_offset,
                    port_name: p,
                    implicit: true,
                    ..
                } = &occ.target
                {
                    if *host_module_offset == module_offset && p == &port_name {
                        if occ.range.0 == 0
                            || module_doc.text.as_bytes().get(occ.range.0 - 1) != Some(&b'.')
                        {
                            return Err(());
                        }
                        push_site(
                            &mut sites,
                            &module_doc.key,
                            (occ.range.0 - 1, occ.range.1),
                            SiteKind::ImplicitHostRename {
                                old: port_name.clone(),
                            },
                        );
                    }
                }
            }
            for d in &nav.docs {
                for occ in &d.occs {
                    if let OccTarget::PortConn {
                        host_module_offset: _,
                        submodule_name: s,
                        port_name: p,
                        implicit,
                    } = &occ.target
                    {
                        if s == &submodule_name && p == &port_name {
                            if *implicit {
                                if occ.range.0 == 0
                                    || d.text.as_bytes().get(occ.range.0 - 1) != Some(&b'.')
                                {
                                    return Err(());
                                }
                                push_site(
                                    &mut sites,
                                    &d.key,
                                    (occ.range.0 - 1, occ.range.1),
                                    SiteKind::ImplicitPortRename {
                                        old: port_name.clone(),
                                    },
                                );
                            } else {
                                push_site(&mut sites, &d.key, occ.range, SiteKind::Name);
                            }
                            affected_docs.insert(d.key.clone());
                        }
                    }
                }
            }
            dedup_sites(&mut sites);
            Ok(RenameTargetData {
                sites,
                affected_docs,
                target_range,
                target_key,
            })
        }
        QueryTarget::Decl { file_key: dkey, decl_idx } => {
            let ddoc = nav.doc(&dkey).ok_or(())?;
            let decl = ddoc.decls.get(decl_idx).ok_or(())?;
            if !matches!(
                decl.kind,
                DeclKind::Signal
                    | DeclKind::Local
                    | DeclKind::Parameter
                    | DeclKind::LocalParam
                    | DeclKind::Function
                    | DeclKind::Task
            ) {
                return Err(());
            }
            let Some(module_decl) = module_decl_at(ddoc, decl.name_range.0) else {
                return Err(());
            };
            let module_offset = module_decl.module_offset.unwrap_or(module_decl.full_range.0);
            if module_is_conditional(ddoc, module_offset) {
                return Err(());
            }
            let old_name = decl.name.clone();

            // Host module wildcard / parameter-override safety and host-actual
            // protection inside #(...) override expressions.
            let mut scans_here = scan_doc_instances(ddoc, &all_doc_defs(ddoc));
            let module_level = decl.scope_id == 0;
            let host_has_wildcard = scans_here
                .iter()
                .any(|s| s.host_module_offset == module_offset && s.wildcard);
            if module_level
                && matches!(decl.kind, DeclKind::Signal | DeclKind::LocalParam | DeclKind::Port)
                && host_has_wildcard
            {
                return Err(());
            }
            if module_level && decl.kind == DeclKind::Parameter {
                // Parameter rename requires no #(...) overrides on instantiations
                // of this module anywhere in the workspace, and no wildcard.
                for d in &nav.docs {
                    let defs = all_doc_defs(d);
                    let scans = scan_doc_instances(d, &defs);
                    if scans.iter().any(|s| {
                        s.module_type == module_decl.name
                            && (s.has_param_override || s.wildcard)
                    }) {
                        return Err(());
                    }
                }
                if host_has_wildcard {
                    return Err(());
                }
            }

            // Collect declaration + occurrences of this declaration in its doc.
            push_site(&mut sites, &dkey, decl.name_range, SiteKind::Name);
            for occ in &ddoc.occs {
                if let OccTarget::Decl(idx) = occ.target {
                    if idx == decl_idx {
                        push_site(&mut sites, &dkey, occ.range, SiteKind::Name);
                    }
                }
            }

            // Implicit `.old` host-signal expansion for module-level signal/port-like declarations.
            if module_level && matches!(decl.kind, DeclKind::Signal | DeclKind::LocalParam) {
                for occ in &ddoc.occs {
                    if let OccTarget::PortConn {
                        host_module_offset,
                        port_name,
                        implicit: true,
                        ..
                    } = &occ.target
                    {
                        if *host_module_offset == module_offset && port_name == &old_name {
                            if occ.range.0 == 0
                                || ddoc.text.as_bytes().get(occ.range.0 - 1) != Some(&b'.')
                            {
                                return Err(());
                            }
                            push_site(
                                &mut sites,
                                &ddoc.key,
                                (occ.range.0 - 1, occ.range.1),
                                SiteKind::ImplicitHostRename {
                                    old: old_name.clone(),
                                },
                            );
                        }
                    }
                }
            }

            // Host actual protection inside any `#(...)` parameter override across workspace.
            for d in &nav.docs {
                let defs = all_doc_defs(d);
                let scans = scan_doc_instances(d, &defs);
                if scans.iter().any(|s| s.param_override_range.is_some()) {
                    let dtoks = make_sig_tokens(&d.text, d.dialect);
                    for scan in &scans {
                        if let Some((os, oe)) = scan.param_override_range {
                            if dtoks.iter().any(|t| {
                                t.kind == TokenKind::Identifier
                                    && t.text == old_name
                                    && t.start >= os
                                    && t.start < oe
                            }) {
                                return Err(());
                            }
                        }
                    }
                }
            }
            // Avoid unused mutable warning.
            scans_here.clear();

            dedup_sites(&mut sites);
            Ok(RenameTargetData {
                sites,
                affected_docs,
                target_range,
                target_key,
            })
        }
        QueryTarget::Include { .. } => Err(()),
    }
}

fn valid_identifier(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
}

fn scope_range(doc: &NavDoc, scope_id: usize) -> Option<(usize, usize)> {
    doc.scopes
        .iter()
        .find(|s| s.id == scope_id)
        .map(|s| (s.start, s.end))
}

fn validate_capture_and_scope(
    nav: &NavWorkspace,
    ddoc: &NavDoc,
    decl: &NavDecl,
    new_name: &str,
    sites: &[RenameSite],
) -> bool {
    let Some(module_decl) = module_decl_at(ddoc, decl.name_range.0) else {
        return false;
    };
    let module_offset = module_decl.module_offset.unwrap_or(module_decl.full_range.0);

    // Same-scope duplicate declaration.
    for other in &ddoc.decls {
        if other.module_offset != Some(module_offset) || other.name != new_name {
            continue;
        }
        if other.scope_id != decl.scope_id {
            continue;
        }
        if other.name_range == decl.name_range && other.kind == decl.kind {
            continue;
        }
        return false;
    }

    // Occurrences of the target (after rename) in this document.
    let target_occurrences: Vec<usize> = sites
        .iter()
        .filter(|s| s.key == ddoc.key && matches!(s.kind, SiteKind::Name | SiteKind::ImplicitHostRename { .. }))
        .map(|s| s.start)
        .collect();

    if decl.scope_id == 0 {
        // Outer target captured by any inner declaration named new_name whose
        // scope contains an occurrence of the target.
        for other in &ddoc.decls {
            if other.module_offset != Some(module_offset)
                || other.name != new_name
                || other.scope_id == 0
            {
                continue;
            }
            if let Some((ss, se)) = scope_range(ddoc, other.scope_id) {
                if target_occurrences
                    .iter()
                    .any(|&pos| pos >= ss && pos <= se)
                {
                    return false;
                }
            }
        }
        true
    } else {
        let Some((target_ss, target_se)) = scope_range(ddoc, decl.scope_id) else {
            return false;
        };
        // Inner target captures an outer free reference to new_name.
        let mut local_new_name_scopes: Vec<(usize, usize)> = Vec::new();
        for other in &ddoc.decls {
            if other.module_offset == Some(module_offset)
                && other.name == new_name
                && other.scope_id != decl.scope_id
                && other.scope_id != 0
            {
                if let Some(range) = scope_range(ddoc, other.scope_id) {
                    local_new_name_scopes.push(range);
                }
            }
        }
        for doc in &nav.docs {
            let _ = doc;
        }
        for occ in &ddoc.occs {
            if occ.range.0 < target_ss || occ.range.0 > target_se {
                continue;
            }
            if let OccTarget::Decl(idx) = occ.target {
                let Some(other) = ddoc.decls.get(idx) else {
                    continue;
                };
                if other.name != new_name || other.scope_id == decl.scope_id {
                    continue;
                }
                // If an inner scope inside the target scope already declares
                // new_name and shadows this occurrence, it is not captured.
                let shadowed = local_new_name_scopes.iter().any(|&(ss, se)| {
                    occ.range.0 >= ss && occ.range.0 <= se && ss >= target_ss && se <= target_se
                });
                if !shadowed {
                    return false;
                }
            }
        }
        // Also reject same-scope/self duplicate check when new_name equals another
        // declaration in an enclosing active scope? Same-scope check covers.
        true
    }
}

fn validate_port_rename(
    nav: &NavWorkspace,
    module_name: &str,
    old_port: &str,
    new_name: &str,
) -> bool {
    let Some((module_doc, module_decl)) = unique_module_definition(nav, module_name) else {
        return false;
    };
    let module_offset = module_decl.module_offset.unwrap_or(module_decl.full_range.0);
    let Some(port_decl_idx) = module_doc.decls.iter().position(|d| {
        d.kind == DeclKind::Port
            && d.module_name.as_deref() == Some(module_name)
            && d.name == old_port
            && d.module_offset == Some(module_offset)
    }) else {
        return false;
    };

    // Module-scope name collision with existing ports/signals/params/subprograms.
    for d in &module_doc.decls {
        if d.module_offset != Some(module_offset) || d.scope_id != 0 || d.name != new_name {
            continue;
        }
        if matches!(
            d.kind,
            DeclKind::Port
                | DeclKind::Signal
                | DeclKind::Parameter
                | DeclKind::LocalParam
                | DeclKind::Local
                | DeclKind::Function
                | DeclKind::Task
        ) {
            return false;
        }
    }

    // Outer port reference captured by a local declaration named new_name.
    let local_new_name_scopes: Vec<(usize, usize)> = module_doc
        .decls
        .iter()
        .filter(|d| {
            d.module_offset == Some(module_offset)
                && d.scope_id != 0
                && d.name == new_name
        })
        .filter_map(|d| scope_range(module_doc, d.scope_id))
        .collect();
    if !local_new_name_scopes.is_empty() {
        let mut reference_positions: Vec<usize> = Vec::new();
        for occ in &module_doc.occs {
            match &occ.target {
                OccTarget::Decl(idx) if *idx == port_decl_idx => {
                    reference_positions.push(occ.range.0);
                }
                OccTarget::PortConn {
                    host_module_offset,
                    port_name,
                    implicit: true,
                    ..
                } if *host_module_offset == module_offset && port_name == old_port => {
                    reference_positions.push(occ.range.0);
                }
                _ => {}
            }
        }
        if reference_positions.iter().any(|&pos| {
            local_new_name_scopes
                .iter()
                .any(|&(ss, se)| pos >= ss && pos <= se)
        }) {
            return false;
        }
    }
    true
}

fn validate_module_collision(nav: &NavWorkspace, new_name: &str) -> bool {
    for doc in &nav.docs {
        for def in all_doc_defs(doc) {
            if def.name == new_name {
                return false;
            }
        }
    }
    true
}

fn validate_macro_collision(nav: &NavWorkspace, new_name: &str) -> bool {
    // A macro must never be renamed to a reserved compiler directive name.
    if is_compiler_directive_word(new_name) {
        return false;
    }
    for doc in &nav.docs {
        for d in &doc.decls {
            if d.kind == DeclKind::Define && d.name == new_name {
                return false;
            }
        }
        // Existing `new_name macro calls anywhere (inline, line-start,
        // indented, multi-line expressions and non-compiler directive lines;
        // non-compiler lines have been expanded to MacroName tokens).
        for tok in make_sig_tokens(&doc.text, doc.dialect) {
            if tok.kind == TokenKind::MacroName
                && tok.text.trim_start_matches('`') == new_name
            {
                return false;
            }
        }
        // Existing conditional/undef directives, token pasting, or nested
        // macro references inside any compiler directive line.
        match directive_macro_refs(doc, new_name) {
            Ok(refs) if refs.is_empty() => {}
            _ => return false,
        }
        // Token-pasting involving new_name on any raw directive line.
        for tok in lex(&doc.text, doc.dialect) {
            if tok.kind == TokenKind::DirectiveLine {
                let line = &doc.text[tok.start..tok.end];
                let mask = directive_skip_mask(line);
                if directive_has_token_paste(line.as_bytes(), &mask)
                    && directive_has_ident(line.as_bytes(), &mask, new_name)
                {
                    return false;
                }
            }
        }
    }
    true
}

fn build_rename_edit(
    nav: &NavWorkspace,
    sites: &[RenameSite],
    new_name: &str,
) -> WorkspaceEdit {
    let mut changes: Vec<(lsp_types::Uri, Vec<TextEdit>)> = Vec::new();
    for site in sites {
        let Some(doc) = nav.doc(&site.key) else {
            continue;
        };
        let replacement = match &site.kind {
            SiteKind::Name | SiteKind::MacroUse => new_name.to_string(),
            SiteKind::ImplicitPortRename { old } => {
                format!(".{new_name}({old})")
            }
            SiteKind::ImplicitHostRename { old } => {
                format!(".{old}({new_name})")
            }
        };
        let li = LineIndex::new(&doc.text);
        let range = Range::new(
            li.byte_to_position(&doc.text, site.start),
            li.byte_to_position(&doc.text, site.end),
        );
        let uri = key_to_uri(&site.key);
        let edit = TextEdit {
            range,
            new_text: replacement,
        };
        if let Some((_, edits)) = changes
            .iter_mut()
            .find(|(existing, _)| existing.as_str() == uri.as_str())
        {
            edits.push(edit);
        } else {
            changes.push((uri, vec![edit]));
        }
    }
    changes.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    WorkspaceEdit {
        changes: Some(changes.into_iter().collect()),
        ..Default::default()
    }
}

pub fn prepare_rename(
    nav: &NavWorkspace,
    file_key: &str,
    offset: usize,
) -> Option<PrepareRenameResponse> {
    let doc = nav.doc(file_key)?;
    let (_, target_range) = resolve_target_at(nav, doc, offset)?;
    let plan = collect_plan(nav, file_key, offset).ok()?;
    let mut range_bytes = if plan.target_range == (0, 0) {
        target_range
    } else {
        plan.target_range
    };
    // For macro uses navigation ranges include the backtick; rename ranges
    // cover only the identifier fragment to preserve the leading backtick.
    if matches!(
        resolve_target_at(nav, doc, offset),
        Some((QueryTarget::Macro { .. }, _))
    ) && doc.text.as_bytes().get(range_bytes.0) == Some(&b'`')
    {
        range_bytes.0 += 1;
    }
    let placeholder = doc
        .text
        .get(range_bytes.0..range_bytes.1)
        .unwrap_or("")
        .to_string();
    if placeholder.is_empty() {
        return None;
    }
    let li = LineIndex::new(&doc.text);
    let range = Range::new(
        li.byte_to_position(&doc.text, range_bytes.0),
        li.byte_to_position(&doc.text, range_bytes.1),
    );
    Some(PrepareRenameResponse::RangeWithPlaceholder {
        range,
        placeholder,
    })
}

pub fn rename(
    nav: &NavWorkspace,
    file_key: &str,
    offset: usize,
    new_name: &str,
) -> Result<WorkspaceEdit, RenameError> {
    if !valid_identifier(new_name) {
        return Err(RenameError::InvalidName(format!(
            "Invalid identifier: {new_name}"
        )));
    }
    let plan = collect_plan(nav, file_key, offset)
        .map_err(|_| RenameError::InvalidName("Unsupported rename target".to_string()))?;
    // Validate keyword against every affected document's effective dialect.
    for key in &plan.affected_docs {
        if let Some(doc) = nav.doc(key) {
            if is_keyword(doc.dialect, new_name) {
                return Err(RenameError::InvalidName(format!(
                    "'{new_name}' is a reserved keyword in {}",
                    key
                )));
            }
        }
    }
    let target_doc = nav
        .doc(&plan.target_key)
        .ok_or_else(|| RenameError::InvalidName("missing target document".to_string()))?;
    let old_name = match resolve_target_at(nav, target_doc, offset) {
        Some((QueryTarget::Module { name }, _)) => name,
        Some((QueryTarget::Macro { name }, _)) => name,
        Some((QueryTarget::Port { port_name, .. }, _)) => port_name,
        Some((QueryTarget::PortConn { port_name, .. }, _)) => port_name,
        Some((QueryTarget::Decl { file_key: dk, decl_idx }, _)) => nav
            .doc(&dk)
            .and_then(|d| d.decls.get(decl_idx))
            .map(|d| d.name.clone())
            .ok_or_else(|| RenameError::InvalidName("missing declaration".to_string()))?,
        _ => return Err(RenameError::InvalidName("Unsupported rename target".to_string())),
    };
    if old_name == new_name {
        return Ok(WorkspaceEdit {
            changes: Some(HashMap::new()),
            ..Default::default()
        });
    }

    // Unified scope/capture/collision validation for all rename targets.
    match resolve_target_at(nav, target_doc, offset) {
        Some((QueryTarget::Module { .. }, _)) => {
            if !validate_module_collision(nav, new_name) {
                return Err(RenameError::InvalidName(
                    "Rename would create a duplicate module name".to_string(),
                ));
            }
        }
        Some((QueryTarget::Macro { .. }, _)) => {
            if !validate_macro_collision(nav, new_name) {
                return Err(RenameError::InvalidName(
                    "Rename would create a duplicate macro definition".to_string(),
                ));
            }
        }
        Some((
            QueryTarget::Port {
                module_name,
                port_name,
                ..
            },
            _,
        )) => {
            if !validate_port_rename(nav, &module_name, &port_name, new_name) {
                return Err(RenameError::InvalidName(
                    "Rename would conflict with an existing declaration or capture references"
                        .to_string(),
                ));
            }
        }
        Some((
            QueryTarget::PortConn {
                submodule_name,
                port_name,
                ..
            },
            _,
        )) => {
            if !validate_port_rename(nav, &submodule_name, &port_name, new_name) {
                return Err(RenameError::InvalidName(
                    "Rename would conflict with an existing declaration or capture references"
                        .to_string(),
                ));
            }
        }
        Some((QueryTarget::Decl { file_key: dkey, decl_idx }, _)) => {
            if let Some(ddoc) = nav.doc(&dkey) {
                if let Some(decl) = ddoc.decls.get(decl_idx) {
                    if !validate_capture_and_scope(nav, ddoc, decl, new_name, &plan.sites) {
                        return Err(RenameError::InvalidName(
                            "Rename would conflict with an existing declaration or capture references"
                                .to_string(),
                        ));
                    }
                }
            }
        }
        _ => {}
    }

    let edit = build_rename_edit(nav, &plan.sites, new_name);
    // Ensure edits are non-overlapping per file.
    if let Some(changes) = &edit.changes {
        for edits in changes.values() {
            let mut sorted: Vec<(Position, Position)> = edits
                .iter()
                .map(|e| (e.range.start, e.range.end))
                .collect();
            sorted.sort_by(|a, b| {
                (a.0.line, a.0.character, a.1.line, a.1.character)
                    .cmp(&(b.0.line, b.0.character, b.1.line, b.1.character))
            });
            for pair in sorted.windows(2) {
                if pair[1].0 < pair[0].1 {
                    return Err(RenameError::InvalidName(
                        "Rename edits overlap".to_string(),
                    ));
                }
            }
        }
    }
    Ok(edit)
}

fn diagnostic_matches_range(
    diag_start: usize,
    diag_end: usize,
    req_start: usize,
    req_end: usize,
) -> bool {
    if req_start == req_end {
        diag_start <= req_start && req_start <= diag_end
    } else {
        diag_start <= req_end && req_start <= diag_end
    }
}

fn only_allows_quickfix(only: Option<&[CodeActionKind]>) -> bool {
    match only {
        None => true,
        Some(kinds) => kinds.iter().any(|k| {
            let s = k.as_str();
            s == "quickfix" || s.starts_with("quickfix.")
        }),
    }
}

fn eol_style(text: &str) -> &'static str {
    if text.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

fn line_start_of(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(0)
}

fn line_ending_at(text: &str, line_start: usize) -> (usize, &'static str) {
    if let Some(rel) = text[line_start.min(text.len())..].find('\n') {
        let end = line_start + rel + 1;
        let eol = if end >= 2 && &text[end - 2..end] == "\r\n" {
            "\r\n"
        } else {
            "\n"
        };
        (end, eol)
    } else {
        (text.len(), "")
    }
}

fn make_edit(line_index: &LineIndex, text: &str, start: usize, end: usize, new_text: String) -> TextEdit {
    TextEdit {
        range: Range::new(
            line_index.byte_to_position(text, start),
            line_index.byte_to_position(text, end),
        ),
        new_text,
    }
}

fn workspace_edit_for(key: &str, mut edits: Vec<TextEdit>) -> WorkspaceEdit {
    edits.sort_by(|a, b| {
        (a.range.start.line, a.range.start.character, a.range.end.line, a.range.end.character)
            .cmp(&(
                b.range.start.line,
                b.range.start.character,
                b.range.end.line,
                b.range.end.character,
            ))
    });
    WorkspaceEdit {
        changes: Some(std::iter::once((key_to_uri(key), edits)).collect()),
        ..Default::default()
    }
}

fn relevant_diagnostics(
    all: &[Diagnostic],
    line_index: &LineIndex,
    text: &str,
    code: &str,
    diag_start: usize,
    diag_end: usize,
) -> Option<Vec<Diagnostic>> {
    let out: Vec<Diagnostic> = all
        .iter()
        .filter(|d| {
            matches!(
                d.code.as_ref(),
                Some(NumberOrString::String(s)) if s == code
            )
        })
        .filter(|d| {
            let s = line_index.position_to_byte(text, d.range.start);
            let e = line_index.position_to_byte(text, d.range.end);
            match (s, e) {
                (Some(s), Some(e)) => s == diag_start && e == diag_end,
                _ => false,
            }
        })
        .cloned()
        .collect();
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

struct InstanceCtx {
    type_name: String,
    inst_name: String,
    type_start: usize,
    open_idx: usize,
    close_idx: usize,
    #[allow(dead_code)]
    has_param_override: bool,
}

fn find_instance_ctx(
    _text: &str,
    dialect: crate::dialect::Dialect,
    toks: &[crate::parser::SigToken<'_>],
    inst_start: usize,
    inst_end: usize,
) -> Option<InstanceCtx> {
    let inst_idx = toks
        .iter()
        .position(|t| t.start == inst_start && t.end == inst_end)?;
    let inst_name = toks[inst_idx].text.to_string();
    let mut p = inst_idx.checked_sub(1)?;
    let mut has_param_override = false;
    if toks[p].text == ")" {
        let open_p = matching_backward(toks, p, "(", ")")?;
        if open_p == 0 || toks[open_p - 1].text != "#" {
            return None;
        }
        has_param_override = true;
        p = open_p.checked_sub(2)?;
    }
    if toks[p].kind != TokenKind::Identifier || is_keyword(dialect, toks[p].text) {
        return None;
    }
    let type_name = toks[p].text.to_string();
    let type_start = toks[p].start;
    let mut open = inst_idx + 1;
    while open < toks.len() && toks[open].text == "[" {
        open = matching_forward(toks, open, "[", "]", toks.len())? + 1;
    }
    if open >= toks.len() || toks[open].text != "(" {
        return None;
    }
    let close = matching_forward(toks, open, "(", ")", toks.len())?;
    // Must be a named connection list to align with named MissingPort issues.
    if open + 1 >= close || toks[open + 1].text != "." {
        return None;
    }
    Some(InstanceCtx {
        type_name,
        inst_name,
        type_start,
        open_idx: open,
        close_idx: close,
        has_param_override,
    })
}

fn packed_dim_matches(a: PackedDims, b: PackedDims) -> bool {
    !matches!(a, PackedDims::Unknown)
        && !matches!(b, PackedDims::Unknown)
        && a == b
}

fn new_decl_net_type(dialect: crate::dialect::Dialect) -> &'static str {
    match dialect {
        crate::dialect::Dialect::SystemVerilog => "logic",
        crate::dialect::Dialect::Verilog => "wire",
    }
}

fn packed_decl_text(packed: PackedDims) -> Option<String> {
    match packed {
        PackedDims::Scalar => Some(String::new()),
        PackedDims::ConstRange { hi, lo } => Some(format!("[{hi}:{lo}] ")),
        PackedDims::Unknown => None,
    }
}

fn host_decl_conflict(doc: &NavDoc, module_offset: usize, name: &str) -> bool {
    doc.decls.iter().any(|d| {
        d.module_offset == Some(module_offset)
            && d.scope_id == 0
            && d.name == name
            && matches!(
                d.kind,
                DeclKind::Function
                    | DeclKind::Task
                    | DeclKind::Parameter
                    | DeclKind::LocalParam
                    | DeclKind::Instance
                    | DeclKind::Module
            )
    })
}

fn append_named_connections(
    text: &str,
    toks: &[crate::parser::SigToken<'_>],
    open_idx: usize,
    close_idx: usize,
    ports: &[String],
    edits: &mut Vec<TextEdit>,
    line_index: &LineIndex,
) -> bool {
    if ports.is_empty() || open_idx + 1 >= close_idx {
        return false;
    }
    let joined = ports
        .iter()
        .map(|p| format!(".{p}({p})"))
        .collect::<Vec<_>>()
        .join(", ");
    let last_sig = close_idx - 1;
    if last_sig <= open_idx {
        return false;
    }
    let trailing_comma = toks[last_sig].text == ",";
    let has_newline_before_close = text[toks[last_sig].end.min(text.len())..toks[close_idx].start.min(text.len())]
        .contains('\n');
    if !has_newline_before_close {
        let (insert_at, insert_text) = if trailing_comma {
            (toks[last_sig].end, format!(" {joined}"))
        } else {
            (toks[last_sig].end, format!(", {joined}"))
        };
        edits.push(make_edit(
            line_index,
            text,
            insert_at,
            insert_at,
            insert_text,
        ));
        return true;
    }

    // Multiline connection list with closing paren on a later line: append
    // comma to the last existing connection if needed and insert new lines
    // before the closing-paren line using the existing connection indentation.
    let mut last_conn_dot = None;
    let mut depth = 0i32;
    for (i, tok) in toks.iter().enumerate().take(close_idx).skip(open_idx + 1) {
        match tok.text {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth = (depth - 1).max(0),
            "." if depth == 0 => last_conn_dot = Some(i),
            _ => {}
        }
    }
    let conn_indent = last_conn_dot
        .and_then(|dot| {
            let ls = line_start_of(text, toks[dot].start);
            if toks[dot].start >= ls {
                Some(text[ls..toks[dot].start].to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| " ".repeat(2));
    let eol = eol_style(text);
    if !trailing_comma {
        edits.push(make_edit(
            line_index,
            text,
            toks[last_sig].end,
            toks[last_sig].end,
            ",".to_string(),
        ));
    }
    let close_line_start = line_start_of(text, toks[close_idx].start);
    let mut insert_text = String::new();
    for (i, p) in ports.iter().enumerate() {
        insert_text.push_str(&conn_indent);
        insert_text.push_str(&format!(".{p}({p})"));
        if i + 1 < ports.len() {
            insert_text.push(',');
        }
        insert_text.push_str(eol);
    }
    edits.push(make_edit(
        line_index,
        text,
        close_line_start,
        close_line_start,
        insert_text,
    ));
    true
}

struct MissingPortCtx<'a, 'b> {
    doc: &'a NavDoc,
    module_analysis: &'a crate::parser::ModuleAnalysis,
    defs: &'a [ModuleDefinition],
    toks: &'a [crate::parser::SigToken<'b>],
    trusted: &'a HashMap<String, ModuleSignature>,
    lsp_diags: &'a [Diagnostic],
    line_index: &'a LineIndex,
}

fn missing_port_action(
    info: &MissingPortCtx<'_, '_>,
    inst_name: &str,
    inst_range: (usize, usize),
    missing_ports: &[String],
) -> Option<CodeAction> {
    let doc = info.doc;
    let module_analysis = info.module_analysis;
    let defs = info.defs;
    let toks = info.toks;
    let trusted = info.trusted;
    let lsp_diags = info.lsp_diags;
    let line_index = info.line_index;
    let text = &doc.text;
    let ctx = find_instance_ctx(text, doc.dialect, toks, inst_range.0, inst_range.1)?;
    if ctx.inst_name != inst_name {
        return None;
    }
    let sig = trusted.get(&ctx.type_name)?;
    let def = module_defs_at(defs, ctx.type_start)?;
    // Only aggregate named MissingPorts (all ports must belong to this instance).
    let mut ordered_ports: Vec<crate::parser::PortInfo> = Vec::new();
    for sig_port in &sig.ports {
        if missing_ports.iter().any(|m| m == &sig_port.name) {
            ordered_ports.push(sig_port.clone());
        }
    }
    if ordered_ports.is_empty() {
        return None;
    }
    // Every missing port must be input/output with resolvable constant packed dims.
    let mut new_decls: Vec<(String, String)> = Vec::new(); // (name, packed decl prefix)
    for port in &ordered_ports {
        if !matches!(port.direction, Some(PortDirection::Input) | Some(PortDirection::Output)) {
            return None;
        }
        if !matches!(port.net_type, crate::parser::NetType::Wire | crate::parser::NetType::Logic | crate::parser::NetType::None)
            || port.has_unpacked_dims
        {
            return None;
        }
        let dims = packed_decl_text(port.packed)?;
        if host_decl_conflict(doc, def.module_range.0, &port.name) {
            // Existing parameters/functions/tasks/instances cannot be reused or shadowed.
            if let Some(existing) = module_analysis.signals.iter().find(|s| s.name == port.name) {
                if !existing.is_parameter {
                    // handled below for reuse; function/task/instance always reject.
                }
            }
            let nav_conflict = doc.decls.iter().any(|d| {
                d.module_offset == Some(def.module_range.0)
                    && d.scope_id == 0
                    && d.name == port.name
                    && matches!(
                        d.kind,
                        DeclKind::Function
                            | DeclKind::Task
                            | DeclKind::Parameter
                            | DeclKind::LocalParam
                            | DeclKind::Instance
                            | DeclKind::Module
                    )
            });
            if nav_conflict {
                return None;
            }
        }
        if let Some(host) = module_analysis.signals.iter().find(|s| s.name == port.name) {
            if host.is_parameter || host.is_supply {
                return None;
            }
            if host.has_unpacked_dims
                || !matches!(host.net_type, crate::parser::NetType::Wire | crate::parser::NetType::Logic | crate::parser::NetType::None)
            {
                return None;
            }
            if !packed_dim_matches(host.packed, port.packed) {
                return None;
            }
            match port.direction {
                Some(PortDirection::Input) => {
                    if host.is_port && host.direction != Some(PortDirection::Input) {
                        return None;
                    }
                }
                Some(PortDirection::Output) => {
                    if host.driven || host.has_initializer {
                        return None;
                    }
                    if !matches!(host.net_type, crate::parser::NetType::Wire | crate::parser::NetType::Logic | crate::parser::NetType::None) {
                        return None;
                    }
                    if host.is_port {
                        if host.direction != Some(PortDirection::Output) {
                            return None;
                        }
                        if matches!(host.net_type, crate::parser::NetType::Reg | crate::parser::NetType::Other) {
                            return None;
                        }
                    } else if !matches!(host.net_type, crate::parser::NetType::Wire | crate::parser::NetType::Logic) {
                        return None;
                    }
                }
                _ => return None,
            }
        } else {
            // No existing host declaration: ensure a safe insertion point at
            // the start of the instance's own line inside the module body.
            let type_line_start = line_start_of(text, ctx.type_start);
            if !text[type_line_start..ctx.type_start]
                .chars()
                .all(|c| c == ' ' || c == '\t')
            {
                return None;
            }
            if ctx.type_start < def.body_start || ctx.type_start >= def.module_range.1 {
                return None;
            }
            if doc.scopes.iter().any(|s| s.start <= ctx.type_start && ctx.type_start <= s.end) {
                return None;
            }
            new_decls.push((port.name.clone(), dims));
        }
    }
    let port_names: Vec<String> = ordered_ports.iter().map(|p| p.name.clone()).collect();
    let mut edits: Vec<TextEdit> = Vec::new();
    if !append_named_connections(
        text,
        toks,
        ctx.open_idx,
        ctx.close_idx,
        &port_names,
        &mut edits,
        line_index,
    ) {
        return None;
    }
    if !new_decls.is_empty() {
        let type_line_start = line_start_of(text, ctx.type_start);
        let indent = &text[type_line_start..ctx.type_start];
        let eol = eol_style(text);
        let net = new_decl_net_type(doc.dialect);
        let mut decl_text = String::new();
        for (name, dims) in &new_decls {
            decl_text.push_str(indent);
            decl_text.push_str(net);
            decl_text.push(' ');
            decl_text.push_str(dims);
            decl_text.push_str(name);
            decl_text.push(';');
            decl_text.push_str(eol);
        }
        edits.push(make_edit(
            line_index,
            text,
            type_line_start,
            type_line_start,
            decl_text,
        ));
    }
    let diagnostics = relevant_diagnostics(
        lsp_diags,
        line_index,
        text,
        crate::diagnostics::VLS005,
        inst_range.0,
        inst_range.1,
    );
    Some(CodeAction {
        title: format!("Add missing port connection(s) for '{inst_name}'"),
        kind: Some(CodeActionKind::QUICKFIX),
        diagnostics,
        edit: Some(workspace_edit_for(&doc.key, edits)),
        command: None,
        is_preferred: Some(false),
        disabled: None,
        data: None,
    })
}

fn module_defs_at(defs: &[ModuleDefinition], pos: usize) -> Option<&ModuleDefinition> {
    defs.iter()
        .find(|d| d.module_range.0 <= pos && pos <= d.module_range.1)
}

fn zero_drive_action(
    doc: &NavDoc,
    signal: &crate::parser::SignalInfo,
    lsp_diags: &[Diagnostic],
    line_index: &LineIndex,
) -> Option<CodeAction> {
    if signal.is_port || signal.is_parameter || signal.is_supply || signal.driven || signal.has_initializer || signal.has_unpacked_dims {
        return None;
    }
    match (doc.dialect, signal.net_type) {
        (crate::dialect::Dialect::Verilog, crate::parser::NetType::Wire) => {}
        (crate::dialect::Dialect::SystemVerilog, crate::parser::NetType::Wire)
        | (crate::dialect::Dialect::SystemVerilog, crate::parser::NetType::Logic) => {}
        _ => return None,
    }
    let text = &doc.text;
    let decl_line_start = line_start_of(text, signal.decl_range.0);
    // Find the terminating semicolon on the declaration line/statement.
    let semi_rel = text[signal.decl_range.1.min(text.len())..].find(';')?;
    let semi = signal.decl_range.1 + semi_rel;
    if text[decl_line_start..semi].contains('\n') {
        // Multiline declaration: conservative reject.
        return None;
    }
    let (line_end_with_nl, eol) = line_ending_at(text, decl_line_start);
    let line_end = line_end_with_nl.saturating_sub(eol.len());
    let after_semi = &text[semi + 1..line_end];
    let trimmed = after_semi.trim_start_matches([' ', '\t']);
    if !trimmed.is_empty() && !trimmed.starts_with("//") {
        return None;
    }
    let indent: String = text[decl_line_start..]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let rhs = match doc.dialect {
        crate::dialect::Dialect::Verilog => "1'b0",
        crate::dialect::Dialect::SystemVerilog => "'0",
    };
    let doc_eol = eol_style(text);
    let insert_at = line_end_with_nl;
    let assign = format!("assign {} = {};", signal.name, rhs);
    let new_text = if !eol.is_empty() {
        format!("{indent}{assign}{eol}")
    } else {
        // Declaration is on the last line without a trailing newline:
        // append a line break first, then the assignment (never concatenate).
        format!("{doc_eol}{indent}{assign}")
    };
    let edit = make_edit(line_index, text, insert_at, insert_at, new_text);
    let diagnostics = relevant_diagnostics(
        lsp_diags,
        line_index,
        text,
        crate::diagnostics::VLS003,
        signal.decl_range.0,
        signal.decl_range.1,
    );
    Some(CodeAction {
        title: format!("Add default zero driver for '{}'", signal.name),
        kind: Some(CodeActionKind::QUICKFIX),
        diagnostics,
        edit: Some(workspace_edit_for(&doc.key, vec![edit])),
        command: None,
        is_preferred: Some(false),
        disabled: None,
        data: None,
    })
}

fn remove_unused_action(
    doc: &NavDoc,
    module_offset: usize,
    signal: &crate::parser::SignalInfo,
    lsp_diags: &[Diagnostic],
    line_index: &LineIndex,
) -> Option<CodeAction> {
    if signal.is_port
        || signal.is_parameter
        || signal.is_supply
        || signal.driven
        || signal.read
        || signal.has_initializer
    {
        return None;
    }
    let text = &doc.text;
    let line_start = line_start_of(text, signal.decl_range.0);
    let (line_end_with_nl, eol) = line_ending_at(text, line_start);
    // Never split a multi-line lexical unit (block comment, string literal,
    // directive line) at either deletion boundary.
    let full_tokens = lex(text, doc.dialect);
    if full_tokens.iter().any(|t| {
        (t.start < line_start && t.end > line_start)
            || (t.start < line_end_with_nl && t.end > line_end_with_nl)
    }) {
        return None;
    }
    let line_end = line_end_with_nl.saturating_sub(eol.len());
    let toks = make_sig_tokens(text, doc.dialect);
    let name_tok_idx = toks.iter().position(|t| {
        t.start == signal.decl_range.0 && t.end == signal.decl_range.1
    })?;
    let is_boundary = |s: &str| {
        matches!(
            s,
            ";" | "begin"
                | "end"
                | "generate"
                | "endgenerate"
                | "endcase"
                | "endfunction"
                | "endtask"
                | "module"
                | "endmodule"
        )
    };
    // Locate the complete declaration statement [stmt_start..=stmt_end] in the
    // full token stream: from the declaration prefix start through its `;`.
    let mut stmt_start = name_tok_idx;
    while stmt_start > 0 {
        let prev = stmt_start - 1;
        if is_boundary(toks[prev].text) {
            break;
        }
        stmt_start = prev;
    }
    let mut stmt_end = name_tok_idx;
    while stmt_end < toks.len() && toks[stmt_end].text != ";" {
        if stmt_end > name_tok_idx && is_boundary(toks[stmt_end].text) {
            return None;
        }
        stmt_end += 1;
    }
    if stmt_end >= toks.len() || toks[stmt_end].text != ";" {
        return None;
    }
    let stmt = &toks[stmt_start..=stmt_end];
    // Entire declaration statement must sit on the single target line.
    if stmt.iter().any(|t| t.start < line_start || t.end > line_end) {
        return None;
    }
    // No other statements/declarations may share this line.
    if toks.iter().enumerate().any(|(idx, t)| {
        let overlaps_line = t.start < line_end_with_nl && t.end > line_start;
        overlaps_line && (idx < stmt_start || idx > stmt_end)
    }) {
        return None;
    }
    if stmt.iter().any(|t| t.text == ",") {
        return None;
    }
    let local_name_idx = name_tok_idx - stmt_start;
    // Only declaration prefix tokens before the name; no second declarator.
    if local_name_idx == 0 {
        return None;
    }
    for t in stmt.iter().take(local_name_idx) {
        if matches!(t.text, "," | ";" | "=" | "module" | "endmodule") {
            return None;
        }
    }
    // After the name may only be unpacked dimension groups and the final `;`.
    let mut i = local_name_idx + 1;
    while i < stmt.len() && stmt[i].text == "[" {
        let mut depth = 0i32;
        while i < stmt.len() {
            if stmt[i].text == "[" {
                depth += 1;
            } else if stmt[i].text == "]" {
                depth -= 1;
                if depth == 0 {
                    i += 1;
                    break;
                }
            }
            i += 1;
        }
        if depth != 0 {
            return None;
        }
    }
    if i + 1 != stmt.len() || stmt[i].text != ";" {
        return None;
    }
    // Must be a module-level declaration in this module.
    if !doc.decls.iter().any(|d| {
        d.module_offset == Some(module_offset)
            && d.scope_id == 0
            && d.kind == DeclKind::Signal
            && d.name == signal.name
            && d.name_range == signal.decl_range
    }) {
        return None;
    }
    let edit = make_edit(
        line_index,
        text,
        line_start,
        line_end_with_nl,
        String::new(),
    );
    let diagnostics = relevant_diagnostics(
        lsp_diags,
        line_index,
        text,
        crate::diagnostics::VLS004,
        signal.decl_range.0,
        signal.decl_range.1,
    );
    Some(CodeAction {
        title: format!("Remove unused signal '{}'", signal.name),
        kind: Some(CodeActionKind::QUICKFIX),
        diagnostics,
        edit: Some(workspace_edit_for(&doc.key, vec![edit])),
        command: None,
        is_preferred: Some(false),
        disabled: None,
        data: None,
    })
}

/// Quick-fix / code action entry point.
pub fn code_actions(
    nav: &NavWorkspace,
    file_key: &str,
    trusted: &HashMap<String, ModuleSignature>,
    range_start: usize,
    range_end: usize,
    only: Option<&[CodeActionKind]>,
) -> Vec<CodeAction> {
    if !only_allows_quickfix(only) {
        return Vec::new();
    }
    let Some(doc) = nav.doc(file_key) else {
        return Vec::new();
    };
    let text = &doc.text;
    let line_index = LineIndex::new(text);
    let analysis = analyze_document_with_signatures(text, doc.dialect, trusted);
    let defs = all_doc_defs(doc);
    let toks = make_sig_tokens(text, doc.dialect);
    let lsp_diags = diagnostics_with_workspace(text, doc.dialect, trusted);
    let mut actions: Vec<(usize, usize, CodeAction)> = Vec::new();

    for module in &analysis.modules {
        if module.has_conditional_compilation {
            continue;
        }
        let Some(module_def) = defs.iter().find(|d| d.name == module.name) else {
            continue;
        };
        let module_offset = module_def.module_range.0;

        // VLS005: aggregate named missing ports per instance.
        let mut by_instance: Vec<((usize, usize), String, Vec<String>)> = Vec::new();
        for issue in &module.instantiation_issues {
            if let crate::parser::InstantiationIssue::MissingPort {
                range,
                instance,
                port_name,
                named: true,
            } = issue
            {
                if let Some(entry) = by_instance
                    .iter_mut()
                    .find(|(r, inst, _)| r == range && inst == instance)
                {
                    entry.2.push(port_name.clone());
                } else {
                    by_instance.push((*range, instance.clone(), vec![port_name.clone()]));
                }
            }
        }
        for (range, instance, missing) in by_instance {
            let info = MissingPortCtx {
                doc,
                module_analysis: module,
                defs: &defs,
                toks: &toks,
                trusted,
                lsp_diags: &lsp_diags,
                line_index: &line_index,
            };
            if let Some(action) = missing_port_action(&info, &instance, range, &missing) {
                actions.push((range.0, range.1, action));
            }
        }

        for signal in &module.signals {
            if signal.is_port || signal.is_parameter {
                continue;
            }
            if !signal.driven && !signal.is_supply {
                if let Some(action) = zero_drive_action(doc, signal, &lsp_diags, &line_index) {
                    actions.push((signal.decl_range.0, signal.decl_range.1, action));
                }
            }
            if !signal.read && !signal.driven && !signal.has_initializer {
                if let Some(action) =
                    remove_unused_action(doc, module_offset, signal, &lsp_diags, &line_index)
                {
                    actions.push((signal.decl_range.0, signal.decl_range.1, action));
                }
            }
        }
    }

    let mut out = Vec::new();
    for (ds, de, action) in actions {
        if diagnostic_matches_range(ds, de, range_start, range_end) {
            out.push(action);
        }
    }
    out
}
