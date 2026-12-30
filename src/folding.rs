use lsp_types::{FoldingRange, FoldingRangeKind};

use crate::dialect::Dialect;
use crate::lexer::{lex, TokenKind};
use crate::position::LineIndex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FoldBlockKind {
    Module,
    Begin,
    Case,
    Function,
    Task,
    Generate,
    Interface,
    Package,
    Class,
    Fork,
}

fn classify_open(word: &str, prev_word: Option<&str>) -> Option<FoldBlockKind> {
    match word {
        "module" | "macromodule" => Some(FoldBlockKind::Module),
        "begin" => Some(FoldBlockKind::Begin),
        "case" | "casex" | "casez" => Some(FoldBlockKind::Case),
        "function" => Some(FoldBlockKind::Function),
        "task" => Some(FoldBlockKind::Task),
        "generate" => Some(FoldBlockKind::Generate),
        "interface" => {
            if prev_word == Some("virtual") {
                None
            } else {
                Some(FoldBlockKind::Interface)
            }
        }
        "package" => Some(FoldBlockKind::Package),
        "class" => {
            if prev_word == Some("typedef") {
                None
            } else {
                Some(FoldBlockKind::Class)
            }
        }
        "fork" => {
            if matches!(prev_word, Some("disable" | "wait")) {
                None
            } else {
                Some(FoldBlockKind::Fork)
            }
        }
        _ => None,
    }
}

fn classify_close(word: &str) -> Option<FoldBlockKind> {
    match word {
        "endmodule" => Some(FoldBlockKind::Module),
        "end" => Some(FoldBlockKind::Begin),
        "endcase" => Some(FoldBlockKind::Case),
        "endfunction" => Some(FoldBlockKind::Function),
        "endtask" => Some(FoldBlockKind::Task),
        "endgenerate" => Some(FoldBlockKind::Generate),
        "endinterface" => Some(FoldBlockKind::Interface),
        "endpackage" => Some(FoldBlockKind::Package),
        "endclass" => Some(FoldBlockKind::Class),
        "join" | "join_any" | "join_none" => Some(FoldBlockKind::Fork),
        _ => None,
    }
}

/// Compute LSP folding ranges for Verilog/SystemVerilog source text.
///
/// Covers:
/// - Block constructs (`module`, `begin`, `case`, `function`, `task`,
///   `generate`, `interface`, `package`, `class`, `fork`/`join`)
/// - Multi-line block comments (`/* ... */`)
/// - Consecutive single-line comment runs (`// ...`, 2+ lines)
/// - Multi-line parenthesized lists (module port headers, parameter lists,
///   module instantiations)
pub fn folding_ranges(text: &str, dialect: Dialect) -> Vec<FoldingRange> {
    if text.is_empty() {
        return Vec::new();
    }

    let tokens = lex(text, dialect);
    let line_index = LineIndex::new(text);
    let mut ranges: Vec<FoldingRange> = Vec::new();

    // 1. Block keywords & multi-line parentheses & block comments
    let mut block_stack: Vec<(FoldBlockKind, u32)> = Vec::new();
    let mut paren_stack: Vec<u32> = Vec::new();
    let mut prev_sig_word: Option<&str> = None;

    // Track lines that contain only a single-line comment (`// ...`) for
    // consecutive comment run folding.
    let mut line_comment_only: Vec<u32> = Vec::new();
    let mut code_lines: std::collections::HashSet<u32> = std::collections::HashSet::new();

    for tok in &tokens {
        match tok.kind {
            TokenKind::Whitespace | TokenKind::Newline => continue,
            TokenKind::BlockComment { closed: true } => {
                let start_line = line_index.byte_to_position(text, tok.start).line;
                let end_byte = tok.end.saturating_sub(1).max(tok.start);
                let end_line = line_index.byte_to_position(text, end_byte).line;
                if end_line > start_line {
                    ranges.push(FoldingRange {
                        start_line,
                        start_character: None,
                        end_line,
                        end_character: None,
                        kind: Some(FoldingRangeKind::Comment),
                        collapsed_text: None,
                    });
                }
                continue;
            }
            TokenKind::BlockComment { closed: false } => continue,
            TokenKind::LineComment => {
                let line = line_index.byte_to_position(text, tok.start).line;
                line_comment_only.push(line);
                continue;
            }
            _ => {}
        }

        let start_line = line_index.byte_to_position(text, tok.start).line;
        code_lines.insert(start_line);

        let slice = tok.slice(text);
        if tok.kind == TokenKind::Keyword {
            if let Some(kind) = classify_open(slice, prev_sig_word) {
                block_stack.push((kind, start_line));
            } else if let Some(kind) = classify_close(slice) {
                if let Some(pos) = block_stack.iter().rposition(|(k, _)| *k == kind) {
                    let (_, open_line) = block_stack[pos];
                    block_stack.truncate(pos);
                    if start_line > open_line {
                        ranges.push(FoldingRange {
                            start_line: open_line,
                            start_character: None,
                            end_line: start_line,
                            end_character: None,
                            kind: Some(FoldingRangeKind::Region),
                            collapsed_text: None,
                        });
                    }
                }
            }
        } else if slice == "(" {
            paren_stack.push(start_line);
        } else if slice == ")" {
            if let Some(open_line) = paren_stack.pop() {
                if start_line > open_line {
                    ranges.push(FoldingRange {
                        start_line: open_line,
                        start_character: None,
                        end_line: start_line,
                        end_character: None,
                        kind: Some(FoldingRangeKind::Region),
                        collapsed_text: None,
                    });
                }
            }
        }

        prev_sig_word = Some(slice);
    }

    // 2. Consecutive comment-only `//` lines (2+ lines).
    let pure_comment_lines: Vec<u32> = line_comment_only
        .into_iter()
        .filter(|l| !code_lines.contains(l))
        .collect();
    let mut i = 0usize;
    while i < pure_comment_lines.len() {
        let start = pure_comment_lines[i];
        let mut end = start;
        while i + 1 < pure_comment_lines.len() && pure_comment_lines[i + 1] == end + 1 {
            i += 1;
            end = pure_comment_lines[i];
        }
        if end > start {
            ranges.push(FoldingRange {
                start_line: start,
                start_character: None,
                end_line: end,
                end_character: None,
                kind: Some(FoldingRangeKind::Comment),
                collapsed_text: None,
            });
        }
        i += 1;
    }

    ranges.sort_by_key(|r| (r.start_line, r.end_line));
    ranges.dedup_by_key(|r| (r.start_line, r.end_line));
    ranges
}
