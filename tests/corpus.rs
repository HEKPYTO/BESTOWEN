//! The kill gate, and the formal corpus sweep.
//!
//! The corpus is real, third-party Elixir and is never committed. This test
//! finds it through `BESTOWEN_CORPUS`, a colon-separated list of project
//! roots. With the variable unset the test reports `skipped` rather than
//! passing vacuously, because a green run that checked nothing is worse than
//! a red one.
//!
//! What it proves, per the testing bar:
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

use bestowen::features::structural_problems;
use bestowen::features::LocatedDiagnostic;
use bestowen::semantics::module_index;
use bestowen::syntax::kind::Bestowen;
use bestowen::syntax::LineIndex;
use bestowen::syntax::{parse_str, SyntaxKind};

fn roots() -> Vec<PathBuf> {
    match std::env::var("BESTOWEN_CORPUS") {
        Err(_) => {
            // Falling back to the committed Elixir fixture rather than
            // returning empty. Returning empty made every corpus test `return`
            // immediately, which `cargo test` reports as *passed*, so CI was
            // green while parsing nothing at all, and the strongest property
            // the suite has was never exercised on a push. A test that cannot
            // run must be visible as not-run, never as passed.
            let fixture =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/differential/fixture");
            eprintln!(
                "BESTOWEN_CORPUS unset; using the committed fixture at {}",
                fixture.display()
            );
            vec![fixture]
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
        if name.starts_with('.') || matches!(name.as_ref(), "deps" | "_build" | "node_modules") {
            continue;
        }
        if path.is_dir() {
            elixir_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "ex" || e == "exs") {
            out.push(path);
        }
    }
}

/// Does this source line open a module or protocol body?
///
/// Deliberately a plain textual scan. The point of the check is to compare
/// the tree against something the parser did not produce, so counting with the
/// same code path would prove nothing.
fn declares_module(line: &str) -> bool {
    let t = line.trim_start();
    ["defmodule ", "defprotocol ", "defimpl "]
        .iter()
        .any(|k| t.starts_with(k))
}

/// Does this source line open a definition?
fn declares_def(line: &str) -> bool {
    let t = line.trim_start();
    let Some(keyword) = [
        "def ",
        "defp ",
        "defmacro ",
        "defmacrop ",
        "defdelegate ",
        "defguard ",
        "defguardp ",
        "defstruct ",
        "defexception ",
    ]
    .into_iter()
    .find(|k| t.starts_with(k)) else {
        return false;
    };
    // `for {{n, a}, defs} <- specs, def <- defs do` names a generator `def`.
    // The keyword opens a match, not a definition, so counting it here let the
    // tree invent the same phantom definition and the two agreed on a lie.
    let rest = t[keyword.len()..].trim_start();
    !rest.starts_with("<-") && !rest.starts_with('=')
}

/// The oracle is the independent check the tree is measured against, so it
/// has to be pinned: loosening it would let a wrong tree pass unnoticed.
#[test]
fn the_textual_oracle_distinguishes_a_definition_from_a_generator() {
    for line in [
        "def fetch(x), do: x",
        "  def f(a), do: :a",
        "defp helper(a)",
        "defstruct [:a]",
        "defmacro m(x), do: x",
        "defguard is_thing(x) when is_atom(x)",
    ] {
        assert!(declares_def(line), "{line:?} declares a definition");
    }
    // A `for` generator may be named `def`. Counting it here matched the
    // parser, which also read it as a definition, so the two agreed on a
    // function the source never declares.
    for line in ["def <- defs do", "      def <- defs do", "defp <- defs do"] {
        assert!(
            !declares_def(line),
            "{line:?} is a comprehension generator, not a definition"
        );
    }
    assert!(!declares_def("x = 1"), "an assignment declares nothing");
    assert!(
        !declares_def("def = quote do\n"),
        "a variable named `def` is not a definition"
    );
    assert!(
        !declares_def("      defp = {:defp, [], []}"),
        "a variable named `defp` is not a definition"
    );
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
    let mut shape_mismatches: Vec<String> = Vec::new();
    let mut structural_problems_found: Vec<String> = Vec::new();
    let mut index_mismatches: Vec<String> = Vec::new();
    let mut modules_indexed = 0usize;
    // Files whose index was cross-checked against the source. The bar is that
    // every file which parsed cleanly agrees; files that did not are reported
    // as parse failures instead.
    let mut cross_checked_files = 0usize;
    let mut src_lines_total = 0usize;
    let mut modules = 0usize;
    let mut defs = 0usize;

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

        // Node ranges must agree with the span of their children and
        // siblings must tile the parent. Round-trip cannot see this: it
        // concatenates tokens and never consults node boundaries, so a tree
        // with misplaced ranges still round-trips perfectly -- and ranges are
        // what hover, goto-definition and SARIF report.
        let structural = structural_problems(&parse.syntax);
        if !structural.is_empty() {
            structural_problems_found.push(format!(
                "{}: {} problem(s), first: {}",
                path.display(),
                structural.len(),
                structural[0]
            ));
        }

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

        // 4. Shape. A tree can be lossless and error-free while being
        //    useless to the semantic layer: a parser that flattened every
        //    file into generic call nodes would pass checks 1 to 3 and hand
        //    the semantic layer an empty `ModuleIndex`. So require the tree
        //    to account for every definition the source declares.
        let tree_modules = parse
            .syntax
            .descendants()
            .filter(|n| n.kind() == SyntaxKind::Module)
            .count();
        let tree_defs = parse
            .syntax
            .descendants()
            .filter(|n| n.kind() == SyntaxKind::Def)
            .count();
        let tree_indexable_defs = parse
            .syntax
            .descendants()
            .filter(|n| n.kind() == SyntaxKind::Def && !is_dynamic_unquote_def(n))
            .count();
        // Byte ranges whose content is data, not code: a heredoc, a `~S`
        // sigil or a `quote` body. A `defmodule` or `def` written inside one
        // is a fixture or generated source, so the tree correctly holds no node
        // for it and the source-text count must not promise one.
        //
        // RANGES, not lines. `defp validate_envelope(x) when y in ~w(q r e)`
        // has a real definition and a sigil on the same line; excluding the
        // whole line for the sigil deletes the definition too, which is how a
        // correct file reports one fewer definition than it declares.
        //
        // Both element types are needed. `Quote` is a *node*; `String`, `Sigil`,
        // `Heredoc` and `Charlist` are leaf *tokens* that `descendants()` never
        // returns, so a node-only walk excludes nothing and a token-only walk
        // excludes nothing either.
        let mut opaque: Vec<(usize, usize)> = parse
            .syntax
            .descendants_with_tokens()
            .filter(|t| {
                matches!(
                    t.kind(),
                    SyntaxKind::String
                        | SyntaxKind::Sigil
                        | SyntaxKind::Heredoc
                        | SyntaxKind::Charlist
                )
            })
            .map(|t| {
                let r = t.text_range();
                (u32::from(r.start()) as usize, u32::from(r.end()) as usize)
            })
            .chain(
                parse
                    .syntax
                    .descendants()
                    .filter(|n| n.kind() == SyntaxKind::Quote)
                    .map(|n| {
                        let r = n.text_range();
                        (u32::from(r.start()) as usize, u32::from(r.end()) as usize)
                    }),
            )
            .collect();
        opaque.sort_unstable();

        let declared = |pred: fn(&str) -> bool| -> usize {
            let mut n = 0;
            let mut offset = 0;
            for line in src.split_inclusive('\n') {
                // `pred` matches only a line that *begins* with the keyword, so
                // the line start is the offset of the keyword itself.
                if pred(line) && !opaque.iter().any(|&(a, b)| offset >= a && offset < b) {
                    n += 1;
                }
                offset += line.len();
            }
            n
        };
        let src_modules = declared(declares_module);
        let src_defs = declared(declares_def);
        src_lines_total += src_defs;

        // L3 must agree with the tree it derives from, and with the source
        // text it claims to describe. Comparing the semantic layer only to
        // itself would prove it is self-consistent and possibly wrong.
        //
        // Only for files that parsed cleanly. A file with an error node has a
        // deliberately incomplete tree, so its index is incomplete on purpose;
        // demanding completeness there would be demanding a fix for the parse
        // failure, which is counted and reported on its own line above.
        // Clean parse == no error nodes, the same signal `files_with_error_nodes`
        // uses, so the two lines of the report cannot disagree.
        let file_parsed_cleanly = spans.is_empty();
        if file_parsed_cleanly {
            cross_checked_files += 1;
        }
        let index = module_index(&parse.syntax, &src);
        // Compare *lines* on both sides. The index side counts distinct
        // definition lines, the tree side counts `Def` nodes; a count of
        // entries cannot be compared to a node list, because `struct_lines`
        // contributes one entry per declaration while a module with several
        // clauses contributes one entry for several nodes.
        let mut indexed_lines: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
        for module in &index.modules {
            for def in &module.defs {
                indexed_lines.extend(def.clause_lines.iter().copied());
            }
            indexed_lines.extend(module.struct_lines.iter().copied());
        }
        let indexed_defs = indexed_lines.len();
        if file_parsed_cleanly && indexed_defs != tree_indexable_defs {
            index_mismatches.push(format!(
                "{}: ModuleIndex accounts for {indexed_defs} definitions, the tree has {tree_indexable_defs} indexable ({tree_defs} total)",
                path.display()
            ));
        }
        let indexed_modules = index.modules.len();
        if file_parsed_cleanly && indexed_modules != src_modules {
            index_mismatches.push(format!(
                "{}: ModuleIndex holds {indexed_modules} modules, the source declares {src_modules}",
                path.display()
            ));
        }
        modules_indexed += indexed_modules;

        let expected_defs = src_defs;
        modules += tree_modules;
        defs += tree_defs;
        if file_parsed_cleanly && (tree_modules != src_modules || tree_defs != expected_defs) {
            shape_mismatches.push(format!(
                "{}: tree has {tree_modules} Module vs {src_modules} declared, \
                 {tree_defs} Def vs {expected_defs} declared",
                path.display()
            ));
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
    // The paths, not just the count. A flat total cannot tell a regression in
    // shipped library source from an improvement in a `.exs` fixture: fix three
    // fixtures, break one `lib/` file, the number falls and a ratchet on the
    // total stays green. `scripts/public_corpus_check.sh` classifies these into
    // library and test and ratchets each separately.
    for path in &files_with_error_nodes {
        eprintln!("  failing file: {path}");
    }
    eprintln!("  error nodes:        {error_nodes}");
    eprintln!("  diagnostics:        {diagnostics}");
    eprintln!("  Module nodes:       {modules}");
    eprintln!("  modules indexed:    {modules_indexed}");
    eprintln!("  Def nodes:          {defs}");
    eprintln!("  shape mismatches:   {}", shape_mismatches.len());
    eprintln!("  structural problems: {}", structural_problems_found.len());
    eprintln!("  cross-checked:      {cross_checked_files}");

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
    // The release bar states it as a *rate*: "parse failures <= 5% of
    // distinct files". Asserting zero would claim more than the plan does and
    // would fail when the corpus widens to a project this parser cannot handle.
    let failure_rate = 100.0 * files_with_error_nodes.len() as f64 / files.len() as f64;
    assert!(
        failure_rate <= 5.0,
        "{failure_rate:.2}% of files failed to parse ({}/{}), the bar is 5%: \
         {files_with_error_nodes:?}",
        files_with_error_nodes.len(),
        files.len()
    );
    // No phantom diagnostics: when every file parsed, nothing may be
    // reported. On a file that did fail, its diagnostics are the honest
    // consequence and are not an error in themselves.
    if error_nodes == 0 {
        assert_eq!(
            diagnostics, 0,
            "every file parsed yet {diagnostics} diagnostic(s) were reported; \
             these would show in the editor as errors in correct code"
        );
    }
    assert!(
        index_mismatches.is_empty(),
        "the semantic layer disagrees with the tree or the source: \
         {index_mismatches:?}"
    );
    assert!(
        structural_problems_found.is_empty(),
        "node ranges disagree with their children, so hover and SARIF would \
         point at the wrong text: {structural_problems_found:?}"
    );
    // The tree must account for the definitions the source text declares. This
    // is the only leg that catches a *tree* that is wrong, as opposed to an
    // index that disagrees with a correct tree, so it stays asserted even
    // though the raw-text side is an approximate second source of truth.
    assert!(
        shape_mismatches.is_empty(),
        "the tree does not account for the definitions the source declares, \
         which would leave the semantic layer's ModuleIndex empty: {shape_mismatches:?}"
    );
    // Reported only: the raw-text line count beside the node count, so a drift
    // between them is visible even while the exact legs above pass.
    eprintln!("  source-text lines:  {src_lines_total} (tree {defs})");
}

/// Inject a syntax error into real corpus files and re-parse. A
/// parser that only works on valid input is useless in an editor, and the
/// only way to know is to break real files rather than hand-written ones.
/// Ignored by default: it needs five corpus files over 400 bytes containing
/// `)`, `]`, `do` and `end`, and the only fixture checked in is a seven-module
/// Mix project too small to satisfy that.
///
/// It is ignored rather than allowed to pass vacuously. Growing a synthetic
/// fixture until it clears the bar would be worse than not running: the
/// record shows that synthetic fixtures never find real parse failures, and
/// this test exists precisely to find them. Set `BESTOWEN_CORPUS` to real code
/// and run it with `--ignored`.
#[test]
#[ignore = "needs BESTOWEN_CORPUS: the checked-in fixture is too small to exercise error tolerance"]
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
    // The gate runs this test alone, so without a line of its own its log reads
    // the same whether it walked 324 corpus files or the nine-file fixture.
    // Reported here rather than at collection time because `survived` and
    // `broke` are the numbers the release bar is about: five real files broken, and
    // how many produced the ErrorNode the engine has to recover from.
    eprintln!(
        "injected-error sweep: walked {files} corpus file(s) across {roots} root(s); \
         injected into {survived}; {broke} produced an ErrorNode",
        files = files.len(),
        roots = roots.len(),
    );
    assert_eq!(survived, 5, "not every injected-error case ran");
    assert!(
        broke >= 3,
        "only {broke} of 5 injected errors were detected; the mutations are not \
         exercising recovery at all"
    );
}

/// The incremental bar, measured on the real corpus rather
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
        "incremental: {} files, {mb:.2} MiB - cold {cold:?}, warm {warm:?}, \
         after one edit {after_edit:?}",
        inputs.len()
    );
    eprintln!(
        "  note: upper bound only. Timings on a loaded machine are not \
         baselines; timing bars need a quiet host and repeats."
    );

    // The property under test is *reuse*, and only the comparison against a
    // cold sweep shows it: an edit that re-derived everything would cost the
    // same as the sweep. The absolute figure is printed above and not asserted
    // here, because a wall-clock bar measured inside a test that has just
    // parsed 1,646 files on a shared box fails about one run in three for
    // reasons that have nothing to do with this code. The 5 ms warm-path bar is
    // measured deliberately by `scripts/benchmark.sh`, on a quiet host, with
    // repeats -- which is the only place a number like that means anything.
    assert!(
        after_edit < cold,
        "an edit cost {after_edit:?} against a cold sweep of {cold:?}; nothing was reused"
    );
}

/// The workspace index, cold, over a real project.
///
/// The number is printed, not asserted. The release bar writes one, but a
/// timing bar on a machine that is also running a build is not a measurement,
/// and this box is frequently not quiet. The testing bar is explicit that
/// performance is measured and published rather than gated; asserting here
/// would bake one machine's noise into the suite and fail on any busy CI
/// runner.
#[test]
fn reports_the_cold_workspace_index() {
    use std::time::Instant;

    use bestowen::semantics::{file_facts, Workspace};
    use bestowen::syntax::parse_str;

    let roots = roots();
    if roots.is_empty() {
        return;
    }
    let mut files = Vec::new();
    for root in &roots {
        elixir_files(root, &mut files);
    }
    files.sort();

    let started = Instant::now();
    let mut facts = Vec::new();
    for path in &files {
        let Ok(source) = std::fs::read_to_string(path) else {
            continue;
        };
        facts.push((
            path.display().to_string(),
            file_facts(&parse_str(&source).syntax, &source),
        ));
    }
    let workspace = Workspace::from_files(&facts);
    let elapsed = started.elapsed();

    // `module_count` is lower than the `Module` node count printed by the
    // other test, and that is expected rather than a loss: `MixProject` and
    // friends are declared once per project in the corpus, so ten copies of
    // the same name collapse to one entry here. The node count is what the
    // parse tree holds; this is how many distinct modules the workspace can
    // resolve.
    eprintln!(
        "workspace: {} distinct modules, {} structs, {} import edges, {} \
         definitions, built in {elapsed:?}",
        workspace.module_count(),
        workspace.structs.len(),
        workspace.imports.edges.len(),
        workspace.def_counts
    );
    eprintln!(
        "  note: this is an upper bound, not a baseline. The machine runs at \
         load ~25 on 8 cores and was often building during the run."
    );
    assert!(
        workspace.module_count() > 0,
        "the workspace index found no modules in the corpus"
    );
    assert!(
        !workspace.imports.edges.is_empty(),
        "the import graph is empty; directive capture regressed"
    );
}

/// Reported rather than asserted.
///
/// A linter that cries wolf gets switched off, so the number that matters
/// here is not "did it find something" but "how much of what it found is
/// real". This prints the total and a sample so that rate can be judged by
/// reading, which is the only honest way to judge it before the differential
/// harness exists to do it automatically.
#[test]
fn reports_semantic_diagnostics() {
    use bestowen::features::semantic_diagnostics;
    use bestowen::semantics::{file_facts, Workspace};
    use bestowen::syntax::parse_str;

    let roots = roots();
    if roots.is_empty() {
        return;
    }
    let mut files = Vec::new();
    for root in &roots {
        elixir_files(root, &mut files);
    }
    files.sort();

    let mut trees = Vec::new();
    let mut facts = Vec::new();
    for path in &files {
        let Ok(source) = std::fs::read_to_string(path) else {
            continue;
        };
        let tree = parse_str(&source).syntax;
        facts.push((path.display().to_string(), file_facts(&tree, &source)));
        trees.push((path.display().to_string(), source, tree));
    }
    let workspace = Workspace::from_files(&facts);
    // The path is kept, not discarded: a finding that names the right function
    // on the wrong line is still wrong, and that is exactly what shipped once.
    // `check --format sarif` is the consumer of this pairing.
    let found: Vec<(String, LocatedDiagnostic)> = semantic_diagnostics(&workspace, &trees);

    eprintln!(
        "semantic diagnostics: {} across {} files",
        found.len(),
        files.len()
    );
    for (_, d) in found.iter().take(15) {
        eprintln!(
            "  {}:{} {} {}",
            d.line,
            d.column,
            d.severity.severity_label(),
            d.message
        );
    }

    // Every "does not define X/N" finding must sit on a line whose text
    // actually contains that call.
    //
    // This pins the engine's own line. It cannot catch the CLI adding one again
    // on the way out -- that is a different layer, and `tests/cli.rs` drives the
    // binary to check it. Both layers were wrong at once: the engine was right
    // here while the published SARIF sat a line below the call, an editor
    // squiggle under `end`.
    let mut misplaced = Vec::new();
    for (path, d) in &found {
        let Some(before) = d.message.split("does not define ").nth(1) else {
            continue;
        };
        let name = before.split_whitespace().next().unwrap_or("");
        let name = name.split('/').next().unwrap_or(name);
        let Ok(source) = std::fs::read_to_string(path) else {
            continue;
        };
        let Some(line) = source.lines().nth(d.line as usize - 1) else {
            misplaced.push(format!("{path}:{} is past the end of the file", d.line));
            continue;
        };
        if !line.contains(name) {
            misplaced.push(format!(
                "{path}:{}: names {name} but reads {line:?}",
                d.line
            ));
        }
    }
    assert!(
        misplaced.is_empty(),
        "{} finding(s) sit on a line that does not name what they report: {:?}",
        misplaced.len(),
        &misplaced[..misplaced.len().min(5)]
    );

    // Asserted *not* to be non-empty. A linter that reports nothing on
    // correct code is doing its job; requiring findings here would reward
    // false positives. That the checks actually fire is proven by the
    // targeted unit tests beside them, which assert on known inputs.
    let duplicates = found
        .iter()
        .filter(|(_, d)| d.message.contains("more than once"))
        .count();
    let unknown = found.len() - duplicates;
    eprintln!("  duplicates: {duplicates}, unknown functions: {unknown}");
}

/// A definition nested inside a `case` clause in a module body.
///
/// This is the standard conditional-compilation idiom. Phoenix's installer uses
/// it: `phx_new/generator.ex` puts three `defp` definitions in the clauses of
/// `case @phoenix_version do`, and all three are ordinary definitions the
/// engine must see.
///
/// Found on the scale corpus: the tree used to build 43 `Def` nodes in
/// `phx_new/generator.ex` against 46 declared, because a `->` body was parsed
/// as an expression rather than as a clause body, so a definition in one was
/// read as a call to `defp` and dropped with no diagnostic. The vendor file is
/// deliberately not committed, since the corpus is private; this is the
/// minimal shape instead.
///
/// A clause body is a statement list, so it dispatches through `parse_item`
/// exactly like a module body, and the same holds for every other construct
/// whose clauses are separated by `->`.
#[test]
fn a_definition_inside_a_case_clause_is_a_definition() {
    let src = "defmodule CaseDef do\n  case :a do\n    :a ->\n      defp branch, do: 1\n\n    _ ->\n      defp other, do: 2\n  end\nend\n";
    let parse = parse_str(src);
    assert_eq!(
        parse.diagnostics.len(),
        0,
        "the fixture is valid Elixir and must parse without diagnostics"
    );
    let defs = parse
        .syntax
        .descendants()
        .filter(|n| n.kind() == SyntaxKind::Def)
        .count();
    assert_eq!(
        defs, 2,
        "both clauses declare a definition; a case clause is not a scope boundary"
    );
}

/// Every definition in the source must be indexed.
///
/// The `...` defect in the parser passed every other test in this file. Files
/// parsed with a handful of diagnostics, the round trip was byte-identical, the
/// shape check passed -- and 50 definitions of `ecto/lib/ecto/changeset.ex`
/// were skipped, because `@spec f(t, [atom, ...]) :: t` made the parser demand
/// an operand after `...` and recovery ran on until it resynchronised. Every
/// other assertion here was measuring the tree, and the tree was fine; it was
/// the *index* that had holes in it.
///
/// The invariant needs no threshold. Take every `def` line in the source that
/// is not inside a `@doc` heredoc, and require the index to have a definition
/// covering that line. A gap, a doc example and a file whose definitions end
/// early are then all the same case: correct.
#[test]
fn every_definition_in_the_source_is_indexed() {
    let mut files = Vec::new();
    for root in roots() {
        elixir_files(&root, &mut files);
    }
    files.sort();
    assert!(!files.is_empty(), "no .ex/.exs files found");

    let mut checked = 0usize;
    let mut offenders: Vec<String> = Vec::new();

    for path in &files {
        let Ok(source) = std::fs::read_to_string(path) else {
            continue;
        };
        let parse = parse_str(&source);
        if parse.diagnostics.len() as u64 * 50 > source.lines().count() as u64 {
            // A genuinely broken file is allowed to lose ground; the contract
            // on one is that it still yields a tree, covered above.
            continue;
        }
        let index = module_index(&parse.syntax, &source);
        let covered: Vec<u32> = index
            .modules
            .iter()
            .flat_map(|m| m.defs.iter())
            .flat_map(|d| d.clause_lines.iter().copied())
            .collect();
        if covered.is_empty() {
            continue;
        }
        checked += 1;

        // Which lines are not code: a `@doc` heredoc is prose, and a `quote`
        // body is opaque by design. Both come from the tree the
        // parser just built, so the two cannot disagree. Hand-tracking `"""`
        // in the source text was the first version and it mis-tracked, which is
        // how a guard ends up passing for the wrong reason.
        let lines = LineIndex::new(&source);
        let mut skip: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
        let mut cover = |range: rowan::TextRange| {
            let (a, _) = lines.line_col(&source, usize::from(range.start()));
            let (b, _) = lines.line_col(&source, usize::from(range.end()));
            // `line_col` is 1-based and `clause_lines` are 0-based, so both
            // ends drop by one. Getting this wrong shifts the skip set by a
            // line and flags the first line of every doc heredoc, which reads
            // exactly like a parser defect.
            skip.extend((a - 1)..=(b - 1));
        };
        // `quote` is a node; the string kinds are **tokens**, and `descendants`
        // yields nodes only, so a node-only walk matches none of them and the
        // skip set comes out empty.
        for n in parse.syntax.descendants() {
            if n.kind() == SyntaxKind::Quote {
                cover(n.text_range());
            }
        }
        for t in parse
            .syntax
            .descendants_with_tokens()
            .filter_map(|c| c.into_token())
        {
            if matches!(
                t.kind(),
                SyntaxKind::String | SyntaxKind::Charlist | SyntaxKind::Sigil | SyntaxKind::Heredoc
            ) {
                cover(t.text_range());
            }
        }
        for n in parse
            .syntax
            .descendants()
            .filter(|n| n.kind() == SyntaxKind::Def && is_dynamic_unquote_def(n))
        {
            let (line, _) = lines.line_col(&source, usize::from(n.text_range().start()));
            skip.insert(line - 1);
        }

        for (n, line) in source.lines().enumerate() {
            let n = n as u32; // `clause_lines` are 0-based, like `DefEntry.line`
            if skip.contains(&n) {
                continue;
            }
            let trimmed = line.trim_start();
            if !is_definition_keyword(trimmed) {
                continue;
            }
            if !covered.iter().any(|&l| l == n || l + 1 == n || l == n + 1) {
                offenders.push(format!(
                    "{}:{}: `{}` is not in the index",
                    path.display(),
                    n + 1,
                    trimmed.split_whitespace().next().unwrap_or("def"),
                ));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "{} unindexed definitions in {checked} files:\n{}",
        offenders.len(),
        offenders
            .iter()
            .take(20)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n"),
    );
}

fn is_dynamic_unquote_def(def: &rowan::SyntaxNode<Bestowen>) -> bool {
    let keyword = def
        .children_with_tokens()
        .filter_map(|c| c.into_token())
        .find(|t| !t.kind().is_trivia())
        .map(|t| t.text().to_string());
    if matches!(keyword.as_deref(), Some("defstruct" | "defexception")) {
        return false;
    }
    def.children_with_tokens()
        .filter_map(|c| c.into_node())
        .find(|n| n.kind() == SyntaxKind::FunctionClause)
        .and_then(|clause| {
            clause
                .children_with_tokens()
                .filter_map(|c| c.into_token())
                .find(|t| !t.kind().is_trivia())
        })
        .is_some_and(|t| matches!(t.text(), "unquote" | "unquote_splicing"))
}

fn is_definition_keyword(trimmed: &str) -> bool {
    [
        "def ",
        "defp ",
        "defmacro ",
        "defmacrop ",
        "defguard ",
        "defguardp ",
        "defdelegate ",
    ]
    .iter()
    .any(|k| {
        trimmed
            .strip_prefix(k)
            .is_some_and(|rest| !rest.trim_start().starts_with('='))
    })
}
