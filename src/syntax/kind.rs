//! The shared vocabulary of the syntax layer.
//!
//! One enum carries both token kinds and node kinds, the way `rowan` expects
//! for a `Language`. Tokens occupy the low range so `is_token` is a range
//! check rather than a match.
//!
//! Operators are stored as *classes*, not spellings. The published grammar
//! gives precedence to the class (`rel_op_eol`, `dual_op_eol`, ...) and only
//! then enumerates spellings, so keying on the class keeps the precedence
//! table one row per class instead of one row per spelling. Exact text is
//! recovered from the tree when a feature needs it.
//!
//! `and`/`or` and `&&`/`||` share one kind each because the grammar gives them
//! one class (`and_op_eol`, `or_op_eol`). Same for the soft keywords: a kind
//! carries the class, and the text tells the spelling apart.

/// First discriminant reserved for nodes. Tokens are everything below this.
pub const FIRST_NODE: u16 = 66;
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(u16)]
pub enum SyntaxKind {
    // ---- trivia -------------------------------------------------------
    Whitespace = 0,
    Comment,
    Shebang,

    // ---- literals -----------------------------------------------------
    Int,
    Float,
    Char,
    /// `:foo`, `:"foo bar"`, `:<>`, `:"Elixir"`.
    Atom,

    /// `"..."`, `~s...`.
    String,
    /// `'...'`, `~c...`.
    Charlist,
    /// A sigil, delimiters included. The parser re-nests it under `Sigil`.
    Sigil,
    /// `"""` / `'''`, sigil heredocs included.
    Heredoc,

    // ---- identifiers --------------------------------------------------
    /// Lowercase or `_`-prefixed.
    Identifier,
    /// Uppercase-initial. Dotted aliases are split by the parser.
    Alias,

    // ---- hard keywords ------------------------------------------------
    Fn,
    Do,
    End,
    After,
    Else,
    Catch,
    Rescue,
    True,
    False,
    Nil,

    // ---- soft keywords, also operator classes ------------------------
    When, // when_op_eol
    And,  // and_op_eol: `and` `&&` `&&&`
    Or,   // or_op_eol:  `or` `||` `|||`
    Not,  // unary_op_eol
    In,   // in_op_eol

    // ---- remaining operator classes, in grammar order ----------------
    Stab,      // ->
    InMatch,   // <- , \\  -- legal only where `=` is legal
    Type,      // ::
    Pipe,      // |>
    Cons,      // |  -- list cons and bitwise or; NOT the pipe operator
    Assoc,     // =>
    Capture,   // &
    Ellipsis,  // ...
    Match,     // =
    Comp,      // == != =~ === !==
    Rel,       // < > <= >=
    Arrow,     // <<< >>> <<~ ~>> <~ ~> <~> <|>
    Xor,       // ^^^
    Ternary,   // //
    Concat,    // ++ -- +++ --- <>
    Range,     // .. ..//
    Dual,      // + -
    Mult,      // * /
    Power,     // **
    Unary,     // + - ! ^ not ~~~
    At,        // @
    Dot,       // .
    Comma,     // ,
    Semicolon, // ;

    // ---- punctuation --------------------------------------------------
    LParen,
    RParen,
    LBracket,
    RBracket,
    LCurly,
    RCurly,
    /// A `:` that is not an atom and not part of `::`. It survives only where
    /// no token precedes it that could absorb it -- a keyword colon rides inside
    /// the identifier or atom before it -- which is exactly `[%{}: 1]`, a map
    /// literal used as a keyword key. Elixir accepts that; without this the
    /// lexer read the `:` as an atom opener and reported "invalid atom literal".
    Colon,
    LBitstring, // <<
    RBitstring, // >>
    Percent,    // %

    /// `#{` opening a hole inside a string literal. A token of its own so it
    /// cannot be confused with the `LCurly` of a map or a block.
    InterpolationOpen,
    /// `}` closing that hole.
    InterpolationClose,

    /// End of input. Carries no text.
    Eof,

    /// Text the lexer could not classify. Carries the raw bytes so the tree
    /// stays lossless, and is always accompanied by a diagnostic.
    Error,

    // ---- nodes --------------------------------------------------------
    SourceFile,
    /// `defmodule X do ... end` and friends.
    Module,
    /// `def name(args) when g do body end` and its variants.
    Def,
    /// One `->`-separated clause inside a def.
    FunctionClause,
    /// `@name value`, including the `@`.
    Attribute,
    /// A call, parenthesised or not.
    Call,
    /// `lhs |> rhs`, distinct so a pipeline is visible to L3.
    PipeExpr,
    /// `%Foo{a: 1}` and `%{a: 1}`.
    StructLiteral,
    /// A quoted or unquoted body. Opaque to L3.
    Quote,
    /// A `do ... end` body, or a bare `do:` keyword body.
    Block,
    /// `a: b` inside a list, map, or call.
    KeywordPair,
    BinaryOp,
    UnaryOp,
    /// A `->` stab outside a function clause.
    StabClause,
    /// `&1` and `&foo/1`.
    CaptureExpr,
    /// An interpolated hole `#{...}`.
    Interpolation,
    /// Recovery node wrapping text the parser could not use. Distinct from
    /// the `Error` *token*, which is what the lexer emits for text it could
    /// not classify. A token cannot also be a node, so they cannot be one
    /// kind.
    ErrorNode,
}

use SyntaxKind::*;

/// Every token kind, in discriminant order.
///
/// The parser indexes its lookahead table off this, and the `is_token` test
/// below asserts the two stay consistent, so a kind inserted into the middle
/// of the token range cannot silently escape the table.
/// `InterpolationOpen` is `#{` opening a hole inside a string literal and
/// `InterpolationClose` is the `}` closing it. They are tokens of their own
/// rather than `LCurly`/`RCurly` so a hole cannot be confused with the braces of
/// a map or a block. `InterpolationOpen` is currently unused: the lexer stops the
/// string token *at* the `#{`, so the parser detects an opening hole by the
/// token text rather than by a marker.
pub const TOKENS: &[SyntaxKind] = &[
    Whitespace,
    Comment,
    Shebang,
    Int,
    Float,
    Char,
    Atom,
    String,
    Charlist,
    Sigil,
    Heredoc,
    Identifier,
    Alias,
    Fn,
    Do,
    End,
    After,
    Else,
    Catch,
    Rescue,
    True,
    False,
    Nil,
    When,
    And,
    Or,
    Not,
    In,
    Stab,
    InMatch,
    Type,
    Pipe,
    Cons,
    Assoc,
    Capture,
    Ellipsis,
    Match,
    Comp,
    Rel,
    Arrow,
    Xor,
    Ternary,
    Concat,
    Range,
    Dual,
    Mult,
    Power,
    Unary,
    At,
    Dot,
    Comma,
    Semicolon,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LCurly,
    RCurly,
    Colon,
    LBitstring,
    RBitstring,
    Percent,
    InterpolationOpen,
    InterpolationClose,
    Eof,
    Error,
];

impl SyntaxKind {
    #[inline]
    pub fn is_trivia(self) -> bool {
        matches!(self, Whitespace | Comment | Shebang)
    }

    #[inline]
    pub fn is_token(self) -> bool {
        (self as u16) < FIRST_NODE
    }

    /// Kinds that can open or close a block body. The keyword-list versus
    /// `do`-block decision turns on these.
    #[inline]
    pub fn is_keyword_like(self) -> bool {
        matches!(self, Do | Fn | End)
    }

    /// Operator classes, in the order the grammar's precedence table lists
    /// them. `None` for a kind that is not an infix operator.
    pub fn as_infix_class(self) -> Option<InfixClass> {
        Some(match self {
            Stab => InfixClass::Stab,
            InMatch => InfixClass::InMatch,
            When => InfixClass::When,
            Type => InfixClass::Type,
            Pipe => InfixClass::Pipe,
            Cons => InfixClass::Pipe,
            Assoc => InfixClass::Assoc,
            Capture => InfixClass::Capture,
            Ellipsis => InfixClass::Ellipsis,
            Match => InfixClass::Match,
            Or => InfixClass::Or,
            And => InfixClass::And,
            Comp => InfixClass::Comp,
            Rel => InfixClass::Rel,
            Arrow => InfixClass::Arrow,
            In => InfixClass::In,
            Xor => InfixClass::Xor,
            Ternary => InfixClass::Ternary,
            Concat => InfixClass::Concat,
            Range => InfixClass::Range,
            Dual => InfixClass::Dual,
            Mult => InfixClass::Mult,
            Power => InfixClass::Power,
            Dot => InfixClass::Dot,
            _ => return None,
        })
    }

    /// True for operators that Elixir also accepts as an unquoted atom name,
    /// and which may therefore be a keyword key: `import Bitwise, only:
    /// [&&&: 2, |||: 2, <<<: 2]`.
    ///
    /// The exclusion of delimiters is the entire point. `{` sits in the same
    /// table as `&&&`, but `{:a}` is a tuple, not a key whose name is `"{:"`.
    /// Letting `{` take the colon swallows the atom's own colon and turns
    /// every tuple in the language into a syntax error.
    pub const fn may_be_key(self) -> bool {
        !matches!(
            self,
            LParen
                | RParen
                | LBracket
                | RBracket
                | LCurly
                | RCurly
                | Comma
                | Semicolon
                | Percent
                | Dot
                | Match
                | Type
                // `&:queue.in/2` is a capture of a remote function. The
                // colon opens an atom, it does not end a key.
                | Capture
                // `<<:rand.uniform(n)>>` opens a bitstring whose first segment
                // is an atom. Left key-able, the `<<` swallowed the `:` and the
                // whole pair came out as one `<<:` identifier. A delimiter is
                // structural and never names a key.
                | LBitstring
                | RBitstring
        )
    }
}

/// The grammar's operator classes, with precedence and associativity taken
/// verbatim from `elixir_parser.yrl:69-97`.
///
/// This is the single precedence source. The parser never hard-codes a number.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum InfixClass {
    Stab,
    InMatch,
    When,
    Type,
    Pipe,
    Assoc,
    Capture,
    Ellipsis,
    Match,
    Or,
    And,
    Comp,
    Rel,
    Arrow,
    In,
    Xor,
    Ternary,
    Concat,
    Range,
    Dual,
    Mult,
    Power,
    Dot,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Assoc {
    Left,
    Right,
    Nonassoc,
}

impl InfixClass {
    /// Binding power. Lower binds tighter, matching the yecc table.
    pub const fn precedence(self) -> u16 {
        match self {
            InfixClass::Stab => 10,
            InfixClass::InMatch => 40,
            InfixClass::When => 50,
            InfixClass::Type => 60,
            InfixClass::Pipe => 70,
            InfixClass::Assoc => 80,
            InfixClass::Capture | InfixClass::Ellipsis => 90,
            InfixClass::Match => 100,
            InfixClass::Or => 120,
            InfixClass::And => 130,
            InfixClass::Comp => 140,
            InfixClass::Rel => 150,
            InfixClass::Arrow => 160,
            InfixClass::In => 170,
            InfixClass::Xor => 180,
            InfixClass::Ternary => 190,
            InfixClass::Concat | InfixClass::Range => 200,
            InfixClass::Dual => 210,
            InfixClass::Mult => 220,
            InfixClass::Power => 230,
            InfixClass::Dot => 310,
        }
    }

    /// Binding power for precedence climbing, where **higher binds tighter**.
    ///
    /// `precedence` is yecc's number and runs the other way: lower binds
    /// tighter. Precedence climbing wants the conventional direction, so the
    /// table is inverted once here rather than at every comparison site,
    /// where an inverted `>=` would silently mis-parse real code.
    pub const fn binding_power(self) -> u16 {
        1000 - self.precedence()
    }

    pub const fn assoc(self) -> Assoc {
        match self {
            InfixClass::Stab
            | InfixClass::When
            | InfixClass::Type
            | InfixClass::Pipe
            | InfixClass::Assoc
            | InfixClass::Match
            | InfixClass::Ternary
            | InfixClass::Concat
            | InfixClass::Range => Assoc::Right,
            InfixClass::Capture | InfixClass::Ellipsis => Assoc::Nonassoc,
            InfixClass::InMatch
            | InfixClass::Or
            | InfixClass::And
            | InfixClass::Comp
            | InfixClass::Rel
            | InfixClass::Arrow
            | InfixClass::In
            | InfixClass::Xor
            | InfixClass::Dual
            | InfixClass::Mult
            | InfixClass::Power
            | InfixClass::Dot => Assoc::Left,
        }
    }
}

/// Every node kind, in discriminant order. Paired with `FIRST_NODE`; the
/// tests below keep them consistent so `is_token` stays a correct range check.
pub const ALL_NODES: &[SyntaxKind] = &[
    SourceFile,
    Module,
    Def,
    FunctionClause,
    Attribute,
    Call,
    PipeExpr,
    StructLiteral,
    Quote,
    Block,
    KeywordPair,
    BinaryOp,
    UnaryOp,
    StabClause,
    CaptureExpr,
    Interpolation,
    ErrorNode,
];

/// `rowan` needs to round-trip a kind through its own opaque `SyntaxKind`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Bestowen {}

impl rowan::Language for Bestowen {
    type Kind = SyntaxKind;

    fn kind_from_raw(raw: rowan::SyntaxKind) -> SyntaxKind {
        // Only the parser constructs trees here, so `raw.0` is always one of
        // ours. A lookup keeps that guarantee checkable instead of assumed:
        // an out-of-range value becomes `Error`, never undefined behaviour.
        let disc = raw.0;
        TOKENS
            .iter()
            .chain(ALL_NODES.iter())
            .copied()
            .find(|k| *k as u16 == disc)
            .unwrap_or(ErrorNode)
    }

    fn kind_to_raw(kind: SyntaxKind) -> rowan::SyntaxKind {
        rowan::SyntaxKind(kind as u16)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_range_is_dense_and_ends_at_first_node() {
        // The parser treats everything below FIRST_NODE as a token. A node
        // kind that lands in the token range would make a whole subtree
        // invisible to trivia-stripping, silently.
        for (i, kind) in TOKENS.iter().enumerate() {
            assert_eq!(*kind as usize, i, "{kind:?} is out of order or sparse");
        }
        for (i, kind) in ALL_NODES.iter().enumerate() {
            assert_eq!(
                *kind as usize,
                FIRST_NODE as usize + i,
                "{kind:?} out of order"
            );
            assert!(!kind.is_token());
        }
    }

    #[test]
    fn the_only_shared_precedences_are_the_two_documented_pairs() {
        // The yecc table gives each class its own number except two pairs it
        // documents as equal. Counting distinct precedences cannot tell those
        // apart from a typo -- two accidental collisions and two real ones
        // yield the same count -- so the pairs are named here instead.
        let mut by_precedence: Vec<(u16, Vec<InfixClass>)> = Vec::new();
        for kind in TOKENS {
            let Some(class) = kind.as_infix_class() else {
                continue;
            };
            let p = class.precedence();
            // Deduplicated by class, not by kind. `Pipe` and `Cons` are two
            // tokens on purpose -- `|>` and `|` mean different things downstream
            // -- and both carry `InfixClass::Pipe` so parsing is unchanged. What
            // this test guards is a *precedence collision between two classes*,
            // so one class reached twice is not a collision.
            match by_precedence.iter_mut().find(|(bp, _)| *bp == p) {
                Some((_, v)) => {
                    if !v.contains(&class) {
                        v.push(class)
                    }
                }
                None => by_precedence.push((p, vec![class])),
            }
        }
        let mut shared: Vec<(u16, Vec<InfixClass>)> = by_precedence
            .into_iter()
            .filter(|(_, v)| v.len() > 1)
            .collect();
        shared.sort_by_key(|(p, _)| *p);
        assert_eq!(
            shared,
            vec![
                (90, vec![InfixClass::Capture, InfixClass::Ellipsis]),
                (200, vec![InfixClass::Concat, InfixClass::Range]),
            ],
            "a precedence is shared by classes other than the two the grammar documents"
        );
    }

    #[test]
    fn higher_precedence_binds_tighter() {
        // Lower number binds tighter, because these are yecc's numbers.
        // Every assertion below is an inversion a reader will get backwards,
        // and each one corresponds to code that parses a specific way.
        let p = |c: InfixClass| c.precedence();
        assert!(p(InfixClass::Pipe) < p(InfixClass::Match), "a = b |> c");
        assert!(p(InfixClass::Pipe) < p(InfixClass::Comp), "a |> b == c");
        assert!(p(InfixClass::Rel) < p(InfixClass::Concat), "a ++ b < c");
        assert!(p(InfixClass::Concat) < p(InfixClass::Dual), "a + b ++ c");
        assert!(p(InfixClass::Mult) < p(InfixClass::Power), "a * b ** c");
        // `a ** b + c` is `a ** (b + c)`. Elixir's own surprise, and the
        // single most commonly misremembered rule in the table.
        assert!(p(InfixClass::Dual) < p(InfixClass::Power), "a ** b + c");
    }
}
