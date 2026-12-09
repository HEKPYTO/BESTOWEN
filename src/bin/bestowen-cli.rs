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
    bestowen-cli --version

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
        "--version" | "-V" => {
            println!("bestowen-cli {}", env!("CARGO_PKG_VERSION"));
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
        let Ok(source) = bestowen::collector::read_capped(path) else {
            continue;
        };
        let parse = parse_str(&source);
        let lines = LineIndex::new(&source);
        let Ok(rel) = path.strip_prefix(&root) else {
            continue;
        };
        for site in call_sites(&parse.syntax, None, None) {
            let (line, col) = lines.line_col(&source, u32::from(site.range.start()) as usize);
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
    let source = bestowen::collector::read_capped(std::path::Path::new(path))
        .map_err(|e| format!("{path}: {e}"))?;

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

    let mut trees = Vec::new();
    for path in &files {
        let Ok(source) = bestowen::collector::read_capped(path) else {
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
    let pre = bestowen::features::FileIndexes::build(&trees);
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
        let Ok(source) = bestowen::collector::read_capped(path) else {
            continue;
        };
        let parse = parse_str(&source);
        let index = module_index(&parse.syntax, &source);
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
        "text": src.get(a..b).unwrap_or_default(),
    })
}

fn kind_name(kind: SyntaxKind) -> String {
    let base = format!("{kind:?}");
    if kind.is_token() {
        format!("token:{base}")
    } else {
        format!("node:{base}")
    }
}

fn level(s: Severity) -> &'static str {
    match s {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Information => "note",
    }
}

fn end_column(src: &str, d: &LocatedDiagnostic) -> u32 {
    let (_, column) = LineIndex::new(src).line_col(src, d.end as usize);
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

struct Finding {
    path: String,
    diagnostic: LocatedDiagnostic,
    rule: &'static str,
}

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
        let Ok(source) = bestowen::collector::read_capped(path) else {
            continue;
        };
        let parse = parse_str(&source);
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
    let sources: HashMap<&str, &str> = trees
        .iter()
        .map(|(path, src, _)| (path.as_str(), src.as_str()))
        .collect();

    let rank = |s: Severity| match s {
        Severity::Error => 0u8,
        Severity::Warning => 1,
        Severity::Information => 2,
    };
    let rule = |m: &str| {
        if m.contains("defined more than once") {
            "duplicate-definition"
        } else if m.contains("is not defined") || m.contains("does not define") {
            "unknown-function"
        } else {
            "bestowen.finding"
        }
    };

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
                                "artifactLocation": {
                                    "uri": std::path::Path::new(path)
                                        .strip_prefix(&root_path)
                                        .unwrap_or(std::path::Path::new(path))
                                        .display()
                                        .to_string()
                                },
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
