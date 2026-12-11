//! Source text helpers: the identifier under the cursor, and converting between byte offsets
//! and LSP positions (UTF-16 columns).

use lsp_types::{Position, Range};

/// Returns the byte range of the identifier at or directly before `offset`.
pub(crate) fn identifier_at(text: &str, offset: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    let offset = offset.min(bytes.len());
    let mut start = offset;
    while start > 0 && is_identifier_byte(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = offset;
    while end < bytes.len() && is_identifier_byte(bytes[end]) {
        end += 1;
    }
    (start < end && !bytes[start].is_ascii_digit()).then(|| &text[start..end])
}

pub(crate) fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Maps byte offsets of a text to LSP positions and back.
pub(crate) struct LineIndex<'a> {
    text: &'a str,
    line_starts: Vec<usize>,
}

impl<'a> LineIndex<'a> {
    pub(crate) fn new(text: &'a str) -> Self {
        let mut line_starts = vec![0];
        line_starts.extend(text.match_indices('\n').map(|(index, _)| index + 1));
        Self { text, line_starts }
    }

    pub(crate) fn position(&self, offset: usize) -> Position {
        let line = self.line_starts.partition_point(|&start| start <= offset) - 1;
        let column = self.text[self.line_starts[line]..offset]
            .encode_utf16()
            .count();
        Position::new(line as u32, column as u32)
    }

    pub(crate) fn range(&self, start: usize, end: usize) -> Range {
        Range::new(self.position(start), self.position(end))
    }

    pub(crate) fn offset(&self, position: Position) -> Option<usize> {
        let line = position.line as usize;
        let start = *self.line_starts.get(line)?;
        let end = self
            .line_starts
            .get(line + 1)
            .copied()
            .unwrap_or(self.text.len());
        let mut units = 0;
        for (index, character) in self.text[start..end].char_indices() {
            if units >= position.character as usize {
                return Some(start + index);
            }
            units += character.len_utf16();
        }
        Some(end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_utf16_positions() {
        let text = "ä😀x\nfoo";
        let lines = LineIndex::new(text);
        let x = text.find('x').unwrap();
        assert_eq!(lines.position(x), Position::new(0, 3));
        assert_eq!(lines.offset(Position::new(0, 3)), Some(x));
        assert_eq!(lines.offset(Position::new(1, 1)), Some(text.len() - 2));
    }

    #[test]
    fn finds_identifiers() {
        let text = "call(Java_a_B_c, x)";
        assert_eq!(identifier_at(text, 7), Some("Java_a_B_c"));
        assert_eq!(identifier_at(text, 15), Some("Java_a_B_c"));
        assert_eq!(identifier_at(text, 4), Some("call"));
    }
}
