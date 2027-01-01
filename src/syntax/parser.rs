use rowan::{
    Checkpoint, GreenNode, GreenNodeBuilder, SyntaxKind as RowKind, SyntaxNode, TextRange, TextSize,
};

use super::kind::InfixClass;
use super::kind::SyntaxKind::{self, *};
use super::lexer::lex;
use super::token::{Diagnostic, LineIndex};

pub struct Parse {
    pub green: GreenNode,
    pub syntax: SyntaxNode<super::kind::Bestowen>,
    pub diagnostics: Vec<Diagnostic>,
}

const PREFIX_BP: u16 = InfixClass::Stab.binding_power() + 1;
const MAX_DEPTH: usize = 256;
const MAX_LOOKAHEAD_DEPTH: usize = 64;

fn closing_delimiter(kind: SyntaxKind) -> Option<SyntaxKind> {
    Some(match kind {
        LParen => RParen,
        LBracket => RBracket,
        LCurly => RCurly,
        LBitstring => RBitstring,
        _ => return None,
    })
}

fn is_closing_delimiter(kind: SyntaxKind) -> bool {
    matches!(kind, RParen | RBracket | RCurly | RBitstring)
}

fn can_start_expr_kind(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        Int | Float
            | Char
            | Atom
            | String
            | Charlist
            | Sigil
            | Heredoc
            | Identifier
            | Alias
            | True
            | False
            | Nil
            | LParen
            | LBracket
            | LCurly
            | LBitstring
            | Percent
            | Fn
            | Unary
            | At
            | Capture
            | Ellipsis
            | InMatch
    )
}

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

    all_kinds: Vec<SyntaxKind>,
    all_spans: Vec<(usize, usize)>,

    sig: Vec<usize>,
    sig_kinds: Vec<SyntaxKind>,
    sig_texts: Vec<&'a str>,
    sig_line_start: Vec<bool>,

    pos: usize,
    emitted: usize,

    quote_depth: usize,
    lines: Option<LineIndex>,

    no_stab: bool,
    blocks: usize,
    depth: usize,
    depth_capped: bool,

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
            depth: 0,
            depth_capped: false,
            emitted: 0,
            builder: GreenNodeBuilder::new(),
            diagnostics: lexed.diagnostics,
            lines: lexed.lines,
        }
    }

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
        self.at_line_start_at(0)
    }

    #[inline]
    fn at_line_start_at(&self, n: usize) -> bool {
        self.sig_line_start
            .get(self.pos + n)
            .copied()
            .unwrap_or(false)
    }

    fn at_word(&self, word: &str) -> bool {
        self.kind() == Identifier && self.text() == word
    }

    fn at_kw_key_at(&self, n: usize) -> bool {
        let text = self.sig_texts.get(self.pos + n).copied().unwrap_or("");
        if !text.ends_with(':') || text == "::" {
            return false;
        }
        match self.kind_at(n) {
            Identifier => true,
            Atom => !text.starts_with(":\""),
            _ => false,
        }
    }

    fn at_kw_key(&self) -> bool {
        self.at_kw_key_at(0)
    }

    fn balanced_group_end(&self, open: usize) -> Option<usize> {
        let mut stack = [Eof; MAX_LOOKAHEAD_DEPTH];
        let mut depth = 0usize;
        let mut n = open;
        loop {
            let kind = self.kind_at(n);
            if matches!(kind, Eof | End | Semicolon) {
                return None;
            }
            if let Some(close) = closing_delimiter(kind) {
                if depth == MAX_LOOKAHEAD_DEPTH {
                    return None;
                }
                stack[depth] = close;
                depth += 1;
            } else if is_closing_delimiter(kind) {
                if depth == 0 || stack[depth - 1] != kind {
                    return None;
                }
                depth -= 1;
                if depth == 0 {
                    return Some(n + 1);
                }
            }
            n += 1;
        }
    }

    fn quote_args_follow(&self, start: usize) -> bool {
        let mut stack = [Eof; MAX_LOOKAHEAD_DEPTH];
        let mut depth = 0usize;
        let mut n = start;
        let mut prev = Eof;
        let mut expect_arg = false;
        loop {
            let kind = self.kind_at(n);
            if matches!(kind, Eof | End | Semicolon) {
                return false;
            }
            if depth == 0 {
                if kind == Do {
                    return !expect_arg;
                }
                if kind == Comma {
                    if expect_arg {
                        return false;
                    }
                    expect_arg = true;
                    prev = kind;
                    n += 1;
                    continue;
                }
                if is_closing_delimiter(kind) {
                    return false;
                }
                if expect_arg {
                    if !can_start_expr_kind(kind) {
                        return false;
                    }
                    expect_arg = false;
                }
                if self.at_line_start_at(n) {
                    let continues = matches!(prev, Comma | Unary | Not | At | Capture | Percent)
                        || prev.as_infix_class().is_some()
                        || (kind.as_infix_class().is_some() && kind != Dot)
                        || self.at_kw_key_at(n - 1);
                    if !continues {
                        return false;
                    }
                }
            }
            if let Some(close) = closing_delimiter(kind) {
                if depth == MAX_LOOKAHEAD_DEPTH {
                    return false;
                }
                stack[depth] = close;
                depth += 1;
            } else if is_closing_delimiter(kind) {
                if depth == 0 || stack[depth - 1] != kind {
                    return false;
                }
                depth -= 1;
            }
            prev = kind;
            n += 1;
        }
    }

    fn quote_block_follows(&self) -> bool {
        if self.at_line_start_at(1) {
            return false;
        }
        match self.kind_at(1) {
            LParen => self
                .balanced_group_end(1)
                .is_some_and(|after| self.kind_at(after) == Do),
            Do => true,
            kind if can_start_expr_kind(kind) => self.quote_args_follow(1),
            _ => false,
        }
    }

    fn at_module_def(&self) -> bool {
        if self.kind() != Identifier
            || !matches!(self.text(), "defmodule" | "defprotocol" | "defimpl")
        {
            return false;
        }
        self.kind_at(1) != LParen
    }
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
            && self.kind_at(1) != InMatch
            && self.kind_at(1) != Match
            && (self.kind_at(1) != LParen || self.kind_at(2).as_infix_class().is_some())
    }

    fn at_operator_name(&self) -> bool {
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

    fn wrap(&mut self, kind: SyntaxKind, f: impl FnOnce(&mut Self)) {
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

    fn offset(&self) -> usize {
        if self.pos < self.sig.len() {
            self.all_spans[self.sig[self.pos]].0
        } else {
            self.src.len()
        }
    }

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
        if self.depth_capped && from >= self.src.len() {
            return;
        }
        let to = self.offset().max(from);
        self.push_diagnostic(from, to, message);
    }

    fn at_sync_point(&self) -> bool {
        matches!(
            self.kind(),
            End | Do | Stab | Comma | RParen | RBracket | RCurly | RBitstring | Eof
        )
    }

    fn recover(&mut self, what: &str) {
        if self.at_eof() {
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
            if p.pos == start_pos {
                p.bump();
            }
        });
        self.report(from, format!("unexpected token, expected {what}"));
    }

    fn depth_exceeded(&mut self) {
        let message = "expression nesting exceeds the maximum depth";
        let from = self.offset();
        if self.at_eof() {
            self.report(from, message);
            self.depth_capped = true;
            return;
        }
        self.depth_capped = true;
        self.wrap(ErrorNode, |p| {
            while !p.at_eof() {
                p.bump();
            }
        });
        self.report(from, message);
    }

    fn eat_or_recover(&mut self, kind: SyntaxKind, what: &str) {
        if self.at(kind) {
            self.bump();
        } else {
            self.recover(what);
        }
    }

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

    fn parse_file(&mut self) {
        self.start(SourceFile);
        while !self.at_eof() {
            let before = self.pos;
            self.parse_item();
            if self.pos == before {
                self.recover("an expression");
            }
            self.eat_trailing_separator();
        }
        self.flush();
        self.bump();
        self.finish();
    }

    fn parse_item(&mut self) {
        if self.depth >= MAX_DEPTH {
            self.depth_exceeded();
            return;
        }
        self.depth += 1;
        self.parse_item_inner();
        self.depth -= 1;
    }

    fn parse_item_inner(&mut self) {
        if self.quote_depth > 0 {
            self.parse_expr(0);
            return;
        }
        if self.at_module_def() {
            self.parse_module();
        } else if self.at_def() {
            self.parse_def();
        } else if self.at_word("quote") && self.quote_block_follows() {
            self.parse_quote();
            self.parse_infix_tail(0);
        } else {
            self.parse_expr(0);
        }
    }

    fn parse_module(&mut self) {
        self.wrap(Module, |p| {
            let from = p.offset();
            let name_is_evaluated = p.text() != "defprotocol";
            p.bump();
            let blocks = p.blocks;
            let mut has_body = false;
            if !name_is_evaluated && !p.at(Alias) && !p.at(Do) && !p.at_eof() {
                p.recover("a module name");
            } else if !p.at(Do) && !p.at_eof() {
                p.parse_expr(0);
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
            p.bump();
            loop {
                p.wrap(FunctionClause, |p| {
                    p.parse_def_head();
                    if p.at(Do) {
                        p.parse_do_block();
                    } else if p.at(Comma) {
                        p.parse_args_no_parens();
                    }
                });
                if p.at_def() && !p.at_line_start() {
                    p.bump();
                } else {
                    break;
                }
            }
        });
    }

    fn parse_def_head(&mut self) {
        if self.at(At) && self.kind_at(1) == Identifier {
            self.bump();
            self.bump();
            return;
        }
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
            self.parse_args_no_parens();
        }
        if self.at(When) {
            self.bump();
            self.parse_expr(0);
        }
    }

    fn parse_attribute(&mut self) {
        self.wrap(Attribute, |p| {
            p.bump();
            let saved = p.no_stab;
            p.no_stab = true;
            p.parse_expr(0);
            if p.at(Do) {
                p.parse_do_block();
            }
            p.no_stab = saved;
        });
    }

    fn parse_quote(&mut self) {
        self.wrap(Quote, |p| {
            p.bump();
            p.quote_depth += 1;
            if p.at(Do) {
                p.parse_do_block();
            } else {
                p.parse_args_no_parens();
                if p.at(Do) {
                    p.parse_do_block();
                }
            }
            p.quote_depth -= 1;
        });
    }

    fn parse_do_block(&mut self) {
        self.blocks += 1;
        self.wrap(Block, |p| {
            p.bump();
            p.parse_block_statements();
            if p.at(End) {
                p.bump();
            } else {
                p.error_tail("unterminated `do` block, expected `end`");
            }
        });
    }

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
            self.eat_trailing_separator();
        }
    }

    fn eat_trailing_separator(&mut self) {
        if self.at(Comma) || self.at(Semicolon) {
            self.bump();
        }
    }

    fn at_section_keyword(&self) -> bool {
        matches!(self.kind(), Rescue | After | Else | Catch)
    }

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

    fn can_start_value(&self) -> bool {
        self.can_start_expr() || matches!(self.kind(), Dual | Not)
    }

    fn can_start_expr(&self) -> bool {
        can_start_expr_kind(self.kind())
    }

    fn can_start_call_arg(&self) -> bool {
        !self.at_line_start() && self.can_start_expr() && !self.at(Dot)
    }

    fn parse_expr(&mut self, min_bp: u16) {
        if self.depth >= MAX_DEPTH {
            self.depth_exceeded();
            return;
        }
        self.depth += 1;
        self.parse_binary(min_bp);
        self.depth -= 1;
    }

    fn parse_binary(&mut self, min_bp: u16) {
        self.parse_unary();
        self.parse_infix_tail(min_bp);
    }

    fn parse_infix_tail(&mut self, min_bp: u16) {
        loop {
            if self.at_eof() {
                break;
            }

            if self.at(Not) && self.kind_at(1) == In {
                let bp = InfixClass::In.binding_power();
                if bp >= min_bp {
                    let cp = self.builder.checkpoint();
                    let before = self.emitted;
                    self.bump();
                    self.bump();
                    self.parse_expr(bp);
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
            if class == InfixClass::Dot {
                break;
            }
            if class == InfixClass::Stab && self.no_stab {
                break;
            }
            let bp = class.binding_power();
            if bp < min_bp {
                break;
            }
            let is_stab = class == InfixClass::Stab;
            let is_pipe = class == InfixClass::Pipe && self.text().starts_with("|>");
            let next_min = match class.assoc() {
                super::kind::Assoc::Right => bp - 1,
                _ => bp,
            };
            let cp = self.builder.checkpoint();
            let before = self.emitted;
            self.bump();
            if is_stab {
                self.parse_item();
            } else {
                self.parse_expr(next_min);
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
        if self.quote_depth == 0 && self.at_module_def() {
            self.parse_module();
            return;
        }
        if self.quote_depth == 0 && self.at_word("quote") && self.quote_block_follows() {
            self.parse_quote();
            return;
        }
        match self.kind() {
            At => {
                self.parse_attribute();
                return;
            }
            Capture => {
                self.parse_capture();
                self.parse_postfix_tail();
                return;
            }
            Range => {
                self.bump();
                if self.can_start_expr() {
                    self.parse_expr(InfixClass::Range.binding_power() + 1);
                }
                return;
            }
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

    fn parse_capture(&mut self) {
        self.wrap(CaptureExpr, |p| {
            p.bump();
            if p.kind() == Int {
                p.bump();
                return;
            }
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
        let saved = self.no_stab;
        self.no_stab = false;
        self.parse_primary();
        self.parse_postfix_tail();
        self.no_stab = saved;
    }

    fn parse_postfix_tail(&mut self) {
        loop {
            if self.at_eof() {
                break;
            }
            if self.at(Dot) && !self.at_line_start() {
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

    fn parse_postfix_arg(&mut self) {
        match self.kind() {
            Identifier | Alias | True | False | Nil | In | And | Or | Not | When | End | Do
            | After | Else | Catch | Rescue | Fn => {
                self.bump();
                if self.at(LParen) && !self.at_line_start() {
                    self.parse_paren_args();
                }
            }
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
        self.bump();
        if self.at(Stab) {
            self.bump();
        }
        while !self.at(RParen) && !self.at_eof() {
            let before = self.pos;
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
            }
            if self.pos == before {
                self.recover("an argument");
            }
        }
        self.eat_or_recover(RParen, "`)`");
    }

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
            p.bump();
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
                let opens = self.text().ends_with("#{");
                self.bump();
                if opens {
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
                if self.at(RParen) {
                    self.bump();
                    return;
                }
                if self.at(Stab) {
                    self.bump();
                }
                self.parse_expr(0);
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
            p.bump();
            let saved = p.no_stab;
            p.no_stab = true;
            if p.at(LParen) && p.kind_at(1) == RParen {
                p.bump();
                p.bump();
            }
            while !p.at(Stab) && !p.at(End) && !p.at(When) && !p.at_eof() {
                let before = p.pos;
                p.parse_expr(0);
                p.eat_trailing_separator();
                if p.pos == before {
                    p.recover("a parameter");
                    break;
                }
            }
            if p.at(When) {
                p.bump();
                p.parse_expr(0);
            }
            p.no_stab = saved;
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
        self.bump();
        while !self.at(RBracket) && !self.at_eof() {
            let before = self.pos;
            if self.at_kw_key() {
                self.parse_kw_pair();
            } else {
                let cp = self.builder.checkpoint();
                let emitted = self.emitted;
                self.parse_expr(0);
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

    fn parse_brace(&mut self) {
        self.bump();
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
        self.bump();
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

    fn parse_percent(&mut self) {
        if self.kind_at(1) == LCurly {
            self.bump();
            self.parse_brace();
            return;
        }
        if self.kind_at(1) == Colon {
            self.bump();
            self.bump();
            return;
        }
        self.wrap(StructLiteral, |p| {
            p.bump();
            if p.at(Identifier) && p.text() == "unquote" && p.kind_at(1) == LParen {
                p.wrap(Call, |p| {
                    p.bump();
                    p.parse_paren_args();
                });
            } else if p.at(Atom) {
                p.bump();
            } else if p.at(Alias) || p.at(Identifier) {
                p.bump();
                while p.at(Dot) {
                    p.wrap(Call, |p| {
                        p.bump();
                        if p.at(Identifier) || p.at(Alias) || p.at(Atom) {
                            p.bump();
                        }
                        if p.at(LParen) {
                            p.parse_paren_args();
                        }
                    });
                }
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

    #[test]
    fn a_keyword_operator_can_name_a_function() {
        assert_eq!(
            shape("defmodule A do\n  def not value do\n    1\n  end\nend\n").1,
            1
        );
    }

    #[test]
    fn a_module_attribute_can_name_a_function() {
        assert_eq!(
            shape("defmodule A do\n  defmacro @expr\n  defmacro @expr do\n    1\n  end\nend\n").1,
            1
        );
        assert_eq!(shape("defmodule A do\n  defmacro @expr\nend\n").1, 1);
    }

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

    #[test]
    fn every_prefix_of_a_real_file_parses_without_panicking() {
        const SOURCES: [&str; 3] = [
            "defmodule Example.Peer.PEX do\n  use GenServer\n               alias Example.Peer.{Connection, Controller}\n               def start_link(opts \\\\ []) when is_list(opts) do\n                 GenServer.start_link(__MODULE__, opts, name: __MODULE__)\n               end\n\n  defmodule Tracker do\n    @moduledoc false\n                 def start_link(_), do: Agent.start_link(fn -> %{} end)\n               end\nend\n",
            "defmodule P do\n  @doc \"\"\"\n  example:\n      iex> P.go([1, 2])\n  \"\"\"\n               def go(list) do\n    case \\\\#{Enum.count(list)}\\n      n when n > 0 -> \\n        for <<x::8 <- list>>, do: x\n      _ -> raise ArgumentError, message: \\\"empty\\\"\n    end\n               rescue\n    e -> reraise e, __STACKTRACE__\n  end\nend\n",
            "defmodule Q do\n  defstruct [:a, :b]\n               def a(%__MODULE__{} = s, opts \\\\ []) when is_list(opts), do: {s, opts}\n               def a(s, _o, x), do: {s, x}\n               def run(xs), do: xs |> Enum.map(&to_string/1) |> Enum.filter(&(&1 != \\\"\\\"))\n               def apply_a(s, o \\\\ []), do: apply(a(s, o), [s, o])\nend\n",
        ];
        let mut checked = 0usize;
        for src in SOURCES {
            for cut in 0..=src.len() {
                let head = match src.get(..cut) {
                    Some(h) if src.is_char_boundary(cut) => h,
                    _ => continue,
                };
                checked += 1;
                let parse = parse_str(head);
                let _ = crate::semantics::module_index(&parse.syntax, head);
                assert!(
                    parse.syntax.descendants().count() > 0 || head.trim().is_empty(),
                    "a non-empty prefix yielded no tree: {:?}",
                    head
                );
            }
        }
        let offsets: usize = SOURCES.iter().map(|s| s.len() + 1).sum();
        assert!(
            checked * 2 > offsets,
            "only {checked} of ~{offsets} prefixes were parsed; the sweep is \
             not running"
        );
    }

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
            "defmodule M do\n  def f(%^struct_name{a: 1} = s), do: s\nend\n",
            "defmodule M do\n  def f({%@mod{}, %{a: 1}}), do: :ok\nend\n",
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
    fn atom_and_remote_struct_names_parse_clean_and_lossless() {
        for src in [
            "defmodule M do\n  def f(%:\"Elixir.Foo\"{age: 0} = s), do: s\nend\n",
            "defmodule M do\n  def f(%:elixir_struct_from_erlang_module{} = s), do: s\nend\n",
            "defmodule M do\n  def f(%URI.t(){}), do: :ok\nend\n",
            "defmodule M do\n  def f(), do: [%: :%{}]\nend\n",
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
        assert_eq!(count("%:\"Elixir.Foo\"{}\n", StructLiteral), 1);
        assert_eq!(
            count("%:elixir_struct_from_erlang_module{}\n", StructLiteral),
            1
        );
        assert_eq!(count("%URI.t(){}\n", StructLiteral), 1);
        assert_eq!(count("%URI.t(){}\n", Call), 1);
        assert_eq!(count("%{a: 1}\n", StructLiteral), 0);
    }

    #[test]
    fn an_unquote_struct_name_parses_clean_and_lossless() {
        let src = "defmodule M do\n  for {node_name, _children} <- nodes do\n    def walk(%unquote(node_name){} = node, acc) do\n      {%unquote(node_name){of_type: node}, acc}\n    end\n  end\nend\n";
        let parse = parse_str(src);
        assert!(parse.diagnostics.is_empty(), "{:?}", parse.diagnostics);
        assert_eq!(parse.green.to_string(), src);
        assert_eq!(
            parse
                .syntax
                .descendants()
                .filter(|n| n.kind() == StructLiteral)
                .count(),
            2
        );
        for bad in ["%unquote(node_name)\n", "%foo(node_name){}\n"] {
            assert!(
                !parse_str(bad).diagnostics.is_empty(),
                "malformed struct must still report: {bad:?}"
            );
        }
    }

    #[test]
    fn precedence_follows_the_grammar_table() {
        let parse = parse_str("a = b |> c");
        let text = parse.green.to_string();
        assert_eq!(text, "a = b |> c");
        assert!(parse.syntax.descendants().any(|n| n.kind() == PipeExpr));

        let parse = parse_str("2 ** 3 + 1");
        assert_eq!(parse.green.to_string(), "2 ** 3 + 1");
    }

    #[test]
    fn a_quote_body_produces_no_definitions() {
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
    fn a_quote_body_in_expression_position_produces_no_definitions() {
        for src in [
            "defmodule A do\n  def f do\n    quoted = quote generated: true, unquote: false do\n      def hidden(), do: 1\n    end\n    quoted\n  end\nend\n",
            "defmodule A do\n  def f do\n    helper(quote do\n      defp hidden(x), do: x\n    end)\n  end\nend\n",
        ] {
            let parse = parse_str(src);
            assert!(
                parse.diagnostics.is_empty(),
                "expected no diagnostics for {src:?}: {:?}",
                parse.diagnostics
            );
            assert_eq!(
                parse
                    .syntax
                    .descendants()
                    .filter(|n| n.kind() == Quote)
                    .count(),
                1,
                "the quote block was not parsed as a quote node: {src:?}"
            );
            let defs = parse
                .syntax
                .descendants()
                .filter(|n| n.kind() == Def)
                .count();
            assert_eq!(defs, 1, "only the outer def is a definition: {src:?}");
        }
    }

    #[test]
    fn a_comprehension_generator_named_def_is_not_a_definition() {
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
        for (src, want_line) in [
            ("defmodule A do\n  @x \"unterminated\nend\n", 2),
            ("x = 1\ny = \"oops\n", 2),
            ("a\n  b = ~r/noend\n", 2),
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

    #[test]
    fn quote_with_parenthesized_options_and_a_do_block_is_a_quote_node() {
        let src = "quote(unquote: false) do 1 end";
        let parse = parse_str(src);
        assert!(parse.diagnostics.is_empty(), "{:?}", parse.diagnostics);
        assert_eq!(parse.green.to_string(), src);
        assert_eq!(
            parse
                .syntax
                .descendants()
                .filter(|n| n.kind() == Quote)
                .count(),
            1
        );
    }

    #[test]
    fn quote_do_keyword_in_an_expression_call_is_not_a_quote_block() {
        for src in [
            "defmodule M do\n  def f(binding, env), do: Builder.escape_binding(quote(do: query), binding, env)\nend\n",
            "defmodule M do\n  def f(binding, env), do: Builder.escape_binding(quote(do: query), binding, env)\n  def g do\n    :ok\n  end\nend\n",
        ] {
            let parse = parse_str(src);
            assert!(parse.diagnostics.is_empty(), "{:?}", parse.diagnostics);
            assert_eq!(parse.green.to_string(), src);
            assert_eq!(
                parse
                    .syntax
                    .descendants()
                    .filter(|n| n.kind() == Quote)
                    .count(),
                0,
                "quote(do: query) is a call, not a quote block: {src:?}"
            );
            assert!(
                parse.syntax.descendants().any(|n| {
                        n.kind() == Call
                            && n.text()
                                .to_string()
                                .contains("escape_binding(quote(do: query), binding, env)")
                }),
                "the call arguments after quote(do: query) were swallowed: {src:?}"
            );
        }
    }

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

    #[test]
    fn a_zero_arity_fn_with_a_guard_parses_clean() {
        for src in [
            "defmodule A do\n  def f, do: fn () when true -> true end\nend\n",
            "defmodule A do\n  def f, do: fn () when node() == :nonode@nohost -> true end\nend\n",
            "defmodule A do\n  def f, do: fn (x) when is_integer(x) -> x end\nend\n",
        ] {
            let parse = parse_str(src);
            assert_eq!(
                parse.diagnostics.len(),
                0,
                "expected no diagnostics for {src:?}: {:?}",
                parse
                    .diagnostics
                    .iter()
                    .map(|d| d.message.clone())
                    .collect::<Vec<_>>()
            );
        }
    }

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
    #[test]
    fn deep_nesting_is_capped_with_a_diagnostic_and_no_lost_bytes() {
        let src = format!("{}x{}", "(".repeat(200_000), ")".repeat(200_000));
        let parse = parse_str(&src);
        assert_eq!(parse.green.to_string(), src);
        assert_eq!(
            parse.diagnostics.len(),
            1,
            "{:?}",
            parse
                .diagnostics
                .iter()
                .map(|d| &d.message)
                .collect::<Vec<_>>()
        );
        let error_nodes: Vec<_> = parse
            .syntax
            .descendants_with_tokens()
            .filter(|n| n.kind() == SyntaxKind::ErrorNode)
            .collect();
        assert!(!error_nodes.is_empty());
        for node in &error_nodes {
            let span = node.text_range();
            assert!(
                parse
                    .diagnostics
                    .iter()
                    .any(|d| d.range.start() <= span.start() && d.range.end() >= span.end()),
                "error node at {span:?} has no diagnostic covering it"
            );
        }
    }

    #[test]
    fn deep_lists_modules_and_right_associative_chains_hit_the_same_cap() {
        let mut module_src = std::string::String::new();
        for i in 0..5_000 {
            module_src.push_str(&format!("defmodule M{i} do\n"));
        }
        module_src.push('x');
        for _ in 0..5_000 {
            module_src.push_str("\nend");
        }
        for src in [
            format!("{}x{}", "[".repeat(50_000), "]".repeat(50_000)),
            format!("x{}", " ^ x".repeat(50_000)),
            module_src,
        ] {
            let parse = parse_str(&src);
            assert_eq!(parse.green.to_string(), src);
            assert!(!parse.diagnostics.is_empty());
            for node in parse
                .syntax
                .descendants_with_tokens()
                .filter(|n| n.kind() == SyntaxKind::ErrorNode)
            {
                let span = node.text_range();
                assert!(
                    parse
                        .diagnostics
                        .iter()
                        .any(|d| d.range.start() <= span.start() && d.range.end() >= span.end()),
                    "error node at {span:?} has no diagnostic covering it"
                );
            }
        }
    }

    #[test]
    fn ordinary_nesting_still_parses_clean() {
        let parens = format!("{}x{}", "(".repeat(24), ")".repeat(24));
        let lists = format!("{}x{}", "[".repeat(24), "]".repeat(24));
        for src in [
            parens,
            lists,
            "defmodule A do\n  def f(x), do: [x, {x, (x)}]\nend\n".to_string(),
        ] {
            let parse = parse_str(&src);
            assert_eq!(parse.green.to_string(), src);
            assert_eq!(
                parse.diagnostics.len(),
                0,
                "{:?}",
                parse
                    .diagnostics
                    .iter()
                    .map(|d| &d.message)
                    .collect::<Vec<_>>()
            );
        }
    }
}
