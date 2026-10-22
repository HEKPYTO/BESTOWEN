//! Pick `references` probe positions out of a corpus, reproducibly.
//!
//!     cargo run --release --example sites -- <root> --probes 60 --out sites.json
//!
//! The probe list must not be hand-picked: a hand-picked list measures the
//! picker. So this walks the trees Bestowen already builds and takes every
//! call site that resolves to a definition inside the corpus, sorted by
//! `(file, line, column)`, then samples every `step`-th one, where
//! `step = ceil(candidates / requested)`. Same corpus, same list, every run
//! on every machine.
//!
//! Calls that resolve to nothing in the corpus -- `Enum.map`, `Logger.info`,
//! anything from a dependency -- are counted and reported, not silently
//! dropped: they are probes we could not answer by construction, and the
//! number is printed so a reader can see how much of the corpus it covers.
//! `--unresolved N` adds a systematic sample of those as probes too, so the
//! cost of that filter is measurable rather than assumed.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use bestowen::features::{self, site_under};
use bestowen::semantics::module_index;
use bestowen::syntax::kind::Bestowen;
use bestowen::syntax::{parse_str, LineIndex, SyntaxKind};

type Tree = rowan::SyntaxNode<Bestowen>;
type Workspace = Vec<(String, String, Tree)>;

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if matches!(
            name.as_str(),
            // `.muse` holds agent worktrees: full copies of the same files, so
            // including them doubled the corpus and drew every probe from
            // duplicate trees rather than the real ones.
            ".git"
                | "deps"
                | "_build"
                | "node_modules"
                | ".expert"
                | ".elixir_ls"
                | ".muse"
                | "worktrees"
        ) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().is_some_and(|e| e == "ex" || e == "exs") {
            out.push(path);
        }
    }
}

/// The offset of every identifier token Bestowen reads as a call site.
///
/// `site_under` is the same entry point an editor's cursor goes through, so a
/// probe picked here is a position Bestowen answers by construction.
fn call_offsets(tree: &Tree, cap: usize) -> Vec<u32> {
    let mut out = Vec::new();
    for token in tree
        .descendants_with_tokens()
        .filter_map(|c| c.into_token())
    {
        // Stop early. Building the *complete* call-site set before sampling
        // made `--probes` irrelevant to cost: 210 probes over 327 files took
        // the same time as 120 over 1249, because the scan, not the sample,
        // was the work. A cap per file keeps the sample reproducible -- the
        // first N call sites in file order are a fixed set -- while making the
        // scan bounded. It does not sample call sites, so it introduces no
        // bias beyond "early in each file".
        if out.len() >= cap {
            break;
        }
        if token.kind() == SyntaxKind::Identifier {
            let offset = u32::from(token.text_range().start());
            if site_under(tree, offset).is_some() {
                out.push(offset);
            }
        }
    }
    out
}
#[derive(Clone)]
struct Probe {
    file: String,
    line: u32,
    char: u32,
    target: String,
    resolved: bool,
}

/// Whether the call at `offset` is written with a parenthesis after its name.
///
/// The harness accepts a call only when the parenthesis follows the name, so
/// a no-parenthesis call is not a probe at all.
///
/// The line and the column count characters, so the name starts one character
/// into the line it is on. A byte index into the line points into the middle
/// of a non-ASCII character, and the probe is dropped.
fn parenthesized(src: &str, lines: &LineIndex, offset: u32, name_len: usize) -> bool {
    let (line, col) = lines.line_col(src, offset as usize);
    let Some(text) = src.lines().nth(line as usize - 1) else {
        return false;
    };
    let Some(at) = text.char_indices().nth(col as usize - 1).map(|(at, _)| at) else {
        return false;
    };
    text[at..]
        .get(name_len..)
        .is_some_and(|t| t.trim_start().starts_with('('))
}

fn main() {
    let mut root = None;
    let mut out = String::new();
    let mut wanted = 60usize;
    let mut unresolved = 0usize;
    // Per-file cap on candidates. Bounds the scan without biasing it: the
    // first N call sites in file order are a fixed, reproducible set.
    let mut per_file = 20usize;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out = args.next().expect("--out needs a path"),
            "--probes" => {
                wanted = args
                    .next()
                    .expect("--probes needs a count")
                    .parse()
                    .unwrap()
            }
            "--unresolved" => {
                unresolved = args
                    .next()
                    .expect("--unresolved needs a count")
                    .parse()
                    .unwrap()
            }
            "--per-file" => {
                per_file = args
                    .next()
                    .expect("--per-file needs a count")
                    .parse()
                    .unwrap()
            }
            other => root = Some(PathBuf::from(other)),
        }
    }
    let root = root.expect("a corpus root");
    let root = root.canonicalize().expect("corpus root exists");

    let mut paths = Vec::new();
    walk(&root, &mut paths);
    paths.sort();
    eprintln!("corpus: {} file(s) under {}", paths.len(), root.display());

    let mut files: Workspace = Vec::new();
    for path in &paths {
        let Ok(src) = std::fs::read_to_string(path) else {
            continue;
        };
        let tree = parse_str(&src).syntax;
        files.push((
            path.strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            src,
            tree,
        ));
    }
    eprintln!("parsed: {} file(s)", files.len());

    // How many modules define each `name/arity`. Built from the same trees the
    // probes come from, so the filter is a property of the corpus.
    let mut defining_modules: HashMap<(String, u32), BTreeSet<String>> = HashMap::new();
    for (_, src, tree) in &files {
        for m in module_index(tree, src).modules.iter() {
            for d in &m.defs {
                defining_modules
                    .entry((d.name.clone(), d.arity))
                    .or_default()
                    .insert(m.name.clone());
            }
        }
    }
    let mut ambiguous_probes = 0usize;
    let mut macro_sites: Vec<serde_json::Value> = Vec::new();

    // One resolver for the whole corpus. `definition_target` rebuilds every
    // file's index per call, so calling it per candidate cost thousands of
    // index builds and never finished on a real corpus.
    let pre = features::FileIndexes::build(&files);
    let resolver = features::Resolver::with_indexes(&files, &pre);

    let mut probes = Vec::new();
    let mut macro_probes = 0usize;
    for (path, src, tree) in &files {
        if module_index(tree, src).modules.is_empty() {
            continue;
        }
        let lines = LineIndex::new(src);
        for offset in call_offsets(tree, per_file) {
            let Some(site) = site_under(tree, offset) else {
                continue;
            };
            // `capture.py`'s `check_position` only accepts a call whose
            // parenthesis follows the name, so a no-parenthesis call -- the
            // target of a `|>` pipe, or `f a, b` -- is rejected and the whole
            // capture aborts. Emit only what the harness will accept.
            let name_len = site
                .name
                .char_indices()
                .last()
                .map(|(i, c)| i + c.len_utf8())
                .unwrap_or(0);
            if !parenthesized(src, &lines, offset, name_len) {
                continue;
            }
            let target = resolver.target(tree, &site);
            // Ambiguity is **reported, not excluded**. The exclusion existed
            // because `expert` attributes a reference by name and arity across
            // *every* module -- on a corpus where `changeset/2` is defined in a
            // dozen modules it reported 154 hits for a target that has 2, so
            // those probes measured the oracle rather than the engine.
            //
            // `expert` is gone from this machine. The committed differential
            // oracle reads its own `tests/differential/sites.json` and is
            // untouched by this choice, and every consumer of a generated list
            // checks answers against the source text -- `recall_check` counts
            // qualified calls exactly and declines to count bare ones at all,
            // which is where a shared name would actually bite.
            //
            // Dropping the exclusion took the owner's corpus from 30 candidates
            // and 12 probes to 35 and 17. The count is still printed, so a
            // corpus where ambiguity dominates is visible rather than silent.
            if let Some((_, n, a)) = &target {
                if defining_modules
                    .get(&(n.clone(), *a))
                    .map_or(0, |m| m.len())
                    > 1
                {
                    ambiguous_probes += 1;
                }
            }
            // A macro call site yields no runtime reference: `expert` answers
            // `[]` for one, and `docs/spec/testing.md` counts macro results
            // separately, never as failures. Probing one measures expansion, so
            // they are excluded from the reference probe set entirely.
            if let Some((m, n, a)) = &target {
                if matches!(
                    resolver.def_kind(m, n, *a),
                    Some(bestowen::semantics::DefKind::Defmacro)
                        | Some(bestowen::semantics::DefKind::Defmacrop)
                        | Some(bestowen::semantics::DefKind::Defguard)
                        | Some(bestowen::semantics::DefKind::Defguardp)
                ) {
                    // Recorded, not just counted: the differential counts a
                    // macro call site's result separately and never as a
                    // failure, and it finds them by comparing against this
                    // list. A corpus run that omits it scores every macro hit
                    // as a missed reference.
                    let (ml, mc) = lines.line_col(src, offset as usize);
                    macro_sites.push(serde_json::json!({
                        "file": path,
                        "line": ml - 1,
                        "char": mc - 1,
                    }));
                    macro_probes += 1;
                    continue;
                }
            }
            let (line, char) = lines.line_col(src, offset as usize);
            let resolved = target.is_some();
            let label = target
                .map(|(m, n, a)| format!("{m}.{n}/{a}"))
                .unwrap_or_else(|| format!("{} (no target in corpus)", site.name));
            probes.push(Probe {
                file: path.clone(),
                line: line - 1,
                char: char - 1,
                target: label,
                resolved,
            });
        }
    }
    eprintln!(
        "candidates: {} call site(s), {macro_probes} excluded as macros, \
         {ambiguous_probes} have a name/arity shared across modules",
        probes.len()
    );

    let take = |set: Vec<Probe>, n: usize| -> Vec<Probe> {
        if set.is_empty() || n == 0 {
            return Vec::new();
        }
        let step = set.len().div_ceil(n);
        set.into_iter().step_by(step).take(n).collect()
    };
    let (yes, no): (Vec<_>, Vec<_>) = probes.iter().cloned().partition(|p| p.resolved);
    let mut chosen = take(yes, wanted);
    let extra = take(no, unresolved);
    let sampled_unresolved = extra.len();
    chosen.extend(extra);
    eprintln!(
        "sampled {} probe(s), {sampled_unresolved} of them with no target in the corpus; \
         {} of {} candidate call site(s) not sampled",
        chosen.len(),
        probes.len() - chosen.len(),
        probes.len()
    );

    // The root's name, never its path: this file is committed, and a machine
    // path in it is a leak that ages badly.
    let mut json = String::from("{\n  \"corpus\": ");
    json.push_str(&quote(
        root.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
    ));
    json.push_str(",\n  \"probes\": [\n");
    for (i, probe) in chosen.iter().enumerate() {
        if i > 0 {
            json.push_str(",\n");
        }
        json.push_str(&format!(
            "    {{\"id\": \"probe/{}\", \"file\": {}, \"line\": {}, \"char\": {}, \"target\": {}}}",
            i,
            quote(probe.file.clone()),
            probe.line,
            probe.char,
            quote(probe.target.clone())
        ));
    }
    json.push_str("\n  ],\n  \"macro_sites\": ");
    json.push_str(&serde_json::to_string(&macro_sites).expect("macro sites"));
    json.push_str("\n}\n");
    if out.is_empty() {
        print!("{json}");
    } else {
        std::fs::write(&out, json).expect("write sites");
    }
    eprintln!("wrote {out}");
}

fn quote(s: String) -> String {
    serde_json::to_string(&s).expect("a string")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A call whose line holds a non-ASCII character is still a probe.
    ///
    /// The column counts characters, so a byte index into the line points
    /// into the middle of a non-ASCII character and the probe is dropped.
    #[test]
    fn a_call_after_a_non_ascii_character_is_found() {
        let src = "defmodule A do\n  def f, do: \"héllo\" <> g(1)\nend\n";
        let lines = LineIndex::new(src);
        let offset = src.find("g(1)").expect("the call") as u32;
        assert!(parenthesized(src, &lines, offset, 1));
    }

    /// A call whose name is not followed by a parenthesis is not a probe.
    #[test]
    fn a_call_without_a_parenthesis_is_not_a_probe() {
        let src = "defmodule A do\n  def f, do: g 1\nend\n";
        let lines = LineIndex::new(src);
        let offset = src.find("g 1").expect("the call") as u32;
        assert!(!parenthesized(src, &lines, offset, 1));
    }
}
