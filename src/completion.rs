use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionTextEdit, Position, Range, TextEdit,
};

use crate::dialect::Dialect;
use crate::keywords::keywords_for;
use crate::lexer::{lex, Token, TokenKind};
use crate::position::LineIndex;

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
