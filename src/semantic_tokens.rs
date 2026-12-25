use lsp_types::{SemanticToken, SemanticTokenType, SemanticTokens, SemanticTokensLegend};

use crate::dialect::Dialect;
use crate::lexer::{lex, TokenKind};
use crate::position::{utf16_len, LineIndex};

pub const TOKEN_TYPE_KEYWORD: u32 = 0;

/// Semantic tokens legend advertised during LSP initialization.
pub fn legend() -> SemanticTokensLegend {
    SemanticTokensLegend {
        token_types: vec![SemanticTokenType::KEYWORD],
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
