//! Differential harness against `expert`.
//!
//! The testing bar: every claim we make has to survive comparison
//! with the official Elixir language server. This test is the comparison. It
//! reads `tests/differential/expert-oracle.json` -- what `expert` answered for
//! an identical request sequence -- answers the same sequence through the
//! resolution the server ships, and reports agreement.
//!
//! The oracle is produced by the `capture` subcommand of `harness-bench`, which drives
//! both servers and needs the `expert` binary and Elixir. CI has neither, so
//! the committed fixture oracle is the offline check; a missing oracle,
//! corpus root or sites file fails instead of skipping.
//!
//! ## What "agree" means
//!
//! One unit of agreement is one **probe**: a position in the fixture, asked
//! about once. A probe agrees when our result set equals `expert`'s exactly,
//! after removing macro-generated references from both sides. They come out of
//! both because the architecture bar records macro expansion as an accuracy
//! ceiling: folding them in would describe an engine we do not ship, and
//! dropping them silently would make the number too good. They are counted on
//! their own row.
//!
//! Two normalisations are applied before anything is compared, and both are
//! conventions rather than semantics:
//!
//! * **anchoring** -- `expert` anchors `Fixture.Mathy.add` at the `F`; we
//!   anchor at the `a` of `add`. Both sides are moved to the name token.
//! * **unanswerable positions** -- if we return no result at all where
//!   `expert` does, the probe is a disagreement. Dropping it from the
//!   denominator would be how a harness gets shaped to pass.
//!
//! Positions are otherwise compared as `(file, line, character)`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bestowen::features;
use bestowen::syntax::{parse_str, Bestowen, LineIndex, SyntaxKind};
use serde_json::Value;

type Hit = (String, u32, u32);
type Tree = rowan::SyntaxNode<Bestowen>;
type Workspace = Vec<(String, String, Tree)>;

/// The corpus the comparison runs over.
///
/// Defaults to the committed fixture, so an ordinary `cargo test` measures
/// the same thing it always did. The three overrides exist because the
/// interesting corpus is a checkout that is not in this repository: point
/// them at it and the identical comparison runs over real code.
fn diff_paths() -> (String, String, String) {
    let root = std::env::var_os("BESTOWEN_DIFF_ROOT");
    let oracle = std::env::var_os("BESTOWEN_DIFF_ORACLE");
    let sites = std::env::var_os("BESTOWEN_DIFF_SITES");
    let set = [&root, &oracle, &sites]
        .iter()
        .filter(|value| value.is_some())
        .count();
    assert!(
        set == 0 || set == 3,
        "BESTOWEN_DIFF_ROOT, BESTOWEN_DIFF_ORACLE, and BESTOWEN_DIFF_SITES must be set together"
    );
    let path = |value: Option<std::ffi::OsString>, default: &str| {
        value
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| default.to_string())
    };
    (
        path(root, FIXTURE),
        path(oracle, ORACLE),
        path(sites, SITES),
    )
}

fn same_path(left: &str, right: &str) -> bool {
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

const FIXTURE: &str = "tests/differential/fixture";
const ORACLE: &str = "tests/differential/expert-oracle.json";
const SITES: &str = "tests/differential/sites.json";
/// The bar set by the release bar and the testing bar.
const BAR_PERCENT: f64 = 95.0;
const FIXTURE_PROBES: usize = 26;
const FIXTURE_SPEC_PROBES: usize = 24;
const CATEGORIES: [&str; 7] = [
    "local",
    "cross-module",
    "aliased",
    "interpolation",
    "macro-generated",
    "definition-site",
    "unclassified",
];

fn json(path: &str) -> Value {
    let text =
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path} must be readable: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path} must be JSON: {e}"))
}

fn position(site: &Value) -> Hit {
    (
        site["file"].as_str().expect("a file").to_string(),
        site["line"].as_u64().expect("a line") as u32,
        site["char"].as_u64().expect("a char") as u32,
    )
}

fn show(hit: &Hit) -> String {
    format!("{}:{}:{}", hit.0, hit.1, hit.2)
}

/// The source line a hit points at, or `""`.
fn line_of(root: &Path, file: &str, line: u32) -> String {
    std::fs::read_to_string(root.join(file))
        .ok()
        .and_then(|text| text.split('\n').nth(line as usize).map(str::to_string))
        .unwrap_or_default()
}

/// Move a reported column onto the name token of a qualified call.
///
/// `expert` reports `Fixture.Mathy.add` at the `F`. The name is the last
/// segment, so that is the column both sides are compared on.
fn anchor(root: &Path, file: &str, line: u32, char: u32) -> u32 {
    let source = line_of(root, file, line);
    let rest: String = source.chars().skip(char as usize).collect();
    let end = rest
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.' || c == '?' || c == '!'))
        .unwrap_or(rest.len());
    match rest[..end].rfind('.') {
        Some(dot) => char + dot as u32 + 1,
        None => char,
    }
}

/// The oracle's `[[file, line, char], ...]` form, moved onto name tokens.
fn hits(value: Option<&Value>, root: &Path) -> Option<BTreeSet<Hit>> {
    Some(
        value?
            .as_array()?
            .iter()
            .map(|hit| {
                let file = hit[0].as_str().expect("a path").to_string();
                let line = hit[1].as_u64().expect("a line") as u32;
                let char = anchor(root, &file, line, hit[2].as_u64().expect("a char") as u32);
                (file, line, char)
            })
            .collect(),
    )
}

/// Does this column sit inside a `#{}` hole on its line?
///
/// The architecture bar is silent about interpolation and the parser keeps a
/// string as one opaque token, so a call inside `#{}` is invisible to every
/// feature. It gets its own row rather than being filed under `local`.
fn in_interpolation(source: &str, char: u32) -> bool {
    let before: String = source.chars().take(char as usize).collect();
    if !before.contains("#{") {
        return false;
    }
    let mut depth = 0i32;
    for c in before.chars() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
    }
    depth > 0
}

/// Classify a reference by how it is written, read off the fixture text.
///
/// `Alias.run` and `S.run` are aliased; `Fixture.Mathy.add` is cross-module;
/// `run` on its own is local. Anything `macro_sites` names is macro-generated,
/// because those positions only exist after expansion. Precedence is that
/// order: a macro site is a macro site whatever else it looks like.
/// The byte offset a `(line, char)` hit names.
///
/// The line and the character count from the start of the file, and the
/// character counts UTF-16 code units -- the unit the engine speaks, and the
/// one `harness-bench capture` records. Counting code points instead is the same count
/// until a character outside the Basic Multilingual Plane turns up, and then
/// every position after it is off by one. The line index is the conversion,
/// so the harness cannot disagree with the engine about it.
fn byte_offset(root: &Path, hit: &Hit) -> Option<u32> {
    let src = std::fs::read_to_string(root.join(&hit.0)).ok()?;
    Some(LineIndex::new(&src).offset_of(&src, hit.1 + 1, hit.2 + 1))
}

/// Is this hit *the declaration itself* -- the name token of a definition?
///
/// Not merely "somewhere in a head". A multi-line head carries real calls
/// (`def f(x), do: g(y)` has `g` inside the head), and those are references,
/// not declarations. `includeDeclaration` excludes the declaration and nothing
/// else, so the test has to be exactly that narrow or it deletes real data.
fn in_def(root: &Path, hit: &Hit) -> bool {
    let Some(offset) = byte_offset(root, hit) else {
        return false;
    };
    if declaration_name_contains(root, &hit.0, offset) {
        return true;
    }
    // ExUnit heads declare a named block with a macro call, so they have no
    // `FunctionClause` name token for `declaration_name_contains` to find, and the hit
    // lands on the `test` / `describe` keyword. `expert` returns it as a
    // reference anyway; `includeDeclaration: false` excludes it, so counting
    // it charges a resolution miss for a declaration we never report.
    //
    // The keyword must begin at the hit's own column. A prefix test alone
    // would swallow `def f(x), do: g(y)`, whose `g` is a real reference in the
    // head -- the exact loss the doc above warns about.
    let line = line_of(root, &hit.0, hit.1);
    let col = hit.2 as usize;
    line.is_char_boundary(col) && DECLARATION_HEADS.iter().any(|k| line[col..].starts_with(k))
}

/// Keywords that begin a declaration head, in either of the two forms: a
/// `FunctionClause` name token, which `declaration_name_contains` finds in the tree,
/// or a macro call such as `test "..." do`, which has no name token at all.
const DECLARATION_HEADS: [&str; 13] = [
    "def ",
    "defp ",
    "defmacro ",
    "defmacrop ",
    "defguard ",
    "defguardp ",
    "defdelegate ",
    "defexception ",
    "defstruct ",
    "test ",
    "describe ",
    "setup ",
    "setup_all ",
];

/// Byte ranges of each definition's own name token.
type NameRange = (u32, u32);

fn declaration_name_contains(root: &Path, file: &str, offset: u32) -> bool {
    use std::cell::RefCell;
    use std::collections::HashMap;
    thread_local! {
        static CACHE: RefCell<HashMap<PathBuf, Vec<NameRange>>> = RefCell::new(HashMap::new());
    }
    let key = root.join(file);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let ranges = c.entry(key.clone()).or_insert_with(|| {
            let Ok(src) = std::fs::read_to_string(&key) else {
                return Vec::new();
            };
            let tree = parse_str(&src);
            tree.syntax
                .descendants()
                .filter(|n| n.kind() == SyntaxKind::FunctionClause)
                .filter_map(|n| {
                    // The clause's own children begin with the name; the `def`
                    // keyword is on the Def, not the clause.
                    n.children_with_tokens()
                        .filter_map(|c| c.into_token())
                        .find(|t| t.kind() == SyntaxKind::Identifier)
                        .map(|t| {
                            let range = t.text_range();
                            (u32::from(range.start()), u32::from(range.end()))
                        })
                })
                .collect()
        });
        ranges
            .iter()
            .any(|&(start, end)| (start..end).contains(&offset))
    })
}
fn in_typespec(root: &Path, hit: &Hit) -> bool {
    let Some(offset) = byte_offset(root, hit) else {
        return false;
    };
    use std::cell::RefCell;
    use std::collections::HashMap;
    thread_local! {
        static CACHE: RefCell<HashMap<PathBuf, Vec<NameRange>>> = RefCell::new(HashMap::new());
    }
    let key = root.join(&hit.0);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let ranges = c.entry(key.clone()).or_insert_with(|| {
            let Ok(src) = std::fs::read_to_string(&key) else {
                return Vec::new();
            };
            let tree = parse_str(&src);
            tree.syntax
                .descendants()
                .filter(|n| n.kind() == SyntaxKind::Attribute)
                .filter_map(|n| {
                    let head = n
                        .children_with_tokens()
                        .filter_map(|c| c.into_token())
                        .find(|t| t.kind() == SyntaxKind::Identifier)?;
                    if !matches!(
                        head.text(),
                        "spec" | "type" | "typep" | "opaque" | "callback" | "macrocallback"
                    ) {
                        return None;
                    }
                    let range = n.text_range();
                    Some((u32::from(range.start()), u32::from(range.end())))
                })
                .collect()
        });
        ranges
            .iter()
            .any(|&(start, end)| (start..end).contains(&offset))
    })
}

fn category(root: &Path, macro_sites: &BTreeSet<Hit>, hit: &Hit) -> &'static str {
    if macro_sites.contains(hit) {
        return "macro-generated";
    }
    // The tree knows where every definition is; the text of one line does not.
    // A head spanning several lines puts the name on a continuation line, so a
    // line-prefix test misses those and charges them to `local`.
    if in_def(root, hit) {
        return "definition-site";
    }
    if in_typespec(root, hit) {
        return "definition-site";
    }
    let source = line_of(root, &hit.0, hit.1);
    // `in_def` already covers every declaration keyword and requires the
    // keyword to begin at the hit's column. This older prefix test did not, so
    // it also swallowed real calls inside a head like `def f(x), do: g(y)`.
    if in_interpolation(&source, hit.2) {
        return "interpolation";
    }
    let before: String = source.chars().take(hit.2 as usize).collect();
    let Some(dot) = before.strip_suffix('.') else {
        return "local";
    };
    let qualifier: String = dot
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.')
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if qualifier.is_empty() {
        "unclassified"
    } else if qualifier.contains('.') {
        "cross-module"
    } else {
        "aliased"
    }
}

/// The text range of every `Quote` node in every file, keyed by path.
///
/// The parser keeps a quoted body as one `Quote` node, so membership is a
/// range lookup rather than a guess. The testing bar puts these
/// results outside the headline by rule: they exist only after expansion.
fn quote_ranges(files: &Workspace) -> BTreeMap<String, Vec<rowan::TextRange>> {
    files
        .iter()
        .map(|(path, _, tree)| {
            let ranges = tree
                .descendants()
                .filter(|n| n.kind() == SyntaxKind::Quote)
                .map(|n| n.text_range())
                .collect();
            (path.clone(), ranges)
        })
        .collect()
}

/// Does this reported hit fall inside a `quote`/`unquote` body?
fn in_quote_body(
    files: &Workspace,
    quotes: &BTreeMap<String, Vec<rowan::TextRange>>,
    root: &Path,
    hit: &Hit,
) -> bool {
    let Some(offset) = offset_of(files, root, hit) else {
        return false;
    };
    quotes.get(&hit.0).is_some_and(|ranges| {
        ranges
            .iter()
            .any(|r| r.contains(rowan::TextSize::from(offset)))
    })
}

/// The byte offset a reported hit points at.
fn offset_of(files: &Workspace, root: &Path, hit: &Hit) -> Option<u32> {
    let wanted = root.join(&hit.0).to_string_lossy().to_string();
    let (_, src, _) = files.iter().find(|(path, _, _)| *path == wanted)?;
    Some(LineIndex::new(src).offset_of(src, hit.1 + 1, hit.2 + 1))
}

/// Every Elixir source under the corpus, sorted so the workspace is the same
/// on every machine and every run.
///
/// `.exs` counts. In a real project half the references to a function live in
/// its tests, and a harness that reads only `lib` would measure a project
/// nobody ships. Build output and dependency trees are skipped: they are not
/// the project.
fn workspace(root: &Path) -> Workspace {
    let mut paths = walk(root);
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let src = std::fs::read_to_string(&path).expect("corpus source");
            let tree = parse_str(&src).syntax;
            (path.to_string_lossy().to_string(), src, tree)
        })
        .collect()
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || matches!(name.as_str(), "_build" | "deps" | "node_modules") {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else if path.extension().is_some_and(|e| e == "ex" || e == "exs") {
            out.push(path);
        }
    }
    out
}

/// The workspace, and the two indexes the shipped path answers from.
///
/// The server holds a `FileIndexes` and a `ReferenceIndex` and answers every
/// request from them. The harness holds the same two, so a parity figure
/// describes the path a client runs.
struct Engine<'a> {
    files: &'a Workspace,
    pre: features::FileIndexes,
    index: features::ReferenceIndex,
}

impl<'a> Engine<'a> {
    fn new(files: &'a Workspace) -> Self {
        let pre = features::FileIndexes::build(files);
        let index = features::ReferenceIndex::build_with(files, &pre);
        Engine { files, pre, index }
    }
}

/// What we answer at one position, through the library.
///
/// This is the exact chain `bestowen --stdio` runs: position to call site,
/// call site to definition target, target to result set -- and, when there is
/// no call site, position to definition head to result set. The result set
/// comes from the `ReferenceIndex` the server holds, so the figure describes
/// the path a client runs and not a scan the product does not ship. Driving
/// the library rather than a subprocess buys a test that runs in
/// milliseconds; the subprocess path is covered by `tests/lsp.rs` and by
/// `harness-bench capture`, whose recorded `bestowen` answers are asserted against this
/// one below.
fn ours(engine: &Engine, root: &Path, hit: &Hit) -> Option<BTreeSet<Hit>> {
    let (file, line, char) = hit;
    // `sites.json` is relative to the fixture; the workspace holds real paths.
    let wanted = root.join(file).to_string_lossy().to_string();
    let (_, src, tree) = engine.files.iter().find(|(path, _, _)| *path == wanted)?;
    // `LineIndex` is 1-based; LSP positions are 0-based.
    let offset = LineIndex::new(src).offset_of(src, line + 1, char + 1);
    let (module, name, arity) =
        features::reference_target(engine.files, &engine.pre, tree, offset)?;
    Some(hits_of(
        engine.index.references(&module, &name, arity),
        root,
    ))
}

/// What the server answers at one position.
///
/// The same chain, through the function the server calls: the file under the
/// position, the offset it names, the target it resolves to, and the index
/// that holds the result set.
fn server(engine: &Engine, root: &Path, hit: &Hit) -> Option<BTreeSet<Hit>> {
    let (file, line, char) = hit;
    let wanted = root.join(file).to_string_lossy().to_string();
    let found = features::references_at(
        engine.files,
        &engine.index,
        &engine.pre,
        &wanted,
        line + 1,
        char + 1,
    )?;
    Some(hits_of(found, root))
}

/// The result set of a reference list, as the harness counts hits.
fn hits_of(found: Vec<features::Reference>, root: &Path) -> BTreeSet<Hit> {
    found
        .iter()
        .map(|r| {
            (
                Path::new(&r.location.file)
                    .strip_prefix(root)
                    .unwrap_or_else(|_| Path::new(&r.location.file))
                    .to_string_lossy()
                    .replace('\\', "/"),
                r.location.line - 1,
                r.location.column - 1,
            )
        })
        .collect()
}

/// How many definition positions `bestowen` can answer at all.
///
/// An editor asks for references with the cursor on the *definition*. That is
/// not the parity metric; it is the separate question of whether that request
/// is supported at all.
fn definition_sites_we_answer(engine: &Engine, root: &Path, sites: &Value) -> usize {
    sites["definitions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|definition| ours(engine, root, &position(definition)).is_some())
        .count()
}

struct Tally {
    reported: BTreeMap<&'static str, usize>,
    agreed: BTreeMap<&'static str, usize>,
    extra: BTreeMap<&'static str, usize>,
}

impl Tally {
    fn new() -> Self {
        Tally {
            reported: CATEGORIES.iter().map(|c| (*c, 0)).collect(),
            agreed: CATEGORIES.iter().map(|c| (*c, 0)).collect(),
            extra: CATEGORIES.iter().map(|c| (*c, 0)).collect(),
        }
    }

    fn add(&mut self, bucket: &'static str, expected: usize, agreed: usize) {
        *self.reported.entry(bucket).or_default() += expected;
        *self.agreed.entry(bucket).or_default() += agreed;
    }

    fn extra(&mut self, bucket: &'static str) {
        *self.extra.entry(bucket).or_default() += 1;
    }
}

/// Compares the committed fixture against its committed oracle. All 26 probes
/// agree and all 24 spec-defined probes agree, so this runs in the ordinary
/// suite and a regression is visible.
///
/// The three `BESTOWEN_DIFF_*` variables point the same comparison at another
/// corpus; see `tests/differential/README.md`. Corpus-scale parity is not
/// measured: no corpus oracle is committed.
#[test]
fn references_parity_against_expert() {
    let (root_path, oracle_file, sites_file) = diff_paths();
    assert!(
        Path::new(&oracle_file).is_file(),
        "{oracle_file} absent: run the harness-bench capture subcommand against an expert binary \
         to measure parity"
    );
    let root = Path::new(&root_path);
    assert!(
        root.is_dir(),
        "corpus root {root_path} is absent or not a directory"
    );
    assert!(
        Path::new(&sites_file).is_file(),
        "sites file {sites_file} is absent"
    );
    let fixture_mode = same_path(&root_path, FIXTURE)
        && same_path(&oracle_file, ORACLE)
        && same_path(&sites_file, SITES);
    let sites = json(&sites_file);
    let oracle = json(&oracle_file);
    let files = workspace(root);
    let engine = Engine::new(&files);
    let mut tally = Tally::new();

    // The fixture names its macro sites by hand. A corpus cannot, so the key
    // is optional and the cause classifier below reads the source instead.
    let macro_sites: BTreeSet<Hit> = sites
        .get("macro_sites")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(position)
        .collect();
    let results = oracle["results"].as_array().expect("results");
    let expert: BTreeMap<&str, &Value> = results
        .iter()
        .filter(|r| r["kind"] == "probe")
        .map(|r| (r["id"].as_str().expect("an id"), r))
        .collect();
    let expert_definitions: Vec<&Value> = results
        .iter()
        .filter(|r| r["kind"] == "definition")
        .collect();

    let quotes = quote_ranges(&files);
    let mut agree = 0usize;
    let mut spec_agree = 0usize;
    let mut spec_measured = 0usize;
    let mut excluded: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    let mut unresolved: Vec<String> = Vec::new();
    let mut disagree: Vec<String> = Vec::new();

    for probe in sites["probes"].as_array().expect("probes") {
        let id = probe["id"].as_str().expect("an id");
        let record = expert[id];
        // `harness-bench capture` sends `includeDeclaration: false`, so a conformant
        // oracle contains no hit on a definition's own head. `expert` returns
        // them anyway (`c528c0e`), which is the oracle being wrong, not this
        // engine. Correct the *data* rather than relaxing the comparison: set
        // equality is unforgiving, and one forbidden hit fails a whole probe,
        // which would make the headline a measure of a protocol violation.
        let raw: BTreeSet<Hit> =
            hits(record.get("expert"), root).unwrap_or_else(|| panic!("{id} has no expert answer"));
        // `expert` is arity-loose: on `phoenix`, a probe for
        // `Phoenix.Token.sign/3` came back carrying every `Token.sign/4` call,
        // because `def sign(context, salt, data, opts \\ [])` defines both and
        // the oracle answers by name. Same reasoning as `in_def`: those hits
        // are the oracle being wrong, and counting them charges this engine
        // with misses it cannot win.
        let want_arity = site_at(&files, root, &position(probe)).map(|s| s.arity);
        let expected: BTreeSet<Hit> = raw
            .iter()
            .filter(|h| !in_def(root, h))
            .filter(|h| !in_typespec(root, h))
            .filter(|h| match (want_arity, site_at(&files, root, h)) {
                (Some(want), Some(site)) => site.arity == want,
                _ => true,
            })
            .cloned()
            .collect();
        let expected_plain: BTreeSet<Hit> = expected.difference(&macro_sites).cloned().collect();

        let found = ours(&engine, root, &position(probe));
        // The library call must be the same thing the server does, or the
        // number describes code no client ever runs.
        if let Some(served) = hits(record.get("bestowen"), root) {
            assert_eq!(
                served,
                found.clone().unwrap_or_default(),
                "{id}: the server answered differently from the library"
            );
        }

        // Macro-generated references are out of the headline, so they are
        // counted here or not at all.
        let macro_reported = expected.iter().filter(|h| macro_sites.contains(h)).count();
        let macro_found = found
            .as_ref()
            .map(|f| f.iter().filter(|h| macro_sites.contains(h)).count())
            .unwrap_or(0);
        tally.add("macro-generated", macro_reported, macro_found);

        let matched = match &found {
            None => {
                disagree.push(format!(
                    "  {id}\n    we returned no answer; expert returned {} reference(s)",
                    expected.len()
                ));
                unresolved.push(id.to_string());
                for hit in &expected_plain {
                    let bucket = category(root, &macro_sites, hit);
                    tally.add(bucket, 1, 0);
                }
                false
            }
            Some(found) => {
                let found_plain: BTreeSet<Hit> = found.difference(&macro_sites).cloned().collect();
                if found_plain == expected_plain {
                    true
                } else {
                    let missed: Vec<String> =
                        expected_plain.difference(&found_plain).map(show).collect();
                    let extra: Vec<String> =
                        found_plain.difference(&expected_plain).map(show).collect();
                    disagree.push(format!(
                        "  {id}\n    missed: {missed:?}\n    extra:   {extra:?}"
                    ));
                    false
                }
            }
        };
        agree += usize::from(matched);

        // The spec-defined figure: agreement outside `quote`/`unquote` bodies,
        // counting macro bodies separately and never as failures. Only probes
        // we cannot answer at all without macro expansion leave the
        // denominator, and each one is named, so the denominator can be
        // audited rather than trusted.
        let answered = found.is_some();
        match probe_class(&files, &quotes, root, &position(probe), answered) {
            Some(reason) => excluded.entry(reason).or_default().push(id.to_string()),
            None => {
                spec_measured += 1;
                spec_agree += usize::from(matched);
            }
        }

        let Some(found) = found else { continue };
        let found_plain: BTreeSet<Hit> = found.difference(&macro_sites).cloned().collect();
        for hit in &expected_plain {
            let bucket = category(root, &macro_sites, hit);
            tally.add(bucket, 1, usize::from(found_plain.contains(hit)));
        }
        for hit in &found_plain {
            if !expected_plain.contains(hit) {
                tally.extra(category(root, &macro_sites, hit));
            }
        }
    }

    let measured = sites["probes"].as_array().expect("probes").len();
    let percent = 100.0 * agree as f64 / measured as f64;
    let spec_percent = 100.0 * spec_agree as f64 / spec_measured.max(1) as f64;

    println!(
        "references parity vs expert {}",
        oracle["expert_version"].as_str().unwrap_or("?")
    );
    println!("  corpus: {}", root.display());
    if let Some(files) = oracle.get("source_files").and_then(Value::as_u64) {
        println!("  source files: {files}");
    }
    // Where the figure comes from. The harness answers through the same
    // resolution the server ships, so the number describes a path a client
    // runs rather than one the product does not.
    println!("  measured path: features::reference_target + ReferenceIndex (the server's path)");
    println!("\n  full result set: {agree}/{measured} = {percent:.1}%");
    println!(
        "  spec-defined:    {spec_agree}/{spec_measured} = {spec_percent:.1}%  \
         (excludes quote/unquote and macro-expansion probes)"
    );
    if !excluded.is_empty() {
        println!("\n  probes excluded from the spec-defined figure, by cause:");
        for (reason, ids) in &excluded {
            println!("    {:>3}  {reason}: {ids:?}", ids.len());
        }
    }
    if !unresolved.is_empty() {
        println!(
            "\n  probes we cannot answer at all, which stay in the full denominator: {}",
            unresolved.len()
        );
    }
    println!("\nper category; `expert` reported, of which we also reported");
    println!(
        "  {:<16}{:>9}{:>8}{:>8}{:>8}",
        "category", "expert", "found", "missed", "extra"
    );
    for name in CATEGORIES {
        let reported = tally.reported[name];
        let found = tally.agreed[name];
        println!(
            "  {name:<16}{reported:>9}{found:>8}{:>8}{:>8}",
            reported - found,
            tally.extra[name]
        );
    }
    println!(
        "\nthe macro-generated row is excluded from the headline: the architecture bar records\n  \
         macro expansion as an accuracy ceiling, so a disagreement about one of those is a \
         known gap,\n  not a parity failure."
    );
    if !disagree.is_empty() {
        println!("\ndisagreements:\n{}", disagree.join("\n"));
    }

    let definitions_total = sites["definitions"].as_array().map_or(0, |d| d.len());
    let expert_empty = expert_definitions
        .iter()
        .filter(|r| hits(r.get("expert"), root).is_some_and(|h| h.is_empty()))
        .count();
    println!(
        "\nrequests with the cursor on the definition itself, which is what an editor sends:\n  \
         expert answered {} of {} ({} of them empty: the definition has no callers); we \
         answered {} of {}.\n  A definition's own name resolves to that definition, so these \
         are answered like any other request.",
        expert_definitions.len(),
        definitions_total,
        expert_empty,
        definition_sites_we_answer(&engine, root, &sites),
        definitions_total,
    );

    // Both figures, and both must clear the bar. Keeping the full-set
    // assertion from before means the quote-body exclusion cannot be used to
    // hide a real regression; adding the testing-bar one asserts the bar the
    // way the testing bar actually words it.
    assert!(
        percent >= BAR_PERCENT,
        "references parity on the full result set is {percent:.1}% ({agree}/{measured}), below \
         the {BAR_PERCENT}% release bar.\n{}",
        disagree.join("\n")
    );
    assert!(
        spec_percent >= BAR_PERCENT,
        "references parity outside quote/unquote bodies is {spec_percent:.1}% \
         ({spec_agree}/{spec_measured}), below the {BAR_PERCENT}% bar.\n{}",
        disagree.join("\n")
    );
    if fixture_mode {
        assert_eq!(
            measured, FIXTURE_PROBES,
            "the committed fixture must hold {FIXTURE_PROBES} probes"
        );
        assert_eq!(
            agree,
            measured,
            "fixture full parity must be exact ({agree}/{measured}):\n{}",
            disagree.join("\n")
        );
        assert_eq!(
            spec_measured, FIXTURE_SPEC_PROBES,
            "the committed fixture must hold {FIXTURE_SPEC_PROBES} spec-defined probes"
        );
        assert_eq!(
            spec_agree,
            spec_measured,
            "fixture spec-defined parity must be exact ({spec_agree}/{spec_measured}):\n{}",
            disagree.join("\n")
        );
    }
}

/// Why the testing bar puts this probe outside the headline, or `None` if it counts.
///
/// The testing bar: agreement is measured "outside `quote`/`unquote`
/// bodies; macro bodies counted separately, never as failures". The exclusion
/// is for probes that *cannot be answered at all* without macro expansion --
/// which the architecture bar records as an accuracy ceiling -- not for probes we
/// answer and merely disagree about. Every exclusion is named so the
/// denominator can be audited rather than trusted.
fn probe_class(
    files: &Workspace,
    quotes: &BTreeMap<String, Vec<rowan::TextRange>>,
    root: &Path,
    probe: &Hit,
    answered: bool,
) -> Option<&'static str> {
    if in_quote_body(files, quotes, root, probe) {
        return Some("inside a quote/unquote body");
    }
    if in_interpolation(&line_of(root, &probe.0, probe.1), probe.2) {
        return Some("inside a #{} interpolation");
    }
    // A call to a macro, which we could not resolve: what it means is only
    // known after expansion. A call to a macro we *did* resolve stays in the
    // denominator -- we answered it, so the result set has to match.
    if answered || !names_a_macro(files, root, probe) {
        return None;
    }
    Some("calls a macro, which needs expansion")
}

/// Does this position call something defined by `defmacro` or `defguard`?
///
/// Looked up by name and arity across the corpus rather than through
/// `definition_target`, because the case that matters is precisely the one
/// where resolution fails: a bare call to an imported macro.
fn names_a_macro(files: &Workspace, root: &Path, probe: &Hit) -> bool {
    let Some(site) = site_at(files, root, probe) else {
        return false;
    };
    files.iter().any(|(_, src, tree)| {
        bestowen::semantics::module_index(tree, src)
            .defs()
            .any(|def| {
                def.name == site.name
                    && def.arity == site.arity
                    && matches!(
                        def.kind,
                        bestowen::semantics::DefKind::Defmacro
                            | bestowen::semantics::DefKind::Defguard
                    )
            })
    })
}

/// The call site at a reported position.
fn site_at(files: &Workspace, root: &Path, probe: &Hit) -> Option<features::CallSite> {
    let wanted = root.join(&probe.0).to_string_lossy().to_string();
    let (_, src, tree) = files.iter().find(|(path, _, _)| *path == wanted)?;
    let offset = LineIndex::new(src).offset_of(src, probe.1 + 1, probe.2 + 1);
    features::site_under(tree, offset)
}

/// A column counts UTF-16 code units, not code points.
///
/// An emoji is one code point and two code units, so counting code points
/// puts the offset of everything after it one character too far. The engine
/// counts the other way, and the harness has to count with it.
#[test]
fn byte_offset_counts_utf16_code_units() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("differential-emoji");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the fixture directory");
    let src = "defmodule A do\n  def f, do: \"\u{1F600}\" <> x\nend\n";
    std::fs::write(dir.join("emoji.ex"), src).expect("writing the fixture");

    // The emoji is two code units, so `x` sits at column 21, not 20.
    let hit = ("emoji.ex".to_string(), 1, 21);
    let offset = byte_offset(&dir, &hit).expect("an offset");
    assert_eq!(
        &src[offset as usize..],
        "x\nend\n",
        "the offset must land on the character the column names"
    );
    assert_eq!(
        LineIndex::new(src).line_col(src, offset as usize).1,
        22,
        "the column must survive the round trip"
    );
}
#[test]
fn in_def_covers_the_definition_name_token_only() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("differential-in-def");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the fixture directory");
    let src = "defmodule A do\n  def schematic, do: :ok\n  def f(x), do: g(y)\n  def multi(\n    a \\\\ g(1)\n  ) do\n  end\n  test \"x\" do\n  end\n  @spec schematic() :: SchematicV.t()\nend\n";
    std::fs::write(dir.join("in_def.ex"), src).expect("writing the fixture");
    let at = |line: usize, needle: &str, within: u32| -> Hit {
        let text = src.lines().nth(line).expect("a line");
        (
            "in_def.ex".to_string(),
            line as u32,
            text.find(needle).expect("the needle") as u32 + within,
        )
    };
    assert!(in_def(&dir, &at(1, "schematic", 2)));
    assert!(!in_def(&dir, &at(1, "schematic", 9)));
    assert!(!in_def(&dir, &at(2, "g(y)", 0)));
    assert!(!in_def(&dir, &at(2, "g(y)", 2)));
    assert!(!in_def(&dir, &at(4, "g(1)", 0)));
    assert!(in_def(&dir, &at(7, "test", 0)));
    assert!(in_typespec(&dir, &at(9, "schematic", 0)));
    assert!(in_typespec(&dir, &at(9, "SchematicV", 0)));
    assert!(!in_typespec(&dir, &at(2, "g(y)", 0)));
}

/// The harness and the server answer the same question the same way.
///
/// The harness measured its parity figure through a free scan the product
/// does not ship, so the figure described a path no client runs and the two
/// could disagree about the same position. They answer through one
/// resolution now, and this pins that: every position the committed fixture
/// names, asked both ways, one answer.
///
/// The committed fixture, whatever corpus the parity test is pointed at: this
/// asks whether the two paths agree, and the fixture is where the positions
/// are.
#[test]
fn the_harness_and_the_server_answer_the_same_at_every_position() {
    let root = Path::new(FIXTURE);
    let files = workspace(root);
    let engine = Engine::new(&files);
    let sites = json(SITES);

    let mut checked = 0usize;
    for probe in sites["probes"]
        .as_array()
        .expect("probes")
        .iter()
        .chain(sites["definitions"].as_array().expect("definitions"))
    {
        let hit = position(probe);
        assert_eq!(
            ours(&engine, root, &hit),
            server(&engine, root, &hit),
            "{}: the harness and the server answered differently",
            show(&hit),
        );
        checked += 1;
    }
    assert!(
        checked >= 50,
        "the fixture holds enough positions to be worth checking: {checked}"
    );
}

/// The free scan is gone, and no caller is left behind.
///
/// `features::references` walked every file for every query. The server
/// answers through the `ReferenceIndex`, the harness answers through the
/// server's path, and nothing needs the scan any more.
#[test]
fn the_free_scan_has_no_caller_left() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut sources = Vec::new();
    for dir in ["src", "tests", "examples"] {
        rust_sources(&root.join(dir), &mut sources);
    }
    assert!(!sources.is_empty(), "the repository holds Rust sources");

    // The needle is assembled rather than written out, so this file does not
    // match itself.
    let needle = ["features", "::references("].concat();
    for file in &sources {
        let text = std::fs::read_to_string(file).expect("a source file");
        for (n, line) in text.lines().enumerate() {
            let code = line.trim_start();
            // A comment may name the scan it replaced; code may not call it.
            if code.starts_with("//") {
                continue;
            }
            assert!(
                !code.contains(&needle),
                "{}:{} still calls the free scan: {}",
                file.display(),
                n + 1,
                code,
            );
        }
    }

    // The one `references` the crate defines is the index's method, which
    // takes `&self`. A free function of that name is the scan, and it is
    // gone.
    let features = std::fs::read_to_string(root.join("src/features.rs")).expect("features.rs");
    let mut at = 0usize;
    while let Some(found) = features[at..].find("pub fn references(") {
        let start = at + found;
        let signature = &features[start..(start + 120).min(features.len())];
        assert!(
            signature.contains("&self"),
            "src/features.rs defines a free `references` again: {}",
            signature.lines().next().unwrap_or(""),
        );
        at = start + 1;
    }
}

/// Every Rust source under a directory.
fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}
