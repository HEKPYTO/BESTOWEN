use rowan::{TextRange, TextSize};

use super::kind::SyntaxKind::{self, *};
use super::token::{Diagnostic, Lexed, LineIndex, Token};

pub fn lex(src: &str) -> Lexed<'_> {
    let mut lexer = Lexer::new(src);
    let mut tokens = Vec::with_capacity(src.len() / 4 + 8);
    let mut offsets = Vec::with_capacity(src.len() / 4 + 9);
    offsets.push(0);

    loop {
        let start = lexer.pos;
        let kind = lexer.next_token();
        debug_assert!(
            kind == Eof || lexer.pos > start || (kind == Error && lexer.pos == src.len()),
            "lexer stalled at byte {start}; every token must consume input or end at EOF"
        );
        offsets.push(lexer.pos);
        tokens.push(Token::new(kind, TextSize::from((lexer.pos - start) as u32)));
        if kind == Eof {
            break;
        }
    }

    Lexed {
        src,
        tokens,
        offsets,
        diagnostics: lexer.diagnostics,
        lines: lexer.lines,
    }
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    diagnostics: Vec<Diagnostic>,
    lines: Option<LineIndex>,
    interp_depth: usize,
    brace_depth: usize,
    resume: Vec<(u8, bool, usize)>,
    pending: Vec<(u8, bool)>,
    eof_hole_reported: bool,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Lexer {
            src,
            pos: 0,
            interp_depth: 0,
            brace_depth: 0,
            resume: Vec::new(),
            pending: Vec::new(),
            eof_hole_reported: false,
            diagnostics: Vec::new(),
            lines: None,
        }
    }

    #[inline]
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.rest().as_bytes().first().copied()
    }

    fn starts_with_heredoc(&self, quote: u8) -> bool {
        self.peek_at(1) == Some(quote) && self.peek_at(2) == Some(quote)
    }

    #[inline]
    fn peek_at(&self, n: usize) -> Option<u8> {
        self.rest().as_bytes().get(n).copied()
    }

    #[inline]
    fn starts_with(&self, s: &str) -> bool {
        self.rest().starts_with(s)
    }

    #[inline]
    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += if b < 0x80 {
            1
        } else {
            self.rest().chars().next().map_or(1, char::len_utf8)
        };
        Some(b)
    }

    #[inline]
    fn bump_char(&mut self) {
        let _ = self.bump();
    }

    fn error(&mut self, start: usize, message: impl Into<std::string::String>) {
        let lines = self.lines.get_or_insert_with(|| LineIndex::new(self.src));
        let (line, column) = lines.line_col(self.src, start);
        self.diagnostics.push(Diagnostic::new(
            TextRange::new(
                TextSize::from(start as u32),
                TextSize::from(self.pos as u32),
            ),
            line,
            column,
            message,
        ));
    }

    fn next_token(&mut self) -> SyntaxKind {
        let start = self.pos;
        let Some(b) = self.peek() else {
            if self.interp_depth > 0 && !self.eof_hole_reported {
                self.eof_hole_reported = true;
                let hole = self.resume.last().map_or(self.pos, |&(_, _, start)| start);
                self.error(hole, "unterminated interpolation");
                return Error;
            }
            self.pos = self.src.len();
            return Eof;
        };

        if let Some((quote, heredoc)) = self.pending.pop() {
            if heredoc {
                let _ = self.scan_sigil_heredoc_interpolating(quote, false);
                return Heredoc;
            }
            let depth_before = self.interp_depth;
            let _ = self.scan_to_closing_quote(quote, true);
            if self.interp_depth != depth_before {
                return Heredoc;
            }
            return if self.takes_key_colon() {
                Identifier
            } else {
                String
            };
        }

        if self.interp_depth > 0 {
            match b {
                b'{' => {
                    self.bump();
                    self.brace_depth += 1;
                    return LCurly;
                }
                b'}' if self.brace_depth > 0 => {
                    self.bump();
                    self.brace_depth -= 1;
                    return RCurly;
                }
                b'}' => {
                    self.bump();
                    self.interp_depth -= 1;
                    self.brace_depth = 0;
                    if let Some((quote, heredoc, _)) = self.resume.pop() {
                        self.pending.push((quote, heredoc));
                    }
                    return InterpolationClose;
                }
                _ => {}
            }
        }

        let kind = match b {
            b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c => {
                self.skip_whitespace();
                Whitespace
            }
            b'#' => self.lex_comment(),
            b'"' => self.lex_quoted(b'"'),
            b'\'' => self.lex_quoted(b'\''),
            b'?' => self.lex_char(),
            b':' => self.lex_atom(),
            b'~' => self.lex_sigil(false),
            b'0'..=b'9' => self.lex_number(),
            _ if is_ident_start(b) => self.lex_identifier(),
            _ => self.lex_operator(),
        };

        if kind != Eof && self.pos == start {
            self.bump();
            self.error(start, format!("unexpected character {:?}", b as char));
            return Error;
        }
        kind
    }

    fn skip_whitespace(&mut self) {
        while matches!(
            self.peek(),
            Some(b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c)
        ) {
            self.pos += 1;
        }
    }

    fn lex_comment(&mut self) -> SyntaxKind {
        let start = self.pos;
        self.pos += 1;
        if start == 0 && self.rest().starts_with('!') {
            self.bump();
            while !matches!(self.peek(), Some(b'\n') | None) {
                self.bump();
            }
            return Shebang;
        }
        while !matches!(self.peek(), Some(b'\n') | None) {
            self.bump();
        }
        Comment
    }

    fn lex_number(&mut self) -> SyntaxKind {
        let start = self.pos;
        let mut is_float = false;

        if self.peek() == Some(b'0')
            && matches!(
                self.peek_at(1),
                Some(b'x' | b'X' | b'o' | b'O' | b'b' | b'B')
            )
        {
            let radix = match self.peek_at(1) {
                Some(b'x' | b'X') => 16,
                Some(b'o' | b'O') => 8,
                _ => 2,
            };
            self.bump();
            self.bump();
            while matches!(self.peek(), Some(c) if c == b'_' || (c as char).is_digit(radix)) {
                self.bump();
            }
            return self.finish_number(start, is_float);
        }

        while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == b'_') {
            self.bump();
        }

        if self.peek() == Some(b'.') && matches!(self.peek_at(1), Some(c) if c.is_ascii_digit()) {
            is_float = true;
            self.bump();
            while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == b'_') {
                self.bump();
            }
        }

        if matches!(self.peek(), Some(b'e' | b'E')) {
            let after = self.peek_at(1);
            let exponent = match after {
                Some(c) if c.is_ascii_digit() => true,
                Some(b'+' | b'-') => matches!(self.peek_at(2), Some(c) if c.is_ascii_digit()),
                _ => false,
            };
            if exponent {
                is_float = true;
                self.bump();
                if matches!(self.peek(), Some(b'+' | b'-')) {
                    self.bump();
                }
                while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == b'_') {
                    self.bump();
                }
            }
        }

        self.finish_number(start, is_float)
    }

    fn finish_number(&mut self, start: usize, is_float: bool) -> SyntaxKind {
        if matches!(self.peek(), Some(b) if is_ident_continue(b) && b != b'_') {
            while matches!(self.peek(), Some(b) if is_ident_continue(b) || b == b'.') {
                self.bump();
            }
            self.error(start, "invalid number literal");
            return Error;
        }
        if self.src[start..self.pos].trim_matches('_').is_empty() {
            self.error(start, "invalid number literal");
            return Error;
        }
        if is_float {
            Float
        } else {
            Int
        }
    }

    fn lex_identifier(&mut self) -> SyntaxKind {
        let start = self.pos;
        if self.peek().is_none() {
            self.error(start, "unexpected end of input");
            return Error;
        }
        self.bump_char();

        let is_alias = self.src[start..self.pos]
            .chars()
            .next()
            .is_some_and(|c| c.is_uppercase());
        if is_alias {
            self.lex_dotted_alias();
            if self.takes_key_colon() {
                return Identifier;
            }
            return Alias;
        }

        loop {
            match self.peek() {
                Some(b) if is_ident_continue(b) => {
                    if b >= 0x80 {
                        self.bump_char()
                    } else {
                        self.bump();
                    }
                }
                Some(b'.') if matches!(self.peek_at(1), Some(c) if c.is_ascii_uppercase()) => {
                    self.bump();
                    self.bump();
                }
                Some(b'?' | b'!') => {
                    self.bump();
                    break;
                }
                _ => break,
            }
        }

        if self.takes_key_colon() {
            return Identifier;
        }

        let text = &self.src[start..self.pos];
        keyword_kind(text).unwrap_or(Identifier)
    }

    fn takes_key_colon(&mut self) -> bool {
        if self.peek() == Some(b':') && self.peek_at(1) != Some(b':') {
            self.bump();
            true
        } else {
            false
        }
    }

    fn lex_dotted_alias(&mut self) {
        loop {
            match self.peek() {
                Some(b) if is_ident_continue(b) => {
                    if b >= 0x80 {
                        self.bump_char()
                    } else {
                        self.bump();
                    }
                }
                Some(b'.') if matches!(self.peek_at(1), Some(c) if c.is_ascii_uppercase()) => {
                    self.bump();
                    self.bump();
                }
                Some(b'?' | b'!') => {
                    self.bump();
                    break;
                }
                _ => break,
            }
        }
    }

    fn lex_atom(&mut self) -> SyntaxKind {
        let start = self.pos;

        if self.starts_with("::") {
            self.pos += 2;
            return Type;
        }
        self.bump();

        match self.peek() {
            Some(b'"') | Some(b'\'') => {
                let Some(quote) = self.bump() else {
                    self.error(start, "unexpected end of input after `:`");
                    return Error;
                };
                if !self.scan_to_closing_quote(quote, false) {
                    self.error(start, "unterminated atom literal");
                    return Error;
                }
                Atom
            }
            Some(b) if is_ident_start(b) => {
                if b.is_ascii_uppercase() {
                    self.lex_dotted_alias();
                } else {
                    loop {
                        match self.peek() {
                            Some(c) if is_ident_continue(c) || c == b'@' => {
                                if c >= 0x80 {
                                    self.bump_char()
                                } else {
                                    self.bump();
                                }
                            }
                            Some(b'?' | b'!') => {
                                self.bump();
                                break;
                            }
                            _ => break,
                        }
                    }
                }
                Atom
            }
            Some(b'{') if self.peek_at(1) == Some(b'}') => {
                self.bump();
                self.bump();
                Atom
            }
            Some(b'\\') => {
                self.bump();
                match self.peek() {
                    None => {
                        self.error(start, "invalid atom literal");
                        return Error;
                    }
                    Some(b'x' | b'u' | b'^' | b'0'..=b'7') => {
                        if !self.scan_escape() {
                            self.error(start, "invalid atom literal");
                            return Error;
                        }
                    }
                    Some(_) => {
                        self.bump();
                    }
                }
                Atom
            }
            Some(_) => {
                let run = self.rest().as_bytes();
                let width = (1..=4.min(run.len()))
                    .rev()
                    .find(|&n| classify_operator(&run[..n]).is_some());
                let Some(mut width) = width else {
                    return Colon;
                };
                if width >= 2 && run.get(width - 2..width) == Some(b"<<") {
                    while run.get(width) == Some(&b'>') {
                        width += 1;
                    }
                }
                let braces = run.get(width..width + 2) == Some(b"{}");
                self.pos += width;
                if braces {
                    self.pos += 2;
                }
                self.takes_key_colon();
                Atom
            }
            None => {
                self.error(start, "unexpected end of input after ':'");
                Error
            }
        }
    }

    fn lex_char(&mut self) -> SyntaxKind {
        let start = self.pos;
        self.bump();

        let Some(b) = self.peek() else {
            self.error(start, "unterminated character literal");
            return Error;
        };

        if b == b'?' {
            self.bump();
            return Char;
        }

        if b == b'\\' {
            self.bump();
            if !self.scan_escape() {
                self.error(start, "unterminated character literal");
                return Error;
            }
            return Char;
        }

        self.bump_char();
        Char
    }

    fn scan_escape(&mut self) -> bool {
        let Some(b) = self.bump() else { return false };
        match b {
            b'x' => {
                for _ in 0..2 {
                    if self.bump().is_none() {
                        return false;
                    }
                }
            }
            b'u' => {
                if self.peek() == Some(b'{') {
                    self.bump();
                    loop {
                        match self.bump() {
                            None => return false,
                            Some(b'}') => break,
                            Some(_) => {}
                        }
                    }
                } else {
                    for _ in 0..4 {
                        if self.bump().is_none() {
                            return false;
                        }
                    }
                }
            }
            b'0'..=b'7' => {
                for _ in 0..2 {
                    match self.peek() {
                        Some(d) if (b'0'..=b'7').contains(&d) => {
                            self.bump();
                        }
                        _ => break,
                    }
                }
            }
            b'^' if self.bump().is_none() => {
                return false;
            }
            _ => {}
        }
        true
    }

    fn lex_quoted(&mut self, quote: u8) -> SyntaxKind {
        let start = self.pos;

        if self.peek_at(1) == Some(quote) && self.peek_at(2) == Some(quote) {
            self.pos += 3;
            let closed = self.scan_sigil_heredoc_interpolating(quote, false);

            if !closed {
                self.error(start, "unterminated heredoc");
            }
            return Heredoc;
        }

        self.bump();
        let closed = self.scan_to_closing_quote(quote, true);
        if !closed {
            self.error(start, "unterminated string literal");
            return Error;
        }
        if self.interp_depth > 0 {
            return if quote == b'\'' { Charlist } else { String };
        }
        if self.takes_key_colon() {
            return Identifier;
        }
        if quote == b'\'' {
            Charlist
        } else {
            String
        }
    }

    fn scan_to_closing_quote(&mut self, quote: u8, split_holes: bool) -> bool {
        loop {
            match self.peek() {
                None => return false,
                Some(b'\\') => {
                    self.bump();
                    if !self.scan_escape() {
                        return false;
                    }
                }
                Some(b) if b == quote => {
                    self.bump();
                    return true;
                }
                Some(b'#') if self.peek_at(1) == Some(b'{') => {
                    if split_holes {
                        let hole = self.pos;
                        self.bump();
                        self.bump();
                        self.resume.push((quote, false, hole));
                        self.interp_depth += 1;
                        return true;
                    }
                    self.bump();
                    self.bump();
                    if !self.scan_interpolation() {
                        return false;
                    }
                }
                Some(b) => {
                    if b >= 0x80 {
                        self.bump_char()
                    } else {
                        self.bump();
                    }
                }
            }
        }
    }

    fn skip_quoted_inline(&mut self, quote: u8) -> bool {
        loop {
            match self.peek() {
                None => return false,
                Some(b'\\') => {
                    self.bump();
                    if self.bump().is_none() {
                        return false;
                    }
                }
                Some(b'#') if self.peek_at(1) == Some(b'{') => {
                    self.bump();
                    self.bump();
                    if !self.scan_interpolation() {
                        return false;
                    }
                }
                Some(b) if b == quote => {
                    self.bump();
                    return true;
                }
                Some(b) => {
                    if b >= 0x80 {
                        self.bump_char();
                    } else {
                        self.bump();
                    }
                }
            }
        }
    }

    fn scan_interpolation(&mut self) -> bool {
        let mut depth = 0usize;
        loop {
            match self.peek() {
                None => return false,
                Some(b'{') => {
                    depth += 1;
                    self.bump();
                }
                Some(b'}') => {
                    self.bump();
                    if depth == 0 {
                        return true;
                    }
                    depth -= 1;
                }
                Some(q @ (b'"' | b'\'')) if self.starts_with_heredoc(q) => {
                    self.pos += 3;
                    if !self.scan_sigil_heredoc_interpolating(q, true) {
                        return false;
                    }
                }
                Some(b'"') => {
                    self.bump();
                    if !self.skip_quoted_inline(b'"') {
                        return false;
                    }
                }
                Some(b'\'') => {
                    self.bump();
                    if !self.skip_quoted_inline(b'\'') {
                        return false;
                    }
                }
                Some(b'#') if self.peek_at(1) == Some(b'{') => {
                    self.bump();
                    self.bump();
                    if !self.scan_interpolation() {
                        return false;
                    }
                }
                Some(b'~') if matches!(self.peek_at(1), Some(c) if is_ident_start(c)) => {
                    let save = self.pos;
                    if !self.skip_sigil() {
                        self.pos = save;
                        self.bump();
                    }
                }
                Some(b) => {
                    if b >= 0x80 {
                        self.bump_char()
                    } else {
                        self.bump();
                    }
                }
            }
        }
    }

    fn scan_heredoc(&mut self, quote: u8) -> bool {
        let delim = [quote, quote, quote];
        let mut at_line_start = false;
        let mut saw_newline = false;

        loop {
            match self.peek() {
                None => return false,
                Some(b'\n') => {
                    self.bump();
                    at_line_start = true;
                    saw_newline = true;
                }
                Some(b' ' | b'\t' | b'\r') => {
                    self.bump();
                }
                Some(_) => {
                    if self.rest().as_bytes().starts_with(&delim) && (at_line_start || !saw_newline)
                    {
                        self.pos += 3;
                        return true;
                    }
                    at_line_start = false;
                    self.bump_char();
                }
            }
        }
    }

    fn lex_sigil(&mut self, inline: bool) -> SyntaxKind {
        let start = self.pos;
        self.bump();

        let name_start = self.pos;
        let Some(first) = self.peek() else {
            self.error(start, "unexpected end of input after '~'");
            return Error;
        };

        let interpolates = if first.is_ascii_lowercase() {
            self.bump();
            true
        } else if first.is_ascii_uppercase() {
            self.bump();
            while matches!(self.peek(), Some(c) if c.is_ascii_uppercase() || c.is_ascii_digit()) {
                self.bump();
            }
            false
        } else {
            self.error(start, "invalid sigil name");
            self.bump_char();
            return Error;
        };
        debug_assert!(self.pos > name_start);

        let Some(delim) = self.peek() else {
            self.error(start, "unexpected end of input in sigil name");
            return Error;
        };

        let closing = match delim {
            b'(' | b'[' | b'{' | b'<' => {
                self.bump();
                match delim {
                    b'(' => b')',
                    b'[' => b']',
                    b'{' => b'}',
                    _ => b'>',
                }
            }
            b'/' | b'|' | b'"' | b'\'' => {
                self.bump();
                delim
            }
            _ => {
                self.error(start, "invalid sigil delimiter");
                self.bump_char();
                return Error;
            }
        };

        if (delim == b'"' || delim == b'\'')
            && self.peek() == Some(delim)
            && self.peek_at(1) == Some(delim)
        {
            self.pos += 2;
            let depth_before = self.interp_depth;
            let closed = if interpolates {
                self.scan_sigil_heredoc_interpolating(delim, inline)
            } else {
                self.scan_heredoc(delim)
            };
            if !closed {
                self.error(start, "unterminated sigil heredoc");
            }
            if self.interp_depth == depth_before {
                self.scan_modifiers();
            }
            return Sigil;
        }

        let closed = if interpolates {
            self.scan_sigil_interpolating(closing)
        } else {
            self.scan_sigil_raw(closing)
        };
        if !closed {
            self.error(start, "unterminated sigil");
            return Error;
        }
        self.scan_modifiers();
        Sigil
    }

    fn scan_sigil_raw(&mut self, closing: u8) -> bool {
        loop {
            match self.peek() {
                None => return false,
                Some(b'\\') => {
                    self.bump();
                    if self.bump().is_none() {
                        return false;
                    }
                }
                Some(b) if b == closing => {
                    self.bump();
                    return true;
                }
                Some(b) => {
                    if b >= 0x80 {
                        self.bump_char()
                    } else {
                        self.bump();
                    }
                }
            }
        }
    }

    fn scan_sigil_interpolating(&mut self, closing: u8) -> bool {
        loop {
            match self.peek() {
                None => return false,
                Some(b'\\') => {
                    self.bump();
                    if self.bump().is_none() {
                        return false;
                    }
                }
                Some(b'#') if self.peek_at(1) == Some(b'{') => {
                    self.bump();
                    self.bump();
                    if !self.scan_interpolation() {
                        return false;
                    }
                }
                Some(b) if b == closing => {
                    self.bump();
                    return true;
                }
                Some(b) => {
                    if b >= 0x80 {
                        self.bump_char()
                    } else {
                        self.bump();
                    }
                }
            }
        }
    }

    fn scan_sigil_heredoc_interpolating(&mut self, quote: u8, inline: bool) -> bool {
        let delim = [quote, quote, quote];
        let mut at_line_start = false;
        let mut saw_newline = false;
        loop {
            match self.peek() {
                None => return false,
                Some(b'\n') => {
                    self.bump();
                    at_line_start = true;
                    saw_newline = true;
                }
                Some(b' ' | b'\t' | b'\r') => {
                    self.bump();
                }
                Some(_) => {
                    if self.rest().as_bytes().starts_with(&delim) && (at_line_start || !saw_newline)
                    {
                        self.pos += 3;
                        return true;
                    }
                    at_line_start = false;
                    if self.peek() == Some(b'\\') {
                        self.bump();
                        if self.peek() != Some(b'\n') {
                            self.bump_char();
                        }
                        continue;
                    }
                    if self.starts_with("#{") {
                        if inline {
                            self.pos += 2;
                            if !self.scan_interpolation() {
                                return false;
                            }
                        } else {
                            let hole = self.pos;
                            self.pos += 2;
                            self.resume.push((quote, true, hole));
                            self.interp_depth += 1;
                            return true;
                        }
                    } else {
                        self.bump_char();
                    }
                }
            }
        }
    }

    fn skip_sigil(&mut self) -> bool {
        let save = self.pos;
        let save_diags = self.diagnostics.len();
        let kind = self.lex_sigil(true);
        if kind == Error {
            self.pos = save;
            self.diagnostics.truncate(save_diags);
            return false;
        }
        true
    }

    fn scan_modifiers(&mut self) {
        while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || c == b'_') {
            self.bump();
        }
    }

    fn lex_operator(&mut self) -> SyntaxKind {
        let start = self.pos;

        if self.peek() == Some(b'\\') {
            if self.peek_at(1) == Some(b'\\') {
                self.pos += 2;
                return InMatch;
            }
            self.bump();
            self.error(start, "unexpected '\\'");
            return Error;
        }

        let bytes = self.rest().as_bytes();
        for width in (1..=bytes.len().min(4)).rev() {
            if let Some(kind) = classify_operator(&bytes[..width]) {
                self.pos += width;
                if kind.may_be_key() && self.takes_key_colon() {
                    return Identifier;
                }
                return kind;
            }
        }

        let ch = self.rest().chars().next().unwrap_or('\0');
        let run: std::string::String = self.rest().chars().take(4).collect();
        self.bump_char();
        if ch.is_ascii() && is_operator_byte(ch as u8) {
            self.error(start, format!("invalid operator {run:?}"));
        } else {
            self.error(start, format!("unexpected character {ch:?}"));
        }
        Error
    }
}

fn classify_operator(bytes: &[u8]) -> Option<SyntaxKind> {
    Some(match bytes {
        b"..//" => Range,
        b"===" | b"!==" => Comp,
        b"..." => Ellipsis,
        b"+++" | b"---" => Concat,
        b"&&&" => And,
        b"|||" => Or,
        b"^^^" => Xor,
        b"~~~" => Unary,
        b"<<<" | b">>>" | b"<<~" | b"~>>" | b"<~>" | b"<|>" => Arrow,
        b"<<" => LBitstring,
        b">>" => RBitstring,
        b"==" | b"!=" | b"=~" => Comp,
        b"<=" | b">=" => Rel,
        b"&&" => And,
        b"||" => Or,
        b"++" | b"--" | b"<>" => Concat,
        b".." => Range,
        b"//" => Ternary,
        b"**" => Power,
        b"->" => Stab,
        b"<-" => InMatch,
        b"::" => Type,
        b"|>" => Pipe,
        b"=>" => Assoc,
        b"<~" | b"~>" => Arrow,
        b"+" | b"-" => Dual,
        b"*" | b"/" => Mult,
        b"!" | b"^" => Unary,
        b"@" => At,
        b"." => Dot,
        b"," => Comma,
        b";" => Semicolon,
        b"(" => LParen,
        b")" => RParen,
        b"[" => LBracket,
        b"]" => RBracket,
        b"{" => LCurly,
        b"}" => RCurly,
        b"&" => Capture,
        b"<" | b">" => Rel,
        b"=" => Match,
        b"%" | b"%%" => Percent,
        b"|" => Cons,
        _ => return None,
    })
}

#[inline]
fn is_operator_byte(b: u8) -> bool {
    matches!(
        b,
        b'+' | b'-' | b'*' | b'/' | b'<' | b'>' | b'=' | b'!' | b'^' | b'&' | b'|' | b'~' | b'.'
    )
}

#[inline]
pub fn is_ident_start(b: u8) -> bool {
    b == b'_' || b.is_ascii_alphabetic() || b >= 0x80
}

#[inline]
pub fn is_ident_continue(b: u8) -> bool {
    b == b'_' || b.is_ascii_alphanumeric() || b >= 0x80
}

fn keyword_kind(text: &str) -> Option<SyntaxKind> {
    Some(match text {
        "fn" => Fn,
        "do" => Do,
        "end" => End,
        "after" => After,
        "else" => Else,
        "catch" => Catch,
        "rescue" => Rescue,
        "true" => True,
        "false" => False,
        "nil" => Nil,
        "when" => When,
        "and" => And,
        "or" => Or,
        "not" => Not,
        "in" => In,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<SyntaxKind> {
        let lexed = lex(src);
        lexed
            .tokens
            .iter()
            .map(|t| t.kind())
            .filter(|k| !k.is_trivia() && *k != Eof)
            .collect()
    }

    fn texts(src: &str) -> Vec<std::string::String> {
        let lexed = lex(src);
        (0..lexed.len())
            .filter(|&i| !lexed.tokens[i].is_trivia() && lexed.kind(i) != Eof)
            .map(|i| lexed.text(i).to_string())
            .collect()
    }

    #[test]
    fn round_trips_every_byte() {
        for src in ["", "a", "  a  ", "# hi\n", "\"s\"", ":atom", "1_000", "?a"] {
            let lexed = lex(src);
            let mut rebuilt = std::string::String::new();
            for i in 0..lexed.len() {
                rebuilt.push_str(lexed.text(i));
            }
            assert_eq!(rebuilt, src, "lexer lost bytes in {src:?}");
        }
    }

    #[test]
    fn always_terminates_and_ends_with_eof() {
        let base =
            "defmodule A do\n  @moduledoc \"\"\"\n  hi #{x}\n  \"\"\"\n  def f(x), do: x\nend\n";
        for n in 0..=base.len() {
            let (src, _) = base.split_at(n);
            if !src.is_char_boundary(n) {
                continue;
            }
            let lexed = lex(src);
            assert!(lexed.tokens.last().unwrap().is_eof(), "no Eof for {src:?}");
        }
        for src in [
            "~", "?", ":", "\\", "\"", "~r/", "#{", "a.", "0x", "~S\"\"\"",
        ] {
            let lexed = lex(src);
            assert!(lexed.tokens.last().unwrap().is_eof(), "no Eof for {src:?}");
        }
    }

    #[test]
    fn identifiers_and_aliases_split_on_the_first_byte() {
        assert_eq!(kinds("foo"), [Identifier]);
        assert_eq!(kinds("_foo"), [Identifier]);
        assert_eq!(kinds("Foo"), [Alias]);
        assert_eq!(kinds("valid?"), [Identifier]);
        assert_eq!(kinds("save!"), [Identifier]);
        assert_eq!(kinds("Foo.Bar"), [Alias]);
        assert_eq!(kinds("foo.bar"), [Identifier, Dot, Identifier]);
    }

    #[test]
    fn soft_keywords_are_identifiers_when_used_as_keys() {
        assert_eq!(kinds("[do: 1]"), [LBracket, Identifier, Int, RBracket]);
        assert_eq!(texts("[do: 1]"), ["[", "do:", "1", "]"]);
        assert_eq!(
            kinds("alias Foo, in: x"),
            [Identifier, Alias, Comma, Identifier, Identifier]
        );
        assert_eq!(kinds("a in b"), [Identifier, In, Identifier]);
        assert_eq!(kinds("a when b"), [Identifier, When, Identifier]);
        assert_eq!(kinds("not a"), [Not, Identifier]);
        assert_eq!(kinds("a::b"), [Identifier, Type, Identifier]);
    }

    #[test]
    fn numbers_do_not_eat_the_range_operator() {
        assert_eq!(kinds("1..2"), [Int, Range, Int]);
        assert_eq!(kinds("1.5"), [Float]);
        assert_eq!(kinds("1.0e-10"), [Float]);
        assert_eq!(kinds("0xFF"), [Int]);
        assert_eq!(kinds("0b1010"), [Int]);
        assert_eq!(kinds("1_000_000"), [Int]);
        assert_eq!(kinds("123abc"), [Error]);
    }

    #[test]
    fn operators_match_longest_first() {
        assert_eq!(kinds("..//"), [Range]);
        assert_eq!(kinds(".."), [Range]);
        assert_eq!(kinds("//"), [Ternary]);
        assert_eq!(kinds("==="), [Comp]);
        assert_eq!(kinds("=="), [Comp]);
        assert_eq!(kinds("&&&"), [And]);
        assert_eq!(kinds("&&"), [And]);
        assert_eq!(kinds("<<<"), [Arrow]);
        assert_eq!(kinds("<~>"), [Arrow]);
        assert_eq!(kinds("<|>"), [Arrow]);
        assert_eq!(kinds("\\\\"), [InMatch]);
    }

    #[test]
    fn every_shape_of_keyword_key_takes_its_colon() {
        for (src, want) in [
            ("[&&&: 2]", "&&&:"),
            ("[|||: 2]", "|||:"),
            ("[<<<: 2]", "<<<:"),
            (r#"["ecto.create": []]"#, r#""ecto.create":"#),
            ("[Engine: []]", "Engine:"),
            ("[do: 1]", "do:"),
        ] {
            let l = lex(src);
            let key = l.text(l.significant_indices().nth(1).unwrap());
            assert_eq!(key, want, "wrong key token for {src:?}");
        }
    }

    #[test]
    fn step_range_and_bitstrings_split_correctly() {
        assert_eq!(kinds("1..6//1"), [Int, Range, Int, Ternary, Int]);
        assert_eq!(kinds("1//-1"), [Int, Ternary, Dual, Int]);
        assert_eq!(kinds("1//1"), [Int, Ternary, Int]);
        assert_eq!(kinds("<<>>"), [LBitstring, RBitstring]);
        assert_eq!(
            kinds("x = <<1, 2>>"),
            [Identifier, Match, LBitstring, Int, Comma, Int, RBitstring]
        );
        assert_eq!(
            kinds("a<<<>>b"),
            [Identifier, Arrow, RBitstring, Identifier]
        );
        assert_eq!(kinds("|>>"), [Pipe, Rel]);
        assert_eq!(
            kinds("for <<chunk::binary-size(n) <- head>>, do: chunk"),
            [
                Identifier, LBitstring, Identifier, Type, Identifier, Dual, Identifier, LParen,
                Identifier, RParen, InMatch, Identifier, RBitstring, Comma, Identifier, Identifier
            ]
        );
    }

    #[test]
    fn a_delimiter_never_takes_the_colon_of_the_value_after_it() {
        assert_eq!(kinds("{:a}"), [LCurly, Atom, RCurly]);
        assert_eq!(kinds("{a: 1}"), [LCurly, Identifier, Int, RCurly]);
        assert_eq!(kinds("{}"), [LCurly, RCurly]);
        assert_eq!(kinds("(a: 1)"), [LParen, Identifier, Int, RParen]);
        assert_eq!(kinds("[a: 1]"), [LBracket, Identifier, Int, RBracket]);
        assert_eq!(kinds("%{a: 1}"), [Percent, LCurly, Identifier, Int, RCurly]);
        assert_eq!(kinds("%Foo{}"), [Percent, Alias, LCurly, RCurly]);
        assert_eq!(kinds("[&&&: 2]"), [LBracket, Identifier, Int, RBracket]);
    }
    #[test]
    fn a_bare_pipe_is_a_cons_not_the_pipe_operator() {
        assert_eq!(
            kinds("[h | t]"),
            [LBracket, Identifier, Cons, Identifier, RBracket]
        );
        assert_eq!(kinds("a |> b"), [Identifier, Pipe, Identifier]);
        assert_eq!(kinds("a ||| b"), [Identifier, Or, Identifier]);
    }

    #[test]
    fn multibyte_text_in_comments_does_not_split_a_codepoint() {
        for src in [
            "# a \u{2014} b\nx",
            "# \u{2014}\n",
            "x = 1 # \u{2014}\u{2014} done\n",
            "# \u{1F600}\n",
            "\"\"\u{2014}\"\"\"",
        ] {
            let lexed = lex(src);
            let rebuilt: std::string::String = (0..lexed.len()).map(|i| lexed.text(i)).collect();
            assert_eq!(rebuilt, src, "lost bytes lexing {src:?}");
        }
    }

    #[test]
    fn sigil_interpolation_follows_the_case_of_the_first_letter() {
        assert_eq!(kinds(r#"~s/a#{b}c/"#), [Sigil]);
        assert_eq!(kinds(r#"~S/a#{b}c/"#), [Sigil]);
        let l = lex(r#"~s/one #{two} three/"#);
        assert_eq!(l.text(0), r#"~s/one #{two} three/"#);
        let l = lex(r#"~S/one #{two} three/"#);
        assert_eq!(l.text(0), r#"~S/one #{two} three/"#);
    }

    #[test]
    fn sigil_terminators_pair() {
        for (src, want) in [
            ("~r(a)", "~r(a)"),
            ("~r[a]", "~r[a]"),
            ("~r{a}", "~r{a}"),
            ("~r<a>", "~r<a>"),
            ("~r/a/", "~r/a/"),
            ("~r|a|", "~r|a|"),
            (r#"~r"a""#, r#"~r"a""#),
        ] {
            let l = lex(src);
            assert_eq!(l.text(0), want, "wrong span for {src:?}");
        }
    }

    #[test]
    fn sigil_modifiers_are_collected_only_when_closed() {
        assert_eq!(kinds("~r/foo/iu"), [Sigil]);
        let l = lex("~r/foo");
        assert!(l
            .diagnostics
            .iter()
            .any(|d| d.message.contains("unterminated sigil")));
    }

    fn significant(src: &str) -> Vec<(usize, SyntaxKind)> {
        lex(src)
            .tokens
            .iter()
            .enumerate()
            .filter(|(_, t)| !t.kind().is_trivia())
            .map(|(i, t)| (i, t.kind()))
            .collect()
    }

    #[test]
    fn interpolation_depth_survives_struct_literals() {
        let src = r#""pre #{%{a: 1}} post""#;
        let l = lex(src);
        assert_eq!(
            kinds(src),
            [
                String,
                Percent,
                LCurly,
                Identifier,
                Int,
                RCurly,
                InterpolationClose,
                String
            ],
            "the hole is lexed as code: the map's braces nest and do not close it"
        );
        assert_eq!(l.text(0), r#""pre #{"#, "the string stops at the hole");
        assert_eq!(l.text(8), r#" post""#, "the rest is still string content");
    }

    #[test]
    fn nested_interpolation_is_scanned_to_the_right_depth() {
        let src = r#""a #{ "b #{ c } d" } e""#;
        let l = lex(src);
        let k = kinds(src);
        assert_eq!(
            k.iter().filter(|x| **x == InterpolationClose).count(),
            2,
            "one close for the inner hole, one for the outer"
        );
        let sig = significant(src);
        let last_string = sig.iter().rev().find(|(_, x)| *x == String).unwrap().0;
        assert_eq!(
            l.text(last_string),
            r#" e""#,
            "the outer hole closed correctly and the rest is string content"
        );
    }
    #[test]
    fn unterminated_interpolation_hole_is_diagnosed() {
        for src in ["\"#{foo", "\"\"\"\n#{foo"] {
            let lexed = lex(src);
            let diag = lexed
                .diagnostics
                .iter()
                .find(|d| d.message.contains("unterminated interpolation"))
                .unwrap_or_else(|| panic!("expected unterminated interpolation for {src:?}"));
            let hole = src.find("#{").unwrap();
            assert!(
                diag.range.start() < diag.range.end(),
                "diagnostic range must be visible for {src:?}"
            );
            assert_eq!(
                diag.range.start(),
                TextSize::from(hole as u32),
                "diagnostic must start at the hole opener for {src:?}"
            );
            assert_eq!(
                diag.range.end(),
                TextSize::from(src.len() as u32),
                "diagnostic must run to EOF for {src:?}"
            );
        }
        for src in ["\"#{foo}\"", "\"#{foo}bar\"", "\"\"\"\n#{foo}\n\"\"\""] {
            let lexed = lex(src);
            assert!(
                lexed.diagnostics.is_empty(),
                "valid interpolation reported for {src:?}"
            );
        }
    }

    #[test]
    fn heredoc_terminates_at_its_own_delimiter_only() {
        let src = "\"\"\"\nline\n\"\"\"";
        let l = lex(src);
        assert_eq!(l.text(0), src);
        let src2 = "\"\"\"\nx = \"\"\"\ny\n\"\"\"";
        let l2 = lex(src2);
        assert_eq!(l2.text(0), src2);
    }

    #[test]
    fn unterminated_literals_report_rather_than_swallow() {
        for (src, needle) in [
            ("\"abc", "unterminated string literal"),
            ("'abc", "unterminated string literal"),
            ("\"\"\"\nabc", "unterminated heredoc"),
            ("~r/abc", "unterminated sigil"),
        ] {
            let l = lex(src);
            assert!(
                l.diagnostics.iter().any(|d| d.message.contains(needle)),
                "no diagnostic for {src:?}: {:#?}",
                l.diagnostics
            );
            assert!(l.tokens.last().unwrap().is_eof());
        }
    }

    #[test]
    fn char_literals() {
        assert_eq!(kinds("?a"), [Char]);
        assert_eq!(kinds("?\\n"), [Char]);
        assert_eq!(kinds("?\\s"), [Char]);
        assert_eq!(kinds("??"), [Char]);
        assert_eq!(kinds("?\\x41"), [Char]);
        let l = lex("?");
        assert!(l
            .diagnostics
            .iter()
            .any(|d| d.message.contains("unterminated character")));
    }

    #[test]
    fn atoms_including_operators_and_quotes() {
        assert_eq!(kinds(":foo"), [Atom]);
        assert_eq!(kinds(":\"foo bar\""), [Atom]);
        assert_eq!(kinds(":'foo'"), [Atom]);
        assert_eq!(kinds(":<>"), [Atom]);
        assert_eq!(kinds(":==="), [Atom]);
        assert_eq!(kinds(":Elixir.Foo"), [Atom]);
    }

    #[test]
    fn a_quoted_atom_with_a_hole_is_one_atom() {
        for src in [":\"a#{b}\"", ":\"a#{b#{c}}\"", ":'a#{b}'"] {
            assert_eq!(kinds(src), [Atom], "{src} is not one atom");
            assert_eq!(texts(src), [src], "{src} lost or split bytes");
            let lexed = lex(src);
            assert!(
                lexed.diagnostics.is_empty(),
                "{src} produced {:?}",
                lexed.diagnostics
            );
        }
    }

    #[test]
    fn comments_stop_at_newline() {
        assert_eq!(texts("a # b\nc"), ["a", "c"]);
        let l = lex("#!/usr/bin/env elixir\nx");
        assert_eq!(l.kind(0), Shebang);
    }

    #[test]
    fn multibyte_identifiers_survive() {
        let l = lex("héllo = 1");
        assert_eq!(l.text(0), "héllo");
    }

    #[test]
    fn every_operator_is_usable_as_an_atom() {
        for atom in [
            ":@", ":%{}", ":<=", ":|>", ":===", ":+", ":<>", ":&&&", ":|||", ":..//", ":<|>",
        ] {
            let lexed = lex(atom);
            assert_eq!(
                lexed.kind(0),
                Atom,
                "{atom} should lex as one atom, got {:?} {:?}",
                lexed.kind(0),
                lexed.diagnostics
            );
            assert_eq!(lexed.text(0), atom, "{atom} did not lex as a single token");
        }
        assert!(
            lex("def a({:@, _, _}), do: 1").diagnostics.is_empty(),
            "an atom-@ pattern must parse"
        );
    }

    #[test]
    fn an_interpolated_string_can_be_a_keyword_key() {
        for src in [
            "defmodule A do\n  @pre \"x\"\n  def f, do: [\"#{@pre}/a.exs\": \"a.exs\"]\nend\n",
            "defmodule B do\n  @pre \"x\"\n  def f, do: [{:a, :b, \"#{@pre}/c.exs\": \"c.exs\"}]\nend\n",
            "defmodule C do\n  @pre \"x\"\n  def f, do: [\"a#{@pre}b.exs\": 1]\nend\n",
        ] {
            assert_eq!(
                crate::syntax::parse_str(src).diagnostics.len(),
                0,
                "expected no diagnostics:\n{}",
                src
            );
        }
    }

    #[test]
    fn the_empty_map_atom_and_an_operator_capture_parse() {
        for src in [
            "defmodule A do\n  def f, do: {:{}, [], []}\nend\n",
            "defmodule B do\n  def f(l), do: {:{}, [], [l]}\nend\n",
            "defmodule C do\n  def f(l), do: Enum.sort_by(l, &>/2)\nend\n",
        ] {
            assert_eq!(
                crate::syntax::parse_str(src).diagnostics.len(),
                0,
                "expected no diagnostics:\n{}",
                src
            );
        }
    }

    #[test]
    fn a_sigil_heredoc_ends_its_token_at_a_hole() {
        let src = "defmodule M do\n  def f(x), do: ~S\"\"\"\n  a\n  \"\"\"\nend\n";
        let parse = crate::syntax::parse_str(src);
        assert!(parse.diagnostics.is_empty(), "{:?}", parse.diagnostics);
        for src in [
            "defmodule A do\n  def f(x), do: ~s\"\"\"\n  a#{x}b\n  \"\"\"\nend\n",
            "defmodule B do\n  def f(x), do: ~s\"\"\"\n  a#{x}b#{x}c\n  \"\"\"\nend\n",
        ] {
            let parse = crate::syntax::parse_str(src);
            assert_eq!(
                parse.diagnostics.len(),
                0,
                "expected no diagnostics:\n{}",
                src
            );
            let opened = parse
                .syntax
                .descendants_with_tokens()
                .filter_map(|c| c.into_token())
                .any(|t| t.kind() == crate::syntax::SyntaxKind::Sigil && t.text().ends_with("#{"));
            assert!(opened, "no Sigil token ends at a hole in:\n{}", src);
        }
    }

    #[test]
    fn a_string_may_hold_several_holes() {
        for src in [
            "defmodule A do\n  def f(a, b), do: \"#{a}-#{b}\"\nend\n",
            "defmodule B do\n  def f(dir), do: \"#{dir}-#{:rand.uniform(1_000_000)}\"\nend\n",
            "defmodule C do\n  def f(a, b, c), do: \"#{a}-#{b}-#{c}\"\nend\n",
        ] {
            assert_eq!(
                crate::syntax::parse_str(src).diagnostics.len(),
                0,
                "expected no diagnostics:\n{}",
                src
            );
        }
    }

    #[test]
    fn a_function_type_may_declare_several_parameters() {
        for src in [
            "defmodule A do\n  @type t :: (term, term -> term)\nend\n",
            "defmodule B do\n  @type t :: (:get, data, (term -> term) -> new_data :: container)\nend\n",
        ] {
            assert_eq!(
                crate::syntax::parse_str(src).diagnostics.len(),
                0,
                "expected no diagnostics:\n{}",
                src
            );
        }
    }

    #[test]
    fn a_braced_unicode_escape_ends_at_its_brace() {
        for src in [
            "defmodule A do\n  def f, do: \"\\u{A}\"\nend\n",
            "defmodule B do\n  def f, do: \"\\u{E9}\"\nend\n",
            "defmodule C do\n  def f, do: \"\\u{10FF}\"\nend\n",
            "defmodule D do\n  def f, do: \"\\u00FF\"\nend\n",
        ] {
            assert_eq!(
                crate::syntax::parse_str(src).diagnostics.len(),
                0,
                "expected no diagnostics:\n{}",
                src
            );
        }
    }

    #[test]
    fn an_octal_escape_is_one_to_three_digits() {
        for src in [
            "defmodule A do\n  def f, do: \"\\0\"\nend\n",
            "defmodule B do\n  def f, do: \"\\07\"\nend\n",
            "defmodule C do\n  def f, do: \"\\077\"\nend\n",
            "defmodule D do\n  def f, do: :binary.match(x, \"\\0\")\nend\n",
            "defmodule E do\n  def f, do: \"a\\0b\"\nend\n",
        ] {
            assert_eq!(
                crate::syntax::parse_str(src).diagnostics.len(),
                0,
                "expected no diagnostics:\n{}",
                src
            );
        }
    }

    #[test]
    fn an_atom_may_have_an_escaped_name() {
        for name in ["\\\\", "\\n", "\\s", "\\\"", "\\<"] {
            let src = format!("defmodule A do\n  def f, do: [:{}]\nend\n", name);
            assert_eq!(
                crate::syntax::parse_str(&src).diagnostics.len(),
                0,
                "atom :{} did not parse",
                name
            );
        }
    }

    #[test]
    fn a_bitstring_atom_is_one_token() {
        for src in [
            "defmodule A do\n  def f, do: [:<<>>]\nend\n",
            "defmodule B do\n  defmacro unquote(:<<>>)(args), do: 1\nend\n",
            "defmodule C do\n  defp f(<<>>), do: 1\nend\n",
        ] {
            assert_eq!(
                crate::syntax::parse_str(src).diagnostics.len(),
                0,
                "expected no diagnostics:\n{}",
                src
            );
        }
    }

    #[test]
    fn an_atom_can_be_a_keyword_key() {
        for src in [
            "defmodule A do\n  def f, do: [:%: 1]\nend\n",
            "defmodule B do\n  def f, do: [:<<>>: 1]\nend\n",
            "defmodule C do\n  def f, do: [:%%]\nend\n",
            "defmodule D do\n  def f, do: [a: 1]\nend\n",
        ] {
            assert_eq!(
                crate::syntax::parse_str(src).diagnostics.len(),
                0,
                "expected no diagnostics:\n{}",
                src
            );
        }
    }

    #[test]
    fn an_atom_carries_a_keyword_key_colon() {
        for src in [
            "defmodule A do\n  def f, do: [:%: :%{}]\nend\n",
            "defmodule B do\n  def f, do: [:\"a:\"]\nend\n",
            "defmodule C do\n  def f, do: [a: 1]\nend\n",
        ] {
            assert_eq!(
                crate::syntax::parse_str(src).diagnostics.len(),
                0,
                "expected no diagnostics:\n{}",
                src
            );
        }
    }
    #[test]
    fn a_sigil_heredoc_inside_a_hole_does_not_strand_resume_state() {
        let src = ":\"#{~s\"\"\"a#{x}b\"\"\"}\" after";
        let lexed = lex(src);
        assert!(
            lexed.diagnostics.is_empty(),
            "unexpected diagnostics: {:?}",
            lexed.diagnostics
        );
        assert_eq!(kinds(src), [Atom, After]);
        assert_eq!(texts(src), [":\"#{~s\"\"\"a#{x}b\"\"\"}\"", "after"]);
    }
    #[test]
    fn a_plain_heredoc_inside_a_hole_does_not_strand_resume_state() {
        let src = ":\"#{\"\"\"a#{1}b\"\"\"}\" after";
        let lexed = lex(src);
        assert!(
            lexed.diagnostics.is_empty(),
            "unexpected diagnostics: {:?}",
            lexed.diagnostics
        );
        assert_eq!(kinds(src), [Atom, After]);
        assert_eq!(texts(src), [":\"#{\"\"\"a#{1}b\"\"\"}\"", "after"]);
        let rebuilt: std::string::String = (0..lexed.len()).map(|i| lexed.text(i)).collect();
        assert_eq!(rebuilt, src, "the lexer lost bytes");
    }
}
