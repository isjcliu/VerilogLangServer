use lsp_types::TextEdit;

use crate::config::FormatConfig;
use crate::dialect::Dialect;
use crate::lexer::{lex, Token, TokenKind};
use crate::position::LineIndex;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockAction {
    Open(BlockKind),
    Close(BlockKind),
}

fn classify_block_keyword(word: &str) -> Option<BlockAction> {
    match word {
        "module" => Some(BlockAction::Open(BlockKind::Module)),
        "endmodule" => Some(BlockAction::Close(BlockKind::Module)),
        "begin" => Some(BlockAction::Open(BlockKind::Begin)),
        "end" => Some(BlockAction::Close(BlockKind::Begin)),
        "case" | "casex" | "casez" => Some(BlockAction::Open(BlockKind::Case)),
        "endcase" => Some(BlockAction::Close(BlockKind::Case)),
        "function" => Some(BlockAction::Open(BlockKind::Function)),
        "endfunction" => Some(BlockAction::Close(BlockKind::Function)),
        "task" => Some(BlockAction::Open(BlockKind::Task)),
        "endtask" => Some(BlockAction::Close(BlockKind::Task)),
        "generate" => Some(BlockAction::Open(BlockKind::Generate)),
        "endgenerate" => Some(BlockAction::Close(BlockKind::Generate)),
        "interface" => Some(BlockAction::Open(BlockKind::Interface)),
        "endinterface" => Some(BlockAction::Close(BlockKind::Interface)),
        "package" => Some(BlockAction::Open(BlockKind::Package)),
        "endpackage" => Some(BlockAction::Close(BlockKind::Package)),
        _ => None,
    }
}

fn is_conditional_directive(slice: &str) -> bool {
    let rest = slice.strip_prefix('`').unwrap_or(slice);
    let name_end = rest
        .bytes()
        .position(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
        .unwrap_or(rest.len());
    let name = &rest[..name_end];
    matches!(name, "ifdef" | "ifndef" | "elsif" | "else" | "endif")
}

struct PhysicalLine {
    start: usize,
    content_end: usize,
    end: usize,
}

fn split_physical_lines(text: &str) -> Vec<PhysicalLine> {
    if text.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut lines = Vec::new();
    let mut i = 0usize;

    while i < len {
        let start = i;
        while i < len && bytes[i] != b'\n' && !(bytes[i] == b'\r' && i + 1 < len && bytes[i + 1] == b'\n') {
            i += 1;
        }
        let content_end = i;
        if i < len {
            if bytes[i] == b'\r' && i + 1 < len && bytes[i + 1] == b'\n' {
                i += 2;
            } else if bytes[i] == b'\n' {
                i += 1;
            }
        }
        lines.push(PhysicalLine {
            start,
            content_end,
            end: i,
        });
    }

    lines
}

/// Tri-state outcome of a formatting attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatStatus {
    /// Formatting produced different text.
    Formatted,
    /// Formatting succeeded but the text already matches.
    Unchanged,
    /// Safety pass aborted; the original text must be kept untouched.
    Aborted,
}

/// Detailed formatting outcome for API/GUI preview consumers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatResult {
    pub status: FormatStatus,
    /// Resulting text: new text when `formatted`, original text otherwise.
    pub formatted: String,
    /// `true` only when `status == Formatted`.
    pub changed: bool,
    /// `true` only when `status == Aborted`.
    pub aborted: bool,
}

impl FormatResult {
    fn unchanged(text: &str) -> Self {
        Self {
            status: FormatStatus::Unchanged,
            formatted: text.to_string(),
            changed: false,
            aborted: false,
        }
    }

    fn aborted(text: &str) -> Self {
        Self {
            status: FormatStatus::Aborted,
            formatted: text.to_string(),
            changed: false,
            aborted: true,
        }
    }

    fn formatted(text: String) -> Self {
        Self {
            status: FormatStatus::Formatted,
            formatted: text,
            changed: true,
            aborted: false,
        }
    }

    /// Stable lowercase status string used by the preview JSON API.
    pub fn status_str(&self) -> &'static str {
        match self.status {
            FormatStatus::Formatted => "formatted",
            FormatStatus::Unchanged => "unchanged",
            FormatStatus::Aborted => "aborted",
        }
    }
}

/// Format `text` and return an explicit tri-state result.
///
/// `formatted` (`changed=true, aborted=false`) when indentation changed,
/// `unchanged` (`changed=false, aborted=false`) when the text is already
/// formatted (including empty input), and `aborted`
/// (`changed=false, aborted=true`) when safety checks reject the document.
/// In the latter two cases `formatted` equals the original `text`.
pub fn format_text_detailed(text: &str, dialect: Dialect, config: FormatConfig) -> FormatResult {
    if text.is_empty() {
        return FormatResult::unchanged(text);
    }

    let tokens = lex(text, dialect);

    // Global safety pass: abort on unclosed comments/strings or conditional compilation directives.
    for tok in &tokens {
        match tok.kind {
            TokenKind::BlockComment { closed: false }
            | TokenKind::StringLiteral { closed: false } => return FormatResult::aborted(text),
            TokenKind::DirectiveLine | TokenKind::MacroName => {
                if is_conditional_directive(tok.slice(text)) {
                    return FormatResult::aborted(text);
                }
            }
            _ => {}
        }
    }

    let lines = split_physical_lines(text);
    let mut preserve = vec![false; lines.len()];
    let mut line_tokens: Vec<Vec<&Token>> = vec![Vec::new(); lines.len()];

    // Map tokens to physical lines and mark protected lines.
    let mut line_idx = 0usize;
    for tok in &tokens {
        if tok.kind == TokenKind::Newline {
            continue;
        }
        // Advance line_idx to the line containing tok.start
        while line_idx + 1 < lines.len() && lines[line_idx].end <= tok.start {
            line_idx += 1;
        }
        let start_line = line_idx;

        // Find last line touched by this token (tok.end is exclusive)
        let mut end_line = start_line;
        while end_line + 1 < lines.len() && lines[end_line + 1].start < tok.end {
            end_line += 1;
        }

        match tok.kind {
            TokenKind::DirectiveLine => {
                // Protect the directive line and all its backslash continuation lines.
                for p in &mut preserve[start_line..=end_line] {
                    *p = true;
                }
            }
            TokenKind::BlockComment { .. } | TokenKind::StringLiteral { .. } => {
                // Any continuation line that starts inside a multiline comment or string is preserved.
                if end_line > start_line {
                    for p in &mut preserve[(start_line + 1)..=end_line] {
                        *p = true;
                    }
                }
                line_tokens[start_line].push(tok);
            }
            _ => {
                line_tokens[start_line].push(tok);
            }
        }
    }

    let mut stack: Vec<BlockKind> = Vec::new();
    let mut output = String::with_capacity(text.len() + 64);

    for (idx, line) in lines.iter().enumerate() {
        let content = &text[line.start..line.content_end];
        let ending = &text[line.content_end..line.end];

        // Empty or whitespace-only line -> preserve verbatim
        let first_non_ws = content
            .bytes()
            .position(|b| b != b' ' && b != b'\t');
        let Some(first_non_ws) = first_non_ws else {
            output.push_str(content);
            output.push_str(ending);
            continue;
        };

        // Check if this line is a comment-only line
        let toks = &line_tokens[idx];
        let has_code_token = toks.iter().any(|t| {
            !matches!(
                t.kind,
                TokenKind::Whitespace
                    | TokenKind::Newline
                    | TokenKind::LineComment
                    | TokenKind::BlockComment { .. }
            )
        });

        if !has_code_token {
            // Comment-only line (or directive/continuation line) -> preserve verbatim
            output.push_str(content);
            output.push_str(ending);
            continue;
        }

        let depth_before = stack.len();
        let mut leading_closers = 0usize;
        let mut seen_non_closer = false;

        for tok in toks {
            if matches!(
                tok.kind,
                TokenKind::Whitespace
                    | TokenKind::Newline
                    | TokenKind::LineComment
                    | TokenKind::BlockComment { .. }
            ) {
                continue;
            }

            let action = if tok.kind == TokenKind::Keyword {
                classify_block_keyword(tok.slice(text))
            } else {
                None
            };

            match action {
                Some(BlockAction::Close(kind)) => {
                    if !seen_non_closer {
                        leading_closers += 1;
                    }
                    if stack.pop() != Some(kind) {
                        // Unbalanced or mismatched block -> abort entire document
                        return FormatResult::aborted(text);
                    }
                }
                Some(BlockAction::Open(kind)) => {
                    seen_non_closer = true;
                    stack.push(kind);
                }
                None => {
                    seen_non_closer = true;
                }
            }
        }

        if preserve[idx] {
            output.push_str(content);
            output.push_str(ending);
            continue;
        }

        let Some(line_depth) = depth_before.checked_sub(leading_closers) else {
            // More closing keywords than open blocks -> abort entire document
            return FormatResult::aborted(text);
        };
        if config.use_tabs {
            for _ in 0..line_depth {
                output.push('\t');
            }
        } else {
            let spaces = line_depth * config.indent_width as usize;
            for _ in 0..spaces {
                output.push(' ');
            }
        }
        output.push_str(&content[first_non_ws..]);
        output.push_str(ending);
    }

    // Any unclosed block at EOF -> abort entire document
    if !stack.is_empty() {
        return FormatResult::aborted(text);
    }

    if output == text {
        FormatResult::unchanged(text)
    } else {
        FormatResult::formatted(output)
    }
}

/// Format `text` by adjusting only leading horizontal indentation of eligible code lines.
///
/// Returns `Some(formatted)` if formatting succeeded and changed the text,
/// or `None` if no changes are needed or if formatting was aborted due to
/// unbalanced blocks, conditional compilation directives, or unclosed comments/strings.
/// Use [`format_text_detailed`] to distinguish `unchanged` from `aborted`.
pub fn format_text(text: &str, dialect: Dialect, config: FormatConfig) -> Option<String> {
    let result = format_text_detailed(text, dialect, config);
    if result.changed {
        Some(result.formatted)
    } else {
        None
    }
}

/// Produce LSP formatting edits: empty vector if no change (or aborted), or a single full-document TextEdit.
pub fn format_document(text: &str, dialect: Dialect, config: FormatConfig) -> Vec<TextEdit> {
    let Some(new_text) = format_text(text, dialect, config) else {
        return Vec::new();
    };
    let line_index = LineIndex::new(text);
    vec![TextEdit {
        range: line_index.full_range(text),
        new_text,
    }]
}
