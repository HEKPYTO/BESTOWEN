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
        if name.starts_with('.') || matches!(name.as_str(), "deps" | "_build" | "node_modules") {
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

fn call_offsets(tree: &Tree, cap: usize) -> Vec<u32> {
    let mut out = Vec::new();
    for token in tree
        .descendants_with_tokens()
        .filter_map(|c| c.into_token())
    {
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

fn definition_min_arities(files: &Workspace) -> HashMap<(String, String, u32), u32> {
    let mut groups = HashMap::new();
    for (fi, (_, src, tree)) in files.iter().enumerate() {
        for m in module_index(tree, src).modules.iter() {
            for d in &m.defs {
                let key = (
                    fi,
                    m.name.clone(),
                    d.name.clone(),
                    u32::from(d.range.start()),
                    u32::from(d.range.end()),
                );
                let entry = groups.entry(key).or_insert((d.arity, d.arity));
                entry.0 = entry.0.min(d.arity);
                entry.1 = entry.1.max(d.arity);
            }
        }
    }
    let mut out: HashMap<(String, String, u32), u32> = HashMap::new();
    for ((_, module, name, _, _), (min, max)) in groups {
        let entry = out.entry((module, name, max)).or_insert(min);
        *entry = (*entry).min(min);
    }
    out
}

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
    let def_mins = definition_min_arities(&files);
    let mut ambiguous_probes = 0usize;
    let mut macro_sites: Vec<serde_json::Value> = Vec::new();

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
            if let Some((_, n, a)) = &target {
                if defining_modules
                    .get(&(n.clone(), *a))
                    .map_or(0, |m| m.len())
                    > 1
                {
                    ambiguous_probes += 1;
                }
            }
            if let Some((m, n, a)) = &target {
                if matches!(
                    resolver.def_kind(m, n, *a),
                    Some(bestowen::semantics::DefKind::Defmacro)
                        | Some(bestowen::semantics::DefKind::Defmacrop)
                        | Some(bestowen::semantics::DefKind::Defguard)
                        | Some(bestowen::semantics::DefKind::Defguardp)
                ) {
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
            let label = if let Some((m, n, a)) = &target {
                let min = def_mins
                    .get(&(m.clone(), n.clone(), *a))
                    .copied()
                    .unwrap_or(*a);
                if min < *a {
                    format!("{m}.{n}/{min}..{a}")
                } else {
                    format!("{m}.{n}/{a}")
                }
            } else {
                format!("{} (no target in corpus)", site.name)
            };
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

    #[test]
    fn a_call_after_a_non_ascii_character_is_found() {
        let src = "defmodule A do\n  def f, do: \"héllo\" <> g(1)\nend\n";
        let lines = LineIndex::new(src);
        let offset = src.find("g(1)").expect("the call") as u32;
        assert!(parenthesized(src, &lines, offset, 1));
    }

    #[test]
    fn a_call_without_a_parenthesis_is_not_a_probe() {
        let src = "defmodule A do\n  def f, do: g 1\nend\n";
        let lines = LineIndex::new(src);
        let offset = src.find("g 1").expect("the call") as u32;
        assert!(!parenthesized(src, &lines, offset, 1));
    }

    #[test]
    fn a_default_definition_records_its_lowest_arity() {
        let src = "defmodule A do\n  def f(a, b \\\\ 1), do: a\nend\n";
        let files = vec![("a.ex".to_string(), src.to_string(), parse_str(src).syntax)];
        let arities = definition_min_arities(&files);
        assert_eq!(
            arities.get(&("A".to_string(), "f".to_string(), 2)),
            Some(&1),
            "f/1 and f/2 are one definition with a default"
        );
    }
    #[test]
    fn separate_defs_do_not_widen_each_other() {
        let src = "defmodule A do\n  def f(a), do: a\n  def f(a, b, c), do: a\nend\n";
        let files = vec![("a.ex".to_string(), src.to_string(), parse_str(src).syntax)];
        let arities = definition_min_arities(&files);
        assert_eq!(
            arities.get(&("A".to_string(), "f".to_string(), 3)),
            Some(&3),
            "f/3 is its own definition, so f/2 stays illegal"
        );
        assert_eq!(
            arities.get(&("A".to_string(), "f".to_string(), 1)),
            Some(&1)
        );
    }
}
