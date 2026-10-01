//! `bestowen-cli`: the batch and debug entry point.
//!
//! Separate from the `bestowen` server binary on purpose. CI wants a one-shot
//! run that exits with a status; an editor wants a long-lived process. One
//! thin `main` each, sharing L1 to L4, costs nothing and saves both from
//! compromising.
//!
//! Roadmap 1.5: `parse <file> --json` prints a machine-readable tree.

use std::io::Write;
use std::process::ExitCode;

use bestowen::syntax::kind::Bestowen;
use bestowen::syntax::parse_str;
use bestowen::syntax::SyntaxKind;
use serde_json::{json, Value};

const USAGE: &str = "\
bestowen-cli -- batch and debug entry points

USAGE:
    bestowen-cli parse <file> [--json] [--no-trivia]
    bestowen-cli --help

COMMANDS:
    parse <file>    Parse one file and print its syntax tree.

OPTIONS:
    --json          Machine-readable output.
    --no-trivia     Omit whitespace and comment tokens from the tree.

EXIT STATUS:
    0  parsed with no diagnostics
    1  parsed, but the file has diagnostics
    2  usage error, or the file could not be read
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
        other => Err(format!("unknown command {other:?}\n\n{USAGE}")),
    }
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
