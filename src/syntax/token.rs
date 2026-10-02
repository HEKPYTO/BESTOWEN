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

/// Maps byte offsets to 1-based line and column.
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

    /// 1-based line and column for a byte offset.
    pub fn line_col(&self, src: &str, offset: usize) -> (u32, u32) {
        let offset = offset.min(src.len()) as u32;
        let line = match self.starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        (line as u32 + 1, offset - self.starts[line] + 1)
    }

    /// 0-based line index for a byte offset, for callers that want a slice.
    pub fn line_index(&self, src: &str, offset: usize) -> usize {
        self.line_col(src, offset).0 as usize - 1
    }

    /// The inverse of `line_col`: a 1-based line and byte column to an offset.
    ///
    /// Columns beyond the end of their line clamp to the line end rather than
    /// spilling into the next one, which is what a client that reports a
    /// position past the end of a line means.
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
        let col = (column.max(1) - 1) as usize;
        (start + col.min(trimmed.len())) as u32
    }
}

/// A user-visible problem. An `Error` node with no diagnostic is silent,
/// which is worse than crashing: the user would believe the code was valid.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Diagnostic {
    pub range: TextRange,
    /// 1-based.
    pub line: u32,
    /// 1-based, counted in bytes. Editors convert; we do not guess widths.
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
