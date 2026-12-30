use lsp_types::{Position, Range, TextEdit};

use crate::config::FormatConfig;
use crate::dialect::Dialect;
use crate::lexer::{lex, Token, TokenKind};
use crate::parser::scan_verilog_number_end;
use crate::position::{utf16_len, LineIndex};

/// Extended formatting configuration for Phase 4 advanced options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtendedFormatConfig {
    pub indent_width: u32,
    pub use_tabs: bool,
    pub align_ports: bool,
    pub align_assignments: bool,
    pub space_around_operators: bool,
    pub indent_comments: bool,
    pub align_comments: bool,
}

impl Default for ExtendedFormatConfig {
    fn default() -> Self {
        Self {
            indent_width: crate::config::DEFAULT_INDENT_WIDTH,
            use_tabs: false,
            align_ports: false,
            align_assignments: false,
            space_around_operators: false,
            indent_comments: false,
            align_comments: false,
        }
    }
}

impl From<FormatConfig> for ExtendedFormatConfig {
    fn from(value: FormatConfig) -> Self {
        Self {
            indent_width: value.indent_width,
            use_tabs: value.use_tabs,
            align_ports: false,
            align_assignments: false,
            space_around_operators: false,
            indent_comments: false,
            align_comments: false,
        }
    }
}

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

fn is_comment_or_whitespace(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Whitespace
            | TokenKind::Newline
            | TokenKind::LineComment
            | TokenKind::BlockComment { .. }
    )
}

/// A `?` inside a based number literal (for example `4'b1???`) is a wildcard
/// digit, not a ternary conditional operator. Only bytes to the left are
/// examined so `a?1'b1` keeps its ternary question mark.
fn is_number_wildcard_question(text: &str, pos: usize) -> bool {
    let bytes = text.as_bytes();
    if bytes.get(pos) != Some(&b'?') {
        return false;
    }
    let is_body_byte = |b: u8| {
        matches!(
            b,
            b'0'..=b'9'
                | b'a'..=b'f'
                | b'A'..=b'F'
                | b'x'
                | b'X'
                | b'z'
                | b'Z'
                | b'?'
                | b'_'
        )
    };
    let has_base_prefix = |end: usize| -> bool {
        if end == 0 {
            return false;
        }
        let base_pos = end - 1;
        if !matches!(
            bytes[base_pos],
            b'b' | b'B' | b'o' | b'O' | b'd' | b'D' | b'h' | b'H'
        ) {
            return false;
        }
        let mut prefix_pos = base_pos;
        if prefix_pos > 0 && matches!(bytes[prefix_pos - 1], b's' | b'S') {
            prefix_pos -= 1;
        }
        prefix_pos > 0 && bytes[prefix_pos - 1] == b'\''
    };

    let mut prefix_end = pos;
    loop {
        let mut probe = prefix_end;
        while probe > 0 && matches!(bytes[probe - 1], b' ' | b'\t') {
            probe -= 1;
        }
        if has_base_prefix(probe) {
            return true;
        }
        if prefix_end == 0 || !is_body_byte(bytes[prefix_end - 1]) {
            return false;
        }
        prefix_end -= 1;
    }
}

/// True for the trailing `?` of the SystemVerilog wildcard equality
/// operators `==?` and `!=?`.
fn is_wildcard_equality_question(text: &str, pos: usize) -> bool {
    let bytes = text.as_bytes();
    if pos < 2 || bytes.get(pos) != Some(&b'?') {
        return false;
    }
    (bytes[pos - 2] == b'=' && bytes[pos - 1] == b'=')
        || (bytes[pos - 2] == b'!' && bytes[pos - 1] == b'=')
}

struct PreparedLines {
    lines: Vec<PhysicalLine>,
    line_tokens: Vec<Vec<Token>>,
    preserve: Vec<bool>,
    transform_protected: Vec<bool>,
    has_code: Vec<bool>,
    next_code_is_else: Vec<bool>,
    next_code_starts_colon: Vec<bool>,
    next_code_is_identifier: Vec<bool>,
}

fn prepare_lines(text: &str, tokens: &[Token]) -> PreparedLines {
    let lines = split_physical_lines(text);
    let count = lines.len();
    let mut preserve = vec![false; count];
    let mut transform_protected = vec![false; count];
    let mut line_tokens: Vec<Vec<Token>> = vec![Vec::new(); count];

    if count > 0 {
        let mut line_idx = 0usize;
        for tok in tokens {
            if tok.kind == TokenKind::Newline {
                continue;
            }
            while line_idx + 1 < count && lines[line_idx].end <= tok.start {
                line_idx += 1;
            }
            let start_line = line_idx;
            let mut end_line = start_line;
            while end_line + 1 < count && lines[end_line + 1].start < tok.end {
                end_line += 1;
            }
            match tok.kind {
                TokenKind::DirectiveLine => {
                    for p in start_line..=end_line {
                        preserve[p] = true;
                        transform_protected[p] = true;
                    }
                }
                TokenKind::BlockComment { .. } | TokenKind::StringLiteral { .. } => {
                    if end_line > start_line {
                        for flag in preserve
                            .iter_mut()
                            .take(end_line + 1)
                            .skip(start_line + 1)
                        {
                            *flag = true;
                        }
                    }
                    line_tokens[start_line].push(*tok);
                }
                _ => line_tokens[start_line].push(*tok),
            }
            if end_line > start_line {
                for flag in transform_protected
                    .iter_mut()
                    .take(end_line + 1)
                    .skip(start_line)
                {
                    *flag = true;
                }
            }
        }
    }

    let has_code: Vec<bool> = (0..count)
        .map(|idx| {
            line_tokens[idx]
                .iter()
                .any(|t| !is_comment_or_whitespace(t.kind))
        })
        .collect();

    let mut next_code_is_else = vec![false; count];
    let mut next_code_starts_colon = vec![false; count];
    let mut next_code_is_identifier = vec![false; count];
    let mut next_is_else = false;
    let mut next_starts_colon = false;
    let mut next_is_identifier = false;
    for idx in (0..count).rev() {
        if let Some(tok) = line_tokens[idx]
            .iter()
            .find(|t| !is_comment_or_whitespace(t.kind))
        {
            next_is_else = tok.kind == TokenKind::Keyword && tok.slice(text) == "else";
            next_starts_colon = tok.slice(text) == ":";
            next_is_identifier = matches!(
                tok.kind,
                TokenKind::Identifier | TokenKind::EscapedIdentifier
            );
        }
        next_code_is_else[idx] = next_is_else;
        next_code_starts_colon[idx] = next_starts_colon;
        next_code_is_identifier[idx] = next_is_identifier;
    }

    PreparedLines {
        lines,
        line_tokens,
        preserve,
        transform_protected,
        has_code,
        next_code_is_else,
        next_code_starts_colon,
        next_code_is_identifier,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingKind {
    /// An `if` statement whose `else` branch is still pending (or possible).
    If,
    /// A paired `else` branch; once its body completes the frame leaves the stack.
    Else,
    Loop,
    Proc,
    Do,
    CaseItem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingState {
    /// Header condition parentheses are still open (no body indent yet).
    HeaderCondition { depth: i32, saw_open: bool },
    /// `always` event/delay control parentheses are still open.
    HeaderControlParen { depth: i32 },
    /// Just past an `always` keyword, before optional `@...`/`#...` control.
    AlwaysStart,
    /// Right after `@` in an `always` control.
    AlwaysAt,
    /// Right after `#` in an `always` delay control.
    AlwaysHash,
    /// Single-statement body expected (contributes one indent level).
    AwaitBody,
    /// Body is an explicit `begin ... end` block (no extra indent level).
    LinkedBegin,
    /// Body is a non-`begin` explicit block such as `case ... endcase`.
    LinkedOther,
    /// `if` body is complete; `else` may still follow at the same level.
    AwaitingElse,
    /// `do` body is complete; trailing `while (...);` still owns the frame.
    DoAwaitWhile,
    /// Parsing the parenthesized condition of a trailing `while (...);`.
    DoTailParen { depth: i32 },
}

impl PendingState {
    fn contribution(self) -> usize {
        match self {
            PendingState::AwaitBody
            | PendingState::LinkedOther
            | PendingState::AlwaysStart => 1,
            _ => 0,
        }
    }
}

struct PendingFrame {
    kind: PendingKind,
    state: PendingState,
    scope_blocks: usize,
    linked_block_id: Option<usize>,
}

struct BlockEntry {
    kind: BlockKind,
    id: usize,
}

struct IndentScanner {
    blocks: Vec<BlockEntry>,
    pending: Vec<PendingFrame>,
    next_block_id: usize,
    /// Delimiter depths at each unmatched ternary `?`, paired with later `:`.
    ternary_stack: Vec<(i32, i32, i32)>,
    expr_paren_depth: i32,
    expr_bracket_depth: i32,
    expr_brace_depth: i32,
    /// Set after an explicit block closer to ignore a following `: <label>`.
    await_end_label_colon: bool,
    /// Consumes the single identifier token after an end-label `:`.
    consume_end_label_token: bool,
}

impl IndentScanner {
    fn new() -> Self {
        Self {
            blocks: Vec::new(),
            pending: Vec::new(),
            next_block_id: 0,
            ternary_stack: Vec::new(),
            expr_paren_depth: 0,
            expr_bracket_depth: 0,
            expr_brace_depth: 0,
            await_end_label_colon: false,
            consume_end_label_token: false,
        }
    }

    fn current_depth(&self) -> usize {
        self.blocks.len()
            + self
                .pending
                .iter()
                .map(|frame| frame.state.contribution())
                .sum::<usize>()
    }

    fn has_unclosed_blocks(&self) -> bool {
        !self.blocks.is_empty()
    }

    fn comment_line_depth(
        &mut self,
        next_code_is_else: bool,
        next_code_starts_colon: bool,
        next_code_is_identifier: bool,
    ) -> usize {
        let keeps_end_label = (self.await_end_label_colon && next_code_starts_colon)
            || (self.consume_end_label_token && next_code_is_identifier);
        if !next_code_is_else && !keeps_end_label {
            self.drop_awaiting_else();
        }
        self.current_depth()
    }

    fn process_code_line(&mut self, toks: &[Token], text: &str) -> Result<usize, ()> {
        let sig: Vec<Token> = toks
            .iter()
            .copied()
            .filter(|tok| !is_comment_or_whitespace(tok.kind))
            .collect();
        let first_is_else = sig.first().is_some_and(|tok| {
            tok.kind == TokenKind::Keyword && tok.slice(text) == "else"
        });
        let first_starts_colon = sig
            .first()
            .is_some_and(|tok| tok.slice(text) == ":");
        let first_is_identifier = sig.first().is_some_and(|tok| {
            matches!(
                tok.kind,
                TokenKind::Identifier | TokenKind::EscapedIdentifier
            )
        });
        let keeps_end_label = (self.await_end_label_colon && first_starts_colon)
            || (self.consume_end_label_token && first_is_identifier);
        if !first_is_else && !keeps_end_label {
            self.drop_awaiting_else();
        }
        self.prune_stale_for_leading_closer(&sig, text);
        let depth = self.compute_line_depth(&sig, text)?;
        let branch_label = self.analyze_ternary_line(&sig, text);
        self.scan_tokens(&sig, text)?;

        if matches!(self.blocks.last().map(|entry| entry.kind), Some(BlockKind::Case))
            && branch_label
        {
            self.pending.push(PendingFrame {
                kind: PendingKind::CaseItem,
                state: PendingState::AwaitBody,
                scope_blocks: self.blocks.len(),
                linked_block_id: None,
            });
        }
        Ok(depth)
    }

    fn prune_stale_for_leading_closer(&mut self, sig: &[Token], text: &str) {
        let Some(first) = sig.first() else {
            return;
        };
        if first.kind != TokenKind::Keyword {
            return;
        }
        let Some(BlockAction::Close(kind)) = classify_block_keyword(first.slice(text)) else {
            return;
        };
        let Some(top_block) = self.blocks.last() else {
            return;
        };
        if top_block.kind != kind {
            return;
        }
        let closing_id = top_block.id;
        let closing_level = self.blocks.len();
        while let Some(frame) = self.pending.last() {
            if frame.linked_block_id == Some(closing_id) {
                break;
            }
            if frame.scope_blocks >= closing_level {
                self.pending.pop();
            } else {
                break;
            }
        }
    }

    fn compute_line_depth(&self, sig: &[Token], text: &str) -> Result<usize, ()> {
        let mut leading_closers = 0usize;
        let mut seen_non_closer = false;
        for tok in sig {
            let action = if tok.kind == TokenKind::Keyword {
                classify_block_keyword(tok.slice(text))
            } else {
                None
            };
            match action {
                Some(BlockAction::Close(_)) => {
                    if !seen_non_closer {
                        leading_closers += 1;
                    }
                }
                Some(BlockAction::Open(_)) => {
                    seen_non_closer = true;
                }
                None => {
                    seen_non_closer = true;
                }
            }
        }

        let mut depth = self.current_depth().checked_sub(leading_closers).ok_or(())?;
        let starts_with_begin = sig.first().is_some_and(|tok| {
            tok.kind == TokenKind::Keyword && tok.slice(text) == "begin"
        });
        if starts_with_begin {
            if let Some(top) = self.pending.last() {
                if matches!(top.state, PendingState::AwaitBody | PendingState::AlwaysStart) {
                    depth = depth.checked_sub(1).ok_or(())?;
                }
            }
        }
        Ok(depth)
    }

    fn open_block(&mut self, kind: BlockKind) {
        let id = self.next_block_id;
        self.next_block_id += 1;
        if matches!(kind, BlockKind::Begin | BlockKind::Case)
            && matches!(
                self.pending.last().map(|frame| frame.state),
                Some(PendingState::AwaitBody)
            )
        {
            if let Some(frame) = self.pending.last_mut() {
                frame.linked_block_id = Some(id);
                frame.state = if kind == BlockKind::Begin {
                    PendingState::LinkedBegin
                } else {
                    PendingState::LinkedOther
                };
            }
        }
        self.blocks.push(BlockEntry { kind, id });
    }

    fn close_block(&mut self, kind: BlockKind) -> Result<(), ()> {
        let Some(top_block) = self.blocks.last() else {
            return Err(());
        };
        if top_block.kind != kind {
            return Err(());
        }
        let closing_id = top_block.id;
        let closing_level = self.blocks.len();

        // Incomplete single-statement headers created inside this block do
        // not leak across the block boundary.
        while let Some(frame) = self.pending.last() {
            if frame.linked_block_id == Some(closing_id) {
                break;
            }
            if frame.scope_blocks >= closing_level {
                self.pending.pop();
            } else {
                break;
            }
        }
        if let Some(frame) = self.pending.last() {
            if frame.linked_block_id == Some(closing_id) {
                self.finish_frame_body();
            }
        }
        self.blocks.pop();
        Ok(())
    }

    fn finish_frame_body(&mut self) {
        loop {
            let Some(top) = self.pending.last() else {
                return;
            };
            match top.kind {
                PendingKind::If => {
                    if let Some(frame) = self.pending.last_mut() {
                        frame.state = PendingState::AwaitingElse;
                        frame.linked_block_id = None;
                    }
                    return;
                }
                PendingKind::Do => {
                    if let Some(frame) = self.pending.last_mut() {
                        frame.state = PendingState::DoAwaitWhile;
                        frame.linked_block_id = None;
                    }
                    return;
                }
                PendingKind::Else
                | PendingKind::Loop
                | PendingKind::Proc
                | PendingKind::CaseItem => {
                    self.pending.pop();
                    if !matches!(
                        self.pending.last().map(|frame| frame.state),
                        Some(PendingState::AwaitBody)
                    ) {
                        return;
                    }
                }
            }
        }
    }

    fn finish_do_tail(&mut self) {
        if matches!(
            self.pending.last().map(|frame| frame.kind),
            Some(PendingKind::Do)
        ) {
            self.pending.pop();
        }
        if matches!(
            self.pending.last().map(|frame| frame.state),
            Some(PendingState::AwaitBody)
        ) {
            self.finish_frame_body();
        }
    }

    fn drop_awaiting_else(&mut self) {
        loop {
            if !matches!(
                self.pending.last().map(|frame| frame.state),
                Some(PendingState::AwaitingElse)
            ) {
                break;
            }
            self.pending.pop();
            if matches!(
                self.pending.last().map(|frame| frame.state),
                Some(PendingState::AwaitBody)
            ) {
                self.finish_frame_body();
            }
        }
    }

    fn analyze_ternary_line(&mut self, sig: &[Token], text: &str) -> bool {
        let mut branch_label = false;
        let mut after_block_close = self.await_end_label_colon;
        for (idx, tok) in sig.iter().enumerate() {
            let slice = tok.slice(text);
            let is_last = idx + 1 == sig.len();
            let is_keyword = tok.kind == TokenKind::Keyword;
            if is_keyword
                && matches!(classify_block_keyword(slice), Some(BlockAction::Close(_)))
            {
                self.ternary_stack.clear();
                self.expr_paren_depth = 0;
                self.expr_bracket_depth = 0;
                self.expr_brace_depth = 0;
                after_block_close = true;
                branch_label = false;
                continue;
            }
            if after_block_close {
                after_block_close = false;
                if slice == ":" {
                    branch_label = false;
                    continue;
                }
            }
            match slice {
                "(" => self.expr_paren_depth += 1,
                ")" => self.expr_paren_depth = (self.expr_paren_depth - 1).max(0),
                "[" => self.expr_bracket_depth += 1,
                "]" => self.expr_bracket_depth = (self.expr_bracket_depth - 1).max(0),
                "{" => self.expr_brace_depth += 1,
                "}" => self.expr_brace_depth = (self.expr_brace_depth - 1).max(0),
                "?" if !is_number_wildcard_question(text, tok.start)
                    && !is_wildcard_equality_question(text, tok.start)
                    && !(idx + 1 < sig.len()
                        && matches!(sig[idx + 1].slice(text), ":" | ",")) =>
                {
                    self.ternary_stack.push((
                        self.expr_paren_depth,
                        self.expr_bracket_depth,
                        self.expr_brace_depth,
                    ));
                }
                ";" => {
                    self.ternary_stack.clear();
                    self.expr_paren_depth = 0;
                    self.expr_bracket_depth = 0;
                    self.expr_brace_depth = 0;
                    branch_label = false;
                }
                ":" => {
                    let prev_double = idx > 0
                        && sig[idx - 1].slice(text) == ":"
                        && sig[idx - 1].end == tok.start;
                    let next_double = idx + 1 < sig.len()
                        && sig[idx + 1].slice(text) == ":"
                        && tok.end == sig[idx + 1].start;
                    let prev_is_begin_label = idx > 0
                        && sig[idx - 1].kind == TokenKind::Keyword
                        && sig[idx - 1].slice(text) == "begin";
                    if !prev_double && !next_double && !prev_is_begin_label {
                        let depths = (
                            self.expr_paren_depth,
                            self.expr_bracket_depth,
                            self.expr_brace_depth,
                        );
                        if self.ternary_stack.last().copied() == Some(depths) {
                            self.ternary_stack.pop();
                        } else if self.ternary_stack.is_empty()
                            && is_last
                            && depths == (0, 0, 0)
                        {
                            branch_label = true;
                        }
                    }
                }
                _ => {}
            }
        }
        branch_label
    }

    #[allow(clippy::too_many_lines)]
    fn scan_tokens(&mut self, sig: &[Token], text: &str) -> Result<(), ()> {
        let mut i = 0usize;
        while i < sig.len() {
            let tok = sig[i];
            let slice = tok.slice(text);
            let is_kw = tok.kind == TokenKind::Keyword;

            if self.consume_end_label_token {
                self.consume_end_label_token = false;
                if matches!(
                    tok.kind,
                    TokenKind::Identifier | TokenKind::EscapedIdentifier
                ) {
                    i += 1;
                    continue;
                }
            }
            if self.await_end_label_colon {
                self.await_end_label_colon = false;
                if slice == ":" {
                    self.consume_end_label_token = true;
                    i += 1;
                    continue;
                }
            }

            // Always headers must move to the body state before a following
            // explicit block is linked as that body.
            if matches!(
                self.pending.last().map(|frame| frame.state),
                Some(PendingState::AlwaysStart)
            ) {
                if slice == "@" {
                    if let Some(frame) = self.pending.last_mut() {
                        frame.state = PendingState::AlwaysAt;
                    }
                    i += 1;
                    continue;
                } else if slice == "#" {
                    if let Some(frame) = self.pending.last_mut() {
                        frame.state = PendingState::AlwaysHash;
                    }
                    i += 1;
                    continue;
                } else if let Some(frame) = self.pending.last_mut() {
                    frame.state = PendingState::AwaitBody;
                }
                // Reprocess the token as the start of the body.
                continue;
            }

            // Explicit block keywords always participate in block-stack
            // validation, even inside a control-flow header being scanned.
            let block_action = if is_kw {
                classify_block_keyword(slice)
            } else {
                None
            };
            if let Some(action) = block_action {
                match action {
                    BlockAction::Open(kind) => self.open_block(kind),
                    BlockAction::Close(kind) => {
                        self.close_block(kind)?;
                        self.await_end_label_colon = true;
                        self.consume_end_label_token = false;
                    }
                }
                i += 1;
                continue;
            }

            if let Some(state) = self.pending.last().map(|frame| frame.state) {
                match state {
                    PendingState::HeaderCondition { depth, saw_open } => {
                        if slice == "(" {
                            if let Some(frame) = self.pending.last_mut() {
                                frame.state = PendingState::HeaderCondition {
                                    depth: depth + 1,
                                    saw_open: true,
                                };
                            }
                        } else if slice == ")" && saw_open {
                            let new_depth = depth - 1;
                            if let Some(frame) = self.pending.last_mut() {
                                frame.state = if new_depth <= 0 {
                                    PendingState::AwaitBody
                                } else {
                                    PendingState::HeaderCondition {
                                        depth: new_depth,
                                        saw_open,
                                    }
                                };
                            }
                        }
                        i += 1;
                        continue;
                    }
                    PendingState::HeaderControlParen { depth } => {
                        if slice == "(" {
                            if let Some(frame) = self.pending.last_mut() {
                                frame.state = PendingState::HeaderControlParen {
                                    depth: depth + 1,
                                };
                            }
                        } else if slice == ")" {
                            let new_depth = depth - 1;
                            if let Some(frame) = self.pending.last_mut() {
                                frame.state = if new_depth <= 0 {
                                    PendingState::AwaitBody
                                } else {
                                    PendingState::HeaderControlParen {
                                        depth: new_depth,
                                    }
                                };
                            }
                        }
                        i += 1;
                        continue;
                    }
                    PendingState::DoTailParen { depth } => {
                        if slice == "(" {
                            if let Some(frame) = self.pending.last_mut() {
                                frame.state = PendingState::DoTailParen { depth: depth + 1 };
                            }
                        } else if slice == ")" {
                            let new_depth = (depth - 1).max(0);
                            if let Some(frame) = self.pending.last_mut() {
                                frame.state = PendingState::DoTailParen { depth: new_depth };
                            }
                        } else if slice == ";" && depth <= 0 {
                            self.finish_do_tail();
                        }
                        i += 1;
                        continue;
                    }
                    PendingState::AlwaysAt => {
                        if slice == "*" {
                            if let Some(frame) = self.pending.last_mut() {
                                frame.state = PendingState::AwaitBody;
                            }
                        } else if slice == "(" {
                            if let Some(frame) = self.pending.last_mut() {
                                frame.state = PendingState::HeaderControlParen { depth: 1 };
                            }
                        } else if let Some(frame) = self.pending.last_mut() {
                            frame.state = PendingState::AwaitBody;
                        }
                        i += 1;
                        continue;
                    }
                    PendingState::AlwaysHash => {
                        if slice == "(" {
                            if let Some(frame) = self.pending.last_mut() {
                                frame.state = PendingState::HeaderControlParen { depth: 1 };
                            }
                        } else if let Some(frame) = self.pending.last_mut() {
                            frame.state = PendingState::AwaitBody;
                        }
                        i += 1;
                        continue;
                    }
                    _ => {}
                }
            }

            let is_else = is_kw && slice == "else";
            if !is_else
                && matches!(
                    self.pending.last().map(|frame| frame.state),
                    Some(PendingState::AwaitingElse)
                )
            {
                self.drop_awaiting_else();
            }

            if is_kw {
                match slice {
                    "if" => {
                        self.pending.push(PendingFrame {
                            kind: PendingKind::If,
                            state: PendingState::HeaderCondition {
                                depth: 0,
                                saw_open: false,
                            },
                            scope_blocks: self.blocks.len(),
                            linked_block_id: None,
                        });
                        i += 1;
                        continue;
                    }
                    "else" => {
                        let next_is_if = i + 1 < sig.len()
                            && sig[i + 1].kind == TokenKind::Keyword
                            && sig[i + 1].slice(text) == "if";
                        if matches!(
                            self.pending.last().map(|frame| frame.state),
                            Some(PendingState::AwaitingElse)
                        ) {
                            if let Some(frame) = self.pending.last_mut() {
                                if next_is_if {
                                    frame.kind = PendingKind::If;
                                    frame.state = PendingState::HeaderCondition {
                                        depth: 0,
                                        saw_open: false,
                                    };
                                } else {
                                    frame.kind = PendingKind::Else;
                                    frame.state = PendingState::AwaitBody;
                                }
                                frame.linked_block_id = None;
                            }
                        } else {
                            self.pending.push(PendingFrame {
                                kind: if next_is_if {
                                    PendingKind::If
                                } else {
                                    PendingKind::Else
                                },
                                state: if next_is_if {
                                    PendingState::HeaderCondition {
                                        depth: 0,
                                        saw_open: false,
                                    }
                                } else {
                                    PendingState::AwaitBody
                                },
                                scope_blocks: self.blocks.len(),
                                linked_block_id: None,
                            });
                        }
                        i += if next_is_if { 2 } else { 1 };
                        continue;
                    }
                    "for" | "foreach" | "repeat" => {
                        self.pending.push(PendingFrame {
                            kind: PendingKind::Loop,
                            state: PendingState::HeaderCondition {
                                depth: 0,
                                saw_open: false,
                            },
                            scope_blocks: self.blocks.len(),
                            linked_block_id: None,
                        });
                        i += 1;
                        continue;
                    }
                    "while" => {
                        if matches!(
                            self.pending.last().map(|frame| frame.state),
                            Some(PendingState::DoAwaitWhile)
                        ) {
                            if let Some(frame) = self.pending.last_mut() {
                                frame.state = PendingState::DoTailParen { depth: 0 };
                            }
                        } else {
                            self.pending.push(PendingFrame {
                                kind: PendingKind::Loop,
                                state: PendingState::HeaderCondition {
                                    depth: 0,
                                    saw_open: false,
                                },
                                scope_blocks: self.blocks.len(),
                                linked_block_id: None,
                            });
                        }
                        i += 1;
                        continue;
                    }
                    "forever" => {
                        self.pending.push(PendingFrame {
                            kind: PendingKind::Loop,
                            state: PendingState::AwaitBody,
                            scope_blocks: self.blocks.len(),
                            linked_block_id: None,
                        });
                        i += 1;
                        continue;
                    }
                    "do" => {
                        self.pending.push(PendingFrame {
                            kind: PendingKind::Do,
                            state: PendingState::AwaitBody,
                            scope_blocks: self.blocks.len(),
                            linked_block_id: None,
                        });
                        i += 1;
                        continue;
                    }
                    "always" | "always_comb" | "always_ff" | "always_latch" => {
                        self.pending.push(PendingFrame {
                            kind: PendingKind::Proc,
                            state: PendingState::AlwaysStart,
                            scope_blocks: self.blocks.len(),
                            linked_block_id: None,
                        });
                        i += 1;
                        continue;
                    }
                    "initial" | "final" => {
                        self.pending.push(PendingFrame {
                            kind: PendingKind::Proc,
                            state: PendingState::AwaitBody,
                            scope_blocks: self.blocks.len(),
                            linked_block_id: None,
                        });
                        i += 1;
                        continue;
                    }
                    "unique" | "unique0" | "priority" => {
                        i += 1;
                        continue;
                    }
                    _ => {}
                }
            }

            if slice == ";"
                && matches!(
                    self.pending.last().map(|frame| frame.state),
                    Some(PendingState::AwaitBody)
                )
            {
                self.finish_frame_body();
            }
            i += 1;
        }
        Ok(())
    }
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
            TokenKind::DirectiveLine | TokenKind::MacroName
                if is_conditional_directive(tok.slice(text)) =>
            {
                return FormatResult::aborted(text);
            }
            _ => {}
        }
    }

    let (work_text_owned, _) = split_instantiation_ports(text, &tokens);
    let work_text = work_text_owned.as_deref().unwrap_or(text);
    let work_tokens = if work_text_owned.is_some() {
        lex(work_text, dialect)
    } else {
        tokens
    };

    let prepared = prepare_lines(work_text, &work_tokens);
    let mut scanner = IndentScanner::new();
    let mut output = String::with_capacity(work_text.len() + 64);

    for (idx, line) in prepared.lines.iter().enumerate() {
        let content = &work_text[line.start..line.content_end];
        let ending = &work_text[line.content_end..line.end];

        // Empty or whitespace-only line -> preserve verbatim
        let first_non_ws = content
            .bytes()
            .position(|b| b != b' ' && b != b'\t');
        let Some(first_non_ws) = first_non_ws else {
            output.push_str(content);
            output.push_str(ending);
            continue;
        };

        if !prepared.has_code[idx] {
            // Comment-only line (or directive/continuation line) -> preserve verbatim
            output.push_str(content);
            output.push_str(ending);
            continue;
        }

        let Ok(line_depth) = scanner.process_code_line(&prepared.line_tokens[idx], work_text) else {
            return FormatResult::aborted(text);
        };

        if prepared.preserve[idx] {
            output.push_str(content);
            output.push_str(ending);
            continue;
        }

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
    if scanner.has_unclosed_blocks() {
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

fn line_index_for_offset(lines: &[PhysicalLine], offset: usize) -> Option<usize> {
    if lines.is_empty() {
        return None;
    }
    let mut lo = 0usize;
    let mut hi = lines.len();
    while lo < hi {
        let mid = (lo + hi) / 2;
        if lines[mid].end <= offset {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Some(lo.min(lines.len().saturating_sub(1)))
}

/// Protect every physical line touched by a multiline Verilog attribute
/// `(* ... *)` (or an unclosed attribute) from advanced formatting passes.
/// Sensitivity wildcards `@(*)` / `@( * )` are not attributes.
fn mark_multiline_attributes(
    tokens: &[Token],
    text: &str,
    lines: &[PhysicalLine],
    protected: &mut [bool],
) {
    if lines.is_empty() {
        return;
    }
    let n = tokens.len();
    let mut i = 0usize;
    let mut prev_sig: Option<&str> = None;
    while i < n {
        let tok = &tokens[i];
        if matches!(
            tok.kind,
            TokenKind::Whitespace
                | TokenKind::Newline
                | TokenKind::LineComment
                | TokenKind::BlockComment { .. }
        ) {
            i += 1;
            continue;
        }
        let slice = tok.slice(text);
        if slice == "(" && i + 1 < n {
            let next = &tokens[i + 1];
            let next_slice = next.slice(text);
            if next_slice == "*" && tok.end == next.start && prev_sig != Some("@") {
                let mut close_end = None;
                let mut j = i + 2;
                while j + 1 < n {
                    let a = &tokens[j];
                    let b = &tokens[j + 1];
                    if a.slice(text) == "*" && b.slice(text) == ")" && a.end == b.start {
                        close_end = Some((j, b.end));
                        break;
                    }
                    j += 1;
                }
                if let Some((close_idx, end_byte)) = close_end {
                    let start_line =
                        line_index_for_offset(lines, tok.start).unwrap_or(0);
                    let end_line = line_index_for_offset(
                        lines,
                        end_byte.saturating_sub(1).max(tok.start),
                    )
                    .unwrap_or(lines.len() - 1);
                    if end_line > start_line {
                        for flag in protected
                            .iter_mut()
                            .take(end_line + 1)
                            .skip(start_line)
                        {
                            *flag = true;
                        }
                    }
                    i = close_idx + 2;
                    prev_sig = Some(")");
                    continue;
                } else {
                    // Unclosed attribute: conservatively protect from its line
                    // through the end of the document.
                    let start_line =
                        line_index_for_offset(lines, tok.start).unwrap_or(0);
                    for flag in protected.iter_mut().skip(start_line) {
                        *flag = true;
                    }
                    break;
                }
            }
        }
        prev_sig = Some(slice);
        i += 1;
    }
}

/// Extended formatting with optional operator spacing and alignment passes.
///
/// The fixed pass order is:
/// global safety scan -> leading indentation -> `space_around_operators`
/// -> `align_ports` -> `align_assignments`.
pub fn format_text_detailed_extended(
    text: &str,
    dialect: Dialect,
    config: ExtendedFormatConfig,
) -> FormatResult {
    if text.is_empty() {
        return FormatResult::unchanged(text);
    }

    let tokens = lex(text, dialect);

    // Global safety pass identical to the legacy R1 formatter.
    for tok in &tokens {
        match tok.kind {
            TokenKind::BlockComment { closed: false }
            | TokenKind::StringLiteral { closed: false } => return FormatResult::aborted(text),
            TokenKind::DirectiveLine | TokenKind::MacroName
                if is_conditional_directive(tok.slice(text)) =>
            {
                return FormatResult::aborted(text);
            }
            _ => {}
        }
    }

    let (work_text_owned, _) = split_instantiation_ports(text, &tokens);
    let work_text = work_text_owned.as_deref().unwrap_or(text);
    let work_tokens = if work_text_owned.is_some() {
        lex(work_text, dialect)
    } else {
        tokens
    };

    let PreparedLines {
        lines,
        line_tokens,
        preserve,
        mut transform_protected,
        has_code,
        next_code_is_else,
        next_code_starts_colon,
        next_code_is_identifier,
    } = prepare_lines(work_text, &work_tokens);
    mark_multiline_attributes(&work_tokens, work_text, &lines, &mut transform_protected);

    let mut scanner = IndentScanner::new();
    let mut indented: Vec<String> = Vec::with_capacity(lines.len());
    let mut line_depths: Vec<Option<usize>> = vec![None; lines.len()];

    for (idx, line) in lines.iter().enumerate() {
        let content = &work_text[line.start..line.content_end];
        let first_non_ws = content
            .bytes()
            .position(|b| b != b' ' && b != b'\t');

        let Some(first_non_ws) = first_non_ws else {
            indented.push(content.to_string());
            continue;
        };

        if !has_code[idx] {
            if config.indent_comments
                && !preserve[idx]
                && !transform_protected[idx]
                && is_single_line_comment_only(&line_tokens[idx], line)
            {
                let depth = scanner.comment_line_depth(
                    next_code_is_else[idx],
                    next_code_starts_colon[idx],
                    next_code_is_identifier[idx],
                );
                line_depths[idx] = Some(depth);
                let mut out_line = String::with_capacity(content.len() + 8);
                push_indent(&mut out_line, depth, config);
                out_line.push_str(&content[first_non_ws..]);
                indented.push(out_line);
            } else {
                indented.push(content.to_string());
            }
            continue;
        }

        let Ok(line_depth) = scanner.process_code_line(&line_tokens[idx], work_text) else {
            return FormatResult::aborted(text);
        };
        line_depths[idx] = Some(line_depth);

        if preserve[idx] {
            indented.push(content.to_string());
            continue;
        }

        let mut out_line = String::with_capacity(content.len() + 8);
        push_indent(&mut out_line, line_depth, config);
        out_line.push_str(&content[first_non_ws..]);
        indented.push(out_line);
    }

    if scanner.has_unclosed_blocks() {
        return FormatResult::aborted(text);
    }

    // (2) operator spacing
    if config.space_around_operators {
        for idx in 0..indented.len() {
            if !has_code[idx] || transform_protected[idx] {
                continue;
            }
            if let Some(new_line) = space_around_operators_line(&indented[idx]) {
                indented[idx] = new_line;
            }
        }
    }

    // (3) port alignment
    if config.align_ports {
        align_ports_lines(&mut indented, &transform_protected, &has_code, dialect);
    }

    // (4) assignment alignment
    if config.align_assignments {
        align_assignment_lines(&mut indented, &transform_protected, &has_code, dialect);
    }

    // (5) trailing line comment alignment (strict identity when disabled)
    if config.align_comments {
        align_comment_lines(
            &mut indented,
            &transform_protected,
            &preserve,
            &has_code,
            &line_depths,
            dialect,
        );
    }

    let mut output = String::with_capacity(work_text.len() + 64);
    for (idx, line) in lines.iter().enumerate() {
        output.push_str(&indented[idx]);
        output.push_str(&work_text[line.content_end..line.end]);
    }

    if output == text {
        FormatResult::unchanged(text)
    } else {
        FormatResult::formatted(output)
    }
}

fn push_indent(out: &mut String, depth: usize, config: ExtendedFormatConfig) {
    if config.use_tabs {
        for _ in 0..depth {
            out.push('\t');
        }
    } else {
        let spaces = depth * config.indent_width as usize;
        for _ in 0..spaces {
            out.push(' ');
        }
    }
}

/// True when every non-whitespace token on the physical line is a comment
/// that starts and ends on this same physical line.
fn is_single_line_comment_only(toks: &[Token], line: &PhysicalLine) -> bool {
    let mut saw_comment = false;
    for tok in toks {
        match tok.kind {
            TokenKind::Whitespace | TokenKind::Newline => {}
            TokenKind::LineComment => {
                if tok.start < line.start || tok.end > line.content_end {
                    return false;
                }
                saw_comment = true;
            }
            TokenKind::BlockComment { closed: true } => {
                if tok.start < line.start || tok.end > line.content_end {
                    return false;
                }
                saw_comment = true;
            }
            _ => return false,
        }
    }
    saw_comment
}

#[derive(Debug, Clone, Copy)]
struct CommentAlignLine {
    leading_ws_end: usize,
    prefix_end_col: usize,
    comment_start: usize,
    escaped: bool,
    line_depth: usize,
}

/// Compute byte spans `(start, end)` of Verilog attributes `(* ... *)` found
/// on one physical line using the lossless lexer token stream. String
/// literals, block comments, line comments, and escaped identifiers are single
/// tokens, so delimiters inside them never open or close an attribute.
/// Sensitivity wildcards `@(*)` are not attributes.
fn attribute_spans(line: &str, tokens: &[Token]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut prev_sig: Option<&str> = None;
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i];
        if matches!(
            tok.kind,
            TokenKind::Whitespace
                | TokenKind::Newline
                | TokenKind::LineComment
                | TokenKind::BlockComment { .. }
        ) {
            i += 1;
            continue;
        }
        let slice = tok.slice(line);
        if slice == "(" && i + 1 < tokens.len() {
            let next = tokens[i + 1];
            if next.slice(line) == "*"
                && tok.end == next.start
                && prev_sig != Some("@")
            {
                let start = tok.start;
                let mut j = i + 2;
                let mut closed: Option<(usize, usize)> = None;
                while j + 1 < tokens.len() {
                    let star = tokens[j];
                    let paren = tokens[j + 1];
                    if star.slice(line) == "*"
                        && paren.slice(line) == ")"
                        && star.end == paren.start
                    {
                        closed = Some((paren.end, j + 2));
                        break;
                    }
                    j += 1;
                }
                if let Some((end, next_i)) = closed {
                    spans.push((start, end));
                    prev_sig = Some(")");
                    i = next_i;
                } else {
                    // Unclosed on this line: conservatively span to EOL.
                    spans.push((start, line.len()));
                    prev_sig = Some(")");
                    i = tokens.len();
                }
                continue;
            }
        }
        prev_sig = Some(slice);
        i += 1;
    }
    spans
}

/// Report whether byte offset `pos` (a `//` start) lies inside a same-line
/// Verilog attribute `(* ... *)`, excluding sensitivity wildcard `@(*)`.
fn position_in_attribute_span(line: &str, tokens: &[Token], pos: usize) -> bool {
    attribute_spans(line, tokens)
        .iter()
        .any(|&(start, end)| pos >= start && pos < end)
}

fn analyze_comment_align_line(
    line: &str,
    dialect: Dialect,
    line_depth: usize,
) -> Option<CommentAlignLine> {
    let tokens = lex(line, dialect);
    let mut line_comment: Option<Token> = None;
    let mut has_code = false;
    for tok in &tokens {
        match tok.kind {
            TokenKind::BlockComment { closed: false }
            | TokenKind::StringLiteral { closed: false } => return None,
            TokenKind::LineComment => {
                if line_comment.is_some() {
                    return None;
                }
                line_comment = Some(*tok);
            }
            TokenKind::Whitespace | TokenKind::Newline | TokenKind::BlockComment { .. } => {}
            TokenKind::DirectiveLine => return None,
            _ => {
                if line_comment.is_none() {
                    has_code = true;
                }
            }
        }
    }
    let lc = line_comment?;
    if lc.end != line.len() || !has_code {
        return None;
    }
    if position_in_attribute_span(line, &tokens, lc.start) {
        return None;
    }
    let prefix = &line[..lc.start];
    let trimmed = prefix.trim_end_matches([' ', '\t']);
    if trimmed.is_empty() {
        return None;
    }
    let last_non_ws = tokens.iter().rfind(|t| {
        t.start < lc.start
            && !matches!(t.kind, TokenKind::Whitespace | TokenKind::Newline)
    })?;
    let escaped = last_non_ws.kind == TokenKind::EscapedIdentifier;
    let leading_ws_end = line
        .bytes()
        .position(|b| b != b' ' && b != b'\t')
        .unwrap_or(line.len());
    Some(CommentAlignLine {
        leading_ws_end,
        prefix_end_col: trimmed.chars().count(),
        comment_start: lc.start,
        escaped,
        line_depth,
    })
}

/// Step 5: align trailing `TokenKind::LineComment` columns for consecutive
/// eligible lines sharing the same `(leading_ws_prefix, line_depth)`.
fn align_comment_lines(
    lines: &mut [String],
    transform_protected: &[bool],
    preserve: &[bool],
    has_code: &[bool],
    line_depths: &[Option<usize>],
    dialect: Dialect,
) {
    let mut infos: Vec<Option<CommentAlignLine>> = vec![None; lines.len()];
    for idx in 0..lines.len() {
        if transform_protected[idx] || preserve[idx] || !has_code[idx] {
            continue;
        }
        let Some(depth) = line_depths[idx] else {
            continue;
        };
        infos[idx] = analyze_comment_align_line(&lines[idx], dialect, depth);
    }

    let mut i = 0usize;
    while i < lines.len() {
        let Some(first) = infos[i] else {
            i += 1;
            continue;
        };
        let depth = first.line_depth;
        let leading_prefix = &lines[i][..first.leading_ws_end];
        let mut j = i + 1;
        while j < lines.len() {
            let Some(info) = infos[j] else {
                break;
            };
            if info.line_depth != depth
                || &lines[j][..info.leading_ws_end] != leading_prefix
            {
                break;
            }
            j += 1;
        }

        if j - i >= 2 {
            let mut max_prefix_end = 0usize;
            for info in infos[i..j].iter().flatten() {
                max_prefix_end = max_prefix_end.max(info.prefix_end_col);
            }
            let target_col = max_prefix_end + 1;
            for idx in i..j {
                let Some(info) = infos[idx] else {
                    continue;
                };
                let line = &lines[idx];
                let trimmed_prefix = line[..info.comment_start].trim_end_matches([' ', '\t']);
                let comment_text = &line[info.comment_start..];
                let mut new_line =
                    String::with_capacity(trimmed_prefix.len() + comment_text.len() + 8);
                new_line.push_str(trimmed_prefix);
                if info.escaped {
                    let after = &line[trimmed_prefix.len()..];
                    let terminator = after
                        .chars()
                        .next()
                        .filter(|c| *c == ' ' || *c == '\t')
                        .unwrap_or(' ');
                    new_line.push(terminator);
                    let padding = target_col.saturating_sub(info.prefix_end_col + 1);
                    for _ in 0..padding {
                        new_line.push(' ');
                    }
                } else {
                    let padding = target_col - info.prefix_end_col;
                    for _ in 0..padding {
                        new_line.push(' ');
                    }
                }
                new_line.push_str(comment_text);
                lines[idx] = new_line;
            }
        }
        i = j;
    }
}

pub fn format_text_extended(
    text: &str,
    dialect: Dialect,
    config: ExtendedFormatConfig,
) -> Option<String> {
    let result = format_text_detailed_extended(text, dialect, config);
    if result.changed {
        Some(result.formatted)
    } else {
        None
    }
}

pub fn format_document_extended(
    text: &str,
    dialect: Dialect,
    config: ExtendedFormatConfig,
) -> Vec<TextEdit> {
    let result = format_text_detailed_extended(text, dialect, config);
    if !result.changed {
        return Vec::new();
    }
    let line_index = LineIndex::new(text);
    vec![TextEdit {
        range: line_index.full_range(text),
        new_text: result.formatted,
    }]
}

/// Format the complete lines covered by `range` and return one exact TextEdit.
/// Range validity is checked by callers as well; invalid ranges yield no edits.
pub fn format_range_extended(
    text: &str,
    dialect: Dialect,
    config: ExtendedFormatConfig,
    range: Range,
) -> Vec<TextEdit> {
    if text.is_empty() {
        return Vec::new();
    }
    let index = LineIndex::new(text);
    if index.position_to_byte(text, range.start).is_none()
        || index.position_to_byte(text, range.end).is_none()
    {
        return Vec::new();
    }
    if range.start.line > range.end.line
        || (range.start.line == range.end.line && range.start.character > range.end.character)
    {
        return Vec::new();
    }

    let orig_lines = split_physical_lines(text);
    // Empty selection on the synthetic line after a trailing newline.
    if range.start == range.end
        && range.start.character == 0
        && range.start.line as usize == orig_lines.len()
    {
        return Vec::new();
    }

    let result = format_text_detailed_extended(text, dialect, config);
    if result.status != FormatStatus::Formatted {
        return Vec::new();
    }

    if orig_lines.is_empty() {
        return Vec::new();
    }
    let start_line = range.start.line as usize;
    let end_line = if range.end.character == 0 && range.end.line > range.start.line {
        (range.end.line as usize) - 1
    } else {
        (range.end.line as usize).min(orig_lines.len() - 1)
    };
    if start_line >= orig_lines.len() || start_line > end_line {
        return Vec::new();
    }

    let new_lines = split_physical_lines(&result.formatted);
    let (new_start_line, new_end_line) = if new_lines.len() == orig_lines.len() {
        (start_line, end_line)
    } else {
        let orig_tokens = lex(text, dialect);
        let (_, line_map) = split_instantiation_ports(text, &orig_tokens);
        if line_map.len() != orig_lines.len() {
            return Vec::new();
        }
        let ns = line_map[start_line].0;
        let ne = line_map[end_line].1;
        if ns >= new_lines.len() || ne >= new_lines.len() || ns > ne {
            return Vec::new();
        }
        (ns, ne)
    };
    let new_start = new_lines[new_start_line].start;
    let new_end = new_lines[new_end_line].content_end;
    let new_text = result.formatted[new_start..new_end].to_string();

    let orig_start = orig_lines[start_line].start;
    let orig_end = orig_lines[end_line].content_end;
    if new_text == text[orig_start..orig_end] {
        return Vec::new();
    }
    let end_utf16 = utf16_len(&text[orig_lines[end_line].start..orig_lines[end_line].content_end]);
    vec![TextEdit {
        range: Range::new(
            Position::new(start_line as u32, 0),
            Position::new(end_line as u32, end_utf16),
        ),
        new_text,
    }]
}

// ---------------------------------------------------------------------------
// Operator spacing pass
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpTokKind {
    Ws,
    Comment,
    Attribute,
    StringLit,
    Escaped,
    Macro,
    System,
    Number,
    Ident,
    Punct,
    ProtectedOp,
    CandidateOp,
    Other,
}

#[derive(Debug, Clone, Copy)]
struct OpTok<'a> {
    kind: OpTokKind,
    text: &'a str,
}

fn is_ident_start_byte(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

const PROTECTED_MULTI_OPS: &[&str] = &[
    "|->", "|=>", "<->", "==?", "!=?", "&&&", "~&", "~|", "~^", "^~", "**", "++", "--",
    "->", "::", "+:", "-:", ".*",
];

const CANDIDATE_MULTI_OPS: &[&str] = &[
    "<<<=", ">>>=", "===", "!==", "<<<", ">>>", "<<=", ">>=", "<=", ">=", "==", "!=", "&&",
    "||", "<<", ">>", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
];

const CANDIDATE_SINGLE_OPS: &[&str] = &["=", "+", "-", "*", "/", "%", "&", "|", "^", "~", "!"];

fn match_at(bytes: &[u8], pos: usize, pat: &str) -> bool {
    let p = pat.as_bytes();
    pos + p.len() <= bytes.len() && &bytes[pos..pos + p.len()] == p
}

fn tokenize_operator_line(line: &str) -> Option<Vec<OpTok<'_>>> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut toks = Vec::new();
    let mut i = 0usize;
    let mut prev_sig_text = String::new();
    let mut in_attribute = false;

    while i < len {
        let b = bytes[i];

        if b == b' ' || b == b'\t' {
            let start = i;
            while i < len && (bytes[i] == b' ' || bytes[i] == b'\t') {
                i += 1;
            }
            toks.push(OpTok {
                kind: OpTokKind::Ws,
                text: &line[start..i],
            });
            continue;
        }

        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            toks.push(OpTok {
                kind: OpTokKind::Comment,
                text: &line[i..],
            });
            break;
        }

        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start = i;
            if let Some(rel) = line[i + 2..].find("*/") {
                i = i + 2 + rel + 2;
                toks.push(OpTok {
                    kind: OpTokKind::Comment,
                    text: &line[start..i],
                });
                continue;
            }
            return None;
        }

        // Verilog attribute (* ... *), except @(*) / @ ( * ) wildcard sensitivity.
        if b == b'(' && i + 1 < len && bytes[i + 1] == b'*' && prev_sig_text != "@" {
            if in_attribute {
                return None;
            }
            if let Some(rel) = line[i + 2..].find("*)") {
                let end = i + 2 + rel + 2;
                toks.push(OpTok {
                    kind: OpTokKind::Attribute,
                    text: &line[i..end],
                });
                i = end;
                in_attribute = false;
                continue;
            }
            return None;
        }

        if b == b'"' {
            let start = i;
            i += 1;
            let mut closed = false;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return None;
            }
            toks.push(OpTok {
                kind: OpTokKind::StringLit,
                text: &line[start..i],
            });
            prev_sig_text.clear();
            continue;
        }

        if b == b'\\' {
            let start = i;
            i += 1;
            while i < len && !matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
                i += 1;
            }
            let text = &line[start..i];
            toks.push(OpTok {
                kind: OpTokKind::Escaped,
                text,
            });
            prev_sig_text = text.to_string();
            continue;
        }

        if b == b'`' {
            let start = i;
            i += 1;
            if i < len && is_ident_start_byte(bytes[i]) {
                i += 1;
                while i < len && is_ident_continue_byte(bytes[i]) {
                    i += 1;
                }
            }
            let text = &line[start..i];
            toks.push(OpTok {
                kind: OpTokKind::Macro,
                text,
            });
            prev_sig_text = text.to_string();
            continue;
        }

        if b == b'$' {
            let start = i;
            i += 1;
            if i < len && is_ident_continue_byte(bytes[i]) {
                while i < len && is_ident_continue_byte(bytes[i]) {
                    i += 1;
                }
            }
            let text = &line[start..i];
            let kind = if text.len() > 1 {
                OpTokKind::System
            } else {
                OpTokKind::Other
            };
            toks.push(OpTok { kind, text });
            prev_sig_text = text.to_string();
            continue;
        }

        if b.is_ascii_digit() || b == b'\'' {
            if let Some(end) = scan_verilog_number_end(bytes, i) {
                if end > i && end <= len && line.is_char_boundary(end) {
                    let text = &line[i..end];
                    toks.push(OpTok {
                        kind: OpTokKind::Number,
                        text,
                    });
                    i = end;
                    prev_sig_text = text.to_string();
                    continue;
                }
            }
        }

        if is_ident_start_byte(b) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue_byte(bytes[i]) {
                i += 1;
            }
            let text = &line[start..i];
            toks.push(OpTok {
                kind: OpTokKind::Ident,
                text,
            });
            prev_sig_text = text.to_string();
            continue;
        }

        // Longest protected operator match.
        let mut matched = false;
        for pat in PROTECTED_MULTI_OPS {
            if match_at(bytes, i, pat) {
                toks.push(OpTok {
                    kind: OpTokKind::ProtectedOp,
                    text: &line[i..i + pat.len()],
                });
                prev_sig_text = pat.to_string();
                i += pat.len();
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }
        for pat in CANDIDATE_MULTI_OPS {
            if match_at(bytes, i, pat) {
                toks.push(OpTok {
                    kind: OpTokKind::CandidateOp,
                    text: &line[i..i + pat.len()],
                });
                prev_sig_text = pat.to_string();
                i += pat.len();
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }
        for pat in CANDIDATE_SINGLE_OPS {
            if match_at(bytes, i, pat) {
                toks.push(OpTok {
                    kind: OpTokKind::CandidateOp,
                    text: &line[i..i + 1],
                });
                prev_sig_text = pat.to_string();
                i += 1;
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }

        let ch = line[i..].chars().next().unwrap_or(' ');
        let end = i + ch.len_utf8();
        let text = &line[i..end];
        toks.push(OpTok {
            kind: OpTokKind::Punct,
            text,
        });
        prev_sig_text = text.to_string();
        i = end;
    }

    Some(toks)
}

fn is_operand_tok(kind: OpTokKind, text: &str) -> bool {
    match kind {
        OpTokKind::StringLit
        | OpTokKind::Escaped
        | OpTokKind::Macro
        | OpTokKind::System
        | OpTokKind::Number => true,
        OpTokKind::Ident => !matches!(text, "return" | "assign"),
        OpTokKind::Punct => matches!(text, ")" | "]" | "}"),
        _ => false,
    }
}

fn is_operator_context_tok(kind: OpTokKind, text: &str) -> bool {
    match kind {
        OpTokKind::CandidateOp | OpTokKind::ProtectedOp => true,
        OpTokKind::Ident => matches!(text, "return" | "assign"),
        OpTokKind::Punct => matches!(text, "(" | "[" | "{" | "," | ";" | "?" | ":" | "@" | "#"),
        _ => false,
    }
}

fn is_unary_capable(text: &str) -> bool {
    matches!(text, "+" | "-" | "~" | "!" | "&" | "|" | "^")
}

fn is_binary_capable(text: &str) -> bool {
    matches!(
        text,
        "<<<="
            | ">>>="
            | "==="
            | "!=="
            | "<<<"
            | ">>>"
            | "<<="
            | ">>="
            | "<="
            | ">="
            | "=="
            | "!="
            | "&&"
            | "||"
            | "<<"
            | ">>"
            | "+="
            | "-="
            | "*="
            | "/="
            | "%="
            | "&="
            | "|="
            | "^="
            | "="
            | "+"
            | "-"
            | "*"
            | "/"
            | "%"
            | "&"
            | "|"
            | "^"
    )
}

fn is_unary_reduction_op(text: &str) -> bool {
    matches!(text, "~&" | "~|" | "~^" | "^~")
}

/// True when concatenating `left` and `right` without whitespace would be
/// consumed by the lossless lexer as a longer single operator/comment token.
fn concat_forms_longer_token(left: &str, right: &str) -> bool {
    if left.is_empty() || right.is_empty() {
        return false;
    }
    let mut combined = String::with_capacity(left.len() + right.len());
    combined.push_str(left);
    combined.push_str(right);
    for pat in PROTECTED_MULTI_OPS
        .iter()
        .chain(CANDIDATE_MULTI_OPS.iter())
        .chain(["//", "/*"].iter())
    {
        if pat.len() > left.len() && pat.starts_with(left) && combined.starts_with(pat) {
            return true;
        }
    }
    false
}

fn next_significant_text<'a>(toks: &'a [OpTok<'a>], after_idx: usize) -> Option<&'a str> {
    let mut j = after_idx + 1;
    while j < toks.len() {
        if toks[j].kind != OpTokKind::Ws {
            return Some(toks[j].text);
        }
        j += 1;
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpAction {
    Binary { prev_escaped: bool },
    UnaryAdjacent { preserve_space: bool },
}

fn space_around_operators_line(line: &str) -> Option<String> {
    let toks = tokenize_operator_line(line)?;

    // Conservative parenthesis/bracket balance check; unbalanced lines are
    // left completely untouched by the operator-spacing pass.
    let mut paren_depth = 0i32;
    let mut bracket_depth = 0i32;
    let mut brace_depth = 0i32;
    for tok in &toks {
        if tok.kind == OpTokKind::Punct {
            match tok.text {
                "(" => paren_depth += 1,
                ")" => paren_depth -= 1,
                "[" => bracket_depth += 1,
                "]" => bracket_depth -= 1,
                "{" => brace_depth += 1,
                "}" => brace_depth -= 1,
                _ => {}
            }
            if paren_depth < 0 || bracket_depth < 0 || brace_depth < 0 {
                return None;
            }
        }
    }
    if paren_depth != 0 || bracket_depth != 0 || brace_depth != 0 {
        return None;
    }

    let mut actions: Vec<Option<OpAction>> = vec![None; toks.len()];
    let mut prev_sig: Option<(OpTokKind, &str)> = None;

    for (idx, tok) in toks.iter().enumerate() {
        if matches!(
            tok.kind,
            OpTokKind::Ws | OpTokKind::Comment | OpTokKind::Attribute
        ) {
            continue;
        }
        if tok.kind == OpTokKind::CandidateOp {
            let prev_operand = prev_sig
                .map(|(k, t)| is_operand_tok(k, t))
                .unwrap_or(false);
            let prev_operator_context = prev_sig
                .map(|(k, t)| is_operator_context_tok(k, t))
                .unwrap_or(true);
            if is_binary_capable(tok.text) && prev_operand {
                let prev_escaped = prev_sig
                    .map(|(k, _)| k == OpTokKind::Escaped)
                    .unwrap_or(false);
                actions[idx] = Some(OpAction::Binary { prev_escaped });
            } else if is_unary_capable(tok.text)
                && (!prev_operand || prev_operator_context)
            {
                let preserve_space = next_significant_text(&toks, idx)
                    .map(|right| concat_forms_longer_token(tok.text, right))
                    .unwrap_or(false);
                actions[idx] = Some(OpAction::UnaryAdjacent { preserve_space });
            }
        } else if tok.kind == OpTokKind::ProtectedOp && is_unary_reduction_op(tok.text) {
            let prev_operand = prev_sig
                .map(|(k, t)| is_operand_tok(k, t))
                .unwrap_or(false);
            let prev_operator_context = prev_sig
                .map(|(k, t)| is_operator_context_tok(k, t))
                .unwrap_or(true);
            if !prev_operand || prev_operator_context {
                let preserve_space = next_significant_text(&toks, idx)
                    .map(|right| concat_forms_longer_token(tok.text, right))
                    .unwrap_or(false);
                actions[idx] = Some(OpAction::UnaryAdjacent { preserve_space });
            }
        }
        prev_sig = Some((tok.kind, tok.text));
    }

    let mut out = String::with_capacity(line.len() + 16);
    let mut i = 0usize;
    let mut skip_ws = false;
    let mut pending_space = false;
    while i < toks.len() {
        let tok = toks[i];
        if skip_ws {
            if tok.kind == OpTokKind::Ws {
                i += 1;
                continue;
            }
            skip_ws = false;
        }
        if pending_space {
            if tok.kind == OpTokKind::Ws {
                i += 1;
                continue;
            }
            out.push(' ');
            pending_space = false;
        }
        match actions[i] {
            Some(OpAction::Binary { prev_escaped }) => {
                if prev_escaped {
                    if !out.ends_with(' ') && !out.ends_with('\t') {
                        out.push(' ');
                    }
                } else {
                    while out.ends_with(' ') || out.ends_with('\t') {
                        out.pop();
                    }
                    out.push(' ');
                }
                out.push_str(tok.text);
                let mut j = i + 1;
                while j < toks.len() && toks[j].kind == OpTokKind::Ws {
                    j += 1;
                }
                if j < toks.len() {
                    out.push(' ');
                }
                i = j;
                continue;
            }
            Some(OpAction::UnaryAdjacent { preserve_space }) => {
                out.push_str(tok.text);
                if preserve_space {
                    pending_space = true;
                } else {
                    skip_ws = true;
                }
                i += 1;
                continue;
            }
            None => {}
        }
        out.push_str(tok.text);
        i += 1;
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Port alignment pass
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PortCtx {
    ModulePorts,
    InstancePorts,
    Parameter,
    Other,
}

#[derive(Debug, Clone, Copy)]
struct ModuleHeaderState {
    seen_name: bool,
    ports_opened: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstancePending {
    None,
    SawType,
    SawTypeName,
}

struct PortContextScanner {
    stack: Vec<PortCtx>,
    header: Option<ModuleHeaderState>,
    pending: InstancePending,
    bracket_depth: i32,
    prev_hash: bool,
}

impl PortContextScanner {
    fn new() -> Self {
        Self {
            stack: Vec::new(),
            header: None,
            pending: InstancePending::None,
            bracket_depth: 0,
            prev_hash: false,
        }
    }

    fn scan_line(&mut self, line: &str, dialect: Dialect) -> Option<PortCtx> {
        let ctx_at_start = self.stack.last().copied();
        let raw = lex(line, dialect);
        for tok in raw {
            if matches!(
                tok.kind,
                TokenKind::Whitespace
                    | TokenKind::Newline
                    | TokenKind::LineComment
                    | TokenKind::BlockComment { .. }
                    | TokenKind::DirectiveLine
                    | TokenKind::StringLiteral { .. }
            ) {
                continue;
            }
            let text = tok.slice(line);
            let is_hash = text == "#";
            let is_ident = matches!(
                tok.kind,
                TokenKind::Identifier | TokenKind::EscapedIdentifier
            ) || text.starts_with('\\');
            let is_keyword = tok.kind == TokenKind::Keyword;

            if text == "[" {
                self.bracket_depth += 1;
                self.prev_hash = false;
                continue;
            }
            if text == "]" {
                self.bracket_depth -= 1;
                self.prev_hash = false;
                continue;
            }
            if text == ")" {
                let popped = self.stack.pop();
                if let Some(ctx) = popped {
                    let _ = ctx;
                }
                self.prev_hash = false;
                continue;
            }
            if text == "(" {
                let kind = if !self.stack.is_empty() {
                    // Nested parentheses inside parameter overrides, port
                    // lists or expressions must not disturb pending instance
                    // detection or parameter/port context.
                    PortCtx::Other
                } else if self.prev_hash {
                    if self.header.is_some()
                        || self.pending == InstancePending::SawType
                        || self.pending == InstancePending::SawTypeName
                    {
                        PortCtx::Parameter
                    } else {
                        PortCtx::Other
                    }
                } else if let Some(header) = self.header.as_mut() {
                    if header.seen_name && !header.ports_opened && self.stack.is_empty() {
                        header.ports_opened = true;
                        PortCtx::ModulePorts
                    } else {
                        PortCtx::Other
                    }
                } else if self.pending == InstancePending::SawTypeName {
                    self.pending = InstancePending::None;
                    PortCtx::InstancePorts
                } else {
                    self.pending = InstancePending::None;
                    PortCtx::Other
                };
                self.stack.push(kind);
                self.prev_hash = false;
                continue;
            }

            if matches!(text, "module" | "macromodule")
                && is_keyword
                && self.header.is_none()
                && self.stack.is_empty()
            {
                self.header = Some(ModuleHeaderState {
                    seen_name: false,
                    ports_opened: false,
                });
                self.pending = InstancePending::None;
                self.prev_hash = false;
                continue;
            }

            if let Some(header) = self.header.as_mut() {
                if !header.seen_name && is_ident {
                    header.seen_name = true;
                }
                if text == ";" && self.stack.is_empty() {
                    self.header = None;
                    self.pending = InstancePending::None;
                    self.prev_hash = false;
                    continue;
                }
                self.prev_hash = is_hash;
                continue;
            }

            if self.stack.is_empty() && self.bracket_depth == 0 {
                if text == ";"
                    || text == ","
                    || (is_keyword && text != "module" && text != "macromodule")
                {
                    self.pending = InstancePending::None;
                } else if is_ident && !self.prev_hash {
                    self.pending = match self.pending {
                        InstancePending::None => InstancePending::SawType,
                        InstancePending::SawType => InstancePending::SawTypeName,
                        InstancePending::SawTypeName => InstancePending::SawType,
                    };
                } else if !is_hash && !text.is_empty() {
                    // Other punctuation/operators break an instance prefix.
                    self.pending = InstancePending::None;
                }
            }
            self.prev_hash = is_hash;
        }
        ctx_at_start
    }
}

/// Split module instantiation port lists that have 2+ port connections on the
/// same physical line into one port per line.
///
/// Returns `(Some(new_text), orig_line_to_new_range)` when any split occurred,
/// or `(None, empty)` when no changes are needed.
fn split_instantiation_ports(
    text: &str,
    tokens: &[Token],
) -> (Option<String>, Vec<(usize, usize)>) {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };

    // Locate all top-level module instantiation port lists `( ... )`.
    let mut stack: Vec<PortCtx> = Vec::new();
    let mut pending = InstancePending::None;
    let mut header_active = false;
    let mut header_seen_name = false;
    let mut header_ports_opened = false;
    let mut bracket_depth: i32 = 0;
    let mut prev_hash = false;
    let mut after_inst_close = false;
    let mut in_func_task_header = false;
    let mut open_inst_paren: Option<usize> = None;
    let mut inst_ranges: Vec<(usize, usize)> = Vec::new();

    for (idx, tok) in tokens.iter().enumerate() {
        if matches!(
            tok.kind,
            TokenKind::Whitespace
                | TokenKind::Newline
                | TokenKind::LineComment
                | TokenKind::BlockComment { .. }
                | TokenKind::DirectiveLine
                | TokenKind::MacroName
                | TokenKind::StringLiteral { .. }
        ) {
            continue;
        }
        let s = tok.slice(text);
        let is_hash = s == "#";
        let is_ident = matches!(tok.kind, TokenKind::Identifier | TokenKind::EscapedIdentifier);
        let is_keyword = tok.kind == TokenKind::Keyword;

        if in_func_task_header {
            if s == ";" {
                in_func_task_header = false;
                prev_hash = false;
            }
            continue;
        }
        if is_keyword && matches!(s, "function" | "task") && stack.is_empty() {
            in_func_task_header = true;
            pending = InstancePending::None;
            prev_hash = false;
            after_inst_close = false;
            continue;
        }

        if s == "[" {
            bracket_depth += 1;
            prev_hash = false;
            continue;
        }
        if s == "]" {
            bracket_depth -= 1;
            prev_hash = false;
            continue;
        }
        if s == ")" {
            if let Some(popped) = stack.pop() {
                if popped == PortCtx::InstancePorts && stack.is_empty() {
                    if let Some(open_idx) = open_inst_paren.take() {
                        inst_ranges.push((open_idx, idx));
                    }
                    after_inst_close = true;
                }
            }
            prev_hash = false;
            continue;
        }
        if s == "(" {
            after_inst_close = false;
            let ctx = if !stack.is_empty() || prev_hash {
                PortCtx::Other
            } else if header_active && header_seen_name && !header_ports_opened {
                header_ports_opened = true;
                PortCtx::ModulePorts
            } else if !header_active && pending == InstancePending::SawTypeName {
                pending = InstancePending::None;
                open_inst_paren = Some(idx);
                PortCtx::InstancePorts
            } else {
                pending = InstancePending::None;
                PortCtx::Other
            };
            stack.push(ctx);
            prev_hash = false;
            continue;
        }

        if is_keyword && (s == "module" || s == "macromodule") && stack.is_empty() {
            header_active = true;
            header_seen_name = false;
            header_ports_opened = false;
            pending = InstancePending::None;
            prev_hash = false;
            after_inst_close = false;
            continue;
        }

        if header_active {
            if !header_seen_name && is_ident {
                header_seen_name = true;
            }
            if s == ";" && stack.is_empty() {
                header_active = false;
                pending = InstancePending::None;
            }
            prev_hash = is_hash;
            continue;
        }

        if stack.is_empty() && bracket_depth == 0 {
            if after_inst_close {
                after_inst_close = false;
                if s == "," {
                    pending = InstancePending::SawType;
                    prev_hash = false;
                    continue;
                }
            }
            if s == ";" || s == "," || is_keyword {
                pending = InstancePending::None;
            } else if is_ident && !prev_hash {
                pending = match pending {
                    InstancePending::None => InstancePending::SawType,
                    InstancePending::SawType => InstancePending::SawTypeName,
                    InstancePending::SawTypeName => InstancePending::SawType,
                };
            } else if !is_hash {
                pending = InstancePending::None;
            }
        }
        prev_hash = is_hash;
    }

    // Collect byte replacements `(start, end, replacement)` for port lists that
    // have >= 2 items with at least two items sharing a physical line.
    let mut edits: Vec<(usize, usize)> = Vec::new();
    for (open_idx, close_idx) in inst_ranges {
        // Safety: skip if any directive line sits inside the port list.
        if tokens[open_idx + 1..close_idx]
            .iter()
            .any(|t| t.kind == TokenKind::DirectiveLine)
        {
            continue;
        }

        // Split into top-level comma-separated items: (first_sig_tok, last_sig_tok, trailing_comma_tok)
        let mut items: Vec<(Option<usize>, Option<usize>, Option<usize>)> = Vec::new();
        let mut cur_first: Option<usize> = None;
        let mut cur_last: Option<usize> = None;
        let mut paren_d = 0i32;
        let mut brack_d = 0i32;
        let mut brace_d = 0i32;

        for (ti, tok) in tokens.iter().enumerate().take(close_idx).skip(open_idx + 1) {
            if matches!(
                tok.kind,
                TokenKind::Whitespace
                    | TokenKind::Newline
                    | TokenKind::LineComment
                    | TokenKind::BlockComment { .. }
            ) {
                continue;
            }
            let s = tok.slice(text);
            if paren_d == 0 && brack_d == 0 && brace_d == 0 && s == "," {
                items.push((cur_first, cur_last, Some(ti)));
                cur_first = None;
                cur_last = None;
                continue;
            }
            if cur_first.is_none() {
                cur_first = Some(ti);
            }
            cur_last = Some(ti);
            match s {
                "(" => paren_d += 1,
                ")" => paren_d -= 1,
                "[" => brack_d += 1,
                "]" => brack_d -= 1,
                "{" => brace_d += 1,
                "}" => brace_d -= 1,
                _ => {}
            }
        }
        if cur_first.is_some() {
            items.push((cur_first, cur_last, None));
        }

        if items.len() < 2 {
            continue;
        }

        // Check if any two adjacent items are on the same physical line.
        let mut has_same_line_pair = false;
        for w in items.windows(2) {
            if let (Some(comma_idx), Some(next_first)) = (w[0].2, w[1].0) {
                let between = &text[tokens[comma_idx].end..tokens[next_first].start];
                if !between.contains('\n') {
                    has_same_line_pair = true;
                    break;
                }
            }
        }
        if !has_same_line_pair {
            continue;
        }

        // 1) If first item is on the same line as `(`, break right after `(`.
        if let Some(first_idx) = items[0].0 {
            let between = &text[tokens[open_idx].end..tokens[first_idx].start];
            if !between.contains('\n') && between.bytes().all(|b| b == b' ' || b == b'\t') {
                edits.push((tokens[open_idx].end, tokens[first_idx].start));
            }
        }

        // 2) Break after every comma whose next item is on the same line.
        for w in items.windows(2) {
            if let (Some(comma_idx), Some(next_first)) = (w[0].2, w[1].0) {
                let between = &text[tokens[comma_idx].end..tokens[next_first].start];
                if !between.contains('\n') {
                    // Trim horizontal whitespace immediately before next_first.
                    let mut trim_start = tokens[next_first].start;
                    let bytes = text.as_bytes();
                    while trim_start > tokens[comma_idx].end
                        && matches!(bytes[trim_start - 1], b' ' | b'\t')
                    {
                        trim_start -= 1;
                    }
                    edits.push((trim_start, tokens[next_first].start));
                }
            }
        }

        // 3) If last item is on the same line as `)`, break right before `)`.
        if let Some(last_idx) = items.last().and_then(|it| it.1) {
            let between = &text[tokens[last_idx].end..tokens[close_idx].start];
            if !between.contains('\n') && between.bytes().all(|b| b == b' ' || b == b'\t') {
                edits.push((tokens[last_idx].end, tokens[close_idx].start));
            }
        }
    }

    if edits.is_empty() {
        return (None, Vec::new());
    }

    edits.sort_by_key(|&(s, e)| (s, e));
    edits.dedup();

    // Build split string and map each original physical line to `(new_start, new_end)`.
    let orig_lines = split_physical_lines(text);
    let mut line_map: Vec<(usize, usize)> = Vec::with_capacity(orig_lines.len());
    let mut out = String::with_capacity(text.len() + edits.len() * 2);
    let mut edit_cursor = 0usize;
    let mut new_line_idx = 0usize;

    for orig in &orig_lines {
        let new_start = new_line_idx;
        let mut pos = orig.start;
        while edit_cursor < edits.len() && edits[edit_cursor].0 <= orig.content_end {
            let (es, ee) = edits[edit_cursor];
            if es >= pos && ee <= orig.content_end {
                out.push_str(&text[pos..es]);
                out.push_str(eol);
                new_line_idx += 1;
                pos = ee;
            }
            edit_cursor += 1;
        }
        out.push_str(&text[pos..orig.end]);
        line_map.push((new_start, new_line_idx));
        new_line_idx += 1;
    }

    (Some(out), line_map)
}

fn compute_port_contexts(
    lines: &[String],
    has_code: &[bool],
    dialect: Dialect,
) -> Vec<Option<PortCtx>> {
    let mut scanner = PortContextScanner::new();
    let mut out = Vec::with_capacity(lines.len());
    for (idx, line) in lines.iter().enumerate() {
        if !has_code[idx] {
            out.push(scanner.stack.last().copied());
            continue;
        }
        out.push(scanner.scan_line(line, dialect));
    }
    out
}

#[derive(Debug, Clone)]
enum PortLineMatch {
    Named {
        indent_len: usize,
        port_name_end: usize,
        open_paren: usize,
        name_chars: usize,
        escaped: bool,
    },
    Ansi {
        prefix_start: usize,
        prefix_end: usize,
        name_start: usize,
        prefix_chars: usize,
    },
}

impl PortLineMatch {
    fn kind(&self) -> u8 {
        match self {
            PortLineMatch::Named { .. } => 0,
            PortLineMatch::Ansi { .. } => 1,
        }
    }
}

fn find_matching_paren_line(line: &str, open: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    if open >= len || bytes[open] != b'(' {
        return None;
    }
    let mut depth = 1usize;
    let mut i = open + 1;
    while i < len {
        let b = bytes[i];
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            return None;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let rel = line[i + 2..].find("*/")?;
            i = i + 2 + rel + 2;
            continue;
        }
        if b == b'"' {
            i += 1;
            let mut closed = false;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return None;
            }
            continue;
        }
        if b == b'\\' {
            i += 1;
            while i < len && !matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
                i += 1;
            }
            continue;
        }
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn parse_named_port_line(line: &str) -> Option<PortLineMatch> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    let indent_len = i;
    if i >= len || bytes[i] != b'.' {
        return None;
    }
    i += 1;
    if i >= len || bytes[i] == b'*' {
        return None;
    }
    let name_start = i;
    let escaped = if bytes[i] == b'\\' {
        i += 1;
        let body_start = i;
        while i < len && !matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
        }
        if i == body_start {
            return None;
        }
        true
    } else if is_ident_start_byte(bytes[i]) {
        i += 1;
        while i < len && is_ident_continue_byte(bytes[i]) {
            i += 1;
        }
        false
    } else {
        return None;
    };
    let name_end = i;
    while i < len && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= len || bytes[i] != b'(' {
        return None;
    }
    let open_paren = i;
    let close = find_matching_paren_line(line, open_paren)?;
    i = close + 1;
    while i < len && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i < len && bytes[i] == b',' {
        i += 1;
        while i < len && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
    }
    if i < len {
        if bytes[i..].starts_with(b"//") {
            // Rest of the line is a trailing comment.
        } else if bytes[i..].starts_with(b"/*") {
            let rel = line[i + 2..].find("*/")?;
            i = i + 2 + rel + 2;
            while i < len && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            if i != len {
                return None;
            }
        } else {
            return None;
        }
    }
    Some(PortLineMatch::Named {
        indent_len,
        port_name_end: name_end,
        open_paren,
        name_chars: line[name_start..name_end].chars().count(),
        escaped,
    })
}

fn is_plain_assignment_eq(line: &str, pos: usize) -> bool {
    let bytes = line.as_bytes();
    if pos >= bytes.len() || bytes[pos] != b'=' {
        return false;
    }
    let next = bytes.get(pos + 1).copied();
    if matches!(next, Some(b'=') | Some(b'>') | Some(b'?')) {
        return false;
    }
    if let Some(prev) = pos.checked_sub(1).and_then(|p| bytes.get(p).copied()) {
        if matches!(
            prev,
            b'=' | b'!' | b'>' | b'<' | b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^' | b'~'
        ) {
            return false;
        }
    }
    true
}

fn parse_ansi_port_line(line: &str, dialect: Dialect) -> Option<PortLineMatch> {
    let raw = lex(line, dialect);
    let code: Vec<Token> = raw
        .into_iter()
        .filter(|t| {
            !matches!(
                t.kind,
                TokenKind::Whitespace
                    | TokenKind::Newline
                    | TokenKind::LineComment
                    | TokenKind::BlockComment { .. }
                    | TokenKind::DirectiveLine
            )
        })
        .collect();
    if code.len() < 2 {
        return None;
    }
    let first_text = code[0].slice(line);
    if !matches!(first_text, "input" | "output" | "inout") {
        return None;
    }
    // Direction must be the first non-whitespace text on the line.
    if line[..code[0].start]
        .bytes()
        .any(|b| b != b' ' && b != b'\t')
    {
        return None;
    }
    let prefix_start = code[0].start;
    let mut decl_end = code.len();
    if decl_end > 1 && code[decl_end - 1].slice(line) == "," {
        decl_end -= 1;
    }
    if decl_end <= 1 {
        return None;
    }

    // Ignore a top-level default initializer `= expr`.
    let mut sq_depth = 0i32;
    let mut par_depth = 0i32;
    let mut brace_depth = 0i32;
    let mut eq_idx: Option<usize> = None;
    for (idx, tok) in code[..decl_end].iter().enumerate().skip(1) {
        let txt = tok.slice(line);
        match txt {
            "[" => sq_depth += 1,
            "]" => sq_depth -= 1,
            "(" => par_depth += 1,
            ")" => par_depth -= 1,
            "{" => brace_depth += 1,
            "}" => brace_depth -= 1,
            "," if sq_depth == 0 && par_depth == 0 && brace_depth == 0 => return None,
            "=" if sq_depth == 0
                && par_depth == 0
                && brace_depth == 0
                && is_plain_assignment_eq(line, tok.start) =>
            {
                eq_idx = Some(idx);
                break;
            }
            _ => {}
        }
        if sq_depth < 0 || par_depth < 0 || brace_depth < 0 {
            return None;
        }
    }
    let mut name_limit = eq_idx.unwrap_or(decl_end);
    if name_limit <= 1 {
        return None;
    }

    // Strip trailing unpacked dimension groups `[...]` after the port name.
    loop {
        if name_limit <= 1 {
            return None;
        }
        if code[name_limit - 1].slice(line) != "]" {
            break;
        }
        let mut depth = 0i32;
        let mut found_open = None;
        let mut k = name_limit;
        while k > 1 {
            k -= 1;
            let txt = code[k].slice(line);
            if txt == "]" {
                depth += 1;
            } else if txt == "[" {
                depth -= 1;
                if depth == 0 {
                    found_open = Some(k);
                    break;
                }
            }
        }
        let open = found_open?;
        if open <= 1 {
            return None;
        }
        name_limit = open;
    }

    let name_idx = name_limit - 1;
    if name_idx == 0 {
        return None;
    }
    let name_tok = code[name_idx];
    if !matches!(
        name_tok.kind,
        TokenKind::Identifier | TokenKind::EscapedIdentifier
    ) {
        return None;
    }
    let name_start = name_tok.start;
    if name_start <= prefix_start {
        return None;
    }
    let prefix_raw = &line[prefix_start..name_start];
    let prefix_trimmed = prefix_raw.trim_end_matches([' ', '\t']);
    if prefix_trimmed.is_empty() {
        return None;
    }
    let prefix_end = prefix_start + prefix_trimmed.len();
    Some(PortLineMatch::Ansi {
        prefix_start,
        prefix_end,
        name_start,
        prefix_chars: prefix_trimmed.chars().count(),
    })
}

fn align_ports_lines(
    lines: &mut [String],
    protected: &[bool],
    has_code: &[bool],
    dialect: Dialect,
) {
    let contexts = compute_port_contexts(lines, has_code, dialect);
    let mut matches: Vec<Option<PortLineMatch>> = vec![None; lines.len()];
    for idx in 0..lines.len() {
        if protected[idx] || !has_code[idx] {
            continue;
        }
        matches[idx] = match contexts[idx] {
            Some(PortCtx::InstancePorts) => parse_named_port_line(&lines[idx]),
            Some(PortCtx::ModulePorts) => parse_ansi_port_line(&lines[idx], dialect),
            _ => None,
        };
    }

    let mut i = 0usize;
    while i < lines.len() {
        let Some(first) = matches[i].as_ref() else {
            i += 1;
            continue;
        };
        let kind = first.kind();
        let indent_len = match first {
            PortLineMatch::Named { indent_len, .. } => *indent_len,
            PortLineMatch::Ansi { prefix_start, .. } => *prefix_start,
        };
        let indent_string = lines[i][..indent_len].to_string();
        let mut j = i + 1;
        while j < lines.len() {
            let Some(m) = matches[j].as_ref() else {
                break;
            };
            if m.kind() != kind {
                break;
            }
            let m_indent_len = match m {
                PortLineMatch::Named { indent_len, .. } => *indent_len,
                PortLineMatch::Ansi { prefix_start, .. } => *prefix_start,
            };
            if m_indent_len != indent_len || lines[j][..m_indent_len] != indent_string {
                break;
            }
            j += 1;
        }

        if j - i >= 2 {
            match kind {
                0 => {
                    let mut max_chars = 0usize;
                    for m in matches[i..j].iter().flatten() {
                        if let PortLineMatch::Named { name_chars, .. } = m {
                            max_chars = max_chars.max(*name_chars);
                        }
                    }
                    for idx in i..j {
                        if let Some(PortLineMatch::Named {
                            port_name_end,
                            open_paren,
                            name_chars,
                            escaped,
                            ..
                        }) = matches[idx]
                        {
                            let mut padding = max_chars.saturating_sub(name_chars);
                            if escaped && padding == 0 {
                                padding = 1;
                            }
                            let mut new_line =
                                String::with_capacity(lines[idx].len() + padding);
                            new_line.push_str(&lines[idx][..port_name_end]);
                            for _ in 0..padding {
                                new_line.push(' ');
                            }
                            new_line.push_str(&lines[idx][open_paren..]);
                            lines[idx] = new_line;
                        }
                    }
                }
                _ => {
                    let mut max_prefix = 0usize;
                    for m in matches[i..j].iter().flatten() {
                        if let PortLineMatch::Ansi { prefix_chars, .. } = m {
                            max_prefix = max_prefix.max(*prefix_chars);
                        }
                    }
                    for offset in 0..(j - i) {
                        let idx = i + offset;
                        if let Some(PortLineMatch::Ansi {
                            prefix_start,
                            prefix_end,
                            name_start,
                            prefix_chars,
                        }) = matches[idx].clone()
                        {
                            let padding = max_prefix + 1 - prefix_chars;
                            let mut new_line = String::new();
                            new_line.push_str(&lines[idx][..prefix_start]);
                            new_line.push_str(&lines[idx][prefix_start..prefix_end]);
                            for _ in 0..padding {
                                new_line.push(' ');
                            }
                            new_line.push_str(&lines[idx][name_start..]);
                            lines[idx] = new_line;
                        }
                    }
                }
            }
        }
        i = j;
    }
}

// ---------------------------------------------------------------------------
// Assignment alignment pass
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct AssignLineMatch {
    indent_len: usize,
    lhs_trim_end: usize,
    lhs_chars: usize,
    op_start: usize,
    op_end: usize,
}

fn assignment_eq_span(line: &str, is_code: &[bool], pos: usize) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    if pos >= bytes.len() || bytes[pos] != b'=' {
        return None;
    }
    let next_code = pos + 1 < bytes.len() && is_code[pos + 1];
    if next_code && matches!(bytes[pos + 1], b'=' | b'>' | b'?') {
        return None;
    }
    let prev_code = pos > 0 && is_code[pos - 1];
    if prev_code {
        let prev = bytes[pos - 1];
        if prev == b'<' {
            let before = if pos >= 2 && is_code[pos - 2] {
                Some(bytes[pos - 2])
            } else {
                None
            };
            if matches!(before, Some(b'<') | Some(b'=') | Some(b'>') | Some(b'!')) {
                return None;
            }
            return Some((pos - 1, pos + 1));
        }
        if matches!(
            prev,
            b'=' | b'!' | b'>' | b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^' | b'~'
        ) {
            return None;
        }
    }
    Some((pos, pos + 1))
}

fn analyze_assignment_line(
    line: &str,
    depth_start: i32,
    dialect: Dialect,
) -> (Option<AssignLineMatch>, i32) {
    let bytes = line.as_bytes();
    let mut is_code = vec![false; bytes.len()];
    for tok in lex(line, dialect) {
        if matches!(
            tok.kind,
            TokenKind::Whitespace
                | TokenKind::Newline
                | TokenKind::LineComment
                | TokenKind::BlockComment { .. }
                | TokenKind::StringLiteral { .. }
                | TokenKind::EscapedIdentifier
                | TokenKind::DirectiveLine
        ) {
            continue;
        }
        let end = tok.end.min(bytes.len());
        if tok.start < end {
            for flag in &mut is_code[tok.start..end] {
                *flag = true;
            }
        }
    }

    let mut first_code = None;
    for (idx, is) in is_code.iter().enumerate() {
        if *is {
            first_code = Some(idx);
            break;
        }
    }
    let Some(first_code) = first_code else {
        return (None, depth_start);
    };
    let mut word_end = first_code;
    while word_end < bytes.len()
        && is_code[word_end]
        && (bytes[word_end].is_ascii_alphanumeric()
            || bytes[word_end] == b'_'
            || bytes[word_end] == b'$')
    {
        word_end += 1;
    }
    let first_word = &line[first_code..word_end];
    let excluded_start = matches!(
        first_word,
        "for"
            | "if"
            | "else"
            | "while"
            | "case"
            | "casex"
            | "casez"
            | "wait"
            | "assert"
            | "parameter"
            | "localparam"
    );

    let mut depth = depth_start;
    let mut semicolons = 0usize;
    let mut top_ops: Vec<(usize, usize)> = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        if !is_code[pos] {
            pos += 1;
            continue;
        }
        match bytes[pos] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b';' => semicolons += 1,
            b'=' if depth == 0 => {
                if let Some(span) = assignment_eq_span(line, &is_code, pos) {
                    top_ops.push(span);
                }
            }
            _ => {}
        }
        pos += 1;
    }
    let end_depth = depth;

    if depth_start != 0
        || end_depth != 0
        || excluded_start
        || semicolons > 1
        || top_ops.len() != 1
    {
        return (None, end_depth);
    }
    let (op_start, op_end) = top_ops[0];

    let mut indent_len = 0usize;
    while indent_len < bytes.len() && matches!(bytes[indent_len], b' ' | b'\t') {
        indent_len += 1;
    }
    if indent_len >= op_start {
        return (None, end_depth);
    }
    let lhs_raw = &line[indent_len..op_start];
    let lhs_trimmed = lhs_raw.trim_end_matches([' ', '\t']);
    if lhs_trimmed.is_empty() {
        return (None, end_depth);
    }
    let lhs_trim_end = indent_len + lhs_trimmed.len();
    let lhs_chars = lhs_trimmed.chars().count();
    (
        Some(AssignLineMatch {
            indent_len,
            lhs_trim_end,
            lhs_chars,
            op_start,
            op_end,
        }),
        end_depth,
    )
}

fn align_assignment_lines(
    lines: &mut [String],
    protected: &[bool],
    has_code: &[bool],
    dialect: Dialect,
) {
    let mut matches: Vec<Option<AssignLineMatch>> = vec![None; lines.len()];
    let mut depth = 0i32;
    for idx in 0..lines.len() {
        if !has_code[idx] {
            matches[idx] = None;
            continue;
        }
        if protected[idx] {
            // Protected lines still update bracket depth using the same
            // lexical rules so an outer multi-line construct disables
            // alignment until it closes.
            let (_, end_depth) = analyze_assignment_line(&lines[idx], depth, dialect);
            depth = end_depth;
            matches[idx] = None;
            continue;
        }
        let (m, end_depth) = analyze_assignment_line(&lines[idx], depth, dialect);
        depth = end_depth;
        matches[idx] = m;
    }

    let mut i = 0usize;
    while i < lines.len() {
        let Some(first) = matches[i] else {
            i += 1;
            continue;
        };
        let indent_len = first.indent_len;
        let indent_string = lines[i][..indent_len].to_string();
        let mut j = i + 1;
        while j < lines.len() {
            let Some(m) = matches[j] else {
                break;
            };
            if m.indent_len != indent_len || lines[j][..m.indent_len] != indent_string {
                break;
            }
            j += 1;
        }
        if j - i >= 2 {
            let mut max_lhs = 0usize;
            for m in matches[i..j].iter().flatten() {
                max_lhs = max_lhs.max(m.lhs_chars);
            }
            for idx in i..j {
                if let Some(m) = matches[idx] {
                    let padding = max_lhs + 1 - m.lhs_chars;
                    let mut new_line = String::with_capacity(lines[idx].len() + padding);
                    new_line.push_str(&lines[idx][..m.lhs_trim_end]);
                    for _ in 0..padding {
                        new_line.push(' ');
                    }
                    new_line.push_str(&lines[idx][m.op_start..m.op_end]);
                    new_line.push_str(&lines[idx][m.op_end..]);
                    lines[idx] = new_line;
                }
            }
        }
        i = j;
    }
}
