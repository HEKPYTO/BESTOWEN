//! L2, the query layer.
//!
//! One rule makes the whole thing work: **every semantic fact is a tracked
//! query with declared inputs.** A query that reached sideways to compute
//! something outside its declared dependencies would invalidate wrongly, and
//! the symptom would be a stale answer that looks correct. For a tool that
//! overwrites editor navigation, that is worse than no answer at all.
//!
//! Granularity, from `architecture.md`:
//!
//! | Level | Key | Why |
//! |---|---|---|
//! | Syntax | per file | A file is the natural edit unit. A one-character edit re-parses exactly one file. |
//! | Semantics | per module | Coarser is safer. Elixir couples modules implicitly through protocols and behaviours, so a symbol-level key would thrash. |

use std::sync::Arc;

use rowan::{GreenNode, SyntaxNode};

use crate::syntax::kind::Bestowen;
use crate::syntax::parse_str;
use crate::syntax::token::Diagnostic;

/// One source file. Its text lives here and nowhere else; every other fact in
/// the system derives from this one input.
#[salsa::input]
pub struct SourceFile {
    #[returns(ref)]
    pub text: Arc<str>,
}

/// A stable handle to a file by path, for the workspace layer. Interned so
/// that two lookups of the same path are one value.
#[salsa::interned]
pub struct FileId {
    pub path: Arc<str>,
}

/// The result of parsing one file.
///
/// Only the green tree is stored. A `SyntaxNode` is a cursor over it and costs
/// an `Arc` bump to rebuild, so keeping one per file would be a cache of
/// pointers, not of work.
#[derive(PartialEq, Eq)]
pub struct ParsedFile {
    green: GreenNode,
    pub diagnostics: Vec<Diagnostic>,
}

impl ParsedFile {
    /// A cursor over the tree. Cheap by construction: the tree is immutable,
    /// so rebuilding the cursor cannot go stale.
    pub fn syntax(&self) -> SyntaxNode<Bestowen> {
        SyntaxNode::new_root(self.green.clone())
    }

    /// The source, reconstructed from the tree. Equal to the input by
    /// construction, which is the losslessness guarantee in testable form.
    pub fn source(&self) -> String {
        self.green.to_string()
    }
}

/// Parse one file.
///
/// The only syntax query in v0.1. It exists to be invalidated by exactly one
/// thing: the text of exactly one file.
///
/// `returns(ref)` rather than an `Arc`: a tracked function must return a type
/// that can be compared for equality, and comparing whole syntax trees on
/// every memo check would cost more than the re-parse it is meant to avoid.
#[salsa::tracked(returns(ref))]
pub fn parse(db: &dyn salsa::Database, file: SourceFile) -> ParsedFile {
    let parse = parse_str(file.text(db));
    ParsedFile {
        green: parse.green,
        diagnostics: parse.diagnostics,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use salsa::Setter;
    use std::time::Instant;

    fn sample() -> Arc<str> {
        Arc::from("defmodule A do\n  @moduledoc \"docs\"\n  def f(x), do: x * 2\nend\n".repeat(40))
    }

    #[test]
    fn a_repeat_query_reuses_the_memo() {
        // The property the whole query layer exists for: asking twice costs
        // nothing the second time. If this regresses, every editor keystroke
        // re-parses the project.
        let db = salsa::DatabaseImpl::new();
        let file = SourceFile::new(&db, sample());

        let first = parse(&db, file);
        let started = Instant::now();
        let second = parse(&db, file);
        let repeat = started.elapsed();

        assert!(std::ptr::eq(first, second), "the memo was not reused");
        assert_eq!(first.source(), file.text(&db).to_string());
        // Generous, because this asserts the memo rather than the clock. The
        // memo makes it microseconds; a re-parse would be milliseconds.
        assert!(repeat.as_millis() < 5, "a repeat query took {repeat:?}");
    }

    #[test]
    fn a_no_op_edit_yields_an_unchanged_result() {
        // Setting the same text is an edit that changes nothing.
        //
        // Note what is *not* asserted: that the memo keeps the same address.
        // Salsa re-executes a query whose input was touched, allocates a fresh
        // value, and then backdates because the value compares equal. The
        // property that matters is the one downstream queries see: nothing
        // changed, so nothing may re-run.
        let mut db = salsa::DatabaseImpl::new();
        let text = sample();
        let file = SourceFile::new(&db, text.clone());
        let before = parse(&db, file);
        let (src, diags) = (before.source(), before.diagnostics.clone());

        file.set_text(&mut db).to(text);
        let after = parse(&db, file);

        assert_eq!(after.source(), src, "a no-op edit changed the source");
        assert_eq!(
            after.diagnostics, diags,
            "a no-op edit changed the diagnostics"
        );
    }

    #[test]
    fn a_real_edit_reparses_only_that_file() {
        // The granularity claim: one edit, one file.
        let mut db = salsa::DatabaseImpl::new();
        let text = sample();
        let edited = SourceFile::new(&db, text.clone());
        let untouched = SourceFile::new(&db, text.clone());

        let before_edit = parse(&db, edited) as *const ParsedFile;
        let before_other = parse(&db, untouched) as *const ParsedFile;

        edited
            .set_text(&mut db)
            .to(Arc::from("defmodule B do\nend\n"));
        let after_edit = parse(&db, edited);
        let after_other = parse(&db, untouched) as *const ParsedFile;

        assert_ne!(
            before_edit, after_edit as *const ParsedFile,
            "an edited file was not re-parsed"
        );
        assert_eq!(
            before_other, after_other,
            "editing one file invalidated another"
        );
        assert_eq!(after_edit.source(), "defmodule B do\nend\n");
    }
}
