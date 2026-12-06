//! Hand-written Elixir lexer.
//!
//! Two invariants, both load-bearing:
//!
//! 1. **It always terminates.** Every call to `next_token` advances `pos` by
//!    at least one byte, or returns `Eof`. `lex` asserts this. A lexer that
//!    can spin is a hang in an editor, which is the one failure a language
//!    server cannot survive.
//! 2. **It always produces a token.** Unterminated strings, sigils, heredocs
//!    and stray characters become an `Error` token spanning the bad text plus
//!    a diagnostic. Nothing is dropped, so the tree stays lossless and the
//!    message reaches the user.
//!
//! A quoted literal is lexed as **one** token whose span runs to the true
//! closing delimiter. Interpolations are found by scanning, tracking brace
//! depth and stepping over nested strings and sigils so that a `}` belonging
//! to a struct literal inside a hole does not close the hole. Re-lexing the
//! interior into nested nodes is the parser's job; keeping the outer scan
//! here is what stops an unterminated literal from swallowing the rest of the
//! file.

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
    /// Built on the first diagnostic and handed to the parser afterwards.
    lines: Option<LineIndex>,
    /// How many `#{` holes are open. Each one made the string that contained it
    /// stop early so the enclosed code would go through the normal token path.
    interp_depth: usize,
    /// `{` seen inside the innermost hole. A map or a block has braces of its
    /// own and its `}` must not be taken for the hole's.
    brace_depth: usize,
    /// The strings that were interrupted, innermost last, so each can resume
    /// when its hole closes. A stack, not a slot: a hole inside a hole leaves
    /// the outer string waiting for the outer close.
    resume: Vec<(u8, bool, usize)>,
    /// Strings whose hole has closed and whose suffix is the next token.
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

    // ---- cursor primitives -------------------------------------------

    #[inline]
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.rest().as_bytes().first().copied()
    }

    /// Does a heredoc open here?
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

    /// Advance one whole character and return its first byte.
    ///
    /// Whole *character*, not whole byte. A one-byte step through a
    /// multi-byte character leaves `pos` mid-codepoint, and the very next
    /// `peek` slices `src` at a non-boundary and panics. Real Elixir
    /// comments contain em-dashes, so this is not hypothetical: a real corpus
    /// hit it on the first sweep.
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

    /// `bump` without the `#[must_use]` value, for statement-position calls.
    #[inline]
    fn bump_char(&mut self) {
        let _ = self.bump();
    }

    fn error(&mut self, start: usize, message: impl Into<std::string::String>) {
        // Built on first use, so a file with no diagnostics never pays for it.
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

    // ---- token dispatch ----------------------------------------------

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

        // A hole just closed; the rest of the string that was interrupted is
        // the next token.
        if let Some((quote, heredoc)) = self.pending.pop() {
            if heredoc {
                let _ = self.scan_sigil_heredoc_interpolating(quote, false);
                return Heredoc;
            }
            let depth_before = self.interp_depth;
            let _ = self.scan_to_closing_quote(quote, true);
            // The resumed tail of a hole-bearing literal is still a candidate
            // keyword key: `["#{@pre}/config.exs": "config.exs"]` is one, and
            // Phoenix writes that shape. Without the colon riding along the
            // bare `:` was lexed as an atom and every such file reported
            // "invalid atom literal".
            //
            // Only when the scan reached the *closing* quote, though. When it
            // stopped at another `#{` the token ends on the hole opener, and
            // taking a colon there swallowed the hole: `"#{a}-#{b}"` produced
            // one identifier `-#{` and then lost the second interpolation
            // entirely.
            if self.interp_depth != depth_before {
                return Heredoc;
            }
            return if self.takes_key_colon() {
                Identifier
            } else {
                String
            };
        }

        // Inside a `#{...}` hole the code is ordinary Elixir, so it is lexed
        // as such. Without this the whole hole went through
        // `scan_interpolation`, which walks it with `bump()` on raw bytes and
        // emits no tokens for the code inside -- which is why every reference
        // inside an interpolation was invisible, 192 of them on `ecto/lib/ecto`
        // alone.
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
                    // The closing brace is its own token. Emitting the resumed
                    // string from here instead would fold the brace into the
                    // string's span, because the lex loop measures a token from
                    // the position before `next_token` ran.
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

        // Backstop. If a branch above ever returns without consuming, burn
        // one byte as `Error` rather than spinning forever.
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
        self.pos += 1; // '#'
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

    // ---- numbers -----------------------------------------------------

    fn lex_number(&mut self) -> SyntaxKind {
        let start = self.pos;
        let mut is_float = false;

        // Radix prefixes. Only `0` may be followed by these.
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

        // `1..2` is an integer, a range operator, and an integer. Only treat
        // `.` as a decimal point when a digit follows it.
        if self.peek() == Some(b'.') && matches!(self.peek_at(1), Some(c) if c.is_ascii_digit()) {
            is_float = true;
            self.bump();
            while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == b'_') {
                self.bump();
            }
        }

        // Exponent. `1e10`, `1.0e-10`. Not `1e` on its own, which is a call.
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

    /// Validate the literal just scanned and pick its kind.
    ///
    /// A trailing identifier character means the run was never a number:
    /// `123abc` is an error, not the number 123 followed by a name. The
    /// radix is not re-validated here; the caller already consumed only
    /// digits legal for it, so a malformed radix literal self-limits.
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

    // ---- identifiers and keywords ------------------------------------

    fn lex_identifier(&mut self) -> SyntaxKind {
        let start = self.pos;
        // No `unwrap` on input-derived bytes: this is a trust boundary, and
        // the caller has already proved a byte exists, so the branch below is
        // belt and braces rather than the thing keeping the process alive.
        if self.peek().is_none() {
            self.error(start, "unexpected end of input");
            return Error;
        }
        self.bump_char();

        // A Unicode uppercase letter starts an alias just as an ASCII one
        // does. Reading the first character is the only way to know.
        let is_alias = self.src[start..self.pos]
            .chars()
            .next()
            .is_some_and(|c| c.is_uppercase());
        if is_alias {
            self.lex_dotted_alias();
            // A capitalised word is still a keyword key when a colon
            // follows: `[Engine: [A, B], Guides: ~r/x/]` is a keyword list,
            // not an alias followed by a stray colon. Taking the colon here
            // matches what the lowercase branch does below.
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
                // `Foo.Bar` continues the alias, but `a.b` is a dot call.
                Some(b'.') if matches!(self.peek_at(1), Some(c) if c.is_ascii_uppercase()) => {
                    self.bump();
                    self.bump();
                }
                // One trailing `?` or `!`, never both.
                Some(b'?' | b'!') => {
                    self.bump();
                    break;
                }
                _ => break,
            }
        }

        // A keyword used as a key takes its colon with it, because that is
        // what the grammar's `kw_identifier` is: `alias Foo, in: x` and
        // `[do: 1]` are both legal, so `in` and `do` must not be reserved
        // here. `::` is the type operator and never takes the colon.
        if self.takes_key_colon() {
            return Identifier;
        }

        let text = &self.src[start..self.pos];
        keyword_kind(text).unwrap_or(Identifier)
    }

    /// Take the colon of a keyword key, if one is there.
    ///
    /// `::` is the type operator and never counts, so `a::b` leaves the
    /// alias intact. Consuming the colon is what makes the token the
    /// grammar's `kw_identifier`, and it is why `alias Foo, in: x` and
    /// `[do: 1]` do not need `in` and `do` reserved as keywords.
    fn takes_key_colon(&mut self) -> bool {
        if self.peek() == Some(b':') && self.peek_at(1) != Some(b':') {
            self.bump();
            true
        } else {
            false
        }
    }

    /// `Foo.Bar.Baz` is one alias token; the semantic layer splits it.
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

    // ---- atoms --------------------------------------------------------

    fn lex_atom(&mut self) -> SyntaxKind {
        let start = self.pos;

        // `::` is the type operator. It must win over the atom colon.
        if self.starts_with("::") {
            self.pos += 2;
            return Type;
        }
        self.bump(); // ':'

        match self.peek() {
            Some(b'"') | Some(b'\'') => {
                let Some(quote) = self.bump() else {
                    self.error(start, "unexpected end of input after `:`");
                    return Error;
                };
                // The scan's *result* decides, not the final offset: a
                // closing quote in the last column leaves `pos == len`,
                // which is a perfectly closed atom.
                //
                // The hole is stepped over rather than split out: a quoted
                // atom is one token, the kind the language gives it, and the
                // code inside the hole is part of the atom's text.
                if !self.scan_to_closing_quote(quote, false) {
                    self.error(start, "unterminated atom literal");
                    return Error;
                }
                Atom
            }
            Some(b) if is_ident_start(b) => {
                // `:"..."` handled above; here it is `:foo`, `:foo?`, `:Elixir.Foo`.
                if b.is_ascii_uppercase() {
                    self.lex_dotted_alias();
                } else {
                    loop {
                        match self.peek() {
                            // `@` is an atom-name character -- `:foo@bar@` is one
                            // atom -- but it is not an identifier character, so it
                            // belongs here rather than in `is_ident_continue`,
                            // where it would make `x@y` a single identifier and
                            // lose the attribute operator entirely.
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
            // An operator atom: `:<=`, `:|>`, `:+`, `:@`, `:%{}`. Classified
            // with the same table the operators use, rather than a second
            // list of operator bytes -- that list silently omitted `@` and
            // `%`, so `:@` and `:%{}` were rejected as invalid atoms. Both are
            // ordinary in AST-matching code, where `{:@, _, _}` appears
            // throughout.
            //
            // The run runs to the end of the operator, so `:<>` is one atom
            // rather than an atom followed by a dangling `>`.
            // `:{}` is the empty map, and AST-matching code writes it
            // constantly. `:%{}` has a case below; this is the one without the
            // leading percent, which no operator table can match because `{` is
            // not an operator.
            Some(b'{') if self.peek_at(1) == Some(b'}') => {
                self.bump();
                self.bump();
                Atom
            }
            // An atom whose *name* is escaped: `:\\n`, `:\\s`, `:\\\\`, `:\\<`,
            // `:\"`. Elixir writes these wherever a character has to be
            // compared rather than typed, and the operator table below matches
            // none of them, so every one was reported "invalid atom literal".
            Some(b'\\') => {
                // `scan_escape` handles the numeric and named forms but a
                // simple escape (`:\\\\`, `:\"`, `:\\<`) is the backslash plus
                // one character, and it leaves the second one behind.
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
                    // The `:` is consumed and nothing that can start an atom
                    // name follows, so it is not an atom. Normally the colon
                    // would have ridden inside the token before it; a map
                    // literal has no room for it, which is `[%{}: 1]`. Elixir
                    // accepts that, and reporting "invalid atom literal" here
                    // made the file unparseable.
                    return Colon;
                };
                // `:<<>>` is one atom. No operator table has it -- the longest
                // classifying prefix of `<<>>` is `<<>` -- so without this the
                // closing `>` was left dangling and every `unquote(:<<>>)` in the
                // stdlib failed.
                if width >= 2 && run.get(width - 2..width) == Some(b"<<") {
                    while run.get(width) == Some(&b'>') {
                        width += 1;
                    }
                }
                // `:%{}` is one atom, not the atom `:%` followed by a
                // brace. AST-matching code spells the empty map this way often
                // enough that getting it wrong shows up in real code.
                let braces = run.get(width..width + 2) == Some(b"{}");
                self.pos += width;
                if braces {
                    self.pos += 2;
                }
                // An atom can be a keyword key: `[:%: 1]`, `[:<<>>: 1]`. The
                // colon rides along so `at_kw_key` recognises it, the same way
                // it does for a bare identifier.
                self.takes_key_colon();
                Atom
            }
            None => {
                self.error(start, "unexpected end of input after ':'");
                Error
            }
        }
    }

    // ---- character literals -------------------------------------------

    fn lex_char(&mut self) -> SyntaxKind {
        let start = self.pos;
        self.bump(); // '?'

        let Some(b) = self.peek() else {
            self.error(start, "unterminated character literal");
            return Error;
        };

        // `??` is the `?` character. Checked before the backslash case so it
        // is not mistaken for a truncated escape.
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

        // Any other single character, including a multi-byte one and a quote.
        self.bump_char();
        Char
    }

    /// Consume an escape sequence body. Returns false at end of input.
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
            // `\uXXXX` is a fixed four digits, but `\u{...}` is braced and its
            // length varies -- `\u{A}` is three bytes after the `u`, so a fixed
            // four ate the closing quote and the string ran to end of line.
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
            // `\0` is a complete escape on its own; `\07` and `\077` are two
            // and three digits. Consuming a fixed two more ate the closing
            // quote of `"\0"` and ran the string to end of line -- which is
            // how the Elixir standard library's `File` module lost four
            // definitions and, through them, every `normalize_modes` clause.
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
            // `\^?` style control escapes.
            b'^' if self.bump().is_none() => {
                return false;
            }
            _ => {}
        }
        true
    }

    // ---- strings, charlists, heredocs --------------------------------

    fn lex_quoted(&mut self, quote: u8) -> SyntaxKind {
        let start = self.pos;

        // Three in a row is a heredoc, which has different closing rules.
        if self.peek_at(1) == Some(quote) && self.peek_at(2) == Some(quote) {
            self.pos += 3;
            // A triple-quoted string heredoc interpolates like any other
            // string, so it needs the interpolating scanner. Phoenix's module
            // docs put a conditional holding another heredoc inside one, and a
            // raw scanner terminates at the inner delimiter and then swallows
            // the rest of the file.
            let closed = self.scan_sigil_heredoc_interpolating(quote, false);

            if !closed {
                self.error(start, "unterminated heredoc");
            }
            return Heredoc;
        }

        self.bump(); // opening quote
        let closed = self.scan_to_closing_quote(quote, true);
        if !closed {
            self.error(start, "unterminated string literal");
            return Error;
        }
        // Did this literal stop at a `#{` hole rather than end here?
        //
        // It matters: `"...:#{...}"` looks exactly like a quoted keyword key,
        // `"key":`, and the key-colon rule below would swallow the atom's `:`
        // and call the whole thing an identifier. The literal is unfinished
        // here, so the rule does not apply.
        if self.interp_depth > 0 {
            return if quote == b'\'' { Charlist } else { String };
        }
        // A quoted string can be a keyword key: `["ecto.create": [...]]` in
        // an `aliases` list. Same rule as a bare identifier, so the colon
        // rides along and the token reads as a key.
        if self.takes_key_colon() {
            return Identifier;
        }
        if quote == b'\'' {
            Charlist
        } else {
            String
        }
    }

    /// Scan from just after an opening quote to just past its closing quote.
    /// Returns false at end of input, which the caller reports as an
    /// unterminated literal.
    ///
    /// `split_holes` says what a `#{` does. A string stops there, so the code
    /// inside the hole is lexed as code and the parser folds the pieces back
    /// into one literal. A quoted atom steps over the hole instead: the atom
    /// is one token, the kind the language gives it. Splitting it left the
    /// closing quote as a `String` token, so the atom was reported as two
    /// kinds at once.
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
                        // Stop here rather than consuming the hole. The string
                        // token ends at the `#{` and the enclosed code is lexed
                        // normally; `resume` remembers the quote so the suffix
                        // can be scanned when the hole closes.
                        let hole = self.pos;
                        self.bump();
                        self.bump();
                        self.resume.push((quote, false, hole));
                        self.interp_depth += 1;
                        return true;
                    }
                    // Step over the hole. `scan_interpolation` tracks brace
                    // depth, so a hole inside a hole closes on the right brace
                    // and the atom ends at its own quote.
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

    /// A quoted string stepped over *inside* a hole, where the walk is inline.
    ///
    /// `scan_to_closing_quote` is the right scanner for a string in statement
    /// position: it ends the token at `#{` and pushes what is needed to finish
    /// it later. Used here it stopped at the first hole *inside* the nested
    /// string and pushed a `resume` entry that this inline walk never consumes
    /// -- so the walk went on reading that hole's contents as its own and
    /// closed on the first `}`, which is the `}` of `#{key}` rather than the end
    /// of the enclosing hole. The stranded entry was then popped by whatever
    /// quoted form came next, which is how a correctly-bounded sigil token
    /// could still break the rest of the file. In a Livebook source that is the
    /// difference between `~s/..#{g("#{k}")}../` parsing and every token after it
    /// being wrong.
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

    /// Consume a `#{...}` hole, including its closing `}`.
    ///
    /// Depth tracking is the whole point: a `%{a: 1}` or a `}` closing a
    /// `case` inside the hole must not be mistaken for the hole's own
    /// terminator. Nested strings and sigils are stepped over wholesale for
    /// the same reason.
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
                    // A heredoc inside a hole. Its contents are text, and its
                    // closing delimiter sits on its own line, so stepping over
                    // it whole is the only way to keep the hole balanced.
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
                    // `~` that does not begin a well-formed sigil is just a
                    // character here. Treating it as a broken sigil would
                    // report the enclosing string as unterminated, which
                    // blames valid code for the parser's confusion.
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

    /// Heredoc terminator rules, from `elixir_tokenizer.erl`: the closing
    /// delimiter must be the first thing on its line. The one exception is
    /// the single-line `"""text"""` form, where it closes on the opening
    /// line. Tracking "have we passed a newline yet" states that rule
    /// exactly, where guessing from the line's characters would close early
    /// on a line of bare alphanumerics.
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
                    // `bump_char` is correct for ASCII too, so this needs no
                    // branch and cannot split a codepoint.
                    self.bump_char();
                }
            }
        }
    }

    // ---- sigils -------------------------------------------------------

    fn lex_sigil(&mut self, inline: bool) -> SyntaxKind {
        let start = self.pos;
        self.bump(); // '~'

        let name_start = self.pos;
        let Some(first) = self.peek() else {
            self.error(start, "unexpected end of input after '~'");
            return Error;
        };

        // One lowercase letter, or an uppercase letter followed by uppercase
        // letters and digits. Nothing else is a valid sigil name.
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

        // `~S"""` is a heredoc sigil, and heredocs need their own terminator
        // rules, so it cannot share the paired-delimiter path.
        // The opening delimiter was already consumed, so the two quotes that
        // make a heredoc sit at offsets 0 and 1 from here. Reading 1 and 2
        // looks one past them, which is why `~H"""` used to lex as `~H""`
        // followed by a string, and every HEEx template in the corpus turned
        // into a wall of bogus operator errors.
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
            // Modifiers are letters after the closing delimiter. When the scan
            // stopped at a `#{` hole instead, the next byte is the first
            // character of the enclosed *code*, and consuming it as a modifier
            // made the sigil token end on `x` rather than on `#{` -- so
            // `parse_primary`, which folds a hole only when the token ends with
            // `#{`, never folded it. `~s"""` templates were the visible
            // symptom.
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

    /// Non-interpolating sigil body. Raw bytes to the closing delimiter. A
    /// `#{` inside is data, which is exactly what makes `~S` useful.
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

    /// The same terminator rule as `scan_heredoc`, plus interpolation, so a
    /// `#{...}` hole inside a `~r"""` heredoc is skipped as a unit.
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
                    // An escape takes the character after it with it, so that
                    // `\#{` is a literal `#{` and never opens a hole. It is
                    // decided here, where the information exists, rather than
                    // reconstructed later from bytes already passed.
                    //
                    // But a backslash at the end of a line is a *continuation*,
                    // not an escape: taking the pair would swallow the newline,
                    // and `saw_newline` / `at_line_start` are exactly what the
                    // terminator test above depends on. Consume the backslash
                    // alone there and let the newline arm handle it.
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

    /// Step over a whole sigil without interpreting it. Used when a sigil
    /// appears inside an interpolation hole.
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

    // ---- operators ----------------------------------------------------

    /// Longest match among operators that actually exist.
    ///
    /// Taking the longest run of operator *bytes* is wrong. In `1//-1` the
    /// run is `//-`, but that is the step operator `//` followed by a unary
    /// minus, and three-byte runs like `<<>` are not operators at all. So the
    /// length is chosen by asking which prefixes classify, longest first, and
    /// shrinking until one does. That is what makes `1..6//1`, `a<<<>>b` and
    /// `<<>>` all lex, none of which a run-length rule gets right.
    fn lex_operator(&mut self) -> SyntaxKind {
        let start = self.pos;

        // `\\` is the default-argument operator. A lone backslash has no
        // other meaning, so it is checked before the general path.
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
                // Operators can be keyword keys: `import Bitwise, only:
                // [&&&: 2, |||: 2, <<<: 2]`. Same rule as every other key,
                // so the colon belongs to the name and not to the operator.
                // Delimiters are excluded: `{:a}` is a tuple, and taking its
                // colon there merges `{` and `:` into one bogus key.
                if kind.may_be_key() && self.takes_key_colon() {
                    return Identifier;
                }
                return kind;
            }
        }

        // Nothing classifies. Burn one whole character so the scan always
        // makes progress, and say what was wrong.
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

/// Map an operator spelling to its grammar class, or `None` if the bytes are
/// not an Elixir operator. One row per spelling, grouped by length so the
/// longest match reads downward.
///
/// A bare `|` shares the class of `|>`, because `[head | tail]` is a pipe
/// expression. `<<` and `>>` are bitstring delimiters, not comparisons, and
/// are only two bytes because `<<<` and `>>>` are three-byte arrows.
fn classify_operator(bytes: &[u8]) -> Option<SyntaxKind> {
    Some(match bytes {
        // four
        b"..//" => Range,
        // three
        b"===" | b"!==" => Comp,
        b"..." => Ellipsis,
        b"+++" | b"---" => Concat,
        b"&&&" => And,
        b"|||" => Or,
        b"^^^" => Xor,
        b"~~~" => Unary,
        b"<<<" | b">>>" | b"<<~" | b"~>>" | b"<~>" | b"<|>" => Arrow,
        // two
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
        // one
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
        // A bare `|` is a cons or a bitwise or. It is not the pipe operator,
        // and sharing one token kind with `|>` made every recursive call in a
        // list cons look like a piped call: `[n | f(n - 1)]` was indexed as
        // `f/2` instead of `f/1`, so the function could not resolve from its own
        // body. Precedence still comes from `InfixClass::Pipe`, which is what
        // the parser reads.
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

    /// Token kinds in order, trivia dropped. The assertion the lexer exists
    /// to support.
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
        // Losslessness is a product promise. If the token spans do not tile
        // the input exactly, the tree cannot reconstruct the source.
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
        // Every prefix of a token-dense input, including hostile ones.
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
        // Dotted alias is one token; dotted call is three.
        assert_eq!(kinds("Foo.Bar"), [Alias]);
        assert_eq!(kinds("foo.bar"), [Identifier, Dot, Identifier]);
    }

    #[test]
    fn soft_keywords_are_identifiers_when_used_as_keys() {
        // `alias Foo, in: x` and `[do: 1]` are both legal, so the lexer must
        // not blanket-reserve these words. The colon rides along with the
        // identifier, which is what the grammar's `kw_identifier` is.
        assert_eq!(kinds("[do: 1]"), [LBracket, Identifier, Int, RBracket]);
        assert_eq!(texts("[do: 1]"), ["[", "do:", "1", "]"]);
        // `alias` is a lowercase word, so it is an identifier. The alias
        // *reference* it introduces is `Foo`.
        assert_eq!(
            kinds("alias Foo, in: x"),
            [Identifier, Alias, Comma, Identifier, Identifier]
        );
        // In operator position the same word is the operator.
        assert_eq!(kinds("a in b"), [Identifier, In, Identifier]);
        assert_eq!(kinds("a when b"), [Identifier, When, Identifier]);
        assert_eq!(kinds("not a"), [Not, Identifier]);
        // `::` is a type operator and never takes a colon.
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
        // All four shapes appear in real mix.exs files, and all four were
        // corpus failures. The colon belongs to the key, never to the name
        // or operator before it.
        for (src, want) in [
            // `import Bitwise, only: [&&&: 2, |||: 2, <<<: 2]`
            ("[&&&: 2]", "&&&:"),
            ("[|||: 2]", "|||:"),
            ("[<<<: 2]", "<<<:"),
            // `aliases: ["ecto.create": [...]]`
            (r#"["ecto.create": []]"#, r#""ecto.create":"#),
            // `groups_for_modules: [Engine: [A, B]]`
            ("[Engine: []]", "Engine:"),
            // lowercase, the ordinary case
            ("[do: 1]", "do:"),
        ] {
            let l = lex(src);
            let key = l.text(l.significant_indices().nth(1).unwrap());
            assert_eq!(key, want, "wrong key token for {src:?}");
        }
    }

    #[test]
    fn step_range_and_bitstrings_split_correctly() {
        // `(r + 1)..6//1` is a stepped range, and `1//-1` is the step
        // operator followed by a unary minus. Greedy longest-match over
        // operator bytes made both of these a single invalid "operator".
        assert_eq!(kinds("1..6//1"), [Int, Range, Int, Ternary, Int]);
        assert_eq!(kinds("1//-1"), [Int, Ternary, Dual, Int]);
        assert_eq!(kinds("1//1"), [Int, Ternary, Int]);
        // `<<>>` is an empty bitstring and `<<<>>` is an arrow then a
        // bitstring, not four-byte operators.
        assert_eq!(kinds("<<>>"), [LBitstring, RBitstring]);
        assert_eq!(
            kinds("x = <<1, 2>>"),
            [Identifier, Match, LBitstring, Int, Comma, Int, RBitstring]
        );
        assert_eq!(
            kinds("a<<<>>b"),
            [Identifier, Arrow, RBitstring, Identifier]
        );
        // `|>>` is not one operator: `arrow_op` is `|>`, so the three bytes
        // split as the pipe then a bare `>`. Elixir's own tokenizer is greedy
        // left-to-right and agrees; `<<a |>> b>>` is a syntax error there
        // ("error: syntax error before: '>'"), so this asserts the split, not
        // a form we are failing to support.
        assert_eq!(kinds("|>>"), [Pipe, Rel]);
        // And in a real generator, where the `|>` and `>>` are separated.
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
        // Regression: `{` sits in the same classification table as `&&&`, so
        // letting every operator take a key colon merged `{` and `:` into one
        // bogus key. That broke every tuple, map and struct in the language.
        assert_eq!(kinds("{:a}"), [LCurly, Atom, RCurly]);
        assert_eq!(kinds("{a: 1}"), [LCurly, Identifier, Int, RCurly]);
        assert_eq!(kinds("{}"), [LCurly, RCurly]);
        assert_eq!(kinds("(a: 1)"), [LParen, Identifier, Int, RParen]);
        assert_eq!(kinds("[a: 1]"), [LBracket, Identifier, Int, RBracket]);
        assert_eq!(kinds("%{a: 1}"), [Percent, LCurly, Identifier, Int, RCurly]);
        assert_eq!(kinds("%Foo{}"), [Percent, Alias, LCurly, RCurly]);
        // And the real operator keys still work.
        assert_eq!(kinds("[&&&: 2]"), [LBracket, Identifier, Int, RBracket]);
    }
    #[test]
    fn a_bare_pipe_is_a_cons_not_the_pipe_operator() {
        // `[head | tail]` is a cons cell. The grammar gives `|` the same class
        // as `|>`, so parsing is unchanged, but the two are different tokens on
        // purpose: `piped_before` matches `Pipe` to add the piped argument, and
        // a cons made that add one to a recursive call's arity -- `[n | f(n-1)]`
        // was indexed as `f/2` against a definition of `f/1`, so the function
        // could not resolve from its own body.
        assert_eq!(
            kinds("[h | t]"),
            [LBracket, Identifier, Cons, Identifier, RBracket]
        );
        // The pipe operator itself keeps its own kind.
        assert_eq!(kinds("a |> b"), [Identifier, Pipe, Identifier]);
        assert_eq!(kinds("a ||| b"), [Identifier, Or, Identifier]);
    }

    #[test]
    fn multibyte_text_in_comments_does_not_split_a_codepoint() {
        // Regression from the first corpus sweep. A byte-wise advance through
        // the em-dash left `pos` mid-codepoint, and the next `peek` sliced the
        // source at a non-boundary, which panics.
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
        // Lowercase interpolates, so the hole is found and the span runs to
        // the true closing delimiter.
        assert_eq!(kinds(r#"~s/a#{b}c/"#), [Sigil]);
        assert_eq!(kinds(r#"~S/a#{b}c/"#), [Sigil]);
        // Both are one token, but the *text* must be identical in span, which
        // is only true if the scanner did not stop at an interior delimiter.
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
        // An unterminated sigil must not eat the rest of the file as modifiers.
        let l = lex("~r/foo");
        assert!(l
            .diagnostics
            .iter()
            .any(|d| d.message.contains("unterminated sigil")));
    }

    /// The tokens of `src`, trivia dropped, as `(index, kind)` so the index can
    /// still be used against the full token list.
    fn significant(src: &str) -> Vec<(usize, SyntaxKind)> {
        // The index must be into the *full* token list, because that is what
        // `Lexed::text` indexes. `kinds` drops trivia, so enumerating it would
        // hand back positions that address the wrong token.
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
        // The `}` of `%{a: 1}` inside a hole must not close the hole. The hole
        // is real code now, so this asserts both that the braces nest and that
        // the text after the hole is still string content rather than code.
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
        // A string inside a hole is itself a string, with its own hole. The
        // outer hole must close at its own `}` and the trailing text must be
        // string content.
        let src = r#""a #{ "b #{ c } d" } e""#;
        let l = lex(src);
        let k = kinds(src);
        // The nested string is lexed as a string, its own hole as code, and the
        // outer hole closes at the right brace.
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
        // A `"""` inside content does not close it, because it is not first on
        // its line.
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

    /// A quoted atom with a hole in it is one atom.
    ///
    /// `:"a#{b}"` is an atom in Elixir, not an atom followed by a string.
    /// The lexer stopped the atom at the hole and resumed the tail as a
    /// string, so the atom was reported as two kinds at once and its closing
    /// quote came back as a `String` token.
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
        // A byte-wise bump inside a multi-byte char would make the token text
        // unsliceable, which panics on the next `.text()` call.
        let l = lex("héllo = 1");
        assert_eq!(l.text(0), "héllo");
    }

    #[test]
    fn every_operator_is_usable_as_an_atom() {
        // Regression from the 1249-file scale sweep. The atom path had its own
        // list of "operator bytes" that omitted `@` and `%`, so `:@` and
        // `:%{}` were rejected -- and `{:@, _, _}` is how AST-matching code
        // spells a module attribute. It now classifies through the same table
        // the operators use, so the two cannot drift apart again.
        for atom in [
            ":@", // `%{}` is one atom: the empty map.
            ":%{}", ":<=", ":|>", ":===", ":+", ":<>", ":&&&", ":|||", ":..//", ":<|>",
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

    /// A quoted key whose string holds an interpolation is still a key.
    ///
    /// `["#{@pre}/config.exs": "config.exs"]` is how Phoenix spells generated
    /// paths. The hole made the literal unfinished, so the key-colon rule
    /// declined and the bare `:` was lexed as an atom -- every such file
    /// reported "invalid atom literal". Phoenix had four of them.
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

    /// `:{}` is the empty map, and `&>/2` is an operator capture.
    ///
    /// Both are ordinary in the AST-matching code Phoenix and Elixir itself are
    /// written in. `:{}` matched no operator table because `{` is not an
    /// operator, and `&>/2` put `>` where an infix expression expects an
    /// operand on its left. Between them they were the whole of the remaining
    /// Phoenix parse failures that were ours.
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

    /// A triple-quoted sigil keeps its hole opener at the end of the token.
    ///
    /// `~s"""` bodies are how Phoenix writes HEEx templates. When the scan
    /// stopped at a `#{` hole, `scan_modifiers` still ran and ate the first
    /// character of the enclosed code, so the token ended on `x` instead of
    /// `#{` and `parse_primary` never folded the hole.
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

    /// A resumed string suffix stops at the next hole.
    ///
    /// `"#{a}-#{:rand.uniform(n)}"` is two holes in one literal. The suffix
    /// after the first is `-#{`; treating it as finished and looking for a
    /// keyword colon there produced a single identifier `-#{` and lost the
    /// second interpolation entirely.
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

    /// A parenthesised function type may have several parameters.
    ///
    /// `(term -> term)` already parsed; `(term, term -> term)` stopped at the
    /// comma and the `)` became unexpected. Elixir's own `@type` declarations
    /// use the multi-parameter form throughout -- 36 of the 73 files that still
    /// failed on the stdlib were this one construct.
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

    /// `\u{...}` is braced and its length varies.
    ///
    /// `\uXXXX` is a fixed four digits, and the scanner read both as four, so
    /// `\u{A}` -- three bytes after the `u` -- ate the closing quote and the
    /// string ran to end of line. Elixir's own `binary_test.exs` uses it.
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

    /// `\0` is a complete escape on its own.
    ///
    /// Consuming three octal digits unconditionally ate the closing quote of
    /// `"\0"`, ran the string to end of line, and dropped every definition
    /// after it in the file. The Elixir standard library's `File` module lost
    /// four that way, and its `normalize_modes` clauses with them.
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

    /// An atom whose *name* is escaped.
    ///
    /// `:\\n`, `:\\s`, `:\\\\`, `:\"`, `:\\<` are ordinary in code that compares
    /// characters rather than typing them, and the operator table matches none
    /// of them, so every one was reported "invalid atom literal".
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

    /// `:<<>>` is one atom.
    ///
    /// No operator table contains it -- the longest classifying prefix of
    /// `<<>>` is `<<` -- so the closing `>` was left dangling. `unquote(:<<>>)`
    /// is how Elixir's `special_forms` spells a compile error, and it appeared
    /// in five stdlib files.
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

    /// An atom can be a keyword key, and `:%%` is an atom.
    ///
    /// `[:%: 1]` is how Elixir's own `map_test.exs` spells a percent key. The
    /// colon has to ride along with the atom, the way it does for a bare
    /// identifier, or the `:` is left to be read as an atom of its own.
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

    /// An atom may carry a keyword key's colon.
    ///
    /// `[:%: :%{}]` is how Elixir's own `map_test.exs` writes it. The lexer
    /// already produced `Atom ":%:"`; the parser's `at_kw_key` only accepted an
    /// `Identifier`, so the pair was parsed as an expression. A *quoted* atom
    /// must stay excluded -- `:"a:"` also ends in a colon but is a value.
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
