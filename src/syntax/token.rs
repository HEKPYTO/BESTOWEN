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

/// A user-visible problem. An `Error` node with no diagnostic would be silent,
/// which is worse than crashing: the user would believe the code was valid.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Diagnostic {
    pub range: TextRange,
    pub message: String,
}

impl Diagnostic {
    pub fn new(range: TextRange, message: impl Into<String>) -> Self {
        Diagnostic {
            range,
            message: message.into(),
        }
    }
}
