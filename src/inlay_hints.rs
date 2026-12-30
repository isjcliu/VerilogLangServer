use std::collections::HashMap;

use lsp_types::{InlayHint, InlayHintKind, InlayHintLabel, InlayHintTooltip, Position, Range};

use crate::dialect::Dialect;
use crate::lexer::TokenKind;
use crate::parser::{make_sig_tokens, module_signatures, ModuleSignature, PortDirection, SigToken};
use crate::position::LineIndex;

fn direction_label(dir: PortDirection) -> &'static str {
    match dir {
        PortDirection::Input => "input",
        PortDirection::Output => "output",
        PortDirection::Inout => "inout",
        PortDirection::Ref => "ref",
    }
}

fn direction_short(dir: PortDirection) -> &'static str {
    match dir {
        PortDirection::Input => "in",
        PortDirection::Output => "out",
        PortDirection::Inout => "inout",
        PortDirection::Ref => "ref",
    }
}

fn pos_in_range(pos: Position, range: Range) -> bool {
    if range.start == range.end {
        return false;
    }
    let ge_start = pos.line > range.start.line
        || (pos.line == range.start.line && pos.character >= range.start.character);
    let lt_end = pos.line < range.end.line
        || (pos.line == range.end.line && pos.character < range.end.character);
    ge_start && lt_end
}

fn is_name(tok: &SigToken<'_>) -> bool {
    matches!(tok.kind, TokenKind::Identifier | TokenKind::EscapedIdentifier)
}

fn skip_directives(toks: &[SigToken<'_>], mut idx: usize, end: usize) -> usize {
    while idx < end && toks[idx].kind == TokenKind::DirectiveLine {
        idx += 1;
    }
    idx
}

fn trim_directives(toks: &[SigToken<'_>], start: usize, end: usize) -> (usize, usize) {
    let mut s = skip_directives(toks, start, end);
    let mut e = end;
    while e > s && toks[e - 1].kind == TokenKind::DirectiveLine {
        e -= 1;
    }
    if s > e {
        s = e;
    }
    (s, e)
}

fn find_matching(toks: &[SigToken<'_>], open_idx: usize, open: &str, close: &str) -> Option<usize> {
    let mut depth = 0i32;
    for (i, tok) in toks.iter().enumerate().skip(open_idx) {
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

/// Compute port-direction inlay hints for module instantiations within `range`.
///
/// - For named connections (`.port(expr)` / `.port`), shows `input` / `output` /
///   `inout` / `ref` right before `.port` when the submodule signature is known.
/// - For positional connections (`expr1, expr2`), shows `<dir> <port>:` (or
///   `<port>:`) before each argument.
pub fn inlay_hints(
    text: &str,
    dialect: Dialect,
    range: Range,
    external_signatures: &HashMap<String, ModuleSignature>,
) -> Vec<InlayHint> {
    if text.is_empty() {
        return Vec::new();
    }

    let mut sigs = external_signatures.clone();
    for (name, sig) in module_signatures(text, dialect) {
        sigs.insert(name, sig);
    }
    if sigs.is_empty() {
        return Vec::new();
    }

    let toks = make_sig_tokens(text, dialect);
    let n = toks.len();
    let line_index = LineIndex::new(text);
    let mut hints = Vec::new();

    let mut i = 0usize;
    while i < n {
        // Match `<module_name> [#(...)] <inst_name> [[...]] ( ... )`
        if !is_name(&toks[i]) {
            i += 1;
            continue;
        }
        let Some(sig) = sigs.get(toks[i].text) else {
            i += 1;
            continue;
        };
        // Avoid matching the module declaration itself (`module sub (...)`).
        if i > 0 && matches!(toks[i - 1].text, "module" | "macromodule") {
            i += 1;
            continue;
        }

        let mut j = skip_directives(&toks, i + 1, n);
        if j < n && toks[j].text == "#" {
            j = skip_directives(&toks, j + 1, n);
            if j < n && toks[j].text == "(" {
                let Some(close) = find_matching(&toks, j, "(", ")") else {
                    i += 1;
                    continue;
                };
                j = skip_directives(&toks, close + 1, n);
            } else if j < n {
                j = skip_directives(&toks, j + 1, n);
            }
        }

        // Loop over comma-separated instances of this module type.
        let mut matched_any = false;
        loop {
            j = skip_directives(&toks, j, n);
            if j >= n || !is_name(&toks[j]) {
                break;
            }
            j = skip_directives(&toks, j + 1, n);
            while j < n && toks[j].text == "[" {
                let Some(close) = find_matching(&toks, j, "[", "]") else {
                    break;
                };
                j = skip_directives(&toks, close + 1, n);
            }
            j = skip_directives(&toks, j, n);
            if j >= n || toks[j].text != "(" {
                break;
            }
            let Some(close_paren) = find_matching(&toks, j, "(", ")") else {
                break;
            };
            matched_any = true;
            emit_instantiation_hints(
                text,
                &toks,
                j + 1,
                close_paren,
                sig,
                &line_index,
                range,
                &mut hints,
            );
            j = skip_directives(&toks, close_paren + 1, n);
            if j < n && toks[j].text == "," {
                j = skip_directives(&toks, j + 1, n);
            } else {
                break;
            }
        }

        if matched_any {
            i = j;
        } else {
            i += 1;
        }
    }

    hints
}

#[allow(clippy::too_many_arguments)]
fn emit_instantiation_hints(
    text: &str,
    toks: &[SigToken<'_>],
    start: usize,
    end: usize,
    sig: &ModuleSignature,
    line_index: &LineIndex,
    range: Range,
    hints: &mut Vec<InlayHint>,
) {
    if start >= end {
        return;
    }

    // Split top-level comma-separated segments inside `( ... )`.
    let mut segments: Vec<(usize, usize)> = Vec::new();
    let mut seg_start = start;
    let mut paren_d = 0i32;
    let mut brack_d = 0i32;
    let mut brace_d = 0i32;
    for (k, tok) in toks.iter().enumerate().take(end).skip(start) {
        match tok.text {
            "(" => paren_d += 1,
            ")" => paren_d -= 1,
            "[" => brack_d += 1,
            "]" => brack_d -= 1,
            "{" => brace_d += 1,
            "}" => brace_d -= 1,
            "," if paren_d == 0 && brack_d == 0 && brace_d == 0 => {
                segments.push((seg_start, k));
                seg_start = k + 1;
            }
            _ => {}
        }
    }
    segments.push((seg_start, end));
    let segments: Vec<(usize, usize)> = segments
        .into_iter()
        .map(|(s, e)| trim_directives(toks, s, e))
        .collect();

    let is_named = segments
        .iter()
        .any(|&(s, e)| s < e && toks[s].text == ".");

    if is_named {
        for (s, e) in segments {
            let (s, e) = trim_directives(toks, s, e);
            if s >= e || toks[s].text != "." {
                continue;
            }
            let port_pos = skip_directives(toks, s + 1, e);
            if port_pos >= e || toks[port_pos].text == "*" {
                continue;
            }
            let port_tok = &toks[port_pos];
            if !is_name(port_tok) {
                continue;
            }
            let Some(port) = sig.ports.iter().find(|p| p.name == port_tok.text) else {
                continue;
            };
            let Some(dir) = port.direction else {
                continue;
            };
            let position = line_index.byte_to_position(text, toks[s].start);
            if !pos_in_range(position, range) {
                continue;
            }
            hints.push(InlayHint {
                position,
                label: InlayHintLabel::String(direction_label(dir).to_string()),
                kind: Some(InlayHintKind::PARAMETER),
                text_edits: None,
                tooltip: Some(InlayHintTooltip::String(format!(
                    "{} port '{}' of module '{}'",
                    direction_label(dir),
                    port.name,
                    sig.name
                ))),
                padding_left: None,
                padding_right: Some(true),
                data: None,
            });
        }
    } else {
        for (idx, (s, e)) in segments.into_iter().enumerate() {
            let (s, e) = trim_directives(toks, s, e);
            if s >= e || idx >= sig.ports.len() {
                continue;
            }
            let port = &sig.ports[idx];
            let position = line_index.byte_to_position(text, toks[s].start);
            if !pos_in_range(position, range) {
                continue;
            }
            let label = match port.direction {
                Some(dir) => format!("{} {}:", direction_short(dir), port.name),
                None => format!("{}:", port.name),
            };
            let tooltip = match port.direction {
                Some(dir) => format!(
                    "{} port '{}' of module '{}'",
                    direction_label(dir),
                    port.name,
                    sig.name
                ),
                None => format!("port '{}' of module '{}'", port.name, sig.name),
            };
            hints.push(InlayHint {
                position,
                label: InlayHintLabel::String(label),
                kind: Some(InlayHintKind::PARAMETER),
                text_edits: None,
                tooltip: Some(InlayHintTooltip::String(tooltip)),
                padding_left: None,
                padding_right: Some(true),
                data: None,
            });
        }
    }
}
