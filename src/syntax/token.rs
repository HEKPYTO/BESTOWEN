use rowan::{TextRange, TextSize};

use super::kind::SyntaxKind;

/// A lexed token. Only the kind and length are kept; the text is a slice of
/// the original source, which is what makes the tree lossless and byte ranges
/// exact without copying strings.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Token {
    kind: SyntaxKind,
    len: TextSize,
}

impl Token {
    #[inline]
    pub fn new(kind: SyntaxKind, len: TextSize) -> Self {
        debug_assert!(kind.is_token(), "{kind:?} is not a token kind");
        Token { kind, len }
    }

    #[inline]
    pub fn kind(self) -> SyntaxKind {
        self.kind
    }

    #[inline]
    pub fn len(self) -> TextSize {
        self.len
    }

    #[inline]
    pub fn is(self, kind: SyntaxKind) -> bool {
        self.kind == kind
    }

    #[inline]
    pub fn is_eof(self) -> bool {
        self.kind == SyntaxKind::Eof
    }

    #[inline]
    pub fn is_trivia(self) -> bool {
        self.kind.is_trivia()
    }
}

/// The lexer's product: a token slice plus the source it indexes, so token
/// text and byte ranges are both derivable without re-scanning.
pub struct Lexed<'a> {
    pub src: &'a str,
    /// Non-trivia and trivia alike, in source order. Never empty; always ends
    /// with an `Eof` of length zero.
    pub tokens: Vec<Token>,
    /// Byte offset of each token in `tokens`, plus one past-the-end entry.
    pub offsets: Vec<usize>,
    pub diagnostics: Vec<Diagnostic>,
    /// Carried over from the lexer so the parser does not rebuild it. `None`
    /// means no diagnostic was produced, which is the normal case.
    pub lines: Option<LineIndex>,
}

impl<'a> Lexed<'a> {
    #[inline]
    pub fn len(&self) -> usize {
        self.tokens.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    #[inline]
    pub fn text(&self, i: usize) -> &'a str {
        &self.src[self.offsets[i]..self.offsets[i + 1]]
    }

    #[inline]
    pub fn range(&self, i: usize) -> TextRange {
        TextRange::new(
            TextSize::from(self.offsets[i] as u32),
            TextSize::from(self.offsets[i + 1] as u32),
        )
    }

    #[inline]
    pub fn kind(&self, i: usize) -> SyntaxKind {
        self.tokens[i].kind()
    }

    /// Non-trivia token indices, the only ones a parser looks at.
    pub fn significant_indices(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.tokens.len()).filter(|&i| !self.tokens[i].is_trivia())
    }
}

/// Maps byte offsets to 1-based line and character column, and back.
///
/// The one place a byte offset and a character column meet. The engine works
/// in byte offsets; the protocol and the CLI speak characters, so this is
/// where a position is converted between the two.
///
/// Built once per file and queried by bisection. Reporting a position by
/// counting newlines per diagnostic would be O(n) each, and a fuzzed input can
/// produce thousands of diagnostics, which turns error reporting into O(n^2) --
/// the exact shape that makes a fuzz target time out.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LineIndex {
    /// Byte offset of the first byte of each line. Always begins with 0.
    starts: Vec<u32>,
}

impl LineIndex {
    pub fn new(src: &str) -> Self {
        let mut starts = vec![0u32];
        starts.extend(
            src.bytes()
                .enumerate()
                .filter(|(_, b)| *b == b'\n')
                .map(|(i, _)| i as u32 + 1),
        );
        Self { starts }
    }

    /// The number of lines in the text.
    ///
    /// A file that ends with a newline has an empty last line, and a position
    /// may name it, so the count is one more than the number of newlines. A
    /// position on a line past the last names nothing at all.
    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    /// 1-based line and character column for a byte offset.
    ///
    /// The column counts UTF-16 code units, the unit the protocol and the
    /// CLI both speak, so a multi-byte character before the position counts
    /// once. A byte offset that is not on a character boundary moves down to
    /// the nearest one, so the slice below cannot panic on a fuzzed input.
    pub fn line_col(&self, src: &str, offset: usize) -> (u32, u32) {
        let offset = char_boundary(src, offset);
        let line = match self.starts.binary_search(&(offset as u32)) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let start = self.starts[line] as usize;
        (line as u32 + 1, utf16_len(&src[start..offset]) + 1)
    }

    /// 0-based line index for a byte offset, for callers that want a slice.
    pub fn line_index(&self, src: &str, offset: usize) -> usize {
        self.line_col(src, offset).0 as usize - 1
    }

    /// The inverse of `line_col`: a 1-based line and character column to an
    /// offset.
    ///
    /// The column counts UTF-16 code units. Columns beyond the end of their
    /// line clamp to the line end rather than spilling into the next one,
    /// which is what a client that reports a position past the end of a line
    /// means. A column that lands inside a character stops at that character,
    /// because no byte offset names half of one.
    pub fn offset_of(&self, src: &str, line: u32, column: u32) -> u32 {
        let idx = (line.max(1) - 1) as usize;
        let Some(start) = self.starts.get(idx).copied() else {
            return src.len() as u32;
        };
        let start = start as usize;
        let end = self
            .starts
            .get(idx + 1)
            .map(|&n| n as usize)
            .unwrap_or(src.len());
        let line_text = &src[start..end];
        let trimmed = line_text.trim_end_matches('\n').trim_end_matches('\r');
        (start + char_offset(trimmed, column.max(1) - 1)) as u32
    }
}

/// The number of UTF-16 code units in `text`.
///
/// The protocol counts a position in UTF-16 code units, and every column the
/// server publishes or accepts is counted that way.
fn utf16_len(text: &str) -> u32 {
    text.encode_utf16().count() as u32
}

/// The largest offset at or below `offset` that starts a character.
fn char_boundary(src: &str, offset: usize) -> usize {
    let mut at = offset.min(src.len());
    while at > 0 && !src.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// The byte offset inside `line` of a 0-based UTF-16 column.
///
/// A column past the end of the line clamps to the end, and a column that
/// lands inside a character stops at that character, because no byte offset
/// names half of one.
fn char_offset(line: &str, column: u32) -> usize {
    let mut used = 0u32;
    for (i, c) in line.char_indices() {
        let wide = c.len_utf16() as u32;
        if used + wide > column {
            return i;
        }
        used += wide;
        if used == column {
            return i + c.len_utf8();
        }
    }
    line.len()
}

/// A user-visible problem. An `Error` node with no diagnostic is silent,
/// which is worse than crashing: the user would believe the code was valid.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Diagnostic {
    pub range: TextRange,
    /// 1-based.
    pub line: u32,
    /// 1-based, counted in characters (UTF-16 code units). The protocol
    /// counts a position that way and an editor reads it that way.
    pub column: u32,
    pub message: String,
}

impl Diagnostic {
    pub fn new(range: TextRange, line: u32, column: u32, message: impl Into<String>) -> Self {
        Diagnostic {
            range,
            line,
            column,
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LineIndex;

    /// A byte offset and a character column of the same place agree.
    ///
    /// The column counts characters, so a multi-byte character before the
    /// position is counted once and the offset the column converts back to is
    /// the byte the cursor is really on. The two units differ on this line by
    /// one, which is the whole difference between landing on the call and
    /// landing on the dot in front of it.
    #[test]
    fn a_byte_offset_and_a_character_column_agree() {
        let src = "defmodule A do\n  def héllo(x), do: Helper.run(x)\nend\n";
        let lines = LineIndex::new(src);
        let offset = src.find("run").expect("the call");
        let (line, column) = lines.line_col(src, offset);
        assert_eq!(column, 28, "the column counts characters, not bytes");
        assert_eq!(
            lines.offset_of(src, line, column),
            offset as u32,
            "the column converts back to the byte it names"
        );
    }
}
