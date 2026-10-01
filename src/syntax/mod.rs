//! L1, the syntax layer. Dependencies point down only; nothing here resolves
//! a name, and nothing here knows what a module is.

pub mod attrs;
pub mod kind;
pub mod lexer;
pub mod parser;
pub mod token;

pub use kind::{Assoc, Bestowen, InfixClass, SyntaxKind};
pub use lexer::lex;
pub use parser::{parse_str, Parse};
pub use token::{Diagnostic, Lexed, LineIndex, Token};
