use std::collections::{HashMap, HashSet};

use crate::dialect::Dialect;
use crate::lexer::{lex, Token, TokenKind};

/// Port direction keyword recognized in ANSI headers and non-ANSI declarations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PortDirection {
    Input,
    Output,
    Inout,
    Ref,
}

impl PortDirection {
    pub fn word(self) -> &'static str {
        match self {
            PortDirection::Input => "input",
            PortDirection::Output => "output",
            PortDirection::Inout => "inout",
            PortDirection::Ref => "ref",
        }
    }

    pub fn is_bidirectional(self) -> bool {
        matches!(self, PortDirection::Inout | PortDirection::Ref)
    }
}

fn direction_word(text: &str) -> Option<PortDirection> {
    match text {
        "input" => Some(PortDirection::Input),
        "output" => Some(PortDirection::Output),
        "inout" => Some(PortDirection::Inout),
        "ref" => Some(PortDirection::Ref),
        _ => None,
    }
}

/// Synthesizable constant packed dimensions of a port/signal declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackedDims {
    Scalar,
    ConstRange { hi: i64, lo: i64 },
    Unknown,
}

/// Declared net/data type category for a port or signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetType {
    None,
    Wire,
    Reg,
    Logic,
    Other,
}

/// One module port discovered in Pass 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortInfo {
    pub name: String,
    pub direction: Option<PortDirection>,
    /// Byte range of the first declaration identifier token.
    pub range: (usize, usize),
    pub packed: PackedDims,
    pub net_type: NetType,
    /// True if the port name is followed by unpacked `[...]` array dimensions.
    pub has_unpacked_dims: bool,
}

/// Trusted module signature used for forward instantiation checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleSignature {
    pub name: String,
    pub ports: Vec<PortInfo>,
}

/// Final per-module symbol reported by Pass 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalInfo {
    pub name: String,
    pub decl_range: (usize, usize),
    pub is_port: bool,
    pub direction: Option<PortDirection>,
    pub is_parameter: bool,
    pub is_supply: bool,
    pub driven: bool,
    pub read: bool,
    pub packed: PackedDims,
    pub net_type: NetType,
    pub has_initializer: bool,
    /// True if the signal declarator has trailing unpacked `[...]` dimensions.
    pub has_unpacked_dims: bool,
}

/// Instantiation connectivity issue discovered in Pass 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstantiationIssue {
    UnconnectedExplicit {
        range: (usize, usize),
        instance: String,
        port_name: Option<String>,
    },
    UnconnectedSlot {
        range: (usize, usize),
        instance: String,
        port_name: Option<String>,
        index: usize,
    },
    MissingPort {
        range: (usize, usize),
        instance: String,
        port_name: String,
        /// `true` for named connections (`.p`) and `false` for positional slots.
        named: bool,
    },
    ExcessSlot {
        range: (usize, usize),
        instance: String,
        port_count: usize,
        index: usize,
    },
}

/// Pass 2 analysis result for one module.
#[derive(Debug, Clone)]
pub struct ModuleAnalysis {
    pub name: String,
    pub has_conditional_compilation: bool,
    pub signals: Vec<SignalInfo>,
    pub instantiation_issues: Vec<InstantiationIssue>,
    /// Names of modules instantiated anywhere in this module.
    pub instantiated_modules: HashSet<String>,
}

/// Module header/signature declaration metadata used by workspace indexing
/// and navigation (includes both ordinary and conditional modules).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDefinition {
    pub name: String,
    /// Byte range of the declared module name token.
    pub name_range: (usize, usize),
    /// Byte range from `module`/`macromodule` through `endmodule` (or EOF).
    pub module_range: (usize, usize),
    /// Byte offset where the module body starts (after the header `;`).
    pub body_start: usize,
    pub ports: Vec<PortInfo>,
    pub has_conditional: bool,
}

/// Full-document parsed/analyzed model.
#[derive(Debug, Clone)]
pub struct DocumentAnalysis {
    pub modules: Vec<ModuleAnalysis>,
    pub trusted_signatures: HashMap<String, ModuleSignature>,
    pub has_conditional_directives: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SigToken<'a> {
    pub kind: TokenKind,
    pub start: usize,
    pub end: usize,
    pub text: &'a str,
}

/// True for standard IEEE 1364/1800 compiler directives (as opposed to a
/// line-start macro invocation whose first token happens to be classified as
/// `TokenKind::DirectiveLine` by the raw lexer).
pub(crate) fn is_standard_compiler_directive(word: &str) -> bool {
    matches!(
        word,
        "define"
            | "undef"
            | "undefineall"
            | "ifdef"
            | "ifndef"
            | "elsif"
            | "else"
            | "endif"
            | "include"
            | "timescale"
            | "default_nettype"
            | "celldefine"
            | "endcelldefine"
            | "pragma"
            | "line"
            | "resetall"
            | "unconnected_drive"
            | "nounconnected_drive"
            | "begin_keywords"
            | "end_keywords"
            | "protect"
            | "endprotect"
            | "__FILE__"
            | "__LINE__"
            | "default_decay_time"
            | "default_trireg_strength"
            | "delay_mode_distributed"
            | "delay_mode_path"
            | "delay_mode_unit"
            | "delay_mode_zero"
            | "accelerate"
            | "noaccelerate"
            | "autoexpand_vectornets"
            | "expand_vectornets"
            | "noexpand_vectornets"
            | "remove_gatenames"
            | "noremove_gatenames"
            | "remove_netnames"
            | "noremove_netnames"
    )
}

fn expand_non_directive_line(source: &str, tok: Token, dialect: Dialect) -> Vec<Token> {
    let line = &source[tok.start..tok.end];
    // Prefix one sentinel byte so the raw lexer treats the line as mid-line
    // content (MacroName + punctuation/identifiers/strings/comments) instead
    // of another line-start DirectiveLine.
    let mut prefixed = String::with_capacity(line.len() + 1);
    prefixed.push('x');
    prefixed.push_str(line);
    let sub = lex(&prefixed, dialect);
    let mut out = Vec::new();
    for (idx, t) in sub.into_iter().enumerate() {
        if idx == 0 {
            continue;
        }
        if t.start < 1 {
            continue;
        }
        let abs_start = tok.start + (t.start - 1);
        let abs_end = tok.start + (t.end - 1);
        if abs_start >= tok.start && abs_end <= tok.end && abs_start < abs_end {
            out.push(Token {
                kind: t.kind,
                start: abs_start,
                end: abs_end,
            });
        }
    }
    out
}

pub(crate) fn make_sig_tokens(source: &str, dialect: Dialect) -> Vec<SigToken<'_>> {
    let raw = lex(source, dialect);
    // Reclassify non-compiler line-start macro invocations so they tokenize
    // identically to inline macro calls (`ID(a)`, `FOO + a`, etc.).
    let mut normalized: Vec<Token> = Vec::with_capacity(raw.len());
    for tok in raw {
        if tok.kind == TokenKind::DirectiveLine {
            let line = &source[tok.start..tok.end];
            if let Some(word) = directive_word(line) {
                if !is_standard_compiler_directive(word) {
                    normalized.extend(expand_non_directive_line(source, tok, dialect));
                    continue;
                }
            }
        }
        normalized.push(tok);
    }
    let raw = normalized;
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < raw.len() {
        let tok = raw[i];
        let is_skipped = matches!(
            tok.kind,
            TokenKind::Whitespace
                | TokenKind::Newline
                | TokenKind::LineComment
                | TokenKind::BlockComment { .. }
        );
        if is_skipped {
            i += 1;
            continue;
        }
        // Byte-level numeric literal preprocessing. The lexer deliberately
        // keeps its lossless R1 tokenization (`1'b0` -> `1`, `'`, `b0`;
        // `1_000` -> `1`, `_000`; `1.5e3` -> ..., `e3`), so the parser scans
        // the original source bytes for a complete Verilog number and merges
        // all raw tokens covered by that byte range into one non-identifier
        // token. This prevents digits, underscores, base letters, or exponent
        // fragments inside numeric literals from being mistaken for signals.
        if tok.kind == TokenKind::Other && tok.end == tok.start + 1 {
            let first = bytes[tok.start];
            if first == b'\'' || first.is_ascii_digit() {
                if let Some(num_end) = scan_verilog_number_end(bytes, tok.start) {
                    if num_end > tok.start {
                        let mut j = i;
                        while j < raw.len() && raw[j].end <= num_end {
                            j += 1;
                        }
                        // Only merge when the scanned literal ends exactly on
                        // a raw-token boundary (never split an adjacent token
                        // or swallow part of a malformed identifier).
                        if j > i && raw[j - 1].end == num_end {
                            out.push(SigToken {
                                kind: TokenKind::Other,
                                start: tok.start,
                                end: num_end,
                                text: &source[tok.start..num_end],
                            });
                            i = j;
                            continue;
                        }
                    }
                }
            }
        }
        out.push(SigToken {
            kind: tok.kind,
            start: tok.start,
            end: tok.end,
            text: &source[tok.start..tok.end],
        });
        i += 1;
    }
    out
}

/// IEEE 1800-2017 §5.3 whitespace characters: space, tab, LF, CR, VT, FF.
fn is_verilog_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// Identifier-continuation characters `[A-Za-z0-9_$]`.
fn is_identifier_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// Scan a complete Verilog/SystemVerilog number literal starting at byte
/// `start` and return its exclusive end byte offset.
///
/// Supported forms (IEEE 1800-2017 §5.7.1–5.7.2):
/// - unsized unbased literals: `'0`, `'1`, `'x`, `'X`, `'z`, `'Z` not followed
///   by an identifier character (`[A-Za-z0-9_$]`);
/// - based literals with optional width `[0-9][0-9_]*`, optional §5.3
///   whitespace (including `\x0c` and newlines), `'`, optional `s`/`S`, base
///   `b`/`o`/`d`/`h` (either case), optional whitespace, then a non-underscore
///   leading value digit followed by digits/underscores valid for that base;
/// - decimal integers with non-leading underscores, optional real fraction
///   `.digits`, and optional exponent `[eE][+-]?[0-9][0-9_]*` (on integers or
///   reals, e.g. `1_000e3`, `1.2_5e+2`, `236.123_763_e-12`);
/// - an integer width directly followed (or separated by legal whitespace)
///   by a based literal (`1_024'h0`, `8'h\x0cFF`).
///
/// Casts (`my_type'(a)`) and assignment patterns (`'{...}`) are rejected at
/// the `'` because no base/sign follows it. Every successful scan ends on a
/// legal lexical boundary: if the next byte is an identifier character the
/// whole scan fails instead of consuming a prefix of that identifier.
pub(crate) fn scan_verilog_number_end(bytes: &[u8], start: usize) -> Option<usize> {
    let first = *bytes.get(start)?;
    if first == b'\'' {
        scan_quote_number_end(bytes, start)
    } else if first.is_ascii_digit() {
        scan_decimal_or_real_end(bytes, start)
    } else {
        None
    }
}

/// Scan a literal beginning with `'` (unbased or based).
fn scan_quote_number_end(bytes: &[u8], quote: usize) -> Option<usize> {
    // Unsized unbased literal '0/'1/'x/'z, not followed by identifier chars.
    if let Some(&v) = bytes.get(quote + 1) {
        if matches!(v, b'0' | b'1' | b'x' | b'X' | b'z' | b'Z') {
            let end = quote + 2;
            if end < bytes.len() && is_identifier_char(bytes[end]) {
                return None;
            }
            return Some(end);
        }
    }
    scan_based_number_end(bytes, quote)
}

/// Scan a based literal `'<s?><base><ws?><value>` starting at `quote`.
fn scan_based_number_end(bytes: &[u8], quote: usize) -> Option<usize> {
    let len = bytes.len();
    let mut pos = quote + 1;
    if pos >= len {
        return None;
    }
    if matches!(bytes[pos], b's' | b'S') {
        pos += 1;
    }
    let base = *bytes.get(pos)?;
    if !matches!(
        base,
        b'b' | b'B' | b'o' | b'O' | b'd' | b'D' | b'h' | b'H'
    ) {
        return None;
    }
    pos += 1;
    while pos < len && is_verilog_whitespace(bytes[pos]) {
        pos += 1;
    }
    let first_value = *bytes.get(pos)?;
    match base.to_ascii_lowercase() {
        b'b' => {
            if !matches!(first_value, b'0' | b'1' | b'x' | b'X' | b'z' | b'Z' | b'?') {
                return None;
            }
            pos += 1;
            while pos < len
                && matches!(
                    bytes[pos],
                    b'0' | b'1' | b'x' | b'X' | b'z' | b'Z' | b'?' | b'_'
                )
            {
                pos += 1;
            }
        }
        b'o' => {
            if !matches!(
                first_value,
                b'0'..=b'7' | b'x' | b'X' | b'z' | b'Z' | b'?'
            ) {
                return None;
            }
            pos += 1;
            while pos < len
                && matches!(
                    bytes[pos],
                    b'0'..=b'7' | b'x' | b'X' | b'z' | b'Z' | b'?' | b'_'
                )
            {
                pos += 1;
            }
        }
        b'd' => {
            if first_value.is_ascii_digit() {
                pos += 1;
                while pos < len
                    && (bytes[pos].is_ascii_digit() || bytes[pos] == b'_')
                {
                    pos += 1;
                }
            } else if matches!(first_value, b'x' | b'X' | b'z' | b'Z' | b'?') {
                pos += 1;
                while pos < len && bytes[pos] == b'_' {
                    pos += 1;
                }
            } else {
                return None;
            }
        }
        b'h' => {
            if !(first_value.is_ascii_hexdigit()
                || matches!(first_value, b'x' | b'X' | b'z' | b'Z' | b'?'))
            {
                return None;
            }
            pos += 1;
            while pos < len
                && (bytes[pos].is_ascii_hexdigit()
                    || matches!(bytes[pos], b'x' | b'X' | b'z' | b'Z' | b'?' | b'_'))
            {
                pos += 1;
            }
        }
        _ => return None,
    }
    if pos < len && is_identifier_char(bytes[pos]) {
        return None;
    }
    Some(pos)
}

/// Scan a decimal integer / real / scientific number starting with a digit.
fn scan_decimal_or_real_end(bytes: &[u8], start: usize) -> Option<usize> {
    let len = bytes.len();
    if start >= len || !bytes[start].is_ascii_digit() {
        return None;
    }
    let mut pos = start + 1;
    while pos < len && (bytes[pos].is_ascii_digit() || bytes[pos] == b'_') {
        pos += 1;
    }
    let integer_end = pos;
    let mut is_real = false;

    // Optional real fraction: `.` followed by a non-empty digit/underscore body
    // whose first character is a decimal digit.
    if pos + 1 < len && bytes[pos] == b'.' && bytes[pos + 1].is_ascii_digit() {
        is_real = true;
        pos += 2;
        while pos < len && (bytes[pos].is_ascii_digit() || bytes[pos] == b'_') {
            pos += 1;
        }
    }

    // Optional exponent on either an integer or a real mantissa.
    if pos < len && matches!(bytes[pos], b'e' | b'E') {
        let mut p = pos + 1;
        if p < len && matches!(bytes[p], b'+' | b'-') {
            p += 1;
        }
        if p < len && bytes[p].is_ascii_digit() {
            p += 1;
            while p < len && (bytes[p].is_ascii_digit() || bytes[p] == b'_') {
                p += 1;
            }
            pos = p;
            is_real = true;
        }
    }

    // A sized based literal uses an integer width (no fraction/exponent),
    // optionally separated from `'` by legal whitespace/newlines.
    if !is_real {
        let mut q = integer_end;
        while q < len && is_verilog_whitespace(bytes[q]) {
            q += 1;
        }
        if q < len && bytes[q] == b'\'' {
            if let Some(based_end) = scan_based_number_end(bytes, q) {
                return Some(based_end);
            }
        }
    }

    if pos < len && is_identifier_char(bytes[pos]) {
        return None;
    }
    Some(pos)
}

fn directive_word(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('`')?;
    let end = rest
        .bytes()
        .position(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
        .unwrap_or(rest.len());
    let name = &rest[..end];
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

fn is_conditional_word(word: &str) -> bool {
    matches!(word, "ifdef" | "ifndef" | "elsif" | "else" | "endif")
}

/// Shared with diagnostics: classify conditional-compilation tokens exactly
/// like the formatter safety pass (directive lines and inline macro names).
pub(crate) fn is_conditional_directive(kind: TokenKind, text: &str) -> bool {
    matches!(kind, TokenKind::DirectiveLine | TokenKind::MacroName)
        && directive_word(text)
            .map(is_conditional_word)
            .unwrap_or(false)
}

fn is_module_keyword(text: &str) -> bool {
    matches!(text, "module" | "macromodule")
}

fn is_name(tok: &SigToken<'_>) -> bool {
    matches!(tok.kind, TokenKind::Identifier | TokenKind::EscapedIdentifier)
}

fn is_type_or_qualifier_word(text: &str) -> bool {
    matches!(
        text,
        "wire"
            | "reg"
            | "logic"
            | "bit"
            | "integer"
            | "int"
            | "shortint"
            | "longint"
            | "byte"
            | "time"
            | "real"
            | "realtime"
            | "shortreal"
            | "string"
            | "chandle"
            | "event"
            | "tri"
            | "tri0"
            | "tri1"
            | "triand"
            | "trior"
            | "trireg"
            | "wand"
            | "wor"
            | "supply0"
            | "supply1"
            | "uwire"
            | "var"
            | "signed"
            | "unsigned"
            | "const"
            | "static"
            | "automatic"
            | "input"
            | "output"
            | "inout"
            | "ref"
            | "type"
            | "struct"
            | "union"
            | "enum"
            | "packed"
            | "interface"
            | "modport"
            | "genvar"
            | "parameter"
            | "localparam"
    )
}

fn is_decl_prefix_word(text: &str) -> bool {
    is_type_or_qualifier_word(text)
}

/// True if `toks[idx]` looks like a user-defined type token followed (after
/// optional packed dims) by a declarator name.
fn custom_type_followed_by_name(toks: &[SigToken<'_>], idx: usize, end: usize) -> bool {
    if idx >= end || !is_name(&toks[idx]) || is_decl_prefix_word(toks[idx].text) {
        return false;
    }
    let mut j = idx + 1;
    while j < end && toks[j].text == "[" {
        match find_matching_bounded(toks, j, "[", "]", end) {
            Some(c) => j = c + 1,
            None => return false,
        }
    }
    if j >= end || !is_name(&toks[j]) || is_decl_prefix_word(toks[j].text) {
        return false;
    }
    if j + 1 >= end {
        return true;
    }
    matches!(
        toks.get(j + 1).map(|t| t.text),
        Some(";" | "," | "=" | "[")
    )
}

fn is_decl_start_keyword(text: &str) -> bool {
    is_decl_prefix_word(text)
}

/// Declaration boundary keywords used to stop malformed/missing-semicolon
/// recovery without swallowing a following item or module.
fn is_declaration_boundary(text: &str) -> bool {
    matches!(
        text,
        "endmodule"
            | "module"
            | "macromodule"
            | "end"
            | "endcase"
            | "endfunction"
            | "endtask"
            | "endgenerate"
            | "endinterface"
            | "endpackage"
            | "else"
            | "assign"
            | "always"
            | "always_ff"
            | "always_comb"
            | "always_latch"
            | "initial"
            | "final"
            | "wire"
            | "reg"
            | "logic"
            | "bit"
            | "integer"
            | "int"
            | "tri"
            | "wand"
            | "wor"
            | "supply0"
            | "supply1"
            | "input"
            | "output"
            | "inout"
            | "ref"
            | "parameter"
            | "localparam"
            | "genvar"
            | "function"
            | "task"
            | "begin"
            | "for"
            | "while"
            | "case"
            | "casex"
            | "casez"
    )
}

fn find_matching_bounded(
    toks: &[SigToken<'_>],
    open_idx: usize,
    open: &str,
    close: &str,
    limit: usize,
) -> Option<usize> {
    if open_idx >= limit || toks[open_idx].text != open {
        return None;
    }
    let mut depth = 0i32;
    let mut i = open_idx;
    while i < limit {
        let t = toks[i].text;
        if t == open {
            depth += 1;
        } else if t == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

#[derive(Debug, Clone)]
struct Segment {
    start: usize,
    end: usize,
    before_comma: Option<usize>,
    after_comma: Option<usize>,
}

fn split_top_level_segments(
    toks: &[SigToken<'_>],
    start: usize,
    end: usize,
) -> Vec<Segment> {
    let mut segments = Vec::new();
    if start >= end {
        return segments;
    }
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut brace = 0i32;
    let mut seg_start = start;
    let mut before_comma = None;
    for (i, tok) in toks.iter().enumerate().take(end).skip(start) {
        let t = tok.text;
        match t {
            "(" => paren += 1,
            ")" => paren = (paren - 1).max(0),
            "[" => bracket += 1,
            "]" => bracket = (bracket - 1).max(0),
            "{" => brace += 1,
            "}" => brace = (brace - 1).max(0),
            "," if paren == 0 && bracket == 0 && brace == 0 => {
                segments.push(Segment {
                    start: seg_start,
                    end: i,
                    before_comma,
                    after_comma: Some(i),
                });
                before_comma = Some(i);
                seg_start = i + 1;
            }
            _ => {}
        }
    }
    segments.push(Segment {
        start: seg_start,
        end,
        before_comma,
        after_comma: None,
    });
    segments
}

fn split_top_level_semicolons(
    toks: &[SigToken<'_>],
    start: usize,
    end: usize,
) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if start >= end {
        return out;
    }
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut brace = 0i32;
    let mut seg_start = start;
    for (i, tok) in toks.iter().enumerate().take(end).skip(start) {
        let t = tok.text;
        match t {
            "(" => paren += 1,
            ")" => paren = (paren - 1).max(0),
            "[" => bracket += 1,
            "]" => bracket = (bracket - 1).max(0),
            "{" => brace += 1,
            "}" => brace = (brace - 1).max(0),
            ";" if paren == 0 && bracket == 0 && brace == 0 => {
                out.push((seg_start, i));
                seg_start = i + 1;
            }
            _ => {}
        }
    }
    out.push((seg_start, end));
    out
}

/// Candidate inferred identifier for one ANSI/non-ANSI port segment.
fn segment_candidate_name(toks: &[SigToken<'_>], start: usize, end: usize) -> Option<usize> {
    let mut i = start;
    let mut candidate = None;
    while i < end {
        let t = toks[i];
        if t.text == "=" {
            break;
        }
        if t.text == "[" || t.text == "(" || t.text == "{" {
            let (open, close) = match t.text {
                "[" => ("[", "]"),
                "(" => ("(", ")"),
                _ => ("{", "}"),
            };
            if let Some(c) = find_matching_bounded(toks, i, open, close, end) {
                i = c + 1;
                continue;
            }
            break;
        }
        if is_name(&t) && !is_decl_prefix_word(t.text) {
            candidate = Some(i);
        }
        i += 1;
    }
    candidate
}

fn net_type_word(text: &str) -> Option<NetType> {
    match text {
        "wire" | "tri" | "tri0" | "tri1" | "wand" | "wor" | "triand" | "trior"
        | "trireg" | "uwire" | "supply0" | "supply1" => Some(NetType::Wire),
        "reg" => Some(NetType::Reg),
        "logic" => Some(NetType::Logic),
        "bit" | "byte" | "shortint" | "int" | "longint" | "integer" | "time" | "real"
        | "realtime" | "shortreal" | "string" | "chandle" | "event" => Some(NetType::Other),
        _ => None,
    }
}

fn parse_const_int(text: &str) -> Option<i64> {
    if text.is_empty() {
        return None;
    }
    let mut cleaned = String::new();
    for (i, ch) in text.chars().enumerate() {
        if ch == '_' {
            if i == 0 {
                return None;
            }
            continue;
        }
        if !ch.is_ascii_digit() {
            return None;
        }
        cleaned.push(ch);
    }
    cleaned.parse::<i64>().ok()
}

fn parse_bracket_dims(toks: &[SigToken<'_>], open_idx: usize, close_idx: usize) -> PackedDims {
    if close_idx <= open_idx + 1 {
        return PackedDims::Unknown;
    }
    let inner = &toks[open_idx + 1..close_idx];
    if inner.len() == 3 && inner[1].text == ":" {
        if let (Some(hi), Some(lo)) =
            (parse_const_int(inner[0].text), parse_const_int(inner[2].text))
        {
            return PackedDims::ConstRange { hi, lo };
        }
    }
    PackedDims::Unknown
}

fn parse_port_list(toks: &[SigToken<'_>], start: usize, end: usize) -> Vec<PortInfo> {
    let segments = split_top_level_segments(toks, start, end);
    if segments.is_empty() {
        return Vec::new();
    }
    let is_ansi = segments.iter().any(|seg| {
        seg.start < seg.end
            && seg.start < toks.len()
            && direction_word(toks[seg.start].text).is_some()
    });
    let mut ports = Vec::new();
    if is_ansi {
        let mut current_dir: Option<PortDirection> = None;
        let mut current_net = NetType::None;
        let mut current_packed = PackedDims::Scalar;
        for seg in segments {
            if seg.start >= seg.end {
                continue;
            }
            let name_idx = match segment_candidate_name(toks, seg.start, seg.end) {
                Some(idx) => idx,
                None => continue,
            };
            let (decls, _, _, meta) = parse_declaration(toks, seg.start, seg.end);
            let seg_unpacked = decls
                .iter()
                .find(|d| d.name_idx == name_idx)
                .map(|d| d.unpacked)
                .unwrap_or(false);
            let has_prefix = name_idx > seg.start;
            if has_prefix {
                if meta.direction.is_some() {
                    current_dir = meta.direction;
                }
                current_net = meta.net_type;
                current_packed = meta.packed;
            }
            let name = toks[name_idx].text.to_string();
            if !ports.iter().any(|p: &PortInfo| p.name == name) {
                ports.push(PortInfo {
                    name,
                    direction: current_dir,
                    range: (toks[name_idx].start, toks[name_idx].end),
                    packed: current_packed,
                    net_type: current_net,
                    has_unpacked_dims: seg_unpacked,
                });
            }
        }
    } else {
        for seg in segments {
            if seg.start >= seg.end {
                continue;
            }
            if let Some(idx) = segment_candidate_name(toks, seg.start, seg.end) {
                let name = toks[idx].text.to_string();
                if !ports.iter().any(|p: &PortInfo| p.name == name) {
                    ports.push(PortInfo {
                        name,
                        direction: None,
                        range: (toks[idx].start, toks[idx].end),
                        packed: PackedDims::Scalar,
                        net_type: NetType::None,
                        has_unpacked_dims: false,
                    });
                }
            }
        }
    }
    ports
}

#[derive(Debug, Clone, Copy)]
struct DeclMeta {
    direction: Option<PortDirection>,
    is_supply: bool,
    is_parameter: bool,
    packed: PackedDims,
    net_type: NetType,
    has_unpacked_dims: bool,
}

impl Default for DeclMeta {
    fn default() -> Self {
        Self {
            direction: None,
            is_supply: false,
            is_parameter: false,
            packed: PackedDims::Scalar,
            net_type: NetType::None,
            has_unpacked_dims: false,
        }
    }
}

#[derive(Debug, Clone)]
struct Declarator {
    name_idx: usize,
    init_range: Option<(usize, usize)>,
    unpacked: bool,
}

/// Scan an expression until a top-level delimiter/boundary. Does not consume
/// the delimiter. Delimiters are matched by token text, plus declaration/module
/// boundary keywords when `stop_on_boundary` is set.
fn scan_expr_raw(
    toks: &[SigToken<'_>],
    start: usize,
    end: usize,
    stop_tokens: &[&str],
    stop_on_boundary: bool,
) -> (usize, bool) {
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut brace = 0i32;
    let mut i = start;
    while i < end {
        let t = toks[i].text;
        if paren == 0 && bracket == 0 && brace == 0 {
            if stop_tokens.contains(&t) {
                return (i, true);
            }
            if stop_on_boundary && is_declaration_boundary(t) && i > start {
                return (i, false);
            }
            if t == ")" || t == "]" || t == "}" {
                return (i, false);
            }
        }
        match t {
            "(" => paren += 1,
            ")" => paren = (paren - 1).max(0),
            "[" => bracket += 1,
            "]" => bracket = (bracket - 1).max(0),
            "{" => brace += 1,
            "}" => brace = (brace - 1).max(0),
            _ => {}
        }
        i += 1;
    }
    (i, false)
}

/// Parse a declaration starting at keywords/type prefix or at the first
/// declarator when a custom type token has already been skipped.
fn parse_declaration(
    toks: &[SigToken<'_>],
    start: usize,
    end: usize,
) -> (Vec<Declarator>, usize, bool, DeclMeta) {
    parse_declaration_with_net(toks, start, end, NetType::None)
}

fn parse_declaration_with_net(
    toks: &[SigToken<'_>],
    start: usize,
    end: usize,
    initial_net_type: NetType,
) -> (Vec<Declarator>, usize, bool, DeclMeta) {
    let mut meta = DeclMeta {
        net_type: initial_net_type,
        ..DeclMeta::default()
    };
    let mut i = start;
    loop {
        if i >= end {
            return (Vec::new(), i, false, meta);
        }
        let t = toks[i];
        let txt = t.text;
        if let Some(dir) = direction_word(txt) {
            meta.direction = Some(dir);
            i += 1;
            continue;
        }
        if txt == "parameter" || txt == "localparam" || txt == "genvar" {
            meta.is_parameter = true;
            i += 1;
            continue;
        }
        if txt == "supply0" || txt == "supply1" {
            meta.is_supply = true;
            if meta.net_type == NetType::None {
                meta.net_type = NetType::Wire;
            }
            i += 1;
            continue;
        }
        if let Some(nt) = net_type_word(txt) {
            // Any implicit-width/non-1-bit data type (int, integer, real, ...)
            // must downgrade an earlier net kind (e.g. `wire integer p`) to
            // Other; never let the preceding `wire` mask it.
            meta.net_type = match (meta.net_type, nt) {
                (_, NetType::Other) | (NetType::Other, _) => NetType::Other,
                (NetType::None, other) => other,
                (current, _) => current,
            };
            i += 1;
            continue;
        }
        if is_decl_prefix_word(txt) {
            i += 1;
            continue;
        }
        if is_name(&t) && custom_type_followed_by_name(toks, i, end) {
            // User-defined type carries an implicit width that cannot be
            // assumed to be scalar 1-bit, even after `wire`/`var`.
            meta.net_type = NetType::Other;
            i += 1;
            continue;
        }
        if txt == "[" {
            if let Some(c) = find_matching_bounded(toks, i, "[", "]", end) {
                let dim = parse_bracket_dims(toks, i, c);
                meta.packed = if meta.packed == PackedDims::Scalar {
                    dim
                } else {
                    PackedDims::Unknown
                };
                i = c + 1;
                continue;
            }
            return (Vec::new(), end, false, meta);
        }
        if txt == "(" {
            if let Some(c) = find_matching_bounded(toks, i, "(", ")", end) {
                i = c + 1;
                continue;
            }
            return (Vec::new(), end, false, meta);
        }
        if txt == ";" {
            return (Vec::new(), i + 1, true, meta);
        }
        break;
    }

    let mut decls = Vec::new();
    loop {
        if i >= end {
            break;
        }
        let t = toks[i];
        let txt = t.text;
        if is_name(&t) && !is_decl_prefix_word(txt) {
            let name_idx = i;
            i += 1;
            let mut unpacked = false;
            while i < end && toks[i].text == "[" {
                unpacked = true;
                if let Some(c) = find_matching_bounded(toks, i, "[", "]", end) {
                    i = c + 1;
                } else {
                    i = end;
                    break;
                }
            }
            let mut init_range = None;
            if i < end && toks[i].text == "=" {
                i += 1;
                let init_start = i;
                let (next, _) = scan_expr_raw(toks, i, end, &[",", ";"], true);
                i = next;
                init_range = Some((init_start, i));
            }
            decls.push(Declarator {
                name_idx,
                init_range,
                unpacked,
            });
            if i < end && toks[i].text == "," {
                i += 1;
                continue;
            }
            if i < end && toks[i].text == ";" {
                i += 1;
                return (decls, i, true, meta);
            }
            return (decls, i, false, meta);
        } else if txt == ";" {
            return (decls, i + 1, true, meta);
        } else if is_declaration_boundary(txt) {
            return (decls, i, false, meta);
        } else {
            i += 1;
        }
    }
    (decls, i, false, meta)
}

fn skip_to_keyword_after(
    toks: &[SigToken<'_>],
    from: usize,
    end: usize,
    keyword: &str,
) -> usize {
    let mut i = from;
    while i < end {
        if toks[i].text == keyword {
            return i + 1;
        }
        i += 1;
    }
    end
}

fn fill_non_ansi_directions(
    toks: &[SigToken<'_>],
    body_start: usize,
    end_idx: usize,
    ports: &mut [PortInfo],
) {
    let mut i = body_start;
    while i < end_idx {
        let txt = toks[i].text;
        if txt == "function" {
            i = skip_to_keyword_after(toks, i + 1, end_idx, "endfunction");
            continue;
        }
        if txt == "task" {
            i = skip_to_keyword_after(toks, i + 1, end_idx, "endtask");
            continue;
        }
        if direction_word(txt).is_some() {
            let (decls, next, _, meta) = parse_declaration(toks, i, end_idx);
            if let Some(dir) = meta.direction {
                for d in &decls {
                    let name = toks[d.name_idx].text;
                    if let Some(port) = ports.iter_mut().find(|p| p.name == name) {
                        if port.direction.is_none() {
                            port.direction = Some(dir);
                        }
                        if meta.net_type != NetType::None {
                            port.net_type = meta.net_type;
                        }
                        if meta.packed != PackedDims::Scalar {
                            port.packed = if d.unpacked {
                                PackedDims::Unknown
                            } else {
                                meta.packed
                            };
                        }
                        if d.unpacked {
                            port.has_unpacked_dims = true;
                        }
                    }
                }
            }
            i = if next > i { next } else { i + 1 };
        } else {
            i += 1;
        }
    }
}

#[derive(Debug, Clone)]
struct ParsedModule {
    name: String,
    name_range: Option<(usize, usize)>,
    module_range: (usize, usize),
    body_start_idx: usize,
    body_start_byte: usize,
    end_idx: usize,
    ports: Vec<PortInfo>,
    has_conditional: bool,
}

fn parse_modules(
    toks: &[SigToken<'_>],
    source_len: usize,
) -> (Vec<ParsedModule>, bool, HashMap<String, ModuleSignature>) {
    let n = toks.len();
    let mut depth_before = vec![0usize; n];
    let mut cond_prefix = vec![0usize; n + 1];
    let mut depth = 0usize;
    let mut any_conditional = false;
    for i in 0..n {
        depth_before[i] = depth;
        let cond = is_conditional_directive(toks[i].kind, toks[i].text);
        cond_prefix[i + 1] = cond_prefix[i] + if cond { 1 } else { 0 };
        if cond {
            any_conditional = true;
            if let Some(word) = directive_word(toks[i].text) {
                if word == "ifdef" || word == "ifndef" {
                    depth += 1;
                } else if word == "endif" {
                    depth = depth.saturating_sub(1);
                }
            }
        }
    }

    let mut modules = Vec::new();
    let mut i = 0usize;
    while i < n {
        if !is_module_keyword(toks[i].text) {
            i += 1;
            continue;
        }
        let start = i;
        let next_module = ((start + 1)..n)
            .find(|&k| is_module_keyword(toks[k].text))
            .unwrap_or(n);
        let limit = next_module;

        let mut j = start + 1;
        let mut name_range = None;
        let name = if j < limit && is_name(&toks[j]) {
            name_range = Some((toks[j].start, toks[j].end));
            let name = toks[j].text.to_string();
            j += 1;
            name
        } else {
            String::new()
        };

        if j < limit && toks[j].text == "#" {
            j += 1;
            if j < limit && toks[j].text == "(" {
                if let Some(c) = find_matching_bounded(toks, j, "(", ")", limit) {
                    j = c + 1;
                } else {
                    j = limit;
                }
            }
        }

        let mut port_range = None;
        if j < limit && toks[j].text == "(" {
            if let Some(c) = find_matching_bounded(toks, j, "(", ")", limit) {
                port_range = Some((j + 1, c));
                j = c + 1;
            } else {
                port_range = Some((j + 1, limit));
                j = limit;
            }
        }

        let mut body_start = j;
        let mut k = j;
        while k < limit {
            let t = toks[k].text;
            if t == ";" {
                body_start = k + 1;
                break;
            }
            if t == "endmodule" {
                body_start = k;
                break;
            }
            k += 1;
        }
        if k >= limit {
            body_start = limit;
        }

        let mut end_idx = limit;
        let mut has_endmodule = false;
        let mut m = body_start;
        while m < limit {
            if toks[m].text == "endmodule" {
                end_idx = m;
                has_endmodule = true;
                break;
            }
            m += 1;
        }
        if !has_endmodule {
            end_idx = limit;
        }

        let mut ports = match port_range {
            Some((ps, pe)) => parse_port_list(toks, ps, pe.min(limit)),
            None => Vec::new(),
        };
        if ports.iter().any(|p| p.direction.is_none()) {
            fill_non_ansi_directions(toks, body_start, end_idx, &mut ports);
        }

        let enclosed = depth_before[start] > 0;
        let internal = cond_prefix[end_idx] > cond_prefix[start + 1];
        let has_conditional = enclosed || internal;

        let module_start = toks[start].start;
        let module_end = if has_endmodule {
            toks[end_idx].end
        } else if end_idx > start {
            toks[end_idx - 1].end
        } else {
            toks[start].end
        }
        .min(source_len);
        let body_start_byte = if body_start < n {
            toks[body_start].start
        } else {
            source_len
        };

        modules.push(ParsedModule {
            name,
            name_range,
            module_range: (module_start, module_end.max(module_start)),
            body_start_idx: body_start,
            body_start_byte,
            end_idx,
            ports,
            has_conditional,
        });

        i = if has_endmodule {
            end_idx + 1
        } else if limit < n {
            limit
        } else {
            n
        };
    }

    let mut trusted = HashMap::new();
    for pm in &modules {
        if !pm.has_conditional && !pm.name.is_empty() {
            trusted.insert(
                pm.name.clone(),
                ModuleSignature {
                    name: pm.name.clone(),
                    ports: pm.ports.clone(),
                },
            );
        }
    }
    (modules, any_conditional, trusted)
}

/// Return module header definitions (including conditional modules) with byte
/// ranges for workspace indexing and navigation.
pub fn module_definitions(text: &str, dialect: Dialect) -> Vec<ModuleDefinition> {
    let toks = make_sig_tokens(text, dialect);
    let (parsed, _, _) = parse_modules(&toks, text.len());
    parsed
        .into_iter()
        .map(|pm| {
            let fallback = pm.module_range;
            ModuleDefinition {
                name: pm.name,
                name_range: pm.name_range.unwrap_or((fallback.0, fallback.0)),
                module_range: pm.module_range,
                body_start: pm.body_start_byte,
                ports: pm.ports,
                has_conditional: pm.has_conditional,
            }
        })
        .collect()
}

/// Analyze a document with the two-pass parser.
pub fn analyze_document(text: &str, dialect: Dialect) -> DocumentAnalysis {
    analyze_document_with_signatures(text, dialect, &HashMap::new())
}

/// Analyze a document using extra workspace-level trusted module signatures.
///
/// Local module definitions (ordinary or conditional) always take precedence
/// over external signatures; any local conditional definition blocks falling
/// back to an external module of the same name.
pub fn analyze_document_with_signatures(
    text: &str,
    dialect: Dialect,
    external_trusted: &HashMap<String, ModuleSignature>,
) -> DocumentAnalysis {
    let toks = make_sig_tokens(text, dialect);
    let (parsed_modules, has_conditional_directives, trusted_signatures) =
        parse_modules(&toks, text.len());

    let mut local_conditional = HashSet::new();
    let mut local_ordinary_counts: HashMap<String, usize> = HashMap::new();
    for pm in &parsed_modules {
        if pm.name.is_empty() {
            continue;
        }
        if pm.has_conditional {
            local_conditional.insert(pm.name.clone());
        } else {
            *local_ordinary_counts.entry(pm.name.clone()).or_insert(0) += 1;
        }
    }
    let mut effective_signatures = external_trusted.clone();
    for name in local_conditional
        .iter()
        .chain(local_ordinary_counts.keys())
    {
        effective_signatures.remove(name);
    }
    for pm in &parsed_modules {
        if pm.has_conditional || pm.name.is_empty() {
            continue;
        }
        if local_conditional.contains(&pm.name)
            || local_ordinary_counts.get(&pm.name).copied() != Some(1)
        {
            continue;
        }
        effective_signatures.insert(
            pm.name.clone(),
            ModuleSignature {
                name: pm.name.clone(),
                ports: pm.ports.clone(),
            },
        );
    }

    let mut modules = Vec::new();
    for pm in &parsed_modules {
        if pm.has_conditional {
            modules.push(ModuleAnalysis {
                name: pm.name.clone(),
                has_conditional_compilation: true,
                signals: Vec::new(),
                instantiation_issues: Vec::new(),
                instantiated_modules: HashSet::new(),
            });
            continue;
        }
        let mut analyzer = ModuleAnalyzer::new(&toks, &effective_signatures, pm);
        analyzer.analyze(pm);
        analyzer.finish();
        modules.push(ModuleAnalysis {
            name: pm.name.clone(),
            has_conditional_compilation: false,
            signals: analyzer.symbols,
            instantiation_issues: analyzer.issues,
            instantiated_modules: analyzer.instantiated_modules,
        });
    }
    DocumentAnalysis {
        modules,
        trusted_signatures,
        has_conditional_directives,
    }
}

/// Return all module names instantiated in `text` (union across modules).
pub fn instantiated_modules(text: &str, dialect: Dialect) -> HashSet<String> {
    analyze_document(text, dialect)
        .modules
        .into_iter()
        .flat_map(|m| m.instantiated_modules.into_iter())
        .collect()
}

/// Return trusted module signatures keyed by module name (convenience API).
pub fn module_signatures(text: &str, dialect: Dialect) -> HashMap<String, ModuleSignature> {
    analyze_document(text, dialect).trusted_signatures
}

struct ModuleAnalyzer<'t, 's> {
    toks: &'t [SigToken<'s>],
    signatures: &'t HashMap<String, ModuleSignature>,
    symbols: Vec<SignalInfo>,
    index: HashMap<String, usize>,
    scopes: Vec<HashSet<String>>,
    issues: Vec<InstantiationIssue>,
    instantiated_modules: HashSet<String>,
    /// References to not-yet-declared module symbols are recorded and applied
    /// after the whole module body has been scanned (module items may appear
    /// in any order, e.g. instances before host signal declarations).
    pending_drive: HashSet<String>,
    pending_read: HashSet<String>,
    pending_all_both: bool,
}

impl<'t, 's> ModuleAnalyzer<'t, 's> {
    fn new(
        toks: &'t [SigToken<'s>],
        signatures: &'t HashMap<String, ModuleSignature>,
        pm: &ParsedModule,
    ) -> Self {
        let mut analyzer = Self {
            toks,
            signatures,
            symbols: Vec::new(),
            index: HashMap::new(),
            scopes: Vec::new(),
            issues: Vec::new(),
            instantiated_modules: HashSet::new(),
            pending_drive: HashSet::new(),
            pending_read: HashSet::new(),
            pending_all_both: false,
        };
        for port in &pm.ports {
            let meta = DeclMeta {
                direction: port.direction,
                is_supply: false,
                is_parameter: false,
                packed: port.packed,
                net_type: port.net_type,
                has_unpacked_dims: port.has_unpacked_dims,
            };
            analyzer.declare_or_merge(&port.name, port.range, meta, true, false);
        }
        analyzer
    }

    fn declare_or_merge(
        &mut self,
        name: &str,
        range: (usize, usize),
        meta: DeclMeta,
        force_port: bool,
        initialized: bool,
    ) {
        if let Some(&idx) = self.index.get(name) {
            let sym = &mut self.symbols[idx];
            if force_port || meta.direction.is_some() {
                sym.is_port = true;
                if sym.direction.is_none() {
                    sym.direction = meta.direction;
                }
            }
            if meta.is_supply {
                sym.is_supply = true;
                sym.driven = true;
            }
            if meta.is_parameter {
                sym.is_parameter = true;
            }
            if meta.net_type != NetType::None
                && (sym.net_type == NetType::None || sym.net_type == NetType::Other)
            {
                sym.net_type = meta.net_type;
            }
            if meta.packed != PackedDims::Scalar && sym.packed == PackedDims::Scalar {
                sym.packed = meta.packed;
            }
            if meta.has_unpacked_dims {
                sym.has_unpacked_dims = true;
            }
            if initialized {
                sym.driven = true;
                sym.has_initializer = true;
            }
            return;
        }
        let idx = self.symbols.len();
        self.symbols.push(SignalInfo {
            name: name.to_string(),
            decl_range: range,
            is_port: force_port || meta.direction.is_some(),
            direction: meta.direction,
            is_parameter: meta.is_parameter,
            is_supply: meta.is_supply,
            driven: meta.is_supply || initialized,
            read: false,
            packed: meta.packed,
            net_type: meta.net_type,
            has_initializer: initialized,
            has_unpacked_dims: meta.has_unpacked_dims,
        });
        self.index.insert(name.to_string(), idx);
    }

    fn declare_local(&mut self, name: &str) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string());
        }
    }

    fn is_local(&self, name: &str) -> bool {
        self.scopes.iter().any(|scope| scope.contains(name))
    }

    fn mark_drive(&mut self, name: &str) {
        if self.is_local(name) {
            return;
        }
        if let Some(&idx) = self.index.get(name) {
            if !self.symbols[idx].is_parameter {
                self.symbols[idx].driven = true;
            }
        } else {
            self.pending_drive.insert(name.to_string());
        }
    }

    fn mark_read(&mut self, name: &str) {
        if self.is_local(name) {
            return;
        }
        if let Some(&idx) = self.index.get(name) {
            if !self.symbols[idx].is_parameter {
                self.symbols[idx].read = true;
            }
        } else {
            self.pending_read.insert(name.to_string());
        }
    }

    fn mark_both(&mut self, name: &str) {
        self.mark_drive(name);
        self.mark_read(name);
    }

    fn mark_reads_range(&mut self, start: usize, end: usize) {
        let toks = self.toks;
        let limit = end.min(toks.len());
        let mut i = start;
        while i < limit {
            let t = toks[i];
            if is_name(&t) {
                self.mark_read(t.text);
            }
            i += 1;
        }
    }

    fn mark_all_names_both(&mut self, start: usize, end: usize) {
        let toks = self.toks;
        let limit = end.min(toks.len());
        let mut i = start;
        while i < limit {
            let t = toks[i];
            if is_name(&t) {
                self.mark_both(t.text);
            }
            i += 1;
        }
    }

    fn mark_lvalue_range(&mut self, start: usize, end: usize) {
        let toks = self.toks;
        let limit = end.min(toks.len());
        let mut i = start;
        while i < limit {
            let t = toks[i];
            if is_name(&t) {
                self.mark_drive(t.text);
                i += 1;
                loop {
                    if i < limit && toks[i].text == "[" {
                        if let Some(c) = find_matching_bounded(toks, i, "[", "]", limit) {
                            self.mark_reads_range(i + 1, c);
                            i = c + 1;
                        } else {
                            i = limit;
                            break;
                        }
                    } else if i + 1 < limit
                        && toks[i].text == "."
                        && is_name(&toks[i + 1])
                    {
                        i += 2;
                    } else {
                        break;
                    }
                }
            } else if t.text == "[" {
                if let Some(c) = find_matching_bounded(toks, i, "[", "]", limit) {
                    self.mark_reads_range(i + 1, c);
                    i = c + 1;
                } else {
                    i = limit;
                }
            } else {
                i += 1;
            }
        }
    }

    fn mark_output_expr(&mut self, start: usize, end: usize) {
        // Output/ref connection targets: base identifiers are driven, index
        // subexpressions are reads.
        self.mark_lvalue_range(start, end);
    }

    fn apply_host_direction(&mut self, name: &str, dir: Option<PortDirection>) {
        match dir {
            Some(PortDirection::Input) => self.mark_read(name),
            Some(PortDirection::Output) => self.mark_drive(name),
            Some(PortDirection::Inout)
            | Some(PortDirection::Ref)
            | None => self.mark_both(name),
        }
    }

    fn apply_connection_expr(&mut self, dir: Option<PortDirection>, start: usize, end: usize) {
        match dir {
            Some(PortDirection::Input) => self.mark_reads_range(start, end),
            Some(PortDirection::Output) => self.mark_output_expr(start, end),
            Some(PortDirection::Inout)
            | Some(PortDirection::Ref)
            | None => {
                self.mark_output_expr(start, end);
                self.mark_reads_range(start, end);
            }
        }
    }

    fn apply_module_decl(&mut self, decls: &[Declarator], meta: DeclMeta) {
        let toks = self.toks;
        for d in decls {
            let t = toks[d.name_idx];
            let mut dmeta = meta;
            if d.unpacked {
                dmeta.packed = PackedDims::Unknown;
                dmeta.has_unpacked_dims = true;
            }
            self.declare_or_merge(
                t.text,
                (t.start, t.end),
                dmeta,
                dmeta.direction.is_some(),
                d.init_range.is_some(),
            );
        }
        for d in decls {
            if let Some((s, e)) = d.init_range {
                self.mark_reads_range(s, e);
            }
        }
    }

    fn apply_local_decl(&mut self, decls: &[Declarator]) {
        let toks = self.toks;
        for d in decls {
            let name = toks[d.name_idx].text;
            self.declare_local(name);
        }
        for d in decls {
            if let Some((s, e)) = d.init_range {
                self.mark_reads_range(s, e);
            }
        }
    }

    fn analyze(&mut self, pm: &ParsedModule) {
        let mut pos = pm.body_start_idx;
        let end = pm.end_idx;
        let toks = self.toks;
        while pos < end {
            let before = pos;
            self.parse_module_item(&mut pos, end);
            if pos <= before {
                pos = before + 1;
            }
            if pos >= toks.len() {
                break;
            }
        }
    }

    fn parse_module_item(&mut self, pos: &mut usize, end: usize) {
        let toks = self.toks;
        let start = *pos;
        if start >= end {
            return;
        }
        let txt = toks[start].text;
        match txt {
            ";" | "generate" | "endgenerate" | "begin" | "end" | "else" => {
                *pos = start + 1;
            }
            "function" => {
                *pos = self.parse_function_or_task(start, end, false);
            }
            "task" => {
                *pos = self.parse_function_or_task(start, end, true);
            }
            "always" | "always_ff" | "always_comb" | "always_latch" | "initial" | "final" => {
                let mut p = start + 1;
                self.scopes.push(HashSet::new());
                self.parse_statement(&mut p, end, 0);
                self.scopes.pop();
                *pos = if p > start { p } else { start + 1 };
            }
            "assign" => {
                *pos = self.parse_assign_item(start, end);
            }
            "for" => {
                *pos = self.parse_for(start, end, 0);
            }
            "parameter" | "localparam" | "genvar" | "input" | "output" | "inout" | "ref" => {
                let (decls, next, _, meta) = parse_declaration(toks, start, end);
                self.apply_module_decl(&decls, meta);
                *pos = if next > start { next } else { start + 1 };
            }
            _ if is_decl_start_keyword(txt) => {
                let (decls, next, _, meta) = parse_declaration(toks, start, end);
                self.apply_module_decl(&decls, meta);
                *pos = if next > start { next } else { start + 1 };
            }
            _ if toks[start].kind == TokenKind::MacroName => {
                // Line-start/inline macro invocation at module-item level:
                // conservatively treat identifier arguments as reads so
                // VLS004 does not report them as unused.
                let (expr_end, _) = scan_expr_raw(toks, start + 1, end, &[";"], true);
                self.mark_reads_range(start + 1, expr_end);
                *pos = if expr_end < end && toks[expr_end].text == ";" {
                    expr_end + 1
                } else if expr_end > start {
                    expr_end
                } else {
                    start + 1
                };
            }
            _ if is_name(&toks[start]) => {
                if let Some((inst_idx, open_idx)) = detect_instantiation(toks, start, end) {
                    *pos = self.parse_instantiation(start, inst_idx, open_idx, end);
                } else if looks_like_custom_decl(toks, start, end) {
                    let (decls, next, _, meta) =
                        parse_declaration_with_net(toks, start + 1, end, NetType::Other);
                    self.apply_module_decl(&decls, meta);
                    *pos = if next > start { next } else { start + 1 };
                } else {
                    *pos = start + 1;
                }
            }
            _ => {
                *pos = start + 1;
            }
        }
    }

    fn parse_assign_item(&mut self, start: usize, end: usize) -> usize {
        let toks = self.toks;
        let mut p = start + 1;
        if p < end && toks[p].text == "#" {
            p += 1;
            if p < end && toks[p].text == "(" {
                if let Some(c) = find_matching_bounded(toks, p, "(", ")", end) {
                    p = c + 1;
                } else {
                    return end;
                }
            } else if p < end {
                p += 1;
            }
        }
        if p < end && toks[p].text == "(" {
            if let Some(c) = find_matching_bounded(toks, p, "(", ")", end) {
                p = c + 1;
            } else {
                return end;
            }
        }
        self.parse_assignment_list(p, end)
    }

    fn parse_assignment_list(&mut self, start: usize, end: usize) -> usize {
        let toks = self.toks;
        let mut p = start;
        while p < end {
            let before = p;
            if let Some((op_idx, rhs_start)) = find_assignment_operator(toks, p, end) {
                self.mark_lvalue_range(p, op_idx);
                let (rhs_end, _) = scan_expr_raw(toks, rhs_start, end, &[",", ";"], true);
                self.mark_reads_range(rhs_start, rhs_end);
                p = rhs_end;
            } else {
                let (expr_end, _) = scan_expr_raw(toks, p, end, &[",", ";"], true);
                self.mark_reads_range(p, expr_end);
                p = expr_end;
                if p <= before && p < end {
                    p += 1;
                }
            }
            if p < end && toks[p].text == "," {
                p += 1;
                continue;
            }
            if p < end && toks[p].text == ";" {
                p += 1;
            }
            break;
        }
        p
    }

    fn parse_for_action(&mut self, start: usize, end: usize) {
        let toks = self.toks;
        let mut p = start;
        while p < end {
            let before = p;
            if let Some((op_idx, rhs_start)) = find_assignment_operator(toks, p, end) {
                self.mark_lvalue_range(p, op_idx);
                let (rhs_end, _) = scan_expr_raw(toks, rhs_start, end, &[",", ";"], true);
                self.mark_reads_range(rhs_start, rhs_end);
                p = rhs_end;
            } else {
                let (expr_end, _) = scan_expr_raw(toks, p, end, &[",", ";"], true);
                self.mark_reads_range(p, expr_end);
                p = expr_end;
                if p <= before && p < end {
                    p += 1;
                }
            }
            if p < end && toks[p].text == "," {
                p += 1;
                continue;
            }
            break;
        }
    }

    fn parse_for(&mut self, start: usize, end: usize, depth: usize) -> usize {
        let toks = self.toks;
        let mut p = start + 1;
        if p >= end || toks[p].text != "(" {
            if p < end {
                self.parse_statement(&mut p, end, depth + 1);
            }
            return p.max(start + 1);
        }
        let close = match find_matching_bounded(toks, p, "(", ")", end) {
            Some(c) => c,
            None => return end,
        };
        let inner_start = p + 1;
        let inner_end = close;
        let segments = split_top_level_semicolons(toks, inner_start, inner_end);

        self.scopes.push(HashSet::new());
        if let Some(&(is, ie)) = segments.first() {
            if is < ie {
                if is_decl_start_keyword(toks[is].text) {
                    let (decls, _, _, _) = parse_declaration(toks, is, ie);
                    self.apply_local_decl(&decls);
                } else {
                    self.parse_for_action(is, ie);
                }
            }
        }
        if let Some(&(cs, ce)) = segments.get(1) {
            if cs < ce {
                self.mark_reads_range(cs, ce);
            }
        }
        if let Some(&(ss, se)) = segments.get(2) {
            if ss < se {
                self.parse_for_action(ss, se);
            }
        }

        let mut body = close + 1;
        self.parse_statement(&mut body, end, depth + 1);
        self.scopes.pop();
        body.max(close + 1)
    }

    fn parse_case(&mut self, start: usize, end: usize, depth: usize) -> usize {
        let toks = self.toks;
        let mut p = start + 1;
        if p < end && toks[p].text == "(" {
            if let Some(c) = find_matching_bounded(toks, p, "(", ")", end) {
                self.mark_reads_range(p + 1, c);
                p = c + 1;
            } else {
                return end;
            }
        }
        while p < end {
            let before = p;
            let t = toks[p].text;
            if t == "endcase" {
                return p + 1;
            }
            if matches!(t, "endmodule" | "endfunction" | "endtask" | "end") {
                return p;
            }
            if matches!(
                t,
                "begin" | "if" | "for" | "while" | "repeat" | "forever" | "case" | "casex"
                    | "casez" | "@" | "#"
            ) {
                self.parse_statement(&mut p, end, depth + 1);
                if p <= before {
                    p = before + 1;
                }
                continue;
            }
            let label_start = p;
            let mut scan = p;
            let mut colon = None;
            while scan < end {
                let tt = toks[scan].text;
                if tt == ":" {
                    colon = Some(scan);
                    break;
                }
                if tt == ";" || tt == "endcase" || tt == "endmodule" {
                    break;
                }
                scan += 1;
            }
            if let Some(ci) = colon {
                self.mark_reads_range(label_start, ci);
                let mut q = ci + 1;
                if q < end && toks[q].text == ";" {
                    q += 1;
                } else if q < end {
                    let q_before = q;
                    self.parse_statement(&mut q, end, depth + 1);
                    if q <= q_before {
                        q = q_before + 1;
                    }
                }
                p = q;
            } else if scan < end && toks[scan].text == ";" {
                p = scan + 1;
            } else {
                p = scan.max(p + 1);
            }
            if p <= before {
                p = before + 1;
            }
        }
        end
    }

    fn parse_statement(&mut self, pos: &mut usize, end: usize, depth: usize) {
        let toks = self.toks;
        if *pos >= end {
            return;
        }
        let start = *pos;
        if depth > MAX_STATEMENT_DEPTH {
            *pos = start + 1;
            return;
        }
        let txt = toks[start].text;
        match txt {
            ";" => {
                *pos = start + 1;
            }
            "begin" => {
                let mut p = start + 1;
                if p + 1 < end && toks[p].text == ":" {
                    p += 2;
                }
                self.scopes.push(HashSet::new());
                while p < end {
                    let t = toks[p].text;
                    if t == "end" {
                        p += 1;
                        break;
                    }
                    if matches!(t, "endmodule" | "endfunction" | "endtask" | "endcase") {
                        break;
                    }
                    let before = p;
                    self.parse_statement(&mut p, end, depth + 1);
                    if p <= before {
                        p = before + 1;
                    }
                }
                self.scopes.pop();
                *pos = p;
            }
            "end" | "endcase" | "else" => {
                *pos = start + 1;
            }
            "if" => {
                let mut p = start + 1;
                if p < end && toks[p].text == "(" {
                    if let Some(c) = find_matching_bounded(toks, p, "(", ")", end) {
                        self.mark_reads_range(p + 1, c);
                        p = c + 1;
                    } else {
                        p = end;
                    }
                }
                self.parse_statement(&mut p, end, depth + 1);
                if p < end && toks[p].text == "else" {
                    p += 1;
                    self.parse_statement(&mut p, end, depth + 1);
                }
                *pos = p;
            }
            "for" => {
                *pos = self.parse_for(start, end, depth);
            }
            "while" | "repeat" => {
                let mut p = start + 1;
                if p < end && toks[p].text == "(" {
                    if let Some(c) = find_matching_bounded(toks, p, "(", ")", end) {
                        self.mark_reads_range(p + 1, c);
                        p = c + 1;
                    } else {
                        p = end;
                    }
                } else if p < end {
                    p += 1;
                }
                self.parse_statement(&mut p, end, depth + 1);
                *pos = p;
            }
            "forever" => {
                let mut p = start + 1;
                self.parse_statement(&mut p, end, depth + 1);
                *pos = p;
            }
            "case" | "casex" | "casez" => {
                *pos = self.parse_case(start, end, depth);
            }
            "@" => {
                let mut p = start + 1;
                if p < end {
                    if toks[p].text == "(" {
                        if let Some(c) = find_matching_bounded(toks, p, "(", ")", end) {
                            self.mark_reads_range(p + 1, c);
                            p = c + 1;
                        } else {
                            p = end;
                        }
                    } else if toks[p].text == "*" {
                        p += 1;
                    } else if is_name(&toks[p]) {
                        let name = toks[p].text;
                        self.mark_read(name);
                        p += 1;
                    }
                }
                if p < end && toks[p].text != ";" {
                    self.parse_statement(&mut p, end, depth + 1);
                } else if p < end {
                    p += 1;
                }
                *pos = p;
            }
            "#" => {
                let mut p = start + 1;
                if p < end && toks[p].text == "(" {
                    if let Some(c) = find_matching_bounded(toks, p, "(", ")", end) {
                        self.mark_reads_range(p + 1, c);
                        p = c + 1;
                    } else {
                        p = end;
                    }
                } else if p < end {
                    p += 1;
                }
                if p < end && toks[p].text != ";" {
                    self.parse_statement(&mut p, end, depth + 1);
                } else if p < end {
                    p += 1;
                }
                *pos = p;
            }
            "assign" | "force" => {
                let mut p = start + 1;
                if p < end && toks[p].text == "#" {
                    p += 1;
                    if p < end && toks[p].text == "(" {
                        if let Some(c) = find_matching_bounded(toks, p, "(", ")", end) {
                            p = c + 1;
                        } else {
                            p = end;
                        }
                    } else if p < end {
                        p += 1;
                    }
                }
                *pos = self.parse_assignment_list(p, end);
            }
            _ => {
                if is_decl_start_keyword(txt) {
                    let (decls, next, _, _) = parse_declaration(toks, start, end);
                    if self.scopes.is_empty() {
                        // Fallback: treat as module declaration if somehow
                        // reached outside a local procedural scope.
                        self.apply_module_decl(&decls, DeclMeta::default());
                    } else {
                        self.apply_local_decl(&decls);
                    }
                    *pos = if next > start { next } else { start + 1 };
                } else if looks_like_custom_decl(toks, start, end) {
                    let (decls, next, _, meta) =
                        parse_declaration_with_net(toks, start + 1, end, NetType::Other);
                    if self.scopes.is_empty() {
                        self.apply_module_decl(&decls, meta);
                    } else {
                        self.apply_local_decl(&decls);
                    }
                    *pos = if next > start { next } else { start + 1 };
                } else if let Some((op_idx, rhs_start)) = find_assignment_operator(toks, start, end) {
                    self.mark_lvalue_range(start, op_idx);
                    let (rhs_end, _) =
                        scan_expr_raw(toks, rhs_start, end, &[",", ";"], true);
                    self.mark_reads_range(rhs_start, rhs_end);
                    let mut p = rhs_end;
                    if p < end && toks[p].text == "," {
                        p = self.parse_assignment_list(p + 1, end);
                    } else if p < end && toks[p].text == ";" {
                        p += 1;
                    }
                    *pos = p;
                } else {
                    let (expr_end, _) = scan_expr_raw(toks, start, end, &[";"], true);
                    self.mark_reads_range(start, expr_end);
                    let mut p = expr_end;
                    if p < end && toks[p].text == ";" {
                        p += 1;
                    }
                    *pos = p;
                }
            }
        }
        if *pos <= start {
            *pos = start + 1;
        }
    }

    fn parse_function_or_task(&mut self, start: usize, end: usize, is_task: bool) -> usize {
        let toks = self.toks;
        let end_keyword = if is_task { "endtask" } else { "endfunction" };
        let end_kw_idx = (start + 1..end)
            .find(|&i| toks[i].text == end_keyword)
            .unwrap_or(end);

        let mut j = start + 1;
        let mut fn_name_idx = None;
        let mut ansi_args = None;
        let mut body_start = end_kw_idx;
        while j < end_kw_idx {
            let txt = toks[j].text;
            if txt == ";" {
                body_start = j + 1;
                break;
            }
            if txt == "(" {
                if let Some(c) = find_matching_bounded(toks, j, "(", ")", end_kw_idx) {
                    ansi_args = Some((j + 1, c));
                    j = c + 1;
                    continue;
                }
                break;
            }
            if txt == "[" {
                if let Some(c) = find_matching_bounded(toks, j, "[", "]", end_kw_idx) {
                    j = c + 1;
                    continue;
                }
                break;
            }
            if is_name(&toks[j]) && !is_decl_prefix_word(txt) {
                fn_name_idx = Some(j);
            }
            j += 1;
        }

        self.scopes.push(HashSet::new());
        if let Some(idx) = fn_name_idx {
            let name = toks[idx].text;
            self.declare_local(name);
        }
        if let Some((as_, ae)) = ansi_args {
            let args = parse_port_list(toks, as_, ae);
            for arg in args {
                self.declare_local(&arg.name);
            }
        }

        let mut p = body_start;
        while p < end_kw_idx {
            let before = p;
            self.parse_statement(&mut p, end_kw_idx, 0);
            if p <= before {
                p = before + 1;
            }
        }
        self.scopes.pop();
        if end_kw_idx < end {
            end_kw_idx + 1
        } else {
            end
        }
    }

    fn parse_instantiation(
        &mut self,
        type_idx: usize,
        inst_idx: usize,
        open_idx: usize,
        end: usize,
    ) -> usize {
        let toks = self.toks;
        let type_name = toks[type_idx].text.to_string();
        let mut p = self.apply_instantiation_connections(&type_name, inst_idx, open_idx, end);
        // Comma-separated multiple instances of the same module type, e.g.
        // `sub u(.p(a), .q(w)), v(.p(w), .q(y));`.
        while p < end && toks[p].text == "," {
            p += 1;
            if p >= end || !is_name(&toks[p]) {
                break;
            }
            let next_inst = p;
            p += 1;
            while p < end && toks[p].text == "[" {
                match find_matching_bounded(toks, p, "[", "]", end) {
                    Some(c) => p = c + 1,
                    None => {
                        p = end;
                        break;
                    }
                }
            }
            if p < end && toks[p].text == "(" {
                let next_open = p;
                p = self.apply_instantiation_connections(
                    &type_name,
                    next_inst,
                    next_open,
                    end,
                );
            } else {
                break;
            }
        }
        if p < end && toks[p].text == ";" {
            p += 1;
        }
        p
    }

    fn apply_instantiation_connections(
        &mut self,
        type_name: &str,
        inst_idx: usize,
        open_idx: usize,
        end: usize,
    ) -> usize {
        let toks = self.toks;
        self.instantiated_modules.insert(type_name.to_string());
        let inst_name = toks[inst_idx].text.to_string();
        let inst_range = (toks[inst_idx].start, toks[inst_idx].end);
        let close = find_matching_bounded(toks, open_idx, "(", ")", end).unwrap_or(end);
        let inner_start = open_idx + 1;
        let inner_end = close.min(end);
        let named_mode = inner_start < inner_end && toks[inner_start].text == ".";
        let sig_opt = self.signatures.get(type_name).cloned();

        if named_mode {
            let segments = split_top_level_segments(toks, inner_start, inner_end);
            let mut conns: Vec<NamedConn> = Vec::new();
            for seg in segments {
                if seg.start >= seg.end {
                    continue;
                }
                if toks[seg.start].text != "." {
                    continue;
                }
                if seg.start + 1 < seg.end && toks[seg.start + 1].text == "*" {
                    conns.push(NamedConn::Wildcard);
                    continue;
                }
                if seg.start + 1 < seg.end && is_name(&toks[seg.start + 1]) {
                    let port_tok = seg.start + 1;
                    let port_name = toks[port_tok].text.to_string();
                    let mut cursor = seg.start + 2;
                    if cursor < seg.end && toks[cursor].text == "(" {
                        if let Some(pclose) =
                            find_matching_bounded(toks, cursor, "(", ")", seg.end)
                        {
                            if cursor + 1 >= pclose {
                                conns.push(NamedConn::ExplicitEmpty {
                                    port_name,
                                    port_tok,
                                });
                            } else {
                                conns.push(NamedConn::ExplicitExpr {
                                    port_name,
                                    port_tok,
                                    range: (cursor + 1, pclose),
                                });
                            }
                            cursor = pclose + 1;
                        } else {
                            let expr_start = cursor + 1;
                            if expr_start >= seg.end {
                                conns.push(NamedConn::ExplicitEmpty {
                                    port_name,
                                    port_tok,
                                });
                            } else {
                                conns.push(NamedConn::ExplicitExpr {
                                    port_name,
                                    port_tok,
                                    range: (expr_start, seg.end),
                                });
                            }
                            cursor = seg.end;
                        }
                    } else {
                        conns.push(NamedConn::Implicit {
                            port_name,
                            port_tok,
                        });
                    }
                    let _ = cursor;
                }
            }

            if let Some(sig) = sig_opt {
                let ports = &sig.ports;
                let n = ports.len();
                let mut mentioned = vec![false; n];
                let mut wildcard = false;
                for conn in conns {
                    match conn {
                        NamedConn::Wildcard => wildcard = true,
                        NamedConn::Implicit { port_name, .. } => {
                            if let Some(pidx) = ports.iter().position(|p| p.name == port_name) {
                                mentioned[pidx] = true;
                                let dir = ports[pidx].direction;
                                self.apply_host_direction(&port_name, dir);
                            } else {
                                self.apply_host_direction(&port_name, None);
                            }
                        }
                        NamedConn::ExplicitEmpty {
                            port_name,
                            port_tok,
                        } => {
                            if let Some(pidx) = ports.iter().position(|p| p.name == port_name) {
                                mentioned[pidx] = true;
                            }
                            self.issues.push(InstantiationIssue::UnconnectedExplicit {
                                range: (toks[port_tok].start, toks[port_tok].end),
                                instance: inst_name.clone(),
                                port_name: Some(port_name),
                            });
                        }
                        NamedConn::ExplicitExpr {
                            port_name,
                            port_tok: _,
                            range,
                        } => {
                            let dir = if let Some(pidx) =
                                ports.iter().position(|p| p.name == port_name)
                            {
                                mentioned[pidx] = true;
                                ports[pidx].direction
                            } else {
                                None
                            };
                            self.apply_connection_expr(dir, range.0, range.1);
                        }
                    }
                }
                if wildcard {
                    for (idx, port) in ports.iter().enumerate() {
                        if !mentioned[idx] {
                            self.apply_host_direction(&port.name, port.direction);
                        }
                    }
                } else {
                    for (idx, port) in ports.iter().enumerate() {
                        if !mentioned[idx] {
                            self.issues.push(InstantiationIssue::MissingPort {
                                range: inst_range,
                                instance: inst_name.clone(),
                                port_name: port.name.clone(),
                                named: true,
                            });
                        }
                    }
                }
            } else {
                let mut wildcard = false;
                for conn in conns {
                    match conn {
                        NamedConn::Wildcard => wildcard = true,
                        NamedConn::Implicit { port_name, .. } => {
                            self.apply_host_direction(&port_name, None);
                        }
                        NamedConn::ExplicitEmpty {
                            port_name,
                            port_tok,
                        } => {
                            self.issues.push(InstantiationIssue::UnconnectedExplicit {
                                range: (toks[port_tok].start, toks[port_tok].end),
                                instance: inst_name.clone(),
                                port_name: Some(port_name),
                            });
                        }
                        NamedConn::ExplicitExpr {
                            port_tok: _,
                            port_name: _,
                            range,
                        } => {
                            self.mark_all_names_both(range.0, range.1);
                        }
                    }
                }
                if wildcard {
                    self.mark_all_module_signals_both();
                }
            }
        } else {
            let segments = if inner_start < inner_end {
                split_top_level_segments(toks, inner_start, inner_end)
            } else {
                Vec::new()
            };
            if let Some(sig) = sig_opt {
                let ports = &sig.ports;
                let n = ports.len();
                for (j, seg) in segments.iter().enumerate() {
                    let empty = seg.start >= seg.end;
                    if j < n {
                        if empty {
                            let anchor_idx = slot_anchor_idx(seg, inst_idx);
                            let tok = toks[anchor_idx];
                            self.issues.push(InstantiationIssue::UnconnectedSlot {
                                range: (tok.start, tok.end),
                                instance: inst_name.clone(),
                                port_name: Some(ports[j].name.clone()),
                                index: j,
                            });
                        } else {
                            let dir = ports[j].direction;
                            self.apply_connection_expr(dir, seg.start, seg.end);
                        }
                    } else {
                        if j == n {
                            let anchor_idx = slot_anchor_idx(seg, inst_idx);
                            let tok = toks[anchor_idx];
                            self.issues.push(InstantiationIssue::ExcessSlot {
                                range: (tok.start, tok.end),
                                instance: inst_name.clone(),
                                port_count: n,
                                index: j,
                            });
                        }
                        if !empty {
                            self.mark_reads_range(seg.start, seg.end);
                        }
                    }
                }
                if segments.len() < n {
                    for port in ports.iter().take(n).skip(segments.len()) {
                        self.issues.push(InstantiationIssue::MissingPort {
                            range: inst_range,
                            instance: inst_name.clone(),
                            port_name: port.name.clone(),
                            named: false,
                        });
                    }
                }
            } else {
                for (j, seg) in segments.iter().enumerate() {
                    let empty = seg.start >= seg.end;
                    if empty {
                        let anchor_idx = slot_anchor_idx(seg, inst_idx);
                        let tok = toks[anchor_idx];
                        self.issues.push(InstantiationIssue::UnconnectedSlot {
                            range: (tok.start, tok.end),
                            instance: inst_name.clone(),
                            port_name: None,
                            index: j,
                        });
                    } else {
                        self.mark_all_names_both(seg.start, seg.end);
                    }
                }
            }
        }

        if close < end {
            close + 1
        } else {
            end
        }
    }

    fn mark_all_module_signals_both(&mut self) {
        self.pending_all_both = true;
        for sym in &mut self.symbols {
            if !sym.is_parameter {
                sym.driven = true;
                sym.read = true;
            }
        }
    }

    fn finish(&mut self) {
        let pending_drive = &self.pending_drive;
        let pending_read = &self.pending_read;
        let all_both = self.pending_all_both;
        for sym in &mut self.symbols {
            if sym.is_parameter {
                continue;
            }
            if all_both || pending_drive.contains(&sym.name) {
                sym.driven = true;
            }
            if all_both || pending_read.contains(&sym.name) {
                sym.read = true;
            }
        }
    }
}

enum NamedConn {
    Wildcard,
    Implicit {
        port_name: String,
        #[allow(dead_code)]
        port_tok: usize,
    },
    ExplicitEmpty {
        port_name: String,
        port_tok: usize,
    },
    ExplicitExpr {
        port_name: String,
        #[allow(dead_code)]
        port_tok: usize,
        range: (usize, usize),
    },
}

fn slot_anchor_idx(seg: &Segment, inst_idx: usize) -> usize {
    if seg.start >= seg.end {
        seg.after_comma
            .or(seg.before_comma)
            .unwrap_or(inst_idx)
    } else {
        seg.start
    }
}

fn detect_instantiation(
    toks: &[SigToken<'_>],
    pos: usize,
    end: usize,
) -> Option<(usize, usize)> {
    if pos >= end || !is_name(&toks[pos]) || is_decl_prefix_word(toks[pos].text) {
        return None;
    }
    let mut j = pos + 1;
    if j < end && toks[j].text == "#" {
        j += 1;
        if j < end && toks[j].text == "(" {
            j = find_matching_bounded(toks, j, "(", ")", end)? + 1;
        } else if j < end {
            j += 1;
        }
    }
    if j >= end || !is_name(&toks[j]) {
        return None;
    }
    let inst_idx = j;
    j += 1;
    while j < end && toks[j].text == "[" {
        let c = find_matching_bounded(toks, j, "[", "]", end)?;
        j = c + 1;
    }
    if j < end && toks[j].text == "(" {
        Some((inst_idx, j))
    } else {
        None
    }
}

fn looks_like_custom_decl(toks: &[SigToken<'_>], pos: usize, end: usize) -> bool {
    if pos >= end || !is_name(&toks[pos]) || is_decl_prefix_word(toks[pos].text) {
        return false;
    }
    let mut j = pos + 1;
    while j < end && toks[j].text == "[" {
        match find_matching_bounded(toks, j, "[", "]", end) {
            Some(c) => j = c + 1,
            None => return false,
        }
    }
    if j >= end || !is_name(&toks[j]) || is_decl_prefix_word(toks[j].text) {
        return false;
    }
    let after = j + 1;
    if after >= end {
        return false;
    }
    matches!(toks[after].text, ";" | "," | "=" | "[")
}

fn scan_lvalue(
    toks: &[SigToken<'_>],
    start: usize,
    end: usize,
    depth: usize,
) -> Option<usize> {
    if depth > MAX_STATEMENT_DEPTH || start >= end {
        return None;
    }
    let t = toks[start].text;
    if t == "{" {
        let mut i = start + 1;
        if i >= end {
            return None;
        }
        loop {
            let next = scan_lvalue(toks, i, end, depth + 1)?;
            i = next;
            if i < end && toks[i].text == "," {
                i += 1;
                continue;
            }
            if i < end && toks[i].text == "}" {
                return Some(i + 1);
            }
            return None;
        }
    } else if is_name(&toks[start]) {
        let mut i = start + 1;
        loop {
            if i < end && toks[i].text == "[" {
                let c = find_matching_bounded(toks, i, "[", "]", end)?;
                i = c + 1;
            } else if i + 1 < end && toks[i].text == "." && is_name(&toks[i + 1]) {
                i += 2;
            } else {
                break;
            }
        }
        Some(i)
    } else {
        None
    }
}

/// Find a statement-level assignment operator (`=` or nonblocking `<=`).
///
/// The lexer emits `<=` as two adjacent single-character `Other` tokens, so
/// adjacency is checked by byte offsets. Returns `(operator_start, rhs_start)`.
fn find_assignment_operator(
    toks: &[SigToken<'_>],
    start: usize,
    end: usize,
) -> Option<(usize, usize)> {
    let lval_end = scan_lvalue(toks, start, end, 0)?;
    if lval_end >= end {
        return None;
    }
    if toks[lval_end].text == "=" {
        return Some((lval_end, lval_end + 1));
    }
    if toks[lval_end].text == "<"
        && lval_end + 1 < end
        && toks[lval_end + 1].text == "="
        && toks[lval_end].end == toks[lval_end + 1].start
    {
        return Some((lval_end, lval_end + 2));
    }
    None
}

const MAX_STATEMENT_DEPTH: usize = 64;
