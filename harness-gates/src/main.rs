mod gates;
mod gates2;
mod gates3;
mod lsp;
mod probe_scope;
mod probes;
mod text;

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn cli_bin() -> PathBuf {
    repo_root().join("target/release/bestowen-cli")
}

pub fn server_bin() -> PathBuf {
    repo_root().join("target/release/bestowen")
}

pub fn require_binary(path: &Path) -> bool {
    if path.exists() {
        return true;
    }
    eprintln!(
        "{} is missing; run `cargo build --release` first",
        path.display()
    );
    false
}

pub fn run_capture(
    prog: &Path,
    args: &[String],
    cwd: Option<&Path>,
    envs: &[(String, String)],
) -> Option<(i32, String, String)> {
    let mut cmd = Command::new(prog);
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().ok()?;
    Some((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

pub fn which(name: &str) -> bool {
    let path_var = std::env::var("PATH").unwrap_or_default();
    for dir in path_var.split(':') {
        if dir.is_empty() {
            continue;
        }
        let candidate = Path::new(dir).join(name);
        if candidate.is_file() {
            return true;
        }
    }
    false
}

pub fn resolve_path(p: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(p) {
        return canon;
    }
    if p.is_absolute() {
        return p.to_path_buf();
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(p))
        .unwrap_or_else(|_| p.to_path_buf())
}

pub fn read_lossy(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn make_tempdir(prefix: &str) -> PathBuf {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    let mut attempt: u32 = 0;
    loop {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let candidate = base.join(format!("{prefix}{pid}-{nanos}-{attempt}"));
        match std::fs::create_dir(&candidate) {
            Ok(()) => return candidate,
            Err(_) => {
                attempt += 1;
                if attempt > 200 {
                    return candidate;
                }
            }
        }
    }
}

const SKIP_DIRS: [&str; 3] = ["deps", "_build", "node_modules"];

pub fn collect_elixir_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect_walk(root, &mut out);
    out.sort();
    out
}

fn collect_walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if path.is_dir() && !path.is_symlink() {
            if name.starts_with('.') || SKIP_DIRS.iter().any(|s| *s == name) {
                continue;
            }
            collect_walk(&path, out);
        } else if path.is_file() && (name.ends_with(".ex") || name.ends_with(".exs")) {
            out.push(path);
        }
    }
}

pub fn corpus_label(root: &Path) -> String {
    let parts: Vec<String> = root
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if parts.len() >= 2 {
        format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1])
    } else if let Some(first) = parts.first() {
        first.clone()
    } else {
        String::new()
    }
}

pub fn rel_file(root: &Path, path: &str) -> String {
    let p = Path::new(path);
    if let Ok(rel) = p.strip_prefix(root) {
        return rel.to_string_lossy().into_owned();
    }
    if let Ok(canon_root) = std::fs::canonicalize(root) {
        if let Ok(rel) = p.strip_prefix(&canon_root) {
            return rel.to_string_lossy().into_owned();
        }
    }
    path.to_string()
}

pub fn load_exceptions() -> Vec<Value> {
    let path = repo_root().join("scripts/gate_exceptions.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    match data {
        Value::Object(mut map) => match map.remove("exceptions") {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        },
        Value::Array(items) => items,
        _ => Vec::new(),
    }
}

fn opt_i64(v: &Value) -> Option<i64> {
    v.as_i64()
}

fn opt_str(v: &Value) -> Option<String> {
    if v.is_null() {
        None
    } else {
        Some(v.as_str().unwrap_or_default().to_string())
    }
}

#[allow(clippy::too_many_arguments)]
pub fn exception_find<'a>(
    entries: &'a [Value],
    kind: &str,
    corpus: &str,
    file: &str,
    line: Option<i64>,
    column: Option<i64>,
    symbol: Option<&str>,
    arity: Option<i64>,
    message: Option<&str>,
) -> Option<&'a Value> {
    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        if obj.get("kind").and_then(|v| v.as_str()) != Some(kind) {
            continue;
        }
        if obj.get("corpus").and_then(|v| v.as_str()) != Some(corpus) {
            continue;
        }
        if obj.get("file").and_then(|v| v.as_str()) != Some(file) {
            continue;
        }
        let Some(entry_line) = obj.get("line") else {
            continue;
        };
        if opt_i64(entry_line) != line {
            continue;
        }
        if let Some(col) = obj.get("column") {
            if opt_i64(col) != column {
                continue;
            }
        }
        if let Some(sym) = obj.get("symbol") {
            if opt_str(sym).as_deref() != symbol {
                continue;
            }
        }
        if let Some(ar) = obj.get("arity") {
            if opt_i64(ar) != arity {
                continue;
            }
        }
        if let Some(msg) = obj.get("message") {
            if opt_str(msg).as_deref() != message {
                continue;
            }
        }
        return Some(entry);
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub fn exception_match<'a>(
    entries: &'a [Value],
    kind: &str,
    root: &Path,
    path: &Path,
    line1: usize,
    column: Option<i64>,
    symbol: Option<&str>,
    arity: Option<i64>,
    message: Option<&str>,
) -> Option<&'a Value> {
    let corpus = corpus_label(root);
    let file = rel_file(root, &path.to_string_lossy());
    exception_find(
        entries,
        kind,
        &corpus,
        &file,
        Some(line1 as i64),
        column,
        symbol,
        arity,
        message,
    )
}

pub fn category_of(entry: &Value) -> String {
    for key in ["category", "reason"] {
        if let Some(s) = entry.get(key).and_then(|v| v.as_str()) {
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    "classified".to_string()
}

pub fn rel_slash(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) => rel.to_string_lossy().into_owned(),
        Err(_) => path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned()),
    }
}

pub fn self_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("bestowen-gates"))
}

fn usage() -> i32 {
    eprintln!("usage: bestowen-gates subcommand [args]");
    2
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        std::process::exit(usage());
    }
    let rest: Vec<String> = args[1..].to_vec();
    let code = match args[0].as_str() {
        "bare_call_probe" => probes::bare_main(&rest),
        "qualified_call_probe" => probes::qualified_main(&rest),
        "recall_check" => gates::recall_main(&rest),
        "verify_references" => gates::verify_references_main(&rest),
        "verify_definition" => gates::verify_definition_main(&rest),
        "verify_hover" => gates::verify_hover_main(&rest),
        "verify_document_symbol" => gates2::verify_document_symbol_main(&rest),
        "zero_findings" => gates2::zero_findings_main(&rest),
        "broken_project_check" => gates2::broken_main(&rest),
        "unclosed_brackets" => gates2::unclosed_main(&rest),
        "compare_compiler" => gates3::compare_main(&rest),
        "check_readme_claims" => gates3::claims_main(&rest),
        "notice_check" => gates3::notice_main(&rest),
        _ => usage(),
    };
    std::process::exit(code);
}
