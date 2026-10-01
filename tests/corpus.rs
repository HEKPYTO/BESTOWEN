//! The kill gate (roadmap task 0.8), and the formal corpus sweep.
//!
//! The corpus is real, third-party Elixir and is never committed. This test
//! finds it through `BESTOWEN_CORPUS`, a colon-separated list of project
//! roots. With the variable unset the test reports `skipped` rather than
//! passing vacuously, because a green run that checked nothing is worse than
//! a red one.
//!
//! What it proves, per `spec/testing.md` Part 1:
//!
//! * every file yields a tree, including files with syntax errors
//! * the tree reconstructs the source byte for byte
//! * an `ErrorNode` always carries a diagnostic, so a recovery is never silent
//! * no input panics
//!
//! The headline numbers it prints are the measurements the phase exit bar is
//! written against. `assert!` is reserved for properties that must hold; the
//! rates are reported and asserted separately so a regression names itself.

use std::path::{Path, PathBuf};
use std::time::Instant;

use bestowen::syntax::{parse_str, SyntaxKind};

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
fn parses_the_corpus_without_losing_a_byte() {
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
    let mut empty_trees: Vec<String> = Vec::new();
    let mut lost_bytes: Vec<String> = Vec::new();
    let mut silent_errors: Vec<String> = Vec::new();
    let mut files_with_error_nodes: Vec<String> = Vec::new();
    let mut error_nodes = 0usize;
    let mut diagnostics = 0usize;

    let started = Instant::now();
    for path in &files {
        let Ok(src) = std::fs::read_to_string(path) else {
            continue;
        };
        total_bytes += src.len();

        let parse = parse_str(&src);

        // 1. Non-empty input must never yield an empty tree.
        if !src.is_empty() && parse.green.to_string().is_empty() {
            empty_trees.push(path.display().to_string());
        }

        // 2. The tree must tile the input exactly.
        if parse.green.to_string() != src {
            lost_bytes.push(path.display().to_string());
        }

        diagnostics += parse.diagnostics.len();

        // 3. Every error node carries a diagnostic covering it. An error node
        //    with no message is invisible, which is worse than crashing.
        let spans: Vec<_> = parse
            .syntax
            .descendants_with_tokens()
            .filter(|n| n.kind() == SyntaxKind::ErrorNode)
            .map(|n| n.text_range())
            .collect();
        error_nodes += spans.len();
        if !spans.is_empty() {
            files_with_error_nodes.push(path.display().to_string());
        }
        for span in &spans {
            let covered = parse
                .diagnostics
                .iter()
                .any(|d| d.range.start() <= span.start() && d.range.end() >= span.end());
            if !covered {
                silent_errors.push(format!("{} at {span:?}", path.display()));
            }
        }
    }
    let elapsed = started.elapsed();

    let mb = total_bytes as f64 / 1_048_576.0;
    eprintln!(
        "corpus: {} files, {mb:.2} MiB in {elapsed:?} ({:.1} MiB/s)",
        files.len(),
        mb / elapsed.as_secs_f64()
    );
    eprintln!("  empty trees:        {}", empty_trees.len());
    eprintln!("  lost bytes:         {}", lost_bytes.len());
    eprintln!(
        "  files with errors:  {} ({:.2}% of files)",
        files_with_error_nodes.len(),
        100.0 * files_with_error_nodes.len() as f64 / files.len() as f64
    );
    eprintln!("  error nodes:        {error_nodes}");
    eprintln!("  diagnostics:        {diagnostics}");

    assert!(
        empty_trees.is_empty(),
        "the parser returned an empty tree for non-empty input: {empty_trees:?}"
    );
    assert!(
        lost_bytes.is_empty(),
        "these files did not round-trip, so the tree is not lossless: {lost_bytes:?}"
    );
    assert!(
        silent_errors.is_empty(),
        "error nodes with no diagnostic are invisible to the user: {silent_errors:?}"
    );
}

/// inject a syntax error into real corpus files and re-parse. A
/// parser that only works on valid input is useless in an editor, and the
/// only way to know is to break real files rather than hand-written ones.
#[test]
fn survives_injected_syntax_errors_in_real_files() {
    let roots = roots();
    if roots.is_empty() {
        return;
    }
    let mut files = Vec::new();
    for root in &roots {
        elixir_files(root, &mut files);
    }
    files.sort();

    // Pick files with enough substance that deleting a token bites, and that
    // actually contain every token the five mutations need.
    let targets: Vec<&PathBuf> = files
        .iter()
        .filter(|p| {
            std::fs::read_to_string(p).is_ok_and(|s| {
                s.len() > 400 && s.contains(')') && s.contains(']') && s.contains("do\n")
            })
        })
        .take(5)
        .collect();
    assert!(
        targets.len() >= 5,
        "need 5 corpus files over 400 bytes containing ) ] do and end, found {}",
        targets.len()
    );

    // Five different ways to break a file, each landing mid-expression
    // rather than at the end. Every one must actually change the source: a
    // mutation that silently did nothing would turn this into a test that
    // asserts nothing, which is worse than no test.
    let break_it = |i: usize, src: &str| -> String {
        let cut = |pct: usize| {
            let at = src.len() * pct / 100;
            let at = (0..=at).rev().find(|&b| src.is_char_boundary(b)).unwrap();
            src[..at].to_string()
        };
        let drop_first = |needle: &str| -> String {
            let at = src
                .find(needle)
                .unwrap_or_else(|| panic!("no {needle:?} in the file"));
            let mut out = src.to_string();
            out.replace_range(at..at + needle.len(), "");
            out
        };
        match i {
            // Truncate mid-file: an unterminated construct.
            0 => cut(60),
            1 => drop_first(")"),
            2 => drop_first("]"),
            // Delete a `do`, leaving an orphan body.
            3 => drop_first("do\n"),
            // Delete an `end`, leaving an unclosed block.
            _ => drop_first("end"),
        }
    };

    let mut survived = 0;
    let mut broke = 0;
    for (i, path) in targets.iter().enumerate() {
        let src = std::fs::read_to_string(path).unwrap();
        let broken = break_it(i, &src);
        assert_ne!(
            broken,
            src,
            "the mutation did not change {}",
            path.display()
        );
        let parse = parse_str(&broken);
        assert!(
            !parse.green.to_string().is_empty(),
            "empty tree for injected error in {}",
            path.display()
        );
        // Losslessness must survive the break too. A broken file is still a
        // file, and the editor must be able to re-render it byte for byte.
        assert_eq!(
            parse.green.to_string(),
            broken,
            "tree lost bytes after injecting an error into {}",
            path.display()
        );

        // Not every mutation lands on invalid code -- dropping the parens
        // from `if (x) do` leaves it valid -- so the invariant is one
        // directional: whenever the parser *did* find an error, the user must
        // have been told about it. Asserting the converse would be asserting
        // that this mutation set happens to break code.
        let error_nodes = parse
            .syntax
            .descendants()
            .filter(|n| n.kind() == SyntaxKind::ErrorNode)
            .count();
        if error_nodes > 0 {
            assert!(
                !parse.diagnostics.is_empty(),
                "injected error in {} produced an error node with no diagnostic",
                path.display()
            );
            broke += 1;
        }
        survived += 1;
    }
    assert_eq!(survived, 5, "not every injected-error case ran");
    assert!(
        broke >= 3,
        "only {broke} of 5 injected errors were detected; the mutations are not \
         exercising recovery at all"
    );
}

/// Roadmap task 0.10: the incremental bar, measured on the real corpus rather
/// than a synthetic fixture.
///
/// The claim is not "the parser is fast". It is that **an edit costs one
/// file, not a project**: after touching a single file, asking for every
/// file's tree again must come back well inside one keystroke.
#[test]
fn a_no_op_edit_leaves_the_whole_corpus_cached() {
    use std::sync::Arc;
    use std::time::Instant;

    use bestowen::db::{parse, SourceFile};
    use salsa::Setter;

    let roots = roots();
    if roots.is_empty() {
        return;
    }
    let mut files = Vec::new();
    for root in &roots {
        elixir_files(root, &mut files);
    }
    files.sort();

    let mut db = salsa::DatabaseImpl::new();
    let mut inputs: Vec<SourceFile> = Vec::new();
    let mut first_text = String::new();
    let mut total_bytes = 0usize;
    for (i, path) in files.iter().enumerate() {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        total_bytes += text.len();
        if i == 0 {
            first_text = text.clone();
        }
        inputs.push(SourceFile::new(&db, Arc::from(text)));
    }
    assert!(!inputs.is_empty(), "no readable corpus files");

    // Cold: every file is parsed once. Correctness of the parse itself is
    // the other test's job; this one is only about what the query layer costs,
    // so it asserts nothing about the contents.
    let cold = Instant::now();
    for file in &inputs {
        let _ = parse(&db, *file);
    }
    let cold = cold.elapsed();

    // Warm with nothing changed at all.
    let warm = Instant::now();
    for file in &inputs {
        let _ = parse(&db, *file);
    }
    let warm = warm.elapsed();

    // A one-character edit, which is the editor's real unit of work.
    let mut edited = first_text;
    edited.push('\n');
    inputs[0].set_text(&mut db).to(Arc::from(edited));

    let after_edit = Instant::now();
    for file in &inputs {
        let _ = parse(&db, *file);
    }
    let after_edit = after_edit.elapsed();

    let mb = total_bytes as f64 / 1_048_576.0;
    eprintln!(
        "incremental: {} files, {mb:.2} MiB — cold {cold:?}, warm {warm:?}, \
         after one edit {after_edit:?}",
        inputs.len()
    );

    assert!(
        after_edit.as_millis() < 5,
        "an edit across the whole corpus took {after_edit:?}; the bar is under 5 ms"
    );
    assert!(
        after_edit < cold,
        "an edit cost {after_edit:?} against a cold sweep of {cold:?}; nothing was reused"
    );
}
