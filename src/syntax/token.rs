use rowan::{TextRange, TextSize};

use super::kind::SyntaxKind;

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

pub struct Lexed<'a> {
    pub src: &'a str,
    pub tokens: Vec<Token>,
    pub offsets: Vec<usize>,
    pub diagnostics: Vec<Diagnostic>,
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

    pub fn significant_indices(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.tokens.len()).filter(|&i| !self.tokens[i].is_trivia())
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LineIndex {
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

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    pub fn line_col(&self, src: &str, offset: usize) -> (u32, u32) {
        let offset = char_boundary(src, offset);
        let line = match self.starts.binary_search(&(offset as u32)) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let start = self.starts[line] as usize;
        (line as u32 + 1, utf16_len(&src[start..offset]) + 1)
    }

    pub fn line_index(&self, src: &str, offset: usize) -> usize {
        self.line_col(src, offset).0 as usize - 1
    }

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

fn utf16_len(text: &str) -> u32 {
    text.encode_utf16().count() as u32
}

fn char_boundary(src: &str, offset: usize) -> usize {
    let mut at = offset.min(src.len());
    while at > 0 && !src.is_char_boundary(at) {
        at -= 1;
    }
    at
}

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

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Diagnostic {
    pub range: TextRange,
    pub line: u32,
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
