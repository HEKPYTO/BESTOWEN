use std::sync::Arc;

use rowan::{GreenNode, SyntaxNode};

use crate::syntax::kind::Bestowen;
use crate::syntax::parse_str;
use crate::syntax::token::Diagnostic;

#[salsa::input]
pub struct SourceFile {
    #[returns(ref)]
    pub text: Arc<str>,
}

#[derive(PartialEq, Eq)]
pub struct ParsedFile {
    green: GreenNode,
    pub diagnostics: Vec<Diagnostic>,
}

impl ParsedFile {
    pub fn syntax(&self) -> SyntaxNode<Bestowen> {
        SyntaxNode::new_root(self.green.clone())
    }

    pub fn source(&self) -> String {
        self.green.to_string()
    }
}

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
        let db = salsa::DatabaseImpl::new();
        let file = SourceFile::new(&db, sample());

        let first = parse(&db, file);
        let started = Instant::now();
        let second = parse(&db, file);
        let repeat = started.elapsed();

        assert!(std::ptr::eq(first, second), "the memo was not reused");
        assert_eq!(first.source(), file.text(&db).to_string());
        assert!(repeat.as_millis() < 5, "a repeat query took {repeat:?}");
    }

    #[test]
    fn a_no_op_edit_yields_an_unchanged_result() {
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
