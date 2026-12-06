//! L1 parser: recursive descent with precedence climbing over the precedence
//! table in `kind.rs`, producing a lossless `rowan` tree.
//!
//! **The error-tolerance contract, which is the whole product:**
//!
//! ```text
//! parse(text) -> (GreenNode, Vec<Diagnostic>)
//! ```
//!
//! Every input produces a tree. Not most inputs. Every one. The parser never
//! returns an empty tree for non-empty input, and never panics.
//!
//! Two decisions carry most of that weight:
//!
//! * **Every token is written to the builder, trivia included.** Trivia is
//!   emitted lazily, just before the next significant token the parser
//!   consumes. That is what makes the tree lossless, and it means recovery
//!   can never "lose" a byte.
//! * **Recovery resynchronises instead of bailing.** An unexpected token
//!   becomes an `ErrorNode` with a diagnostic, and the scan continues to the
//!   next `do`/`end`/`,`/`)` boundary. One bad line does not cost the file.
//!
//! **Keyword lists versus `do` blocks** needs no special case here. The lexer
//! already resolved it: `do: 1` lexes as one `Identifier` token carrying its
//! colon, while a real block opens with the `Do` keyword. They are different
//! tokens, so no parser rule can confuse them. That is why the colon is
//! consumed in the lexer rather than left for a lookahead dance.

use rowan::{
    Checkpoint, GreenNode, GreenNodeBuilder, SyntaxKind as RowKind, SyntaxNode, TextRange, TextSize,
};

use super::kind::InfixClass;
use super::kind::SyntaxKind::{self, *};
use super::lexer::lex;
use super::token::{Diagnostic, LineIndex};

/// The parse result. `green` is what an incremental query caches; `syntax` is
/// the same tree with a cursor API for L3 to walk.
pub struct Parse {
    pub green: GreenNode,
    pub syntax: SyntaxNode<super::kind::Bestowen>,
    pub diagnostics: Vec<Diagnostic>,
}

/// `min_bp` for a prefix operator's operand.
///
/// Unary binds looser than `**` (`-2 ** 2` is `-4` in Elixir), so the operand
/// takes everything tighter than the prefix operator. `->` is the tightest
/// operator in the language, so sitting *above* it is what keeps a clause
/// arrow from being swallowed as part of the head: `^truncated -> value` and
/// `@v1 -> value` are patterns, not a pin of a stab expression.
const PREFIX_BP: u16 = InfixClass::Stab.binding_power() + 1;

pub fn parse_str(src: &str) -> Parse {
    let mut p = Parser::new(src);
    p.parse_file();
    let diagnostics = p.diagnostics;
    let green = p.builder.finish();
    let syntax = SyntaxNode::new_root(green.clone());
    Parse {
        green,
        syntax,
        diagnostics,
    }
}

struct Parser<'a> {
    src: &'a str,

    /// Every token, trivia included, with its byte span. Indices into this
    /// are what the builder emits in.
    all_kinds: Vec<SyntaxKind>,
    all_spans: Vec<(usize, usize)>,

    /// Indices into `all_*` of the non-trivia tokens, ending with `Eof`.
    sig: Vec<usize>,
    /// Kinds of the significant tokens, for lookahead.
    sig_kinds: Vec<SyntaxKind>,
    /// Text of the significant tokens.
    sig_texts: Vec<&'a str>,
    /// True when a newline separates this token from the previous one. Elixir
    /// ends an expression at a newline, so nearly every loop needs this.
    sig_line_start: Vec<bool>,

    pos: usize,
    /// Next index into `all_*` still to be written to the builder.
    emitted: usize,

    /// Greater than zero while parsing a `quote` body. A `def` inside a
    /// quoted block is a macro call, not a definition, and must not produce
    /// a `Def` node.
    quote_depth: usize,
    /// Adopted from the lexer so a file with diagnostics builds its line
    /// index once, not once per layer.
    lines: Option<LineIndex>,

    /// True where `->` terminates the construct rather than acting as an
    /// operator: a `fn` parameter list, and an attribute value, whose clause
    /// heads are written `@v1 -> value`. Everywhere else the arrow is an
    /// operator and belongs to the expression.
    no_stab: bool,
    /// How many `do` blocks have been parsed. A module's body is one, and
    /// the name's expression can take it, so the count is what says whether
    /// a module got a body.
    blocks: usize,

    builder: GreenNodeBuilder<'static>,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        let lexed = lex(src);
        let mut all_kinds = Vec::with_capacity(lexed.len());
        let mut all_spans = Vec::with_capacity(lexed.len() + 1);
        for i in 0..lexed.len() {
            all_kinds.push(lexed.kind(i));
            all_spans.push((lexed.offsets[i], lexed.offsets[i + 1]));
        }

        let mut sig = Vec::new();
        let mut sig_kinds = Vec::new();
        let mut sig_texts = Vec::new();
        let mut sig_line_start = Vec::new();
        let mut prev_end = 0usize;
        for (i, &(s, e)) in all_spans.iter().enumerate() {
            let kind = lexed.kind(i);
            if kind.is_trivia() {
                continue;
            }
            sig.push(i);
            sig_kinds.push(kind);
            sig_texts.push(lexed.text(i));
            sig_line_start.push(src[prev_end..s].contains('\n'));
            prev_end = e;
        }

        Parser {
            src,
            all_kinds,
            all_spans,
            sig,
            sig_kinds,
            sig_texts,
            sig_line_start,
            pos: 0,
            quote_depth: 0,
            no_stab: false,
            blocks: 0,
            emitted: 0,
            builder: GreenNodeBuilder::new(),
            diagnostics: lexed.diagnostics,
            lines: lexed.lines,
        }
    }

    // ---- cursor -------------------------------------------------------

    #[inline]
    fn kind(&self) -> SyntaxKind {
        self.sig_kinds.get(self.pos).copied().unwrap_or(Eof)
    }

    #[inline]
    fn text(&self) -> &'a str {
        self.sig_texts.get(self.pos).copied().unwrap_or("")
    }

    #[inline]
    fn kind_at(&self, n: usize) -> SyntaxKind {
        self.sig_kinds.get(self.pos + n).copied().unwrap_or(Eof)
    }

    #[inline]
    fn at(&self, kind: SyntaxKind) -> bool {
        self.kind() == kind
    }

    #[inline]
    fn at_eof(&self) -> bool {
        self.pos >= self.sig_kinds.len() || self.kind() == Eof
    }

    #[inline]
    fn at_line_start(&self) -> bool {
        self.sig_line_start.get(self.pos).copied().unwrap_or(false)
    }

    fn at_word(&self, word: &str) -> bool {
        self.kind() == Identifier && self.text() == word
    }

    /// An `Identifier` whose text ends in a colon: `do:`, `else:`, `Engine:`.
    /// The lexer put the colon in the token, so this is the whole test.
    fn at_kw_key(&self) -> bool {
        if !self.text().ends_with(':') || self.text() == "::" {
            return false;
        }
        match self.kind() {
            Identifier => true,
            // An atom can carry the colon too: `[:%: :%{}]` is a keyword pair
            // whose key is the atom `:%`. A *quoted* atom is excluded -- `:"a:"`
            // also ends in a colon but is a value, not a key.
            Atom => !self.text().starts_with(":\""),
            _ => false,
        }
    }

    /// Is the `quote` we are sitting on the head of a block form?
    ///
    /// `quote` is an ordinary identifier, so it cannot simply be treated as a
    /// block opener. The scan tracks bracket depth so a `do` inside
    /// `bind_quoted: [...]` cannot be mistaken for the block opener, and stops
    /// at the first `end`, `;` or EOF. The bound keeps a stray identifier
    /// named `quote` from scanning the rest of the file.
    ///
    /// There is deliberately no newline bail. One was written and removed
    /// because it was measured to change nothing: with `quote x` followed by a
    /// `defmodule` on the next line, the same definitions are indexed with and
    /// without it, in a `def` body and at module-body level alike. A bound no
    /// input distinguishes is a bound no test can cover.
    fn quote_block_follows(&self) -> bool {
        let mut depth = 0i32;
        for n in 1..64usize {
            match self.kind_at(n) {
                LParen | LBracket | LCurly | LBitstring => depth += 1,
                RParen | RBracket | RCurly => depth = (depth - 1).max(0),
                End | Semicolon | Eof => return false,
                Do if depth == 0 => return true,
                _ => {}
            }
        }
        false
    }

    /// True for the keywords that introduce a module body.
    fn at_module_def(&self) -> bool {
        if self.kind() != Identifier
            || !matches!(self.text(), "defmodule" | "defprotocol" | "defimpl")
        {
            return false;
        }
        // A declaration names its module bare -- `defmodule Foo do`. The
        // parenthesised form is a *call* to the macro, and reading it as a
        // declaration invented modules: the Elixir standard library's
        // `guard_test.exs` contains `defmodule(LiteralUsage, do:
        // defguard("literal is bad"))`, testing exactly that shape, and we
        // indexed 54 modules where the file declares 52.
        self.kind_at(1) != LParen
    }
    /// `defmodule (Name, opts...) do` -- a parenthesised form that opens a
    /// module body, rather than `defmodule(Foo, do: bar)`, a call to the macro.
    ///
    /// Keying on the parenthesis alone cannot tell them apart, and getting it
    /// wrong is silent in both directions: treating `defmodule ((( A do` as a
    /// call let a file that does not compile parse with no `ErrorNode` and no
    /// diagnostic, which is exactly the silent recovery `spec/testing.md` says
    /// cannot happen. What follows the closing parenthesis decides it -- a module
    fn at_def(&self) -> bool {
        self.kind() == Identifier
            && matches!(
                self.text(),
                "def"
                    | "defp"
                    | "defmacro"
                    | "defmacrop"
                    | "defdelegate"
                    | "defguard"
                    | "defguardp"
                    | "defstruct"
                    | "defexception"
            )
            // `for x <- xs, def <- defs do` names a generator `def`. Reading
            // that as a definition invented a `def` function the source never
            // declares.
            && self.kind_at(1) != InMatch
            // `def = {:def, [], [...]}` binds a variable named `def`. The
            // `<-` case above is the same mistake in a comprehension; `=` is
            // the plain one, and `ex_unit/lib/ex_unit/case.ex` writes it while
            // building the AST for a definition. Reading it as a declaration
            // dropped the whole right-hand side and every `end` after it.
            && self.kind_at(1) != Match
            // `defguard(args, expr, caller)` and `defdelegate(Kernel, :erlang)`
            // are *calls* to the macro, not declarations. A parenthesis does
            // not by itself decide it: `defmacro (..) do` declares
            // `Kernel../2`, so the parenthesised form is a definition exactly
            // when what it wraps is an operator. Reading the call form as a
            // definition invented three phantom definitions in the Elixir
            // standard library; refusing every parenthesised form lost `../2`.
            && (self.kind_at(1) != LParen || self.kind_at(2).as_infix_class().is_some())
    }

    /// True when the current token is an operator being used as a name.
    ///
    /// `def +value do`, `defmacro !value` and `def <<>> do` all name the
    /// function with one. Only punctuation counts: `value` is an identifier
    /// and belongs on the ordinary path.
    fn at_operator_name(&self) -> bool {
        // `not`, `and`, `or` and `in` lex as keywords, not identifiers, and
        // `def not value do` names `Kernel.not/1` exactly as `def not(value)`
        // does.
        if matches!(self.kind(), Not | And | Or | In) {
            return true;
        }
        let text = self.text();
        !text.is_empty()
            && text.bytes().all(|b| {
                matches!(
                    b,
                    b'+' | b'-'
                        | b'*'
                        | b'/'
                        | b'<'
                        | b'>'
                        | b'='
                        | b'!'
                        | b'^'
                        | b'&'
                        | b'|'
                        | b'~'
                        | b'.'
                        | b'?'
                        | b'\\'
                )
            })
    }

    // ---- emission -----------------------------------------------------

    /// Write every not-yet-written token before the current one, so trivia is
    /// never lost no matter which path the parser took.
    fn flush(&mut self) {
        let target = self.sig[self.pos.min(self.sig.len() - 1)];
        while self.emitted < target {
            let (s, e) = self.all_spans[self.emitted];
            self.builder.token(
                RowKind(self.all_kinds[self.emitted] as u16),
                &self.src[s..e],
            );
            self.emitted += 1;
        }
    }

    fn bump(&mut self) {
        if self.pos >= self.sig.len() {
            return;
        }
        self.flush();
        let i = self.pos;
        let (s, e) = self.all_spans[self.sig[i]];
        self.builder
            .token(RowKind(self.sig_kinds[i] as u16), &self.src[s..e]);
        self.emitted = self.sig[i] + 1;
        self.pos += 1;
    }

    /// Run `f`, wrapping whatever it consumed in a node of `kind`.
    ///
    /// A checkpoint rather than `start_node` before `f`, because the node's
    /// extent is not known until the children are parsed. If `f` consumes
    /// nothing the checkpoint is simply dropped, so no empty node appears.
    fn wrap(&mut self, kind: SyntaxKind, f: impl FnOnce(&mut Self)) {
        // Trivia before a node belongs *before* the node. The builder writes
        // trivia lazily, just before the next significant token, so without
        // this flush the whitespace and the newline of the previous line land
        // inside the node's own range. Every downstream range -- hover,
        // goto-definition, a diagnostic -- would then start on the wrong line.
        self.flush();
        let cp: Checkpoint = self.builder.checkpoint();
        let before = self.emitted;
        f(self);
        if self.emitted == before {
            return;
        }
        self.builder.start_node_at(cp, RowKind(kind as u16));
        self.builder.finish_node();
    }

    fn start(&mut self, kind: SyntaxKind) {
        self.builder.start_node(RowKind(kind as u16));
    }

    fn finish(&mut self) {
        self.builder.finish_node();
    }

    // ---- diagnostics --------------------------------------------------

    fn offset(&self) -> usize {
        if self.pos < self.sig.len() {
            self.all_spans[self.sig[self.pos]].0
        } else {
            self.src.len()
        }
    }

    /// One place that builds a diagnostic, so every one carries a line and a
    /// column and shares the one line index.
    fn push_diagnostic(&mut self, from: usize, to: usize, message: impl Into<std::string::String>) {
        let lines = self.lines.get_or_insert_with(|| LineIndex::new(self.src));
        let (line, column) = lines.line_col(self.src, from);
        self.diagnostics.push(Diagnostic::new(
            TextRange::new(TextSize::from(from as u32), TextSize::from(to as u32)),
            line,
            column,
            message,
        ));
    }

    fn report(&mut self, from: usize, message: impl Into<std::string::String>) {
        let to = self.offset().max(from);
        self.push_diagnostic(from, to, message);
    }

    // ---- recovery -----------------------------------------------------

    /// Tokens that mean the enclosing construct is intact again. Resyncing on
    /// these is what keeps one syntax error from swallowing a whole file.
    fn at_sync_point(&self) -> bool {
        matches!(
            self.kind(),
            End | Do | Stab | Comma | RParen | RBracket | RCurly | RBitstring | Eof
        )
    }

    /// Wrap junk in an `ErrorNode` and say why.
    fn recover(&mut self, what: &str) {
        if self.at_eof() {
            // Report even with nothing left to wrap. Returning here made every
            // construct that ran to end of input fail *silently* -- an unclosed
            // `(` at EOF consumed everything, so there was no token left for an
            // `ErrorNode` and the diagnostic went with it. Five cases in
            // `scripts/unclosed_brackets.py` were quiet for this reason alone.
            // A diagnostic with no node around it is still worth having; the
            // spec forbids a silent recovery, not a node-less report.
            self.report(
                self.offset(),
                format!("unexpected end of input, expected {what}"),
            );
            return;
        }
        let from = self.offset();
        let start_pos = self.pos;
        self.wrap(ErrorNode, |p| {
            while !p.at_eof() && !p.at_sync_point() {
                p.bump();
            }
            // Always consume something, or the caller loops forever.
            if p.pos == start_pos {
                p.bump();
            }
        });
        self.report(from, format!("unexpected token, expected {what}"));
    }

    /// Consume one token, reporting that it was not expected.
    fn eat_or_recover(&mut self, kind: SyntaxKind, what: &str) {
        if self.at(kind) {
            self.bump();
        } else {
            self.recover(what);
        }
    }

    /// Wrap everything remaining in an `ErrorNode` and say why.
    ///
    /// Used when a construct runs to end of file, where `recover` has no sync
    /// point left to stop at. A tree with no error node would claim the file
    /// was fine, which is worse than crashing: the user would trust it.
    ///
    /// The drain condition is `emitted`, not "not at end of input". Trailing
    /// trivia and the `Eof` token are still unwritten when this runs, so a
    /// loop that stops at `Eof` wraps nothing and the error vanishes.
    fn error_tail(&mut self, message: impl Into<std::string::String>) {
        if self.emitted >= self.all_kinds.len() {
            return;
        }
        let from = self
            .emitted
            .checked_sub(1)
            .map_or(0, |i| self.all_spans[i].1);
        self.wrap(ErrorNode, |p| {
            while p.emitted < p.all_kinds.len() {
                p.flush();
                p.bump();
            }
        });
        let to = self.src.len();
        self.push_diagnostic(from, to, message);
    }

    // ---- file ---------------------------------------------------------

    fn parse_file(&mut self) {
        self.start(SourceFile);
        while !self.at_eof() {
            let before = self.pos;
            self.parse_item();
            if self.pos == before {
                // Nothing consumed. Only reachable if a branch returns early
                // on a token it did not handle; burn it so we cannot spin.
                self.recover("an expression");
            }
            self.eat_trailing_separator();
        }
        // The loop stops *at* `Eof`, so the trailing trivia and the `Eof`
        // token itself are still unwritten. Without this the tree silently
        // drops the file's final newline and is not lossless.
        self.flush();
        self.bump();
        self.finish();
    }

    fn parse_item(&mut self) {
        // Inside `quote`, a `def` is a macro call, not a definition. Treating
        // it as one is the documented accuracy ceiling: no definition may
        // originate from a quoted body.
        if self.quote_depth > 0 {
            self.parse_expr(0);
            return;
        }
        if self.at_module_def() {
            self.parse_module();
        } else if self.at_def() {
            self.parse_def();
        } else if self.at_word("quote") && self.quote_block_follows() {
            // Not `quote` immediately followed by `do`. `quote bind_quoted:
            // [opts: opts], generated: true do` is the same construct with
            // options in between, and demanding the `do` here meant it never
            // reached `parse_quote` at all: the options were parsed as an
            // ordinary call and the block that followed was indexed as real
            // code, which is how definitions inside a quoted body became
            // phantom definitions.
            self.parse_quote();
            // `quote do ... end |> Macro.update_meta(...)` -- a pipe applied to
            // the block it just produced. Without this the block ended the
            // expression and the `|>` began a new, unparseable one.
            self.parse_infix_tail(0);
        } else {
            self.parse_expr(0);
        }
    }

    // ---- module and definitions ---------------------------------------

    fn parse_module(&mut self) {
        self.wrap(Module, |p| {
            // `defmodule` and `defimpl` are macros whose module name is
            // *evaluated*: `defmodule name do`, `defmodule :erlang_like do`,
            // `defimpl encoder, for: X do` and even `defmodule 1 + 2, do: :ok`
            // all take the name from a runtime value. Elixir accepts that last
            // one -- `elixir/test/elixir/kernel_test.exs` asserts it raises
            // `invalid module name: 3` at *runtime*, so the source is valid and
            // refusing to parse it was a defect that no corpus figure exposed,
            // because the file was assumed to be a deliberate failure.
            //
            // `defprotocol` is the exception: its name is not evaluated, so it
            // does have to be an alias.
            let from = p.offset();
            let name_is_evaluated = p.text() != "defprotocol";
            p.bump(); // defmodule / defprotocol / defimpl
                      // A module has a body: a `do` block, or the keyword list the
                      // macro takes instead. `defmodule Foo` on its own declares
                      // nothing, and accepting it as a module told the index that a
                      // file held a module when it held a broken line.
                      //
                      // The name is an expression, and it can take the `do` block with
                      // it -- `defmodule Foo do ... end` is the name `Foo` with a
                      // block -- so the count of parsed blocks is what says whether
                      // the body is there.
            let blocks = p.blocks;
            let mut has_body = false;
            if !name_is_evaluated && !p.at(Alias) && !p.at(Do) && !p.at_eof() {
                p.recover("a module name");
            } else if !p.at(Do) && !p.at_eof() {
                p.parse_expr(0);
                // `defimpl Protocol, for: Type do ... end`
                if p.at(Comma) {
                    p.parse_args_no_parens();
                    has_body = true;
                }
            }
            if p.at(Do) {
                p.parse_do_block();
                has_body = true;
            }
            if !has_body && p.blocks == blocks {
                p.report(from, "expected a module body");
            }
        });
    }

    fn parse_def(&mut self) {
        self.wrap(Def, |p| {
            p.bump(); // def / defp / ...
            loop {
                p.wrap(FunctionClause, |p| {
                    p.parse_def_head();
                    if p.at(Do) {
                        p.parse_do_block();
                    } else if p.at(Comma) {
                        p.parse_args_no_parens();
                    }
                });
                // Another clause of the same definition.
                if p.at_def() && !p.at_line_start() {
                    p.bump();
                } else {
                    break;
                }
            }
        });
    }

    /// `name(args) when guard` and the bodiless `def name, args:` forms.
    fn parse_def_head(&mut self) {
        // `def +value do` names the function with an operator. Parsing that as
        // an expression expects a left operand and fails, so the whole
        // definition was dropped: the Elixir standard library's `Kernel`
        // declares nine this way -- `+`, `-`, `*`, `==`, `!` and their macro
        // forms -- and the corpus test named every one as "not in the index".
        // `@{` and `@[` are expressions, not attribute names. Bumping both
        // tokens consumed the brace and left the tuple head unconsumed, so
        // `defmacro @{:__aliases__, _meta, _args} do` lost its whole head.
        // `Kernel` writes two of those. A plain `@name` keeps the two-bump
        // path; these fall through to `parse_expr` below.
        if self.at(At) && self.kind_at(1) == Identifier {
            self.bump();
            self.bump();
            return;
        }
        // `defmacro (..) do` declares `Kernel../2`: the operator is the name,
        // parenthesised. Reading `(..)` as an expression wants an operand on
        // each side of the range operator and finds neither.
        if self.at(LParen) && self.kind_at(1).as_infix_class().is_some() {
            self.bump();
            self.bump();
            if self.at(RParen) {
                self.bump();
            }
            return;
        }
        if self.at_operator_name() {
            self.bump();
            // `defmacro !{:!, _, [value]} do` -- the operand is a tuple literal,
            // so after the operator the head is an expression, not a second bare
            // token. `defmacro !value` takes the two-bump path below.
            if self.at(LCurly) {
                self.parse_expr(0);
                return;
            }
            if !self.at(Do) && !self.at(LParen) && !self.at_eof() {
                self.bump();
            }
            return;
        }
        if self.at_kw_key() {
            self.parse_kw_pair();
            return;
        }
        self.parse_expr(0);
        if self.at(LParen) {
            self.parse_paren_args();
        } else if self.can_start_call_arg() {
            // Definition arguments need no parentheses: `defstruct [:a, :b]`
            // and `def foo a, b` are both idiomatic. `can_start_call_arg`
            // already refuses a leading `do`, `when` or newline, so the
            // block and guard forms are unaffected.
            self.parse_args_no_parens();
        }
        // The capture list, `def f(x) when is_integer(x)`.
        if self.at(When) {
            self.bump();
            self.parse_expr(0);
        }
    }

    fn parse_attribute(&mut self) {
        self.wrap(Attribute, |p| {
            p.bump(); // @
                      // The name is parsed as an expression rather than bumped, for two
                      // reasons. `@type t :: {...}` needs `::` to attach to the name,
                      // and the existing line-start rule then stops a bare `@mask64`
                      // from swallowing the *next* line as a call argument, which is
                      // what an attribute with no value looks like.
                      //
                      // `no_stab` because `@v1 -> value` is a clause head, not an
                      // attribute of the expression `v1 -> value`.
            let saved = p.no_stab;
            p.no_stab = true;
            p.parse_expr(0);
            if p.at(Do) {
                p.parse_do_block();
            }
            p.no_stab = saved;
        });
    }

    /// `quote do ... end`. Opaque to L3: no definition may originate inside,
    /// which is the accuracy ceiling the architecture documents.
    fn parse_quote(&mut self) {
        self.wrap(Quote, |p| {
            p.bump(); // quote
            p.quote_depth += 1;
            if p.at(Do) {
                p.parse_do_block();
            } else {
                p.parse_args_no_parens();
                // `quote bind_quoted: [opts: opts], generated: true do`.
                // Testing for `do` only up front meant the options were eaten
                // as bare arguments and the block after them was parsed
                // *outside* the quote, with `quote_depth` already back to
                // zero -- so every definition in the quoted body was indexed as
                // a real one. Task 1.2 says a quoted body yields zero.
                if p.at(Do) {
                    p.parse_do_block();
                }
            }
            p.quote_depth -= 1;
        });
    }

    // ---- blocks -------------------------------------------------------

    fn parse_do_block(&mut self) {
        // The count of `do` blocks parsed so far. A module's body is one of
        // them, and the name's own expression can swallow it -- `defmodule Foo
        // do ... end` is parsed as the name `Foo` with a block -- so the
        // count is what says whether the module got a body at all.
        self.blocks += 1;
        self.wrap(Block, |p| {
            p.bump(); // do
            p.parse_block_statements();
            if p.at(End) {
                p.bump();
            } else {
                p.error_tail("unterminated `do` block, expected `end`");
            }
        });
    }

    /// Statements until `end`, a `->` clause, or the next `rescue`/`after`
    /// section. Every loop here checks for zero progress, because that is the
    /// only way a parser hangs on hostile input.
    fn parse_block_statements(&mut self) {
        while !self.at_eof() && !self.at(End) {
            if self.at_section_keyword() {
                self.bump();
                continue;
            }
            let before = self.pos;
            self.parse_item();
            if self.pos == before {
                self.recover("an expression");
            }
            // A trailing comma between statements is legal, and idiomatic in
            // a formatted `mix.exs`. Leaving it behind makes the next
            // statement start on `,`, which nothing can parse.
            self.eat_trailing_separator();
        }
    }

    /// A statement separator left over from the statement just parsed.
    ///
    /// `,` and `;` are both statement separators, and a block body that leaves
    /// either behind comes back round and tries to parse it as an expression --
    /// which nothing can do. `,` is the idiomatic one in a formatted `mix.exs`;
    /// `;` is what `try do ...; rescue` is written with, and `ecto_sql`'s
    /// `integration_test/pg/transaction_test.exs` does exactly that. Handling
    /// only one of the two left the other as an expression wherever a comma
    /// would have been accepted.
    fn eat_trailing_separator(&mut self) {
        if self.at(Comma) || self.at(Semicolon) {
            self.bump();
        }
    }

    fn at_section_keyword(&self) -> bool {
        matches!(self.kind(), Rescue | After | Else | Catch)
    }

    /// A clause body: expressions until the construct ends. The next clause
    /// needs no special case here, because `->` is handled by `parse_binary`
    /// and produces its own `StabClause`.
    fn parse_clause_body(&mut self) {
        while !self.at_eof() && !self.at(End) && !self.at_section_keyword() {
            let before = self.pos;
            self.parse_item();
            if self.pos == before {
                self.recover("an expression");
            }
            self.eat_trailing_separator();
        }
    }

    // ---- expressions ---------------------------------------------------

    /// True when the current token can begin an expression *as the value of
    /// something else*, such as a keyword pair or an attribute.
    ///
    /// This is deliberately wider than `can_start_call_arg`. In
    /// `if x, do: -rescore`, the `-` is a negation. In `a - b` the same byte
    /// is subtraction. One predicate cannot be right for both, and `do: -1`
    /// is common enough that getting it wrong is a visible failure.
    fn can_start_value(&self) -> bool {
        // `async: not tags[:async]` is a keyword whose value is a negation,
        // and `do: -rescore` is a keyword whose value is a negative number.
        self.can_start_expr() || matches!(self.kind(), Dual | Not)
    }

    fn can_start_expr(&self) -> bool {
        match self.kind() {
            Int | Float | Char | Atom | String | Charlist | Sigil | Heredoc | Identifier
            | Alias | True | False | Nil | LParen | LBracket | LCurly | LBitstring | Percent
            | Fn => true,
            // Prefix positions only. Treating these as "starts an expression"
            // is what makes `a - b` stop being subtraction.
            Unary | At | Capture | Ellipsis | InMatch => true,
            _ => false,
        }
    }

    /// True when the current token can be a parenthesised-free call argument.
    /// A newline ends the call, which is why `[1, 2]\n|> f()` works but
    /// `foo\nbar` is two statements and not `foo(bar)`.
    fn can_start_call_arg(&self) -> bool {
        !self.at_line_start() && self.can_start_expr() && !self.at(Dot)
    }

    fn parse_expr(&mut self, min_bp: u16) {
        self.parse_binary(min_bp);
    }

    fn parse_binary(&mut self, min_bp: u16) {
        self.parse_unary();
        self.parse_infix_tail(min_bp);
    }

    /// The infix loop, split out so a construct that parses its own primary can
    /// re-enter it. `parse_item` sends a `quote do ... end` block straight to
    /// `parse_quote` and used to stop there, so `quote do ... end |> f()` lost
    /// its pipe -- and that is how a quoted block is rewritten, in
    /// `elixir/lib/regex.ex` and in Livebook. `x = quote do ... end |> f()`
    /// worked, because the right-hand side of `=` goes through `parse_expr`,
    /// which is what made the failure look like it was about pipes.
    fn parse_infix_tail(&mut self, min_bp: u16) {
        loop {
            if self.at_eof() {
                break;
            }

            // `not in` is a single operator in the grammar, which files
            // `in` and `not in` under one class, but it is two tokens here.
            // Without this the expression ends at `x` and the `not` starts a
            // fresh statement, which is what `x not in list` does not mean.
            if self.at(Not) && self.kind_at(1) == In {
                let bp = InfixClass::In.binding_power();
                if bp >= min_bp {
                    let cp = self.builder.checkpoint();
                    let before = self.emitted;
                    self.bump();
                    self.bump();
                    self.parse_binary(bp);
                    if self.emitted > before {
                        self.builder.start_node_at(cp, RowKind(BinaryOp as u16));
                        self.builder.finish_node();
                    }
                    continue;
                }
            }
            let Some(class) = self.kind().as_infix_class() else {
                break;
            };
            // `.` is a call, not an operator; the postfix loop owns it.
            if class == InfixClass::Dot {
                break;
            }
            // A `fn` parameter list ends at its `->`; there the arrow is a
            // terminator, not an operator.
            if class == InfixClass::Stab && self.no_stab {
                break;
            }
            let bp = class.binding_power();
            if bp < min_bp {
                break;
            }
            // An operator at the start of a line continues the previous
            // expression. That is not a special case bolted on for pipes: it
            // is why the leading-`|>` style is legal, and it is how every
            // wrapped call in the corpus is written. A *non* operator at line
            // start still ends the expression, so `foo()\nbar()` stays two
            // statements.
            let is_stab = class == InfixClass::Stab;
            let is_pipe = class == InfixClass::Pipe && self.text().starts_with("|>");
            let next_min = match class.assoc() {
                // Right-associative: the right side may take the same
                // operator again, so the floor drops by one.
                super::kind::Assoc::Right => bp - 1,
                // `Nonassoc` is treated as left here. The grammar forbids
                // `& &x`, but accepting it is the error-tolerant choice,
                // and it cannot mis-parse anything already valid.
                _ => bp,
            };
            let cp = self.builder.checkpoint();
            let before = self.emitted;
            self.bump();
            // A `->` right-hand side is a clause *body*: `case x do :a ->
            // defp branch, do: 1 end` declares `branch/0`, because a case
            // clause is not a scope boundary and `def` is a contextual
            // keyword. Only `parse_item` consults `at_def`, so parsing the
            // body as a plain expression turned the definition into a call
            // and dropped it with no diagnostic. `fn` never reaches here: it
            // consumes its own `->` and already goes through `parse_item`.
            if is_stab {
                self.parse_item();
            } else {
                self.parse_binary(next_min);
            }
            if self.emitted > before {
                let node = if is_stab {
                    StabClause
                } else if is_pipe {
                    PipeExpr
                } else {
                    BinaryOp
                };
                self.builder.start_node_at(cp, RowKind(node as u16));
                self.builder.finish_node();
            }
        }
    }

    fn parse_unary(&mut self) {
        // A module block is a complete expression in any position, not only
        // where a statement may start: Elixir's own tests write
        // `result = defmodule Sample do ... end`, and `parse_expr` is what the
        // right-hand side of `=` goes through. Definitions are deliberately
        // *not* added here -- doing so leaked defs out of a quote body and
        // turned `for def <- defs` into a definition.
        if self.quote_depth == 0 && self.at_module_def() {
            self.parse_module();
            return;
        }
        match self.kind() {
            At => {
                self.parse_attribute();
                return;
            }
            Capture => {
                self.parse_capture();
                // `&1.id` is a field access on the captured value, so the
                // postfix loop has to run over a capture too. Returning here
                // without it left `&1.id == node.id` unparseable.
                self.parse_postfix_tail();
                return;
            }
            // `..3` and a bare `..` -- a range with no left operand. `..` is
            // otherwise only reachable as an infix operator, so `f(.., y)` and
            // `x = (..)` had nowhere to start. The right side is optional, which
            // is what makes a bare `..` a range at all. `1..`, `1..3` and
            // `0..-1//1` go through the infix loop and never reach here.
            Range => {
                self.bump();
                if self.can_start_expr() {
                    self.parse_binary(InfixClass::Range.binding_power() + 1);
                }
                return;
            }
            // `h(== / 2)` -- an operator used as a function reference, with no
            // `&`. Elixir's own tokenizer reclassifies an operator followed by
            // `/` as a `capture_op` precisely so the grammar can accept it where
            // an expression starts (`capture_op_eol matched_expr` in
            // `elixir_parser.yrl`); this is that rule. The trailing arity is
            // what distinguishes it from the start of a division, which is why
            // the `/` is required rather than assumed.
            _ if self.kind_at(1) == Mult
                && self.kind_at(2) == Int
                && (self.at_operator_name() || self.kind().as_infix_class().is_some()) =>
            {
                self.wrap(Call, |p| {
                    p.bump();
                    p.bump();
                    p.bump();
                });
                self.parse_postfix_tail();
                return;
            }
            // `Dual` covers a leading `-` and `+`. `-1` is a negation, and
            // without this arm every negative literal and every `do: -1`
            // was a syntax error.
            // `...` is deliberately absent. It is a complete term in a
            // typespec (`@spec f(...) :: t`, `[atom, ...]`), so it must reach
            // `parse_primary` rather than claiming an operand here. When this
            // arm took it, every definition after such a spec was lost.
            Unary | Not | InMatch | Dual => {
                self.wrap(UnaryOp, |p| {
                    p.bump();
                    p.parse_expr(PREFIX_BP);
                });
                return;
            }
            _ => {}
        }
        self.parse_postfix();
    }

    /// `&1`, `&foo/1`, `&(&1)`. The arity after the slash is what makes this
    /// a capture rather than a division.
    fn parse_capture(&mut self) {
        self.wrap(CaptureExpr, |p| {
            p.bump(); // &
            if p.kind() == Int {
                p.bump();
                return;
            }
            // `&>/2` captures an operator rather than a call. The operator is
            // a complete operand here -- there is nothing to its left -- so it
            // is taken directly rather than parsed as an infix expression,
            // which would demand one.
            if p.kind().is_token()
                && (p.kind().as_infix_class().is_some() || matches!(p.kind(), Not | Unary))
            {
                p.bump();
            } else {
                p.parse_expr(PREFIX_BP);
            }
            if p.at(Mult) && p.text() == "/" && p.kind_at(1) == Int {
                p.bump();
                p.bump();
            }
        });
    }

    fn parse_postfix(&mut self) {
        // Any nested expression is a fresh context for `->`. The flag exists
        // only so `@v1 -> value` reads as a clause head; leaving it set while
        // descending would make every arrow inside
        // `@castling_masks (for sq <- 0..63 do cond do sq == 0 -> ... end)` a
        // syntax error.
        let saved = self.no_stab;
        self.no_stab = false;
        self.parse_primary();
        self.parse_postfix_tail();
        self.no_stab = saved;
    }

    /// The `.field`, `(args)` and `do` loop on its own, without a primary in
    /// front. A capture already produced one, so `&1.id` must continue here
    /// rather than re-enter `parse_primary` and expect a second operand.
    fn parse_postfix_tail(&mut self) {
        loop {
            if self.at_eof() {
                break;
            }
            if self.at(Dot) && !self.at_line_start() {
                // `Foo.bar`, `foo.bar(1)`, `a.b.c`
                self.wrap(Call, |p| {
                    p.bump();
                    if !p.at_eof() {
                        p.parse_postfix_arg();
                    }
                });
                continue;
            }
            if self.at(LParen) && !self.at_line_start() {
                self.parse_paren_args();
                continue;
            }
            if self.at(Do) && !self.at_line_start() {
                // A call with a block: `if x do ... end`.
                self.parse_do_block();
                continue;
            }
            if self.can_start_call_arg() {
                self.wrap(Call, |p| p.parse_args_no_parens());
                continue;
            }
            break;
        }
    }

    /// The target of a dot: a name, or a bracketed expression.
    fn parse_postfix_arg(&mut self) {
        match self.kind() {
            // After a dot the grammar is `dot_identifier`: any name at all,
            // including one that is otherwise a keyword. `range.end.line`,
            // `map.end_column` and `queue.in/2` are all ordinary code, and
            // the keywords matter most precisely because `end` and `start` are
            // what range structs are written with.
            Identifier | Alias | True | False | Nil | In | And | Or | Not | When | End | Do
            | After | Else | Catch | Rescue | Fn => {
                self.bump();
                if self.at(LParen) && !self.at_line_start() {
                    self.parse_paren_args();
                }
            }
            // A name after a dot may itself be an operator. `Kernel.++/2` is
            // ordinary Elixir and appears throughout Phoenix, where a
            // pipeline appends to a list with it.
            k if k.is_token() && k.as_infix_class().is_some() => {
                self.bump();
                if self.at(LParen) && !self.at_line_start() {
                    self.parse_paren_args();
                }
            }
            LParen => {
                self.wrap(Call, |p| p.parse_paren_args());
            }
            LBracket => self.parse_list(),
            LCurly => self.parse_brace(),
            _ => self.parse_unary(),
        }
    }

    fn parse_paren_args(&mut self) {
        self.bump(); // (
                     // A zero-arity arrow can also arrive here rather than through the
                     // `LParen` primary: after `when` in a typespec, `fun:` is taken as a
                     // name and its `(` as a call's parentheses, so `fun: (-> result)` is
                     // parsed as arguments. Both paths need it.
        if self.at(Stab) {
            self.bump();
        }
        while !self.at(RParen) && !self.at_eof() {
            let before = self.pos;
            // A module or definition block is a complete argument. Elixir's own
            // tests generate a module to compile with
            // `write_beam(defn Sample do ... end)`, and `parse_expr` has no
            // rule for `defmodule`, so the block was swallowed as raw arguments
            // and the module vanished from the tree -- nine stdlib files, every
            // one a clean parse.
            if self.at_kw_key() {
                self.parse_kw_pair();
            } else if self.at_module_def() {
                self.parse_module();
            } else {
                self.parse_expr(0);
            }
            if self.at(Comma) {
                self.bump();
            } else if !self.at(RParen) && !self.at_eof() {
                // Elixir allows newline-separated arguments. Keep going.
            }
            if self.pos == before {
                self.recover("an argument");
            }
        }
        self.eat_or_recover(RParen, "`)`");
    }

    /// Arguments with no surrounding parentheses: `f a, b`, `import X, only:
    /// [y]`. Commas are absorbed here rather than in `parse_expr`, so that a
    /// list and an argument list stay distinguishable.
    fn parse_args_no_parens(&mut self) {
        loop {
            if self.at(Comma) {
                self.bump();
                continue;
            }
            if !self.can_start_call_arg() && !self.at_kw_key() {
                break;
            }
            let before = self.pos;
            if self.at_kw_key() {
                self.parse_kw_pair();
            } else {
                self.parse_expr(0);
            }
            if self.pos == before {
                break;
            }
            if !self.at(Comma) {
                break;
            }
        }
    }

    fn parse_kw_pair(&mut self) {
        self.wrap(KeywordPair, |p| {
            p.bump(); // the key, colon included
            if p.can_start_value() {
                p.parse_expr(0);
            } else {
                let from = p.offset();
                p.report(from, "keyword key has no value");
            }
        });
    }

    fn parse_primary(&mut self) {
        match self.kind() {
            Int | Float | Char | Atom | String | Charlist | Sigil | Heredoc => {
                // A literal whose text ends at a `#{` is the *prefix* of an
                // interpolation: the lexer stopped there so the enclosed code
                // would be lexed as code. Parse that code, then the close, then
                // the suffix, and fold all of it into this one literal.
                let opens = self.text().ends_with("#{");
                self.bump();
                if opens {
                    // A string can hold several holes, and each resumed suffix
                    // can open another: `"a#{x}b#{y}c"` arrives as
                    // String, code, close, String, code, close, String.
                    loop {
                        if !self.at(InterpolationClose) {
                            self.parse_expr(0);
                        }
                        if !self.at(InterpolationClose) {
                            break;
                        }
                        self.bump();
                        if self.at(String) || self.at(Heredoc) {
                            let more = self.text().ends_with("#{");
                            self.bump();
                            if !more {
                                break;
                            }
                            continue;
                        }
                        break;
                    }
                }
            }
            Identifier | Alias | True | False | Nil => {
                self.bump();
            }
            Fn => self.parse_fn(),
            LParen => {
                self.bump();
                // `()` is the empty tuple. Everything below parses an
                // expression inside the parentheses, and with nothing there the
                // parser recovered instead -- which cost the rest of the
                // enclosing definition. The Elixir standard library writes it
                // both as a value and as a nullary `fn` pattern.
                if self.at(RParen) {
                    self.bump();
                    return;
                }
                if self.at(Stab) {
                    // A zero-arity function type: `@type f :: (-> result)` and
                    // `@callback c((-> result), opts :: Keyword.t())`. The `->`
                    // opens the type and is followed by its return type. A
                    // clause head cannot reach here -- `fn ->` goes through
                    // `parse_fn`, `x -> y` through the infix arm -- so this is
                    // unambiguous, and without it recovery ran on and cost the
                    // rest of `ecto/lib/ecto/repo.ex` its definitions.
                    self.bump();
                }
                // A parenthesised function type: `(term -> term)` and
                // `(term, term -> term)`. The parameters are comma-separated
                // before the arrow, so a single `parse_expr` stops at the
                // comma and the `)` is then unexpected. `(term -> term)`
                // alone already worked, which is why this only surfaced on
                // Elixir's own `@type` declarations.
                self.parse_expr(0);
                // `(:foo :bar)` on one line is a tuple and already parses. The
                // same thing written across lines -- `(⏎ :foo ⏎ :bar ⏎)` -- is
                // how Elixir's quoted-AST tests spell it, and a newline joins
                // the expressions exactly as whitespace joins them on one line.
                //
                // The `pos` guard is not defensive: without it this loop
                // spins forever, because `parse_expr` on an unexpected token
                // recovers without consuming, `at_line_start` stays true, and
                // nothing advances. A 17-second corpus sweep became one that
                // did not finish in 1,800. The same guard belongs in every
                // loop added to this parser.
                while !self.at(RParen) && !self.at(Comma) && self.at_line_start() {
                    let before = self.pos;
                    self.parse_expr(0);
                    if self.pos == before {
                        break;
                    }
                }
                while self.at(Comma) && self.kind_at(1) != RParen {
                    self.bump();
                    self.parse_expr(0);
                }
                if self.at(Stab) {
                    self.bump();
                    self.parse_expr(0);
                }
                self.eat_or_recover(RParen, "`)`");
            }
            LBracket => self.parse_list(),
            LCurly => self.parse_brace(),
            LBitstring => self.parse_bitstring(),
            Percent => self.parse_percent(),
            At => self.parse_attribute(),
            Capture => self.parse_capture(),
            // `...` is a complete term in a typespec: `@spec f(...) :: t`
            // and `[atom, ...]` both end the ellipsis with nothing after it.
            // Treating it as a prefix operator demanded an operand that never
            // came, and the recovery cascaded until every definition in the
            // file was lost.
            Ellipsis => self.bump(),
            Unary | Not | InMatch => {
                self.wrap(UnaryOp, |p| {
                    p.bump();
                    p.parse_expr(PREFIX_BP);
                });
            }
            _ => self.recover("an expression"),
        }
    }

    fn parse_fn(&mut self) {
        self.wrap(Call, |p| {
            p.bump(); // fn
                      // Parameters, or a `->` immediately for the nullary case.
            let saved = p.no_stab;
            p.no_stab = true;
            // `fn () -> body end` is a nullary function written with explicit
            // parentheses, and it is not rare: the Elixir standard library's
            // own `quote_test.exs` writes `() -> 1`. Parsing `()` as a
            // parenthesised expression expects something inside it, so the
            // whole file failed to parse past that line.
            if p.at(LParen) && p.kind_at(1) == RParen {
                p.bump();
                p.bump();
            }
            // `When` stops the loop because with no parameter there is nothing
            // for the guard to ride along with. With parameters the guard is
            // consumed as part of the last one, so `When` never reaches this
            // test, and stopping on it costs nothing.
            while !p.at(Stab) && !p.at(End) && !p.at(When) && !p.at_eof() {
                let before = p.pos;
                p.parse_expr(0);
                p.eat_trailing_separator();
                if p.pos == before {
                    p.recover("a parameter");
                    break;
                }
            }
            p.no_stab = saved;
            // `fn () when node() == :a -> true end` guards a parameter list
            // that is empty. With parameters the guard rides along with the
            // last one, so nothing is left over here; with none, nothing ever
            // reads the `when` and the `->` check reports it missing.
            if p.at(When) {
                p.bump();
                p.parse_expr(0);
            }
            if p.at(Stab) {
                p.bump();
            } else {
                let from = p.offset();
                p.report(from, "expected `->` in `fn`");
            }
            p.parse_clause_body();
            if p.at(End) {
                p.bump();
            } else {
                p.error_tail("unterminated `fn`, expected `end`");
            }
        });
    }

    fn parse_list(&mut self) {
        self.bump(); // [
        while !self.at(RBracket) && !self.at_eof() {
            let before = self.pos;
            if self.at_kw_key() {
                self.parse_kw_pair();
            } else {
                let cp = self.builder.checkpoint();
                let emitted = self.emitted;
                self.parse_expr(0);
                // `[%{}: 1]` -- a map literal used as a keyword key. Every other
                // key form has a token that absorbs the colon, so nothing else
                // reaches here; a map has no room for it and the colon arrives
                // on its own. Elixir accepts this, so the pair is built here.
                if self.at(Colon) {
                    self.bump();
                    if self.can_start_value() {
                        self.parse_expr(0);
                    }
                    if self.emitted > emitted {
                        self.builder.start_node_at(cp, RowKind(KeywordPair as u16));
                        self.builder.finish_node();
                    }
                }
            }
            if self.at(Comma) {
                self.bump();
            }
            if self.pos == before {
                self.recover("a list element");
            }
        }
        self.eat_or_recover(RBracket, "`]`");
    }

    /// `{...}` is a tuple. Maps are `%{...}`, which arrives via `parse_percent`.
    fn parse_brace(&mut self) {
        self.bump(); // {
        while !self.at(RCurly) && !self.at_eof() {
            let before = self.pos;
            if self.at_kw_key() {
                self.parse_kw_pair();
            } else {
                self.parse_expr(0);
            }
            if self.at(Comma) {
                self.bump();
            }
            if self.pos == before {
                self.recover("a tuple element");
            }
        }
        self.eat_or_recover(RCurly, "`}`");
    }

    fn parse_bitstring(&mut self) {
        self.bump(); // <<
        while !self.at(RBitstring) && !self.at_eof() {
            let before = self.pos;
            self.parse_expr(0);
            if self.at(Comma) {
                self.bump();
            }
            if self.pos == before {
                self.recover("a bitstring segment");
            }
        }
        self.eat_or_recover(RBitstring, "`>>`");
    }

    /// `%{a: 1}` is a map, `%Foo{a: 1}` is a struct. `%` is not a binary
    /// operator in Elixir, so it always introduces one of the two.
    fn parse_percent(&mut self) {
        if self.kind_at(1) == LCurly {
            self.bump(); // %
            self.parse_brace();
            return;
        }
        self.wrap(StructLiteral, |p| {
            p.bump(); // %
            if p.at(Alias) || p.at(Identifier) {
                p.bump();
            } else if p.at(Unary) && p.text() == "^" {
                p.wrap(UnaryOp, |p| {
                    p.bump();
                    if p.at(Identifier) || p.at(Alias) {
                        p.bump();
                    }
                });
            } else if p.at(At) {
                p.wrap(Attribute, |p| {
                    p.bump();
                    if p.at(Identifier) || p.at(Alias) {
                        p.bump();
                    }
                });
            }
            if p.at(LCurly) {
                p.bump();
                while !p.at(RCurly) && !p.at_eof() {
                    let before = p.pos;
                    if p.at_kw_key() {
                        p.parse_kw_pair();
                    } else {
                        p.parse_expr(0);
                    }
                    if p.at(Comma) {
                        p.bump();
                    }
                    if p.pos == before {
                        p.recover("a struct field");
                    }
                }
                p.eat_or_recover(RCurly, "`}`");
            } else {
                let from = p.offset();
                p.report(from, "expected a struct name or `{` after `%`");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::SyntaxKind;

    /// How many modules and distinct functions a source yields.
    ///
    /// Counted through `ModuleIndex`, not by counting `Def` nodes: the parser
    /// emits one `Def` per clause and the index groups the clauses of one
    /// function, so the two differ by design and only the index is what a
    /// consumer sees.
    fn shape(src: &str) -> (usize, usize) {
        let parse = parse_str(src);
        assert_eq!(
            parse.diagnostics.len(),
            0,
            "must parse clean: {:?}",
            parse
                .diagnostics
                .iter()
                .map(|d| d.message.clone())
                .collect::<Vec<_>>()
        );
        let index = crate::semantics::module_index(&parse.syntax, src);
        let defs: usize = index.modules.iter().map(|m| m.defs.len()).sum();
        (index.modules.len(), defs)
    }

    // Eight shapes that all shipped broken.
    //
    // Each was found by putting the Elixir standard library in the corpus
    // sweep, which needs a third-party checkout no CI has. Left unguarded
    // here they would regress the moment that corpus is not run -- the same
    // silence that let them ship in the first place.

    /// `defmodule(Foo, do: ...)` is a call to the macro, not a declaration.
    /// Read as a declaration it invented four modules in `guard_test.exs`.
    /// Broken input that runs to end of file must still say so.
    ///
    /// An unclosed `(` consumes everything, leaving no token for an `ErrorNode`
    /// to wrap -- and `recover` used to return at end of input without
    /// reporting, so five shapes in `scripts/unclosed_brackets.py` failed
    /// silently. The spec forbids a silent recovery; a diagnostic with no node
    /// around it satisfies that, and is what these now produce.
    #[test]
    fn an_unclosed_bracket_at_end_of_file_is_reported() {
        for src in [
            "f(1\n",
            "x = (1\n",
            "[1\n",
            "{1\n",
            "defmodule ((( A do\nend\n",
        ] {
            let parse = parse_str(src);
            assert!(
                !parse.diagnostics.is_empty(),
                "expected a diagnostic for {src:?}, got none"
            );
        }
    }

    #[test]
    fn a_parenthesised_defmodule_is_a_call() {
        assert_eq!(
            shape("defmodule(LiteralUsage, do: defguard(1))\n"),
            (0, 0),
            "a call declares nothing"
        );
        assert_eq!(
            shape("defmodule A do\nend\n").0,
            1,
            "the bare form still declares a module"
        );
    }

    /// A module with no body is a parse error.
    ///
    /// `defmodule Foo` declares nothing: there is no `do` block and no
    /// keyword body. Accepting it as a module told the index that a file
    /// held a module when it held a broken line, and the file parsed clean.
    ///
    /// The two bodies Elixir accepts are a `do` block and a keyword list, so
    /// both must still parse clean.
    #[test]
    fn a_module_without_a_body_is_a_parse_error() {
        for src in [
            "defmodule Foo\n",
            "defmodule Foo",
            "defmodule Foo\ndefmodule Bar do\nend\n",
        ] {
            let parse = parse_str(src);
            assert!(
                !parse.diagnostics.is_empty(),
                "{src:?} parsed as a module with no body"
            );
        }
        for src in [
            "defmodule Foo do\nend\n",
            "defmodule Foo, do: :ok\n",
            "defimpl Foo, for: Bar do\nend\n",
        ] {
            let parse = parse_str(src);
            assert!(
                parse.diagnostics.is_empty(),
                "{src:?} produced {:?}",
                parse
                    .diagnostics
                    .iter()
                    .map(|d| d.message.clone())
                    .collect::<Vec<_>>()
            );
        }
    }

    /// `def +value do` names a function with an operator. Parsing that as an
    /// expression wants a left operand, so nine definitions in `Kernel` were
    /// dropped.
    #[test]
    fn an_operator_can_name_a_function() {
        assert_eq!(
            shape("defmodule A do\n  def +value do\n    1\n  end\nend\n").1,
            1
        );
        assert_eq!(
            shape("defmodule A do\n  defmacro !value do\n    1\n  end\nend\n").1,
            1
        );
    }

    /// `def not value do` names `Kernel.not/1`, and `not` lexes as a keyword
    /// rather than an identifier.
    #[test]
    fn a_keyword_operator_can_name_a_function() {
        assert_eq!(
            shape("defmodule A do\n  def not value do\n    1\n  end\nend\n").1,
            1
        );
    }

    /// `defmacro @expr` declares a function named after a module attribute,
    /// which is how `Kernel` declares `@`.
    #[test]
    fn a_module_attribute_can_name_a_function() {
        // Two clauses of one function: the index groups them, so this is one.
        assert_eq!(
            shape("defmodule A do\n  defmacro @expr\n  defmacro @expr do\n    1\n  end\nend\n").1,
            1
        );
        assert_eq!(shape("defmodule A do\n  defmacro @expr\nend\n").1, 1);
    }

    /// `()` is the empty tuple, and also a nullary `fn` pattern.
    /// `quote_test.exs` writes `() -> 1` and would not parse past it.
    #[test]
    fn an_empty_pair_is_a_tuple_and_a_nullary_pattern() {
        assert_eq!(
            shape("defmodule A do\n  def f do\n    x = ()\n    x\n  end\nend\n").1,
            1
        );
        assert_eq!(
            shape("defmodule A do\n  def f do\n    fn () -> 1 end\n  end\nend\n").1,
            1
        );
    }

    /// `defguard(args, expr, caller)` is a call; `defmacro (..) do` declares
    /// `Kernel../2`. A parenthesis does not by itself decide which.
    #[test]
    fn a_parenthesis_after_a_definition_keyword_is_not_always_a_call() {
        assert_eq!(
            shape("defmodule A do\n  defguard(args, expr, caller)\nend\n").1,
            0,
            "the call form declares nothing"
        );
        assert_eq!(
            shape("defmodule A do\n  defmacro (..) do\n    1\n  end\nend\n").1,
            1,
            "a parenthesised operator is still a name"
        );
    }

    /// Every prefix of a real file must parse without panicking.
    ///
    /// A half-typed file is the normal case in an editor, not the exception,
    /// and one hand-written broken snippet does not stand in for it: the crash
    /// that matters is the one at the byte where the user happens to stop
    /// typing. Truncating at every offset hits every such boundary
    /// deterministically, which a fuzzer would only reach by luck and at a cost
    /// this box cannot spare.
    ///
    /// Three properties, all the contract the rest of the engine relies on: no
    /// panic from the parser, no panic from the semantic layer over what it
    /// returns, and a tree for every input including the empty one.
    #[test]
    fn every_prefix_of_a_real_file_parses_without_panicking() {
        const SOURCES: [&str; 3] = [
            // Grouped alias, nested module, keyword options, defaults, guards.
            "defmodule Example.Peer.PEX do\n  use GenServer\n               alias Example.Peer.{Connection, Controller}\n               def start_link(opts \\\\ []) when is_list(opts) do\n                 GenServer.start_link(__MODULE__, opts, name: __MODULE__)\n               end\n\n  defmodule Tracker do\n    @moduledoc false\n                 def start_link(_), do: Agent.start_link(fn -> %{} end)\n               end\nend\n",
            // Heredocs, sigils, interpolation, bitstrings, rescue.
            "defmodule P do\n  @doc \"\"\"\n  example:\n      iex> P.go([1, 2])\n  \"\"\"\n               def go(list) do\n    case \\\\#{Enum.count(list)}\\n      n when n > 0 -> \\n        for <<x::8 <- list>>, do: x\n      _ -> raise ArgumentError, message: \\\"empty\\\"\n    end\n               rescue\n    e -> reraise e, __STACKTRACE__\n  end\nend\n",
            // Pipelines, capture syntax, structs, multi-clause defs.
            "defmodule Q do\n  defstruct [:a, :b]\n               def a(%__MODULE__{} = s, opts \\\\ []) when is_list(opts), do: {s, opts}\n               def a(s, _o, x), do: {s, x}\n               def run(xs), do: xs |> Enum.map(&to_string/1) |> Enum.filter(&(&1 != \\\"\\\"))\n               def apply_a(s, o \\\\ []), do: apply(a(s, o), [s, o])\nend\n",
        ];
        let mut checked = 0usize;
        for src in SOURCES {
            for cut in 0..=src.len() {
                let head = match src.get(..cut) {
                    Some(h) if src.is_char_boundary(cut) => h,
                    _ => continue,
                };
                // The contract: no panic, and a tree whatever the input.
                checked += 1;
                let parse = parse_str(head);
                // The semantic layer runs on the same half-typed file, so it
                // gets the same sweep. A parser that returns a tree and an
                // indexer that then panics on it is the same crash from the
                // user's side.
                let _ = crate::semantics::module_index(&parse.syntax, head);
                assert!(
                    parse.syntax.descendants().count() > 0 || head.trim().is_empty(),
                    "a non-empty prefix yielded no tree: {:?}",
                    head
                );
            }
        }
        // A sweep that silently stops sweeping is the worst shape a property
        // test can take: it passes forever and proves nothing. If the sources
        // are ever shortened or a boundary check starts rejecting them, this
        // says so instead.
        // Relative to the sources, not an absolute number: cuts that land
        // inside a multi-byte character are skipped, and the sources carry
        // interpolation and escapes. Half the offsets is far above a no-op and
        // far below the real count, so it survives both a genuine regression and
        // an edit to the fixtures.
        let offsets: usize = SOURCES.iter().map(|s| s.len() + 1).sum();
        assert!(
            checked * 2 > offsets,
            "only {checked} of ~{offsets} prefixes were parsed; the sweep is \
             not running"
        );
    }

    /// The test that proves the product. From `spec/testing.md` Part 3,
    /// unchanged. All three assertions matter, and none may be weakened.
    #[test]
    fn parses_broken_code_without_panicking() {
        let broken = "defmodule A do\n  def f do\n    case x do\n";
        let parse = parse_str(broken);
        assert!(
            !parse.green.to_string().is_empty(),
            "must yield a tree even when unterminated"
        );
        assert!(
            parse
                .syntax
                .descendants()
                .any(|n| n.kind() == SyntaxKind::ErrorNode),
            "the error must be represented, not swallowed"
        );
        assert!(
            !parse.diagnostics.is_empty(),
            "an error node without a diagnostic is invisible to the user"
        );
    }
    #[test]
    fn unterminated_interpolation_hole_produces_an_error_node() {
        for src in ["\"#{foo", "\"\"\"\n#{foo"] {
            let parse = parse_str(src);
            let diag = parse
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
            let errors: Vec<_> = parse
                .syntax
                .descendants()
                .filter(|n| n.kind() == SyntaxKind::ErrorNode)
                .collect();
            assert!(
                !errors.is_empty(),
                "the unterminated hole must carry an ErrorNode for {src:?}"
            );
            for span in errors.iter().map(|n| n.text_range()) {
                assert!(
                    parse.diagnostics.iter().any(|d| {
                        d.range.start() <= span.start() && d.range.end() >= span.end()
                    }),
                    "ErrorNode at {span:?} has no covering diagnostic for {src:?}"
                );
            }
            assert_eq!(parse.green.to_string(), src, "tree lost bytes for {src:?}");
        }
        for src in ["\"#{foo}\"", "\"#{foo}bar\""] {
            let parse = parse_str(src);
            assert!(
                parse.diagnostics.is_empty(),
                "valid interpolation reported for {src:?}"
            );
            assert!(
                parse
                    .syntax
                    .descendants()
                    .all(|n| n.kind() != SyntaxKind::ErrorNode),
                "valid interpolation produced an ErrorNode for {src:?}"
            );
        }
    }

    #[test]
    fn never_returns_an_empty_tree_for_non_empty_input() {
        for src in [
            "",
            " ",
            "defmodule A do\n  def f do\n    case x do\n",
            "def f do\n  [do: 1, do: 2]\n",
            "x = ~r/\n",
            "x = ~s#{unclosed\n",
            "\"\"\"\nheredoc\n",
            "a |> b() |> \n",
            "%Struct{field: \n",
            "fn -> \n",
            "?\\\n",
            "alias A.B, as: \n",
            "def f(a, b) do\n",
            "case x do\n  {:ok, y} -> y\n",
            "[\n",
            "{\n",
            "<<\n",
            "def\n",
            "defmodule\n",
            "@\n",
            "fn\n",
        ] {
            let parse = parse_str(src);
            if src.is_empty() {
                continue;
            }
            assert!(
                !parse.green.to_string().is_empty(),
                "empty tree for {src:?}"
            );
        }
    }

    #[test]
    fn tree_reconstructs_the_source_byte_for_byte() {
        // Losslessness is a product promise: every byte, including trivia,
        // must survive into the tree or the file cannot be re-rendered.
        for src in [
            "defmodule A do\n  @moduledoc \"\"\"\n  hi #{x}\n  \"\"\"\n  def f(x), do: x\nend\n",
            "a = ~r/foo/iu\nb = ~S/no #{interp} here/\n",
            "x = [h | t]\ny = <<1, 2>>\nz = 1..6//1\n",
            "  indented   \t stuff \n",
            "# just a comment\n",
        ] {
            let parse = parse_str(src);
            assert_eq!(parse.green.to_string(), src, "tree lost bytes for {src:?}");
        }
    }

    #[test]
    fn keyword_list_and_do_block_stay_distinct() {
        // The lexer resolves this by giving `do:` and `do` different tokens.
        let kw = parse_str("[do: 1, else: 2]");
        assert_eq!(
            kw.syntax
                .descendants()
                .filter(|n| n.kind() == KeywordPair)
                .count(),
            2
        );

        let block = parse_str("if x do\n  1\nend");
        assert_eq!(
            block
                .syntax
                .descendants()
                .filter(|n| n.kind() == Block)
                .count(),
            1
        );
        assert_eq!(
            block
                .syntax
                .descendants()
                .filter(|n| n.kind() == KeywordPair)
                .count(),
            0
        );
    }
    #[test]
    fn dynamic_struct_names_parse_clean_and_lossless() {
        for src in [
            "defmodule M do\n  def f(%^struct_name{}), do: match?(%^struct_name{}, 1)\nend\n",
            "defmodule M do\n  def inspect(%@for{redact: r} = error), do: r\nend\n",
            "defmodule M do\n  def f(%Alias{a: 1}), do: :ok\nend\n",
            "defmodule M do\n  def f(%{a: 1}), do: :ok\nend\n",
        ] {
            let parse = parse_str(src);
            assert!(
                parse.diagnostics.is_empty(),
                "{src:?} {:?}",
                parse.diagnostics
            );
            assert_eq!(parse.green.to_string(), src);
        }
        let count = |src: &str, kind| {
            parse_str(src)
                .syntax
                .descendants()
                .filter(|n| n.kind() == kind)
                .count()
        };
        assert_eq!(count("%^struct_name{}\n", StructLiteral), 1);
        assert_eq!(count("%^struct_name{}\n", UnaryOp), 1);
        assert_eq!(count("%@for{}\n", StructLiteral), 1);
        assert_eq!(count("%@for{}\n", Attribute), 1);
        assert_eq!(count("%Alias{}\n", StructLiteral), 1);
        assert_eq!(count("%{a: 1}\n", StructLiteral), 0);
    }

    #[test]
    fn precedence_follows_the_grammar_table() {
        // `a = b |> c` is `a = (b |> c)`: the pipe binds tighter than the
        // match. Getting this backwards silently reorders real code.
        let parse = parse_str("a = b |> c");
        let text = parse.green.to_string();
        assert_eq!(text, "a = b |> c");
        // The pipe is its own node so L3 can see a pipeline at all.
        assert!(parse.syntax.descendants().any(|n| n.kind() == PipeExpr));

        // `2 ** 3 + 1` is `2 ** (3 + 1)` in Elixir. Unusual, and easy to
        // "fix" into the wrong answer.
        let parse = parse_str("2 ** 3 + 1");
        assert_eq!(parse.green.to_string(), "2 ** 3 + 1");
    }

    #[test]
    fn a_quote_body_produces_no_definitions() {
        // The documented accuracy ceiling: a `quote` body is opaque, so no
        // `def` may originate inside it.
        let parse = parse_str("quote do\n  def hidden(), do: 1\nend\ndef real(), do: 2");
        let in_quote: Vec<_> = parse
            .syntax
            .descendants()
            .filter(|n| n.kind() == Quote)
            .flat_map(|q| {
                q.descendants()
                    .filter(|n| n.kind() == Def)
                    .collect::<Vec<_>>()
            })
            .collect();
        assert!(in_quote.is_empty(), "a def leaked out of a quote body");
    }

    #[test]
    fn a_comprehension_generator_named_def_is_not_a_definition() {
        // A `for` generator may be called anything, including `def`. Treating
        // the keyword as a definition invented a `def` function the source
        // never declares, and the index then had a `Def` node it could not
        // account for.
        let parse = parse_str(
            "def fetch(specs) do\n  for {{name, arity}, defs} <- specs,\n      def <- defs do\n    {name, arity, def}\n  end\nend\n",
        );
        let defs: Vec<_> = parse
            .syntax
            .descendants()
            .filter(|n| n.kind() == Def)
            .collect();
        assert_eq!(defs.len(), 1, "only `def fetch/1` is a definition");
        assert!(
            parse.syntax.descendants().all(|n| n.kind() != ErrorNode),
            "the generator must still parse, not become an error"
        );
    }

    /// Every construct below was a real corpus failure, found by parsing
    /// 357 files of third-party Elixir. They are grouped into one realistic
    /// module so the assertion is that a *file* parses clean, not that
    /// fourteen fragments each happen to.
    #[test]
    fn parses_the_shapes_real_elixir_actually_uses() {
        let src = r#"
defmodule Shapes do
  @behaviour GenServer
  @timeout :infinity

  import Bitwise, only: [&&&: 2, |||: 2, <<<: 2]

  defstruct [
    :game_id,
    :white_player_id
  ]

  @type option ::
          {:depth, pos_integer()}
          | {:nodes, pos_integer()}
          | {:reporter, (map() -> any())}

  @castling_masks (for sq <- 0..63 do
                     cond do
                       sq == 0 -> 15 - @bq
                       sq == 4 -> 15 - @bk - @bq
                     end
                   end)

  @type names :: %{required(:bestmove) => String.t(), optional(:score) => integer()}

  defp classify(params) do
    single_pushes = shift(params) &&& bnot(all) &&& @mask64

    queued =
      Enum.reduce(segments ++ tail, state.queued, &:queue.in(&1, &2))

    %{state | queued: queued}
  end

  defp report(stats) do
    [
      summary("phoenix.endpoint.stop.duration",
        unit: {:native, :millisecond}
      ),
      summary("x", unit: {:native, :ms})
    ]
  end

  def handle(%{info: info} = s, opts) do
    result =
      info
      |> validate()
      |> cast(attrs, [:integer])

    steps =
      for <<chunk::binary-size(@segment) <- head>>, do: chunk

    if re_search?, do: -rescore, else: score
  end

  def dispatch(state, kind) do
    case kind do
      @ready -> :go
      ^pinned -> :stay
      other -> other
    end
  end

  def opts(state) do
    state
    | local_id: id,
      remote_id: conn_id
  end

  def is_new?(x), do: x not in [:a, :b]

  def render(assigns) do
    ~H"""
    <div class="max-w-2xl">
      <.modal id="m" />
    </div>
    """
  end

  def aliases do
    ["ecto.create": [], Engine: [], do: 1]
  end
end
"#;
        let parse = parse_str(src);
        assert_eq!(
            parse.green.to_string(),
            src,
            "the tree did not round-trip this module"
        );
        let errors: Vec<_> = parse
            .syntax
            .descendants()
            .filter(|n| n.kind() == SyntaxKind::ErrorNode)
            .collect();
        assert!(
            errors.is_empty(),
            "{} error node(s) on real-world shapes, first: {:?}",
            errors.len(),
            errors.first().map(|n| n.to_string())
        );
        assert!(
            parse.diagnostics.is_empty(),
            "unexpected diagnostics: {:?}",
            parse
                .diagnostics
                .iter()
                .map(|d| &d.message)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn diagnostics_point_at_the_right_line_and_column() {
        // An LSP client renders a diagnostic at `line`/`column`. If either is
        // wrong the user is shown an error somewhere they did not write it,
        // which is worse than not reporting it.
        for (src, want_line) in [
            ("defmodule A do\n  @x \"unterminated\nend\n", 2),
            ("x = 1\ny = \"oops\n", 2),
            ("a\n  b = ~r/noend\n", 2),
            // An unterminated block is reported where `end` was expected,
            // which is right after the last real token -- not on the line
            // after it, which is where a naive "current line" would put it.
            ("defmodule A do\n  def f do\n    case x do\n", 3),
        ] {
            let parse = parse_str(src);
            let d = parse
                .diagnostics
                .first()
                .unwrap_or_else(|| panic!("no diagnostic for {src:?}"));
            assert_eq!(d.line, want_line, "wrong line for {src:?}: {d:?}");
            assert!(d.column >= 1, "column is 1-based, got {}", d.column);
            assert!(
                u32::from(d.range.end()) <= src.len() as u32,
                "range runs past the end of {src:?}"
            );
        }
    }

    #[test]
    fn a_long_file_reports_positions_correctly() {
        // The line index is built once and queried by bisection. A file long
        // enough to exercise that is where an off-by-one would hide.
        let mut src = std::string::String::new();
        for i in 0..500 {
            src.push_str(&format!("defmodule M{i} do\n  @doc \"d{i}\"\nend\n\n"));
        }
        let broken = format!("{src}defmodule Broken do\n  @x \"unterminated\nend\n");
        let lines = broken.matches('\n').count() as u32;
        let parse = parse_str(&broken);
        let d = parse.diagnostics.last().expect("expected a diagnostic");
        assert_eq!(
            d.line,
            lines + 1,
            "wrong line in a {lines}-line file: {d:?}"
        );
    }

    /// `quote` with options is still a quote, and its body is opaque.
    ///
    /// Two places assumed `do` came immediately after `quote`, so
    /// `quote bind_quoted: [opts: opts], generated: true do` was parsed as an
    /// ordinary call and everything after it as real code. Definitions inside
    /// a quoted body then became phantom definitions -- false `references`
    /// hits, which is exactly what the differential harness scores as `extra`.
    #[test]
    fn a_quote_with_options_keeps_its_body_opaque() {
        let src = "defmodule Q do\n  defmacro __using__(opts) do\n    quote bind_quoted: [opts: opts], generated: true do\n      def inner, do: :ok\n    end\n  end\n  def outer, do: :ok\nend\n";
        let parse = parse_str(src);
        assert!(
            parse.diagnostics.is_empty(),
            "the fixture is valid Elixir and must parse without diagnostics: {:?}",
            parse.diagnostics
        );
        let index = crate::semantics::module_index(&parse.syntax, src);
        let names: Vec<&str> = index
            .modules
            .iter()
            .flat_map(|m| m.defs.iter())
            .map(|d| d.name.as_str())
            .collect();
        assert!(
            names.contains(&"outer"),
            "lost the definition after the quote: {names:?}"
        );
        assert!(
            !names.contains(&"inner"),
            "a definition inside a quoted body is a phantom: {names:?}"
        );
    }

    /// Two shapes the `quote ... do` scan has to get right.
    ///
    /// An option list may wrap onto the next line, and `quote` is an ordinary
    /// identifier a function may take as a parameter. Both reach the same
    /// scan, so both pin it: disabling that scan fails this test and
    /// `a_quote_with_options_keeps_its_body_opaque`.
    #[test]
    fn quote_options_may_wrap_and_quote_may_be_a_variable() {
        for (label, src) in [
            (
                "wrapped options",
                "defmodule C do\n  defmacro __using__(o) do\n    quote bind_quoted: [o: o],\n      generated: true do\n      def inner, do: :ok\n    end\n  end\n  def outer, do: :ok\nend\n",
            ),
            (
                "a variable named quote",
                "defmodule D do\n  def f(quote), do: quote\n  def outer, do: :ok\nend\n",
            ),
        ] {
            let parse = parse_str(src);
            assert!(
                parse.diagnostics.is_empty(),
                "{label} produced {:?}",
                parse.diagnostics
            );
            let index = crate::semantics::module_index(&parse.syntax, src);
            let names: Vec<&str> = index
                .modules
                .iter()
                .flat_map(|m| m.defs.iter())
                .map(|d| d.name.as_str())
                .collect();
            assert!(names.contains(&"outer"), "{label} lost `outer`: {names:?}");
            assert!(
                !names.contains(&"inner"),
                "{label} indexed a definition inside a quoted body: {names:?}"
            );
        }
    }

    /// `...` is a complete term in a typespec, not a prefix operator.
    ///
    /// Both arms that claimed it as a prefix demanded an operand that never
    /// came, so recovery ran on and every definition in the file was lost --
    /// 50 of them in one `ecto/lib/ecto/changeset.ex`, which is 1,720 lines
    /// of its body unreachable from the index.
    #[test]
    fn an_ellipsis_in_a_typespec_does_not_swallow_the_file() {
        for spec in [
            "@spec f(...) :: t",
            "@spec f(t, [atom, ...]) :: t",
            "@spec f(t, atom | [atom, ...], Ecto.Repo.t(), Keyword.t()) :: t",
        ] {
            let src = format!("defmodule M do\n  {spec}\n  def after_the_spec, do: :ok\nend\n");
            let parse = parse_str(&src);
            assert!(
                parse.diagnostics.is_empty(),
                "{spec} produced {:?}",
                parse.diagnostics
            );
            let index = crate::semantics::module_index(&parse.syntax, &src);
            let names: Vec<&str> = index
                .modules
                .iter()
                .flat_map(|m| m.defs.iter())
                .map(|d| d.name.as_str())
                .collect();
            assert!(
                names.contains(&"after_the_spec"),
                "{spec} lost the definition that follows it: {names:?}"
            );
        }
    }

    /// A zero-arity arrow reaches `parse_paren_args`, not just the `LParen`
    /// primary.
    ///
    /// After `when` in a typespec, `fun:` is taken as a name and its `(` as a
    /// call's parentheses, so `fun: (-> result)` arrives as an *argument*.
    /// `ecto_sql/lib/ecto/adapter/migration.ex` failed on exactly that line.
    #[test]
    fn a_zero_arity_arrow_parses_as_a_call_argument() {
        for src in [
            "defmodule A do\n  @callback f(x) :: result\n            when fun: (-> result)\nend\n",
            "defmodule B do\n  @callback f(x) :: result when fun: (-> result)\nend\n",
        ] {
            let parse = parse_str(src);
            assert_eq!(
                parse.diagnostics.len(),
                0,
                "expected no diagnostics:\n{}",
                src
            );
        }
    }

    /// A `defmodule` block can be a call argument.
    ///
    /// Elixir's own tests generate a module to compile with
    /// `write_beam(defn Sample do ... end)`. `parse_expr` has no `defmodule`
    /// case, so the block was swallowed as raw arguments and the module
    /// vanished from the tree -- nine stdlib files, every one a clean parse.
    #[test]
    fn a_module_block_is_a_call_argument() {
        for (label, src, want) in [
            (
                "one",
                "defmodule A do\n  test \"x\" do\n    write_beam(\n      defmodule Inner do\n        def a, do: 1\n      end\n    )\n  end\nend\n",
                2usize,
            ),
            (
                "two",
                "defmodule B do\n  def f, do: [write_beam(\n    defmodule A1 do\n      def a, do: 1\n    end\n  ), write_beam(\n    defmodule A2 do\n      def a, do: 1\n    end\n  )]\nend\n",
                3usize,
            ),
        ] {
            let parse = parse_str(src);
            assert_eq!(parse.diagnostics.len(), 0, "{label} produced {:?}", parse.diagnostics);
            let modules = parse
                .syntax
                .descendants()
                .filter(|n| n.kind() == SyntaxKind::Module)
                .count();
            assert_eq!(modules, want, "{label} lost a module");
        }
    }

    /// A module block is an expression in any position.
    ///
    /// Beyond being a call argument (see the other test here), Elixir's own
    /// tests write `result = defmodule Sample do ... end`. `parse_expr` -- which
    /// is what the right-hand side of `=` goes through -- had no `defmodule`
    /// case, so the module never became a node.
    ///
    /// Definition keywords are deliberately *not* accepted here: adding them
    /// leaked definitions out of a quote body and turned `for def <- defs` into
    /// a definition.
    #[test]
    fn a_module_block_is_an_expression_in_any_position() {
        for (label, src, want) in [
            (
                "assignment right-hand side",
                "defmodule A do\n  test \"x\" do\n    result =\n      defmodule Sample do\n        1 + 2\n      end\n\n    assert result\n  end\nend\n",
                2usize,
            ),
            (
                "inside a quote it stays opaque",
                "defmodule B do\n  defmacro m do\n    quote do\n      defmodule Inner do\n        def a, do: 1\n      end\n    end\n  end\nend\n",
                1usize,
            ),
        ] {
            let parse = parse_str(src);
            assert_eq!(parse.diagnostics.len(), 0, "{label} produced {:?}", parse.diagnostics);
            let modules = parse
                .syntax
                .descendants()
                .filter(|n| n.kind() == SyntaxKind::Module)
                .count();
            assert_eq!(modules, want, "{label}");
        }
    }

    /// Newline-separated expressions inside grouping parentheses.
    ///
    /// `(:foo :bar)` on one line already parsed; the same tuple written across
    /// lines is how Elixir's quoted-AST tests spell it. The last case is the
    /// important one: a loop that keeps parsing while `at_line_start` holds will
    /// spin forever if `parse_expr` recovers without consuming, so it breaks
    /// when `pos` does not advance.
    #[test]
    fn a_paren_tuple_may_span_lines() {
        for (label, src) in [
            (
                "across lines",
                "defmodule A do\n  def f do\n    (\n      :foo\n      :bar\n    )\n  end\nend\n",
            ),
            (
                "nested",
                "defmodule B do\n  def f do\n    (\n      :a\n      (\n        :b\n        :c\n      )\n    )\n  end\nend\n",
            ),
            ("one line", "defmodule C do\n  def f, do: (:foo :bar)\nend\n"),
            (
                "unterminated, must not hang",
                "defmodule D do\n  def f do\n    (\n      )bad(\n    )\n  end\nend\n",
            ),
        ] {
            let parse = parse_str(src);
            if !label.starts_with("unterminated") {
                assert_eq!(parse.diagnostics.len(), 0, "{label} produced {:?}", parse.diagnostics);
            }
        }
    }
}
