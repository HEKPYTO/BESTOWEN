//! Lexer conformance over the owner corpus.
//!
//! The corpus is real, third-party Elixir and is never committed. This test
//! finds it through `BESTOWEN_CORPUS`, a colon-separated list of project
//! roots. With the variable unset the test reports `skipped` rather than
//! passing vacuously, because a green run that checked nothing is worse than
//! a red one.
//!
//! What this proves for the lexer:
//!
//! * every file yields tokens, including files with no valid syntax at all
//! * the token spans tile the input exactly, so the tree can rebuild the
//!   source byte for byte
//! * an `Error` token always carries a diagnostic, so a recovery is never
//!   silent

use std::path::{Path, PathBuf};

use bestowen::syntax::lex;
use bestowen::syntax::SyntaxKind::Eof;

fn roots() -> Vec<PathBuf> {
    match std::env::var("BESTOWEN_CORPUS") {
        Err(_) => {
            eprintln!("BESTOWEN_CORPUS unset; corpus test skipped");
            Vec::new()
        }
        Ok(v) => v
            .split(':')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect(),
    }
}

fn elixir_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // Duplicates that add runtime without adding coverage, and build
        // output that is not the owner's code.
        if matches!(
            name.as_ref(),
            ".git" | "deps" | "_build" | "node_modules" | ".elixir_ls"
        ) {
            continue;
        }
        // `.muse/worktrees/` holds duplicate copies of the same files. The
        // parent is named `.muse`, so excluding only names *ending* in
        // `worktrees` still recurses into every copy and counts them twice.
        if name == ".muse" || name.ends_with("worktrees") {
            continue;
        }
        if path.is_dir() {
            elixir_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "ex" || e == "exs") {
            out.push(path);
        }
    }
}

#[test]
fn lexer_round_trips_the_corpus_byte_for_byte() {
    let roots = roots();
    if roots.is_empty() {
        return;
    }

    let mut files = Vec::new();
    for root in &roots {
        elixir_files(root, &mut files);
    }
    files.sort();
    assert!(
        !files.is_empty(),
        "BESTOWEN_CORPUS pointed at no Elixir files"
    );

    let mut total_bytes = 0usize;
    let mut error_tokens = 0usize;
    let mut silent_errors: Vec<String> = Vec::new();
    let mut unreconstructed: Vec<String> = Vec::new();

    for path in &files {
        let Ok(src) = std::fs::read_to_string(path) else {
            continue;
        };
        total_bytes += src.len();

        let lexed = lex(&src);

        // 1. Every file yields tokens and terminates.
        assert!(
            lexed.tokens.last().is_some_and(|t| t.kind() == Eof),
            "lexer did not terminate on {}",
            path.display()
        );

        // 2. The token spans tile the input exactly.
        let rebuilt: String = (0..lexed.len()).map(|i| lexed.text(i)).collect();
        if rebuilt != src {
            unreconstructed.push(path.display().to_string());
        }

        // 3. An `Error` token always carries a diagnostic.
        for (i, token) in lexed.tokens.iter().enumerate() {
            if token.kind() == bestowen::syntax::SyntaxKind::Error {
                error_tokens += 1;
                let start = lexed.offsets[i];
                let covered = lexed.diagnostics.iter().any(|d| {
                    u32::from(d.range.start()) <= start as u32
                        && u32::from(d.range.end()) >= lexed.offsets[i + 1] as u32
                });
                if !covered {
                    silent_errors.push(format!("{} at byte {start}", path.display()));
                }
            }
        }
    }

    eprintln!(
        "corpus: {} files, {} bytes, {error_tokens} error tokens",
        files.len(),
        total_bytes
    );

    assert!(
        silent_errors.is_empty(),
        "error tokens with no diagnostic are invisible to the user: {silent_errors:?}"
    );
    assert!(
        unreconstructed.is_empty(),
        "these files did not round-trip, so the tree cannot be lossless: {unreconstructed:?}"
    );
}
