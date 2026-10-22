//! `bestowen-cli`: the batch and debug entry point.
//!
//! Separate from the `bestowen` server binary on purpose. CI wants a one-shot
//! run that exits with a status; an editor wants a long-lived process. One
//! thin `main` each, sharing L1 to L4, costs nothing and saves both from
//! compromising.
//!
//! Roadmap 1.5: `parse <file> --json` prints a machine-readable tree.

use std::collections::HashMap;
use std::io::Write;
use std::process::ExitCode;

use bestowen::features::{call_sites, semantic_diagnostics, LocatedDiagnostic, Severity};
use bestowen::semantics::{file_facts, module_index, Workspace};
use bestowen::syntax::kind::Bestowen;
use bestowen::syntax::parse_str;
use bestowen::syntax::LineIndex;
use bestowen::syntax::SyntaxKind;
use serde_json::{json, Value};

const USAGE: &str = "\
bestowen-cli -- batch and debug entry points

USAGE:
    bestowen-cli parse <file> [--json] [--no-trivia]
    bestowen-cli index <dir> [--json]
    bestowen-cli check <dir> [--format sarif|json|text] [--fail-on <level>]
    bestowen-cli references <dir> <file>:<line>:<char> [--json]
    bestowen-cli sites <dir>
    bestowen-cli --help

COMMANDS:
    parse <file>    Parse one file and print its syntax tree.
    index <dir>     Walk a directory and print the module table.
    check <dir>     Report every finding across a project. SARIF by default,
                    for CI to ingest.
    references <dir> <file>:<line>:<char>
                    Every call site of one function. Positions are 0-based.
    sites <dir>       Every call site in the tree, one per line, as
                    `<file>\t<line>:<char>\t<name>/<arity>` with 0-based
                    positions. The qualifier precedes the name when there is
                    one: `Mod.fun/1`, or `fun/1` for a bare call.

OPTIONS:
    --json          Machine-readable output.
    --no-trivia     Omit whitespace and comment tokens from the tree.
    --format <fmt>  check only. One of sarif, json, text. Default sarif.
    --fail-on <lvl> check only. Exit 1 at or above this severity. One of
                    error, warning, note. Default error.

EXIT STATUS:
    0  nothing to report, or nothing at or above --fail-on
    1  findings at or above --fail-on, or a file that has diagnostics
    2  usage error, or a path could not be read
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("bestowen-cli: {message}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &[String]) -> Result<ExitCode, std::string::String> {
    let Some(command) = args.first() else {
        print!("{USAGE}");
        return Ok(ExitCode::from(2));
    };

    match command.as_str() {
        "--help" | "-h" | "help" => {
            print!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        "parse" => parse_command(&args[1..]),
        "index" => index_command(&args[1..]),
        "check" => check_command(&args[1..]),
        "references" => references_command(&args[1..]),
        "sites" => sites_command(&args[1..]),
        other => Err(format!("unknown command {other:?}\n\n{USAGE}")),
    }
}

/// Every call site in a tree, one per line: `<relative path>\t<line>:<char>\t<name>/<arity>`.
///
/// `line` and `char` are 0-based, the same convention `references` takes as
/// input, so a line printed here can be handed straight back. One process for a
/// whole tree: a checker that wants to know what the engine considers a call
/// site otherwise has to spawn a process per candidate position and re-walk the
/// corpus each time.
fn sites_command(args: &[String]) -> Result<ExitCode, std::string::String> {
    let root = args
        .first()
        .map(std::path::PathBuf::from)
        .ok_or_else(|| format!("sites needs a directory\n\n{USAGE}"))?;
    if !root.is_dir() {
        return Err(format!("{} is not a directory", root.display()));
    }

    let mut files = collect(&root).files;
    files.sort();

    for path in &files {
        let Ok(source) = std::fs::read_to_string(path) else {
            continue;
        };
        let parse = parse_str(&source);
        let lines = LineIndex::new(&source);
        let Ok(rel) = path.strip_prefix(&root) else {
            continue;
        };
        for site in call_sites(&parse.syntax, None, None) {
            let (line, col) = lines.line_col(&source, u32::from(site.range.start()) as usize);
            // The qualifier is what tells a bare call from a qualified one, and
            // a checker measuring bare calls needs to tell them apart without
            // re-reading the source.
            let called = match &site.qualifier {
                Some(q) => format!("{q}.{}", site.name),
                None => site.name.clone(),
            };
            println!(
                "{}\t{}:{}\t{}/{}",
                rel.display(),
                line.saturating_sub(1),
                col.saturating_sub(1),
                called,
                site.arity
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn parse_command(args: &[String]) -> Result<ExitCode, std::string::String> {
    let mut json_out = false;
    let mut trivia = true;
    let mut path: Option<&str> = None;

    for arg in args {
        match arg.as_str() {
            "--json" => json_out = true,
            "--no-trivia" => trivia = false,
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(ExitCode::SUCCESS);
            }
            other => path = Some(other),
        }
    }

    let Some(path) = path else {
        return Err("parse needs a file\n\n".to_string() + USAGE);
    };
    let source = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;

    let parse = parse_str(&source);

    if json_out {
        let root = rowan::SyntaxNode::<Bestowen>::new_root(parse.green.clone());
        let value = json!({
            "file": path,
            "bytes": source.len(),
            "diagnostics": parse.diagnostics.iter().map(|d| json!({
                "line": d.line,
                "column": d.column,
                "start": u32::from(d.range.start()),
                "end": u32::from(d.range.end()),
                "message": &d.message,
            })).collect::<Vec<_>>(),
            "root": node_to_json(&root, &source, trivia),
        });
        // A broken pipe is normal when piping into `head`.
        if writeln!(
            std::io::stdout().lock(),
            "{}",
            serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?
        )
        .is_err()
        {
            return Ok(ExitCode::SUCCESS);
        }
    } else {
        let root = rowan::SyntaxNode::<Bestowen>::new_root(parse.green.clone());
        print_node(&root, 0, trivia);
        for d in &parse.diagnostics {
            println!("{}:{}:{}: {}", path, d.line, d.column, d.message);
        }
    }

    Ok(if parse.diagnostics.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

/// Walk a directory and report what it declares.
///
/// Roadmap 2.9. This is the same walk the LSP server does at startup, so a
/// discrepancy between what it prints and what the server believes is a bug
/// in exactly one place rather than two.
/// `references` over one position, without the protocol.
///
/// The differential harness drives this through LSP. This exists so an answer can
/// be checked by hand -- or by a script that does not speak LSP -- against the
/// source it claims.
fn references_command(args: &[String]) -> Result<ExitCode, std::string::String> {
    let mut json_out = false;
    let mut root: Option<&str> = None;
    let mut at: Option<&str> = None;
    for arg in args {
        match arg.as_str() {
            "--json" => json_out = true,
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(ExitCode::SUCCESS);
            }
            other if root.is_none() => root = Some(other),
            other => at = Some(other),
        }
    }
    let (Some(root), Some(at)) = (root, at) else {
        return Err("references needs <dir> and <file>:<line>:<char>\n\n".to_string() + USAGE);
    };
    let root = std::path::PathBuf::from(root);
    if !root.is_dir() {
        return Err(format!("{} is not a directory", root.display()));
    }
    let mut parts = at.rsplitn(3, ':');
    let char: u32 = parts
        .next()
        .and_then(|c| c.parse().ok())
        .ok_or_else(|| format!("bad position {at:?}: expected file:line:char"))?;
    let line: u32 = parts
        .next()
        .and_then(|l| l.parse().ok())
        .ok_or_else(|| format!("bad position {at:?}: expected file:line:char"))?;
    let file = parts.next().unwrap_or_default();
    let rel = std::path::PathBuf::from(file);
    let abs = root.join(&rel);

    let mut files = collect(&root).files;
    files.sort();

    // `definition_target` and `references` both work from the trees; no
    // `Workspace` is needed for a single position.
    let mut trees = Vec::new();
    for path in &files {
        let Ok(source) = std::fs::read_to_string(path) else {
            continue;
        };
        let parse = parse_str(&source);
        trees.push((path.display().to_string(), source, parse.syntax));
    }

    let wanted = abs.display().to_string();
    let Some((_, src, tree)) = trees.iter().find(|(p, _, _)| *p == wanted) else {
        return Err(format!("{} is not in the corpus", abs.display()));
    };
    let offset = bestowen::syntax::LineIndex::new(src).offset_of(src, line + 1, char + 1);
    // The same path the server takes: indexes built once, then looked up. The
    // free `definition_target` and `references` rebuilt the module index, the
    // alias table and the import graph for every file on every call, which
    // measured at roughly 285 microseconds per file -- about 34 ms on a
    // 120-file project against the server's 0.81-1.85 ms, and growing with the
    // project while the indexed path does not.
    let pre = bestowen::features::FileIndexes::build(&trees);
    // A call site under the cursor is the call site; a definition's own name
    // is the fallback. `features::reference_target` is the one answer, so the
    // CLI and the server cannot disagree.
    let Some((module, name, arity)) =
        bestowen::features::reference_target(&trees, &pre, tree, offset)
    else {
        return Err(format!(
            "nothing resolves at {file}:{line}:{char}: no call site, and no definition head"
        ));
    };
    let index = bestowen::features::ReferenceIndex::build_with(&trees, &pre);
    let found = index.references(&module, &name, arity);

    if json_out {
        let items: Vec<serde_json::Value> = found
            .iter()
            .map(|r| {
                serde_json::json!({
                    "file": std::path::Path::new(&r.location.file)
                        .strip_prefix(&root)
                        .unwrap_or(std::path::Path::new(&r.location.file))
                        .display()
                        .to_string(),
                    "line": r.location.line - 1,
                    "char": r.location.column - 1,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&items).unwrap_or_default()
        );
    } else {
        for r in &found {
            println!(
                "{}:{}:{}",
                std::path::Path::new(&r.location.file)
                    .strip_prefix(&root)
                    .unwrap_or(std::path::Path::new(&r.location.file))
                    .display(),
                r.location.line - 1,
                r.location.column - 1
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn index_command(args: &[String]) -> Result<ExitCode, std::string::String> {
    let mut json_out = false;
    let mut root: Option<&str> = None;
    for arg in args {
        match arg.as_str() {
            "--json" => json_out = true,
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(ExitCode::SUCCESS);
            }
            other => root = Some(other),
        }
    }
    let Some(root) = root else {
        return Err("index needs a directory\n\n".to_string() + USAGE);
    };
    let root = std::path::PathBuf::from(root);
    if !root.is_dir() {
        return Err(format!("{} is not a directory", root.display()));
    }

    let collected = collect(&root);
    let mut files = collected.files;
    files.sort();

    let mut modules = Vec::new();
    let mut definitions = Vec::new();
    let mut defs = 0usize;
    let mut parse_errors: Vec<Value> = Vec::new();
    for path in &files {
        let Ok(source) = std::fs::read_to_string(path) else {
            continue;
        };
        let parse = parse_str(&source);
        let index = module_index(&parse.syntax, &source);
        // A file that does not parse is a finding here too. The count of these
        // was taken and thrown away, so the index said nothing about the files
        // it could not read -- and a file it could not read is a file whose
        // modules are missing from the table below.
        for d in bestowen::features::diagnostics(&source, &parse.diagnostics) {
            parse_errors.push(json!({
                "file": path.display().to_string(),
                "line": d.line,
                "column": d.column,
                "severity": level(d.severity),
                "message": d.message,
            }));
        }
        defs += index.defs().count();
        for module in &index.modules {
            // Every `name/arity` the index holds, so the set can be compared
            // against a compiler's own record rather than a count. A count
            // agrees by coincidence often enough to be worth not trusting.
            for d in &module.defs {
                definitions.push(json!({
                    "module": module.name,
                    "name": d.name,
                    "arity": d.arity,
                }));
            }
            modules.push(json!({
                "file": path.display().to_string(),
                "name": module.name,
                "line": module.line,
                "defs": module.defs.len(),
                "structs": module.structs,
            }));
        }
    }

    if json_out {
        // The links the walk refused, named. A run that read fewer files than
        // the tree holds must say which links it did not follow, or the count
        // is a count of what it happened to reach.
        let refused: Vec<Value> = collected
            .refused
            .iter()
            .map(|r| {
                json!({
                    "link": r.link.display().to_string(),
                    "reason": r.reason.to_string(),
                })
            })
            .collect();
        let value = json!({
            "root": root.display().to_string(),
            "files": files.len(),
            "modules": modules.len(),
            "defs": defs,
            "table": modules,
            "definitions": definitions,
            "parse_errors": parse_errors,
            "refused": refused,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?
        );
    } else {
        println!("{:<7} {:<44} {:>5} {:>6}", "FILE", "MODULE", "DEFS", "LINE");
        for m in &modules {
            let file = m["file"].as_str().unwrap_or_default();
            let short = file.rsplit('/').next().unwrap_or(file);
            println!(
                "{short:<7} {:<44} {:>5} {:>6}",
                m["name"].as_str().unwrap_or_default(),
                m["defs"].as_u64().unwrap_or_default(),
                m["line"].as_u64().unwrap_or_default()
            );
        }
        if !parse_errors.is_empty() {
            println!();
            for e in &parse_errors {
                println!(
                    "{}:{}:{}: {} {}",
                    e["file"].as_str().unwrap_or_default(),
                    e["line"].as_u64().unwrap_or_default(),
                    e["column"].as_u64().unwrap_or_default(),
                    e["severity"].as_str().unwrap_or_default(),
                    e["message"].as_str().unwrap_or_default()
                );
            }
        }
        println!(
            "\n{} files, {} modules, {defs} definitions",
            files.len(),
            modules.len()
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// Collect `.ex` and `.exs` files, and name the links the walk refused.
///
/// The walk is `bestowen::collector`, the same one the server walks with. Two
/// copies of it is how the two binaries came to disagree about which files a
/// project holds. The refusal goes to stderr because a link the walk did not
/// follow is something the caller asked about and did not get.
fn collect(root: &std::path::Path) -> bestowen::collector::Collector {
    let collected = bestowen::collector::collect(root);
    for refused in &collected.refused {
        eprintln!("bestowen-cli: refused to follow {refused}");
    }
    collected
}

fn node_to_json(node: &rowan::SyntaxNode<Bestowen>, src: &str, trivia: bool) -> Value {
    let range = node.text_range();
    let mut children = Vec::new();
    for child in node.children_with_tokens() {
        match child {
            rowan::NodeOrToken::Node(n) => children.push(node_to_json(&n, src, trivia)),
            rowan::NodeOrToken::Token(t) => {
                if !trivia && t.kind().is_trivia() {
                    continue;
                }
                children.push(token_to_json(&t, src));
            }
        }
    }
    json!({
        "kind": kind_name(node.kind()),
        "start": u32::from(range.start()),
        "end": u32::from(range.end()),
        "children": children,
    })
}

fn token_to_json(token: &rowan::SyntaxToken<Bestowen>, src: &str) -> Value {
    let range = token.text_range();
    let a = u32::from(range.start()) as usize;
    let b = u32::from(range.end()) as usize;
    json!({
        "kind": kind_name(token.kind()),
        "start": u32::from(range.start()),
        "end": u32::from(range.end()),
        // Tokens carry their text: they are the leaves, and without them the
        // tree cannot be reconstructed. Nodes do not, because that would
        // repeat every byte once per ancestor.
        "text": src.get(a..b).unwrap_or_default(),
    })
}

/// A readable name for a kind. Node and token kinds share a namespace, so the
/// JSON says which is which rather than leaving a consumer to guess.
fn kind_name(kind: SyntaxKind) -> String {
    let base = format!("{kind:?}");
    if kind.is_token() {
        format!("token:{base}")
    } else {
        format!("node:{base}")
    }
}

/// The name a severity is published under.
///
/// One spelling for every form: the SARIF level, the JSON severity and the
/// text prefix all say the same word for the same severity.
fn level(s: Severity) -> &'static str {
    match s {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Information => "note",
    }
}

/// The end column of a finding, in the unit its start column uses.
///
/// The start column counts characters, so the end column has to as well: the
/// byte length of a range is not the length of the text it names, and a range
/// holding a non-ASCII character is longer in bytes than in characters. The
/// end is read off the line index, like the start.
fn end_column(src: &str, d: &LocatedDiagnostic) -> u32 {
    let (_, column) = LineIndex::new(src).line_col(src, d.end as usize);
    // A range with no text of its own still has to end after it starts, or
    // the region is empty and a consumer drops it.
    column.max(d.column + 1)
}

fn print_node(node: &rowan::SyntaxNode<Bestowen>, depth: usize, trivia: bool) {
    println!("{}{}", "  ".repeat(depth), kind_name(node.kind()));
    for child in node.children_with_tokens() {
        match child {
            rowan::NodeOrToken::Node(n) => print_node(&n, depth + 1, trivia),
            rowan::NodeOrToken::Token(t) => {
                if !trivia && t.kind().is_trivia() {
                    continue;
                }
                println!(
                    "{}{} {:?}",
                    "  ".repeat(depth + 1),
                    kind_name(t.kind()),
                    t.text()
                );
            }
        }
    }
}

/// One finding, with the rule that names it.
///
/// `check` reports two kinds: what the semantic layer found, and the parse
/// errors the parser found. They are the same shape to a consumer, and they
/// are not the same rule.
struct Finding {
    path: String,
    diagnostic: LocatedDiagnostic,
    rule: &'static str,
}

/// `check`: every finding in a project, as SARIF by default.
///
/// The path travels with each finding so the log points at the file, which is
/// what makes it ingestible; a SARIF log whose results carry no
/// `artifactLocation` validates against the schema and is still useless.
fn check_command(args: &[String]) -> Result<ExitCode, std::string::String> {
    let mut format = "sarif".to_string();
    let mut fail_on = "error".to_string();
    let mut root: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--format" => {
                i += 1;
                format = args
                    .get(i)
                    .cloned()
                    .ok_or("--format needs a value\n\n".to_string() + USAGE)?;
            }
            "--fail-on" => {
                i += 1;
                fail_on = args
                    .get(i)
                    .cloned()
                    .ok_or("--fail-on needs a value\n\n".to_string() + USAGE)?;
            }
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(ExitCode::SUCCESS);
            }
            other => root = Some(other),
        }
        i += 1;
    }

    let Some(root) = root else {
        return Err("check needs a directory\n\n".to_string() + USAGE);
    };
    let threshold = match fail_on.as_str() {
        "error" => 0u8,
        "warning" => 1,
        "note" => 2,
        other => {
            return Err(format!(
                "unknown --fail-on {other:?}; use error, warning or note"
            ))
        }
    };
    let root_path = std::path::PathBuf::from(root);
    if !root_path.is_dir() {
        return Err(format!("{} is not a directory", root_path.display()));
    }

    let mut files = collect(&root_path).files;
    files.sort();

    let mut trees = Vec::new();
    let mut facts = Vec::new();
    let mut parse_findings: Vec<(String, LocatedDiagnostic)> = Vec::new();
    for path in &files {
        let Ok(source) = std::fs::read_to_string(path) else {
            continue;
        };
        let parse = parse_str(&source);
        // A file that does not parse is a finding. The count of these was
        // taken and thrown away, so the log carried nothing for the broken
        // file and only the exit code said that something was wrong.
        parse_findings.extend(
            bestowen::features::diagnostics(&source, &parse.diagnostics)
                .into_iter()
                .map(|d| (path.display().to_string(), d)),
        );
        facts.push((
            path.display().to_string(),
            file_facts(&parse.syntax, &source),
        ));
        trees.push((path.display().to_string(), source, parse.syntax));
    }
    let workspace = Workspace::from_files(&facts);
    let found = semantic_diagnostics(&workspace, &trees);
    // The source of every file that was read, by path. The end column of a
    // finding is read off its own file's line index, because the byte length
    // of a range is not the length of the text it names.
    let sources: HashMap<&str, &str> = trees
        .iter()
        .map(|(path, src, _)| (path.as_str(), src.as_str()))
        .collect();

    let rank = |s: Severity| match s {
        Severity::Error => 0u8,
        Severity::Warning => 1,
        Severity::Information => 2,
    };
    // Two checks exist today, so two rules. A rule is what a CI dashboard
    // groups by, and one bucket per message string would be useless.
    let rule = |m: &str| {
        if m.contains("defined more than once") {
            "duplicate-definition"
        } else if m.contains("is not defined") || m.contains("does not define") {
            "unknown-function"
        } else {
            "bestowen.finding"
        }
    };

    // Both kinds of finding, in one list, ordered the way a reader reads.
    let mut findings: Vec<Finding> = found
        .into_iter()
        .map(|(path, diagnostic)| Finding {
            path,
            rule: rule(&diagnostic.message),
            diagnostic,
        })
        .collect();
    findings.extend(
        parse_findings
            .into_iter()
            .map(|(path, diagnostic)| Finding {
                path,
                rule: "parse-error",
                diagnostic,
            }),
    );
    findings.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then(a.diagnostic.start.cmp(&b.diagnostic.start))
    });

    let failing = findings
        .iter()
        .any(|f| rank(f.diagnostic.severity) <= threshold);

    match format.as_str() {
        "sarif" => {
            let mut rules: Vec<&str> = findings.iter().map(|f| f.rule).collect();
            rules.sort_unstable();
            rules.dedup();
            let rules: Vec<Value> = rules
                .into_iter()
                .map(|id| json!({"id": id, "shortDescription": {"text": id}}))
                .collect();
            let results: Vec<Value> = findings
                .iter()
                .map(|f| {
                    let (path, d) = (&f.path, &f.diagnostic);
                    let src = sources
                        .get(path.as_str())
                        .expect("a finding names a file that was read");
                    json!({
                        "ruleId": f.rule,
                        "level": level(d.severity),
                        "message": {"text": d.message},
                        "locations": [{
                            "physicalLocation": {
                                // Repo-root-relative. GitHub code scanning drops
                                // an absolute URI, so a log full of
                                // `/Users/you/...` validates against the schema
                                // and still shows nothing in the PR. Resolution
                                // above keeps the absolute path, because that is
                                // what the semantic layer keys modules on.
                                "artifactLocation": {
                                    "uri": std::path::Path::new(path)
                                        .strip_prefix(&root_path)
                                        .unwrap_or(std::path::Path::new(path))
                                        .display()
                                        .to_string()
                                },
                                // `LineIndex::line_col` is already 1-based, and
                                // SARIF regions are 1-based. Adding one here
                                // again put every published finding on the line
                                // *below* the call it names -- an editor
                                // squiggle under `end`.
                                "region": {
                                    "startLine": d.line,
                                    "startColumn": d.column,
                                    "endLine": d.line,
                                    "endColumn": end_column(src, d),
                                }
                            }
                        }]
                    })
                })
                .collect();
            let log = json!({
                "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
                "version": "2.1.0",
                "runs": [{
                    "tool": {"driver": {
                        "name": "bestowen",
                        "informationUri": "https://github.com/HEKPYTO/BESTOWEN",
                        "rules": rules,
                    }},
                    "results": results,
                }]
            });
            writeln!(
                std::io::stdout().lock(),
                "{}",
                serde_json::to_string_pretty(&log).map_err(|e| e.to_string())?
            )
            .map_err(|e| e.to_string())?;
        }
        "json" => {
            let out: Vec<Value> = findings
                .iter()
                .map(|f| {
                    let d = &f.diagnostic;
                    json!({
                        "file": f.path,
                        // Already 1-based; see the SARIF region above.
                        "line": d.line,
                        "column": d.column,
                        "severity": level(d.severity),
                        "message": d.message,
                    })
                })
                .collect();
            writeln!(
                std::io::stdout().lock(),
                "{}",
                serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
            )
            .map_err(|e| e.to_string())?;
        }
        "text" => {
            let mut out = std::io::stdout().lock();
            for f in &findings {
                let d = &f.diagnostic;
                writeln!(
                    out,
                    "{}:{}:{}: {} {}",
                    f.path,
                    d.line,
                    d.column,
                    level(d.severity),
                    d.message
                )
                .map_err(|e| e.to_string())?;
            }
        }
        other => {
            return Err(format!(
                "unknown --format {other:?}; use sarif, json or text"
            ))
        }
    }

    Ok(if failing {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}
