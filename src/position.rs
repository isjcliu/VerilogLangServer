use lsp_types::{Position, Range};

/// Precomputed line start byte offsets for UTF-8 to LSP UTF-16 position conversions.
#[derive(Debug, Clone)]
pub struct LineIndex {
    line_starts: Vec<usize>,
    len: usize,
}

impl LineIndex {
    pub fn new(text: &str) -> Self {
        let mut line_starts = vec![0];
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\n' {
                line_starts.push(i + 1);
            }
            i += 1;
        }
        Self {
            line_starts,
            len: text.len(),
        }
    }

    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// Returns the byte range of the line content excluding trailing `\r\n` or `\n`.
    pub fn line_content_range(&self, text: &str, line: usize) -> Option<(usize, usize)> {
        let start = *self.line_starts.get(line)?;
        let raw_end = if line + 1 < self.line_starts.len() {
            self.line_starts[line + 1]
        } else {
            self.len
        };
        let mut end = raw_end;
        let bytes = text.as_bytes();
        if end > start && bytes[end - 1] == b'\n' {
            end -= 1;
            if end > start && bytes[end - 1] == b'\r' {
                end -= 1;
            }
        }
        Some((start, end))
    }

    /// Convert a byte offset in `text` to an LSP UTF-16 `Position`.
    pub fn byte_to_position(&self, text: &str, offset: usize) -> Position {
        let clamped = offset.min(self.len);
        let line = match self.line_starts.binary_search(&clamped) {
            Ok(idx) => idx,
            Err(next) => next.saturating_sub(1),
        };
        let line_start = self.line_starts[line];
        let utf16_col: u32 = text[line_start..clamped]
            .chars()
            .map(|c| c.len_utf16() as u32)
            .sum();
        Position::new(line as u32, utf16_col)
    }

    /// Convert an LSP UTF-16 `Position` to a byte offset in `text`.
    /// Returns `None` if `line` is out of range, `character` exceeds the line's UTF-16 length,
    /// or `character` lands in the middle of a UTF-16 surrogate pair.
    pub fn position_to_byte(&self, text: &str, pos: Position) -> Option<usize> {
        let (line_start, line_end) = self.line_content_range(text, pos.line as usize)?;
        let line_str = &text[line_start..line_end];
        let target_utf16 = pos.character as usize;

        let mut cur_utf16 = 0usize;
        for (byte_idx, ch) in line_str.char_indices() {
            if cur_utf16 == target_utf16 {
                return Some(line_start + byte_idx);
            }
            let ch_len = ch.len_utf16();
            if cur_utf16 + ch_len > target_utf16 {
                // Lands inside a surrogate pair
                return None;
            }
            cur_utf16 += ch_len;
        }

        if cur_utf16 == target_utf16 {
            Some(line_end)
        } else {
            None
        }
    }

    /// Full document range from `(0, 0)` to the exact end position.
    pub fn full_range(&self, text: &str) -> Range {
        let start = Position::new(0, 0);
        let end = self.byte_to_position(text, self.len);
        Range::new(start, end)
    }
}

/// Compute the UTF-16 code unit length of a string slice.
pub fn utf16_len(s: &str) -> u32 {
    s.chars().map(|c| c.len_utf16() as u32).sum()
}
