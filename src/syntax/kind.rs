pub const FIRST_NODE: u16 = 65;
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(u16)]
pub enum SyntaxKind {
    Whitespace = 0,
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

    InterpolationClose,

    Eof,

    Error,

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
}

use SyntaxKind::*;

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

    #[inline]
    pub fn is_keyword_like(self) -> bool {
        matches!(self, Do | Fn | End)
    }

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
                | Capture
                | LBitstring
                | RBitstring
        )
    }
}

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

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Bestowen {}

impl rowan::Language for Bestowen {
    type Kind = SyntaxKind;

    fn kind_from_raw(raw: rowan::SyntaxKind) -> SyntaxKind {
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
        let mut by_precedence: Vec<(u16, Vec<InfixClass>)> = Vec::new();
        for kind in TOKENS {
            let Some(class) = kind.as_infix_class() else {
                continue;
            };
            let p = class.precedence();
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
        let p = |c: InfixClass| c.precedence();
        assert!(p(InfixClass::Pipe) < p(InfixClass::Match), "a = b |> c");
        assert!(p(InfixClass::Pipe) < p(InfixClass::Comp), "a |> b == c");
        assert!(p(InfixClass::Rel) < p(InfixClass::Concat), "a ++ b < c");
        assert!(p(InfixClass::Concat) < p(InfixClass::Dual), "a + b ++ c");
        assert!(p(InfixClass::Mult) < p(InfixClass::Power), "a * b ** c");
        assert!(p(InfixClass::Dual) < p(InfixClass::Power), "a ** b + c");
    }
}
