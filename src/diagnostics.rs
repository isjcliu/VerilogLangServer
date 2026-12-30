use std::collections::HashMap;

use lsp_types::{
    Diagnostic, DiagnosticSeverity, NumberOrString, Position, Range,
};

use crate::dialect::Dialect;
use crate::lexer::{lex, Token, TokenKind};
use crate::parser::{
    analyze_document_with_signatures, is_conditional_directive, InstantiationIssue, ModuleAnalysis,
    ModuleSignature, PortDirection,
};
use crate::position::LineIndex;

pub const DIAGNOSTIC_SOURCE: &str = "verilog-lang-server";

pub const VLS001: &str = "VLS001";
pub const VLS002: &str = "VLS002";
pub const VLS003: &str = "VLS003";
pub const VLS004: &str = "VLS004";
pub const VLS005: &str = "VLS005";
pub const VLS006: &str = "VLS006";
pub const VLS007: &str = "VLS007";
pub const VLS008: &str = "VLS008";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Module,
    Begin,
    Case,
    Function,
    Task,
    Generate,
    Interface,
    Package,
}

fn classify_open_block(text: &str) -> Option<BlockKind> {
    match text {
        "module" | "macromodule" => Some(BlockKind::Module),
        "begin" => Some(BlockKind::Begin),
        "case" | "casex" | "casez" => Some(BlockKind::Case),
        "function" => Some(BlockKind::Function),
        "task" => Some(BlockKind::Task),
        "generate" => Some(BlockKind::Generate),
        "interface" => Some(BlockKind::Interface),
        "package" => Some(BlockKind::Package),
        _ => None,
    }
}

fn classify_close_block(text: &str) -> Option<BlockKind> {
    match text {
        "endmodule" => Some(BlockKind::Module),
        "end" => Some(BlockKind::Begin),
        "endcase" => Some(BlockKind::Case),
        "endfunction" => Some(BlockKind::Function),
        "endtask" => Some(BlockKind::Task),
        "endgenerate" => Some(BlockKind::Generate),
        "endinterface" => Some(BlockKind::Interface),
        "endpackage" => Some(BlockKind::Package),
        _ => None,
    }
}

struct Draft {
    code: &'static str,
    severity: DiagnosticSeverity,
    message: String,
    start: usize,
    end: usize,
}

fn draft(code: &'static str, severity: DiagnosticSeverity, message: impl Into<String>, start: usize, end: usize) -> Draft {
    Draft {
        code,
        severity,
        message: message.into(),
        start,
        end: end.max(start),
    }
}

fn make_range(line_index: &LineIndex, text: &str, start: usize, end: usize) -> Range {
    Range::new(
        line_index.byte_to_position(text, start),
        line_index.byte_to_position(text, end),
    )
}

fn raw_slice<'a>(text: &'a str, tok: &Token) -> &'a str {
    &text[tok.start..tok.end]
}

/// Compute all static diagnostics for a single document under `dialect`.
///
/// Diagnostics are deterministic and sorted by
/// `(start.line, start.character, code, message)`.
pub fn diagnostics(text: &str, dialect: Dialect) -> Vec<Diagnostic> {
    diagnostics_with_workspace(text, dialect, &HashMap::new())
}

/// Compute diagnostics using workspace-provided trusted module signatures for
/// forward/submodule port checks (local definitions always take precedence).
pub fn diagnostics_with_workspace(
    text: &str,
    dialect: Dialect,
    external_signatures: &HashMap<String, ModuleSignature>,
) -> Vec<Diagnostic> {
    let tokens = lex(text, dialect);
    let line_index = LineIndex::new(text);
    let mut drafts: Vec<Draft> = Vec::new();

    let has_conditional = tokens
        .iter()
        .any(|tok| is_conditional_directive(tok.kind, raw_slice(text, tok)));

    // VLS002: always detected independently of conditional compilation.
    for tok in &tokens {
        match tok.kind {
            TokenKind::BlockComment { closed: false } => {
                drafts.push(draft(
                    VLS002,
                    DiagnosticSeverity::ERROR,
                    "Unclosed block comment",
                    tok.start,
                    tok.end,
                ));
            }
            TokenKind::StringLiteral { closed: false } => {
                drafts.push(draft(
                    VLS002,
                    DiagnosticSeverity::ERROR,
                    "Unclosed string literal",
                    tok.start,
                    tok.end,
                ));
            }
            _ => {}
        }
    }

    // VLS001: document-wide suppression when any conditional directive exists.
    if !has_conditional {
        let mut stack: Vec<BlockKind> = Vec::new();
        let mut stack_ranges: Vec<(usize, usize)> = Vec::new();
        for tok in &tokens {
            if tok.kind != TokenKind::Keyword {
                continue;
            }
            let word = raw_slice(text, tok);
            if let Some(kind) = classify_open_block(word) {
                stack.push(kind);
                stack_ranges.push((tok.start, tok.end));
            } else if let Some(kind) = classify_close_block(word) {
                if let Some(top) = stack.last().copied() {
                    if top == kind {
                        stack.pop();
                        stack_ranges.pop();
                    } else if let Some(pos) = stack.iter().rposition(|k| *k == kind) {
                        drafts.push(draft(
                            VLS001,
                            DiagnosticSeverity::ERROR,
                            format!("Unexpected '{}' does not match the currently open block", word),
                            tok.start,
                            tok.end,
                        ));
                        stack.truncate(pos);
                        stack_ranges.truncate(pos);
                    } else {
                        drafts.push(draft(
                            VLS001,
                            DiagnosticSeverity::ERROR,
                            format!("Unexpected closing block '{}'", word),
                            tok.start,
                            tok.end,
                        ));
                    }
                } else {
                    drafts.push(draft(
                        VLS001,
                        DiagnosticSeverity::ERROR,
                        format!("Unexpected closing block '{}'", word),
                        tok.start,
                        tok.end,
                    ));
                }
            }
        }
        for (_, (start, end)) in stack.into_iter().zip(stack_ranges) {
            let word = &text[start..end];
            drafts.push(draft(
                VLS001,
                DiagnosticSeverity::ERROR,
                format!("Unclosed block starting with '{}'", word),
                start,
                end,
            ));
        }
    }

    // VLS003-VLS006 come from the two-pass parser analysis.
    let analysis = analyze_document_with_signatures(text, dialect, external_signatures);
    for module in &analysis.modules {
        if module.has_conditional_compilation {
            continue;
        }
        collect_signal_diagnostics(module, &mut drafts);
        collect_instantiation_diagnostics(module, &mut drafts);
        collect_undeclared_diagnostics(module, &mut drafts);
    }

    let mut result: Vec<Diagnostic> = drafts
        .into_iter()
        .map(|d| Diagnostic {
            range: make_range(&line_index, text, d.start, d.end),
            severity: Some(d.severity),
            code: Some(NumberOrString::String(d.code.to_string())),
            code_description: None,
            source: Some(DIAGNOSTIC_SOURCE.to_string()),
            message: d.message,
            related_information: None,
            tags: None,
            data: None,
        })
        .collect();

    result.sort_by(|a, b| {
        let key_a = (
            a.range.start.line,
            a.range.start.character,
            a.code.as_ref().and_then(|c| match c {
                NumberOrString::String(s) => Some(s.as_str()),
                _ => None,
            }),
            a.message.as_str(),
        );
        let key_b = (
            b.range.start.line,
            b.range.start.character,
            b.code.as_ref().and_then(|c| match c {
                NumberOrString::String(s) => Some(s.as_str()),
                _ => None,
            }),
            b.message.as_str(),
        );
        key_a.cmp(&key_b)
    });
    result
}

fn collect_signal_diagnostics(module: &ModuleAnalysis, drafts: &mut Vec<Draft>) {
    for signal in &module.signals {
        if signal.is_parameter {
            continue;
        }
        let port_unknown_bidir =
            signal.is_port && matches!(signal.direction, None | Some(PortDirection::Inout) | Some(PortDirection::Ref));
        let skip_undriven = matches!(signal.direction, Some(PortDirection::Input)) || port_unknown_bidir;
        let skip_unused = matches!(signal.direction, Some(PortDirection::Output)) || port_unknown_bidir;
        if !skip_undriven && !signal.driven && !signal.is_supply {
            drafts.push(draft(
                VLS003,
                DiagnosticSeverity::WARNING,
                format!("Signal '{}' is not driven", signal.name),
                signal.decl_range.0,
                signal.decl_range.1,
            ));
        }
        if !skip_unused && !signal.read {
            drafts.push(draft(
                VLS004,
                DiagnosticSeverity::WARNING,
                format!("Signal '{}' is never read", signal.name),
                signal.decl_range.0,
                signal.decl_range.1,
            ));
        }
    }
}

fn collect_instantiation_diagnostics(module: &ModuleAnalysis, drafts: &mut Vec<Draft>) {
    for issue in &module.instantiation_issues {
        match issue {
            InstantiationIssue::UnconnectedExplicit {
                range,
                instance,
                port_name,
            } => {
                let port = port_name.as_deref().unwrap_or("<unknown>");
                drafts.push(draft(
                    VLS005,
                    DiagnosticSeverity::WARNING,
                    format!("Instance '{instance}': port '{port}' is explicitly unconnected"),
                    range.0,
                    range.1,
                ));
            }
            InstantiationIssue::UnconnectedSlot {
                range,
                instance,
                port_name,
                index,
            } => {
                let message = match port_name {
                    Some(port) => format!(
                        "Instance '{instance}': positional slot {index} for port '{port}' is empty"
                    ),
                    None => format!("Instance '{instance}': positional slot {index} is empty"),
                };
                drafts.push(draft(
                    VLS005,
                    DiagnosticSeverity::WARNING,
                    message,
                    range.0,
                    range.1,
                ));
            }
            InstantiationIssue::MissingPort {
                range,
                instance,
                port_name,
                ..
            } => {
                drafts.push(draft(
                    VLS005,
                    DiagnosticSeverity::WARNING,
                    format!("Instance '{instance}': port '{port_name}' is not connected"),
                    range.0,
                    range.1,
                ));
            }
            InstantiationIssue::ExcessSlot {
                range,
                instance,
                port_count,
                index,
            } => {
                drafts.push(draft(
                    VLS006,
                    DiagnosticSeverity::WARNING,
                    format!(
                        "Instance '{instance}': too many positional connections (expected {port_count}, first excess at position {index})"
                    ),
                    range.0,
                    range.1,
                ));
            }
            InstantiationIssue::UnknownPort {
                range,
                instance,
                module_name,
                port_name,
            } => {
                drafts.push(draft(
                    VLS007,
                    DiagnosticSeverity::ERROR,
                    format!(
                        "Instance '{instance}': port '{port_name}' does not exist on module '{module_name}'"
                    ),
                    range.0,
                    range.1,
                ));
            }
        }
    }
}

fn collect_undeclared_diagnostics(module: &ModuleAnalysis, drafts: &mut Vec<Draft>) {
    for u in &module.undeclared_refs {
        drafts.push(draft(
            VLS008,
            DiagnosticSeverity::ERROR,
            format!("Undeclared signal or port '{}'", u.name),
            u.range.0,
            u.range.1,
        ));
    }
}

/// Convenience for tests/tools: return the exact `Position` of a byte offset.
pub fn position_of(text: &str, offset: usize) -> Position {
    LineIndex::new(text).byte_to_position(text, offset)
}
