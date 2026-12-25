use crate::dialect::Dialect;
use crate::keywords::is_keyword;

/// Token categories produced by the lossless Verilog/SystemVerilog lexer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    /// Reserved keyword in the active dialect.
    Keyword,
    /// Regular identifier (`[A-Za-z_][A-Za-z0-9_$]*`) that is not a keyword.
    Identifier,
    /// Escaped identifier (`\...` terminated by whitespace or EOF).
    EscapedIdentifier,
    /// System task/function identifier (`$...`).
    SystemIdentifier,
    /// Compiler directive line (starting with `` ` `` as first non-whitespace on a line,
    /// including any backslash line continuations).
    DirectiveLine,
    /// Backtick macro/directive name occurring mid-line (`` `name ``).
    MacroName,
    /// Single-line comment (`//...` excluding line ending).
    LineComment,
    /// Block comment (`/* ... */`, or unclosed `/* ... EOF`).
    BlockComment { closed: bool },
    /// String literal (`"..."`, supporting `\"`, `\\`, and `\<newline>`).
    StringLiteral { closed: bool },
    /// Horizontal whitespace (` ` and `\t`).
    Whitespace,
    /// Line ending (`\r\n` or `\n`).
    Newline,
    /// Any other single character / punctuation / numeric fragment.
    Other,
}

/// A lossless token slice into the original source text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub start: usize,
    pub end: usize,
}

impl Token {
    pub fn slice<'a>(&self, source: &'a str) -> &'a str {
        &source[self.start..self.end]
    }
}

/// Scan `source` into a lossless sequence of tokens for the given `dialect`.
/// Concatenating all token slices reproduces `source` byte-for-byte.
pub fn lex(source: &str, dialect: Dialect) -> Vec<Token> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let mut at_line_start = true;

    while i < len {
        let b = bytes[i];

        // Newlines: \r\n or \n
        if b == b'\r' && i + 1 < len && bytes[i + 1] == b'\n' {
            tokens.push(Token {
                kind: TokenKind::Newline,
                start: i,
                end: i + 2,
            });
            i += 2;
            at_line_start = true;
            continue;
        }
        if b == b'\n' {
            tokens.push(Token {
                kind: TokenKind::Newline,
                start: i,
                end: i + 1,
            });
            i += 1;
            at_line_start = true;
            continue;
        }

        // Horizontal whitespace
        if b == b' ' || b == b'\t' {
            let start = i;
            while i < len && (bytes[i] == b' ' || bytes[i] == b'\t') {
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::Whitespace,
                start,
                end: i,
            });
            // Preserve `at_line_start` across leading horizontal whitespace
            continue;
        }

        // Compiler directive line (backtick as first non-whitespace on a line)
        if b == b'`' && at_line_start {
            let start = i;
            i = scan_directive_line(bytes, i);
            tokens.push(Token {
                kind: TokenKind::DirectiveLine,
                start,
                end: i,
            });
            at_line_start = false;
            continue;
        }

        // Backtick macro/directive name mid-line
        if b == b'`' {
            let start = i;
            i += 1;
            if i < len && is_ident_start(bytes[i]) {
                i += 1;
                while i < len && is_ident_continue(bytes[i]) {
                    i += 1;
                }
            }
            tokens.push(Token {
                kind: TokenKind::MacroName,
                start,
                end: i,
            });
            at_line_start = false;
            continue;
        }

        at_line_start = false;

        // Line comment //
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            let start = i;
            i += 2;
            while i < len && bytes[i] != b'\n' && !(bytes[i] == b'\r' && i + 1 < len && bytes[i + 1] == b'\n') {
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::LineComment,
                start,
                end: i,
            });
            continue;
        }

        // Block comment /* ... */
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start = i;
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
            tokens.push(Token {
                kind: TokenKind::BlockComment { closed },
                start,
                end: i,
            });
            continue;
        }

        // String literal "..."
        if b == b'"' {
            let start = i;
            i += 1;
            let mut closed = false;
            while i < len {
                if bytes[i] == b'\\' {
                    if i + 1 < len {
                        if bytes[i + 1] == b'\r' && i + 2 < len && bytes[i + 2] == b'\n' {
                            i += 3;
                        } else {
                            i += 2;
                        }
                        continue;
                    } else {
                        i += 1;
                        break;
                    }
                }
                if bytes[i] == b'"' {
                    i += 1;
                    closed = true;
                    break;
                }
                if bytes[i] == b'\n' || (bytes[i] == b'\r' && i + 1 < len && bytes[i + 1] == b'\n') {
                    // Unescaped newline terminates unclosed string literal
                    break;
                }
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::StringLiteral { closed },
                start,
                end: i,
            });
            continue;
        }

        // Escaped identifier: \ followed by non-whitespace printable ASCII until whitespace/EOF
        if b == b'\\' {
            let start = i;
            i += 1;
            while i < len && !matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::EscapedIdentifier,
                start,
                end: i,
            });
            continue;
        }

        // System identifier: $display, $finish, etc.
        if b == b'$' {
            let start = i;
            i += 1;
            if i < len && is_ident_continue(bytes[i]) {
                while i < len && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                tokens.push(Token {
                    kind: TokenKind::SystemIdentifier,
                    start,
                    end: i,
                });
            } else {
                tokens.push(Token {
                    kind: TokenKind::Other,
                    start,
                    end: i,
                });
            }
            continue;
        }

        // Regular identifier or keyword
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = &source[start..i];
            let kind = if is_keyword(dialect, word) {
                TokenKind::Keyword
            } else {
                TokenKind::Identifier
            };
            tokens.push(Token { kind, start, end: i });
            continue;
        }

        // Any other UTF-8 character (handles multi-byte UTF-8 safely)
        let start = i;
        let ch_len = source[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        i += ch_len;
        tokens.push(Token {
            kind: TokenKind::Other,
            start,
            end: i,
        });
    }

    tokens
}

/// Scan a compiler directive line starting at `` ` ``, including any `\<newline>` continuations.
/// Stops immediately before the final line ending (`\r\n` or `\n`) or EOF.
fn scan_directive_line(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    loop {
        while i < len && bytes[i] != b'\n' && !(bytes[i] == b'\r' && i + 1 < len && bytes[i + 1] == b'\n') {
            i += 1;
        }
        // Check if this line ends with a backslash continuation (possibly followed by trailing spaces/tabs?
        // In IEEE 1364/1800, backslash must immediately precede the newline).
        let is_continued = i > 0 && bytes[i - 1] == b'\\';
        if is_continued && i < len {
            if bytes[i] == b'\r' && i + 1 < len && bytes[i + 1] == b'\n' {
                i += 2;
            } else if bytes[i] == b'\n' {
                i += 1;
            }
            continue;
        }
        break;
    }
    i
}

#[inline]
fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}
