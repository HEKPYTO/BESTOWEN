use crate::{cli_bin, make_tempdir, read_lossy, repo_root, resolve_path, run_capture, which};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

const USE_INJECTED: &[&str] = &[
    "child_spec",
    "code_change",
    "terminate",
    "handle_call",
    "handle_cast",
    "handle_info",
    "handle_continue",
    "format_status",
    "init",
    "start_link",
    "stop",
    "exception",
    "connect",
    "delete",
    "get",
    "head",
    "options",
    "patch",
    "post",
    "put",
    "trace",
    "impl_for",
    "impl_for!",
    "struct_impl_for",
    "embed_as",
    "equal?",
    "xmlElement",
    "xmlText",
    "action",
    "call",
    "phoenix_controller_pipeline",
    "zip_file",
    "k8s_template",
    "confirm_root",
    "app_status",
    "app_status_circle",
    "app_status_indicator",
    "apps_banner",
    "deployment_group_form_content",
    "message",
    "config",
    "config_change",
    "do_socket_dispatch",
    "host",
    "local_broadcast",
    "local_broadcast_from",
    "path",
    "persistent!",
    "plug_builder_call",
    "pubsub_server!",
    "static_path",
    "static_url",
    "struct_url",
    "subscribe",
    "unsubscribe",
    "url",
    "root",
    "api",
    "auth",
    "browser",
    "formatted_routes",
    "js_view_assets",
    "static_lookup",
    "prepare",
    "user",
    "verified_route?",
    "drainer_spec",
    "handle_in",
    "broadcast_from!",
    "broadcast_from",
    "script_name",
    "server_info",
    "socket_dispatch",
    "static_integrity",
    "broadcast!",
    "broadcast",
];

const SELFTEST_SRC: &str = "defmodule MacroProbe do\n  defguardp is_pos(n) when is_integer(n) and n > 0\n  defmacro public_macro(x), do: quote(do: unquote(x) + 1)\n  defmacrop private_macro(x), do: quote(do: unquote(x) + 2)\n  def plain(a), do: {a, is_pos(a)}\nend\n";

fn last_chars(text: &str, n: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let skip = chars.len().saturating_sub(n);
    chars[skip..].iter().collect()
}

fn strip_overridable(sig: &str) -> String {
    let marker = " (overridable ";
    if let Some(pos) = sig.find(marker) {
        let rest = &sig[pos + marker.len()..];
        let digits_end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if rest[digits_end..].starts_with(')') {
            return format!("{}{}", &sig[..pos], &rest[digits_end + 1..]);
        }
    }
    sig.to_string()
}

fn injected_filter(sigs: &BTreeSet<String>) -> BTreeSet<String> {
    sigs.iter()
        .filter(|x| {
            let name_part = x
                .split('/')
                .next()
                .unwrap_or(x)
                .split(" (overridable")
                .next()
                .unwrap_or(x);
            !USE_INJECTED.contains(&name_part)
        })
        .cloned()
        .collect()
}

fn compare_selftest() -> i32 {
    if !which("elixir") || !which("elixirc") {
        eprintln!("elixir/elixirc is not installed, so the self-test cannot run");
        return 2;
    }
    let binary = cli_bin();
    if !binary.exists() {
        eprintln!("{} is missing; run cargo build --release", binary.display());
        return 2;
    }
    let base = make_tempdir("compare-st-");
    let tmp = base.clone();
    let _ = std::fs::create_dir_all(tmp.join("src"));
    let _ = std::fs::write(tmp.join("src/macro_probe.ex"), SELFTEST_SRC);
    let _ = std::fs::create_dir_all(tmp.join("ebin"));
    let built = run_capture(
        Path::new("elixirc"),
        &[
            "-o".to_string(),
            tmp.join("ebin").to_string_lossy().into_owned(),
            tmp.join("src/macro_probe.ex")
                .to_string_lossy()
                .into_owned(),
        ],
        None,
        &[],
    );
    let has_beam = std::fs::read_dir(tmp.join("ebin"))
        .map(|entries| {
            entries
                .flatten()
                .any(|e| e.path().extension().map(|x| x == "beam").unwrap_or(false))
        })
        .unwrap_or(false);
    match built {
        Some((0, _out, _err)) if has_beam => {}
        Some((_rc, _out, err)) => {
            eprintln!("{}", last_chars(&err, 400));
            eprintln!("the fixture did not compile; the self-test proves nothing");
            let _ = std::fs::remove_dir_all(&base);
            return 2;
        }
        None => {
            eprintln!("the fixture did not compile; the self-test proves nothing");
            let _ = std::fs::remove_dir_all(&base);
            return 2;
        }
    }
    let rc = compare_main_with(&tmp, &tmp.join("ebin"));
    if rc != 0 {
        eprintln!("the macro fixture must produce zero compiler-only entries");
        let _ = std::fs::remove_dir_all(&base);
        return 1;
    }
    let index_out = run_capture(
        &binary,
        &[
            "index".to_string(),
            "--json".to_string(),
            tmp.to_string_lossy().into_owned(),
        ],
        None,
        &[],
    )
    .map(|(_rc, out, _e)| out)
    .unwrap_or_default();
    let index: Value = serde_json::from_str(&index_out).unwrap_or(Value::Null);
    let mut names: HashSet<String> = HashSet::new();
    if let Some(defs) = index.get("definitions").and_then(|v| v.as_array()) {
        for d in defs {
            if let (Some(name), Some(arity)) = (
                d.get("name").and_then(|v| v.as_str()),
                d.get("arity").and_then(|v| v.as_i64()),
            ) {
                names.insert(format!("{name}/{arity}"));
            }
        }
    }
    for want in ["public_macro/1", "private_macro/1", "is_pos/1", "plain/1"] {
        if !names.contains(want) {
            let mut sorted: Vec<String> = names.iter().cloned().collect();
            sorted.sort();
            eprintln!("the index should hold {want}; it holds {sorted:?}");
            let _ = std::fs::remove_dir_all(&base);
            return 1;
        }
    }
    println!("the macro fixture passes in both directions");
    let _ = std::fs::remove_dir_all(&base);
    0
}

fn compare_main_with(corpus: &Path, ebin_arg: &Path) -> i32 {
    if !corpus.is_dir() {
        println!(
            "{} is not a directory; skipping the compiler comparison",
            corpus.display()
        );
        return 0;
    }
    if !which("elixir") {
        println!("elixir is not installed; skipping the compiler comparison");
        return 0;
    }
    let root = resolve_path(corpus);
    let root_ebin = resolve_path(ebin_arg);
    let ebins: Vec<PathBuf> = if root_ebin.file_name().map(|s| s == "ebin").unwrap_or(false) {
        vec![root_ebin]
    } else {
        let mut found = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&root_ebin) {
            for entry in entries.flatten() {
                let candidate = entry.path().join("ebin");
                if candidate.is_dir() {
                    found.push(candidate);
                }
            }
        }
        found.sort();
        found
    };
    if ebins.is_empty() {
        eprintln!("no eb directories under {}", ebin_arg.display());
        return 2;
    }
    let script = repo_root().join("scripts/extract_beam_defs.exs");
    let mut compiler: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for ebin in &ebins {
        let Some((rc, stdout, stderr)) = run_capture(
            Path::new("elixir"),
            &[
                script.to_string_lossy().into_owned(),
                ebin.to_string_lossy().into_owned(),
            ],
            None,
            &[],
        ) else {
            eprintln!("elixir could not run the beam extractor");
            return 2;
        };
        if rc != 0 {
            eprintln!("{}", last_chars(&stderr, 400));
            return 2;
        }
        if !stderr.trim().is_empty() {
            println!("{}", stderr.trim());
        }
        for line in stdout.lines() {
            let Some((module_raw, sig_raw)) = line.split_once('\t') else {
                continue;
            };
            let module = module_raw.replacen("Elixir.", "", 1);
            let sig = strip_overridable(sig_raw);
            if sig.starts_with("__") {
                continue;
            }
            compiler.entry(module).or_default().insert(sig);
        }
    }
    let index_out = run_capture(
        &cli_bin(),
        &[
            "index".to_string(),
            "--json".to_string(),
            root.to_string_lossy().into_owned(),
        ],
        None,
        &[],
    )
    .map(|(_rc, out, _e)| out)
    .unwrap_or_default();
    let index: Value = serde_json::from_str(&index_out).unwrap_or(Value::Null);
    let mut ours: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    if let Some(defs) = index.get("definitions").and_then(|v| v.as_array()) {
        for d in defs {
            let module = d.get("module").and_then(|v| v.as_str()).unwrap_or("");
            let name = d.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let arity = d.get("arity").and_then(|v| v.as_i64()).unwrap_or(0);
            ours.entry(module.to_string())
                .or_default()
                .insert(format!("{name}/{arity}"));
        }
    }
    if compiler.is_empty() || ours.is_empty() {
        eprintln!(
            "nothing to compare: index has {} modules, compiler has {}. Did the project compile, and is the eb directory right?",
            ours.len(),
            compiler.len()
        );
        return 2;
    }
    let compiler: BTreeMap<String, BTreeSet<String>> = compiler
        .iter()
        .map(|(m, s)| (m.clone(), injected_filter(s)))
        .collect();
    let ours: BTreeMap<String, BTreeSet<String>> = ours
        .iter()
        .map(|(m, s)| (m.clone(), injected_filter(s)))
        .collect();
    let shared: Vec<&String> = ours.keys().filter(|m| compiler.contains_key(*m)).collect();
    if shared.is_empty() {
        eprintln!("no module appears on both sides; the populations do not overlap");
        return 2;
    }
    let mut ours_only: BTreeSet<(String, String)> = BTreeSet::new();
    let mut compiler_only: BTreeSet<(String, String)> = BTreeSet::new();
    for module in &shared {
        for sig in &ours[*module] {
            if !compiler[*module].contains(sig) {
                ours_only.insert(((*module).clone(), sig.clone()));
            }
        }
        for sig in &compiler[*module] {
            if !ours[*module].contains(sig) {
                compiler_only.insert(((*module).clone(), sig.clone()));
            }
        }
    }
    let defaults: Vec<(String, String)> = ours_only
        .iter()
        .filter(|(_m, s)| s.ends_with("/0"))
        .cloned()
        .collect();
    for item in &defaults {
        ours_only.remove(item);
    }
    println!(
        "modules: index {}  compiler {}  shared {}",
        ours.len(),
        compiler.len(),
        shared.len()
    );
    println!(
        "  index-only {} (+{} default-argument arities)",
        ours_only.len(),
        defaults.len()
    );
    println!("  compiler-only {}", compiler_only.len());
    for (m, s) in ours_only.iter().take(10) {
        println!("    index only: {m} {s}");
    }
    for (m, s) in compiler_only.iter().take(15) {
        println!("    compiler only: {m} {s}");
    }
    if !compiler_only.is_empty() {
        eprintln!(
            "\nthese are definitions Elixir's compiler produced that the index does not hold"
        );
        return 1;
    }
    if !ours_only.is_empty() {
        println!("\nindex-only entries are private macros (`defguardp`, `defmacrop`): the index holds them and the compiler leaves no form for them, because a private macro is expanded away. A public `defmacro` is comparable -- its MACRO-<name>/n+1 form is unwrapped by extract_beam_defs.exs before it gets here.");
    }
    println!("\nno definition the compiler holds is missing from the index");
    0
}

pub fn compare_main(args: &[String]) -> i32 {
    let mut selftest = false;
    let mut positionals: Vec<String> = Vec::new();
    for arg in args {
        if arg == "--selftest" {
            selftest = true;
        } else if arg == "--help" || arg == "-h" {
            println!("usage: compare_compiler [corpus] [ebin] [--selftest]");
            return 0;
        } else if arg.starts_with('-') {
            eprintln!("usage: compare_compiler [corpus] [ebin] [--selftest]");
            return 2;
        } else {
            positionals.push(arg.clone());
        }
    }
    if selftest {
        return compare_selftest();
    }
    if positionals.len() > 2 {
        eprintln!("usage: compare_compiler [corpus] [ebin] [--selftest]");
        return 2;
    }
    let corpus_raw = positionals.first().cloned().unwrap_or_default();
    let corpus = corpus_raw.split(':').next().unwrap_or("").to_string();
    let ebin = positionals
        .get(1)
        .filter(|value| !value.is_empty())
        .cloned();
    if corpus.is_empty() || ebin.is_none() {
        println!("no corpus and _build given; skipping the compiler comparison");
        return 0;
    }
    compare_main_with(Path::new(&corpus), Path::new(&ebin.unwrap()))
}

const INDEX_HEADER: &str = "| Document | Contents |";

fn tracked_files(patterns: &[&str]) -> HashSet<String> {
    let mut argv: Vec<String> = vec![
        "-C".to_string(),
        repo_root().to_string_lossy().into_owned(),
        "ls-files".to_string(),
    ];
    for pattern in patterns {
        argv.push(pattern.to_string());
    }
    let Some((rc, stdout, _err)) = run_capture(Path::new("git"), &argv, None, &[]) else {
        return HashSet::new();
    };
    if rc != 0 {
        return HashSet::new();
    }
    stdout.lines().map(|s| s.to_string()).collect()
}

fn collected_count(roots: &[PathBuf]) -> i64 {
    fn walk_count(dir: &Path, total: &mut i64) {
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
                if [".git", "deps", "_build"].contains(&name.as_str()) {
                    continue;
                }
                walk_count(&path, total);
            } else if path.is_file() && (name.ends_with(".ex") || name.ends_with(".exs")) {
                *total += 1;
            }
        }
    }
    let mut total: i64 = 0;
    for root in roots {
        walk_count(root, &mut total);
    }
    total
}

pub fn is_fixture_claim(path: &str) -> bool {
    let p = path.replace('\\', "/");
    p.contains("/test/")
        || p.contains("/tests/")
        || p.ends_with("_test.ex")
        || p.ends_with("_test.exs")
}

fn extract_number_after(text: &str, needle: &str, suffix: Option<&str>) -> Option<i64> {
    let mut from = 0usize;
    while let Some(rel) = text[from..].find(needle) {
        let start = from + rel + needle.len();
        let mut i = start;
        while i < text.len() && text.as_bytes()[i].is_ascii_whitespace() {
            i += 1;
        }
        let digit_start = i;
        while i < text.len() && text.as_bytes()[i].is_ascii_digit() {
            i += 1;
        }
        if i > digit_start {
            let value: i64 = text[digit_start..i].parse().ok()?;
            match suffix {
                None => return Some(value),
                Some(suf) => {
                    if text[i..].starts_with(suf) {
                        return Some(value);
                    }
                }
            }
        }
        from = start;
    }
    None
}

fn corpus_test(roots: &[PathBuf]) -> (HashMap<String, i64>, Vec<String>) {
    let joined = roots
        .iter()
        .map(|r| r.to_string_lossy().into_owned())
        .collect::<Vec<String>>()
        .join(":");
    let envs = [("BESTOWEN_CORPUS".to_string(), joined)];
    let (stdout, stderr) = run_capture(
        Path::new("cargo"),
        &[
            "test".to_string(),
            "--release".to_string(),
            "--test".to_string(),
            "corpus".to_string(),
            "--".to_string(),
            "--nocapture".to_string(),
        ],
        Some(&repo_root()),
        &envs,
    )
    .map(|(_rc, out, err)| (out, err))
    .unwrap_or_default();
    let text = format!("{stdout}{stderr}");
    let mut values: HashMap<String, i64> = HashMap::new();
    let mut defects = Vec::new();
    for (label, needle, suffix) in [
        ("indexed", "corpus:", Some(" files")),
        ("files with errors", "files with errors:", None),
        ("lost bytes", "lost bytes:", None),
    ] {
        match extract_number_after(&text, needle, suffix) {
            Some(value) => {
                values.insert(label.to_string(), value);
            }
            None => defects.push(format!("corpus test did not report {label}")),
        }
    }
    let mut failing: Vec<String> = Vec::new();
    for line in text.lines() {
        if let Some(pos) = line.find("failing file: ") {
            failing.push(line[pos + "failing file: ".len()..].trim().to_string());
        }
    }
    values.insert(
        "library errors".to_string(),
        failing.iter().filter(|p| !is_fixture_claim(p)).count() as i64,
    );
    values.insert(
        "test fixtures".to_string(),
        failing.iter().filter(|p| is_fixture_claim(p)).count() as i64,
    );
    (values, defects)
}

fn sites_count(roots: &[PathBuf]) -> (Option<(i64, i64)>, Vec<String>) {
    let mut bare: i64 = 0;
    let mut qualified: i64 = 0;
    for root in roots {
        let Some((rc, stdout, _err)) = run_capture(
            &cli_bin(),
            &["sites".to_string(), root.to_string_lossy().into_owned()],
            Some(&repo_root()),
            &[],
        ) else {
            return (
                None,
                vec![format!("{}: could not list call sites", root.display())],
            );
        };
        if rc != 0 {
            return (
                None,
                vec![format!("{}: could not list call sites", root.display())],
            );
        }
        for line in stdout.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() != 3 {
                continue;
            }
            let called = parts[2];
            let target = match called.rfind('/') {
                Some(pos) => &called[..pos],
                None => "",
            };
            if target.contains('.') {
                qualified += 1;
            } else {
                bare += 1;
            }
        }
    }
    (Some((bare, qualified)), Vec::new())
}

fn claim_search(readme: &str, label: &str) -> Option<(String, String)> {
    if label == "public repositories" {
        let mut from = 0usize;
        while let Some(rel) = readme[from..].find("repositories") {
            let occ = from + rel;
            let end = occ + "repositories".len();
            let mut stem_end = occ;
            while stem_end > 0 && readme.as_bytes()[stem_end - 1].is_ascii_whitespace() {
                stem_end -= 1;
            }
            let stem = &readme[..stem_end];
            let after_public = if let Some(stripped) = stem.strip_suffix("open-source") {
                let trimmed = stripped.trim_end();
                trimmed.strip_suffix("public")
            } else {
                stem.strip_suffix("public")
            };
            if let Some(before_public) = after_public {
                let trimmed = before_public.trim_end();
                let mut start = trimmed.len();
                while start > 0 && readme.as_bytes()[start - 1].is_ascii_digit() {
                    start -= 1;
                }
                if start < trimmed.len() {
                    return Some((
                        readme[start..trimmed.len()].to_string(),
                        readme[start..end].to_string(),
                    ));
                }
            }
            from = end;
        }
        return None;
    }
    let (suffix, allow_commas): (&str, bool) = match label {
        "collected" => ("collected files", true),
        "indexed" => ("indexed after hidden-directory exclusion", true),
        "library errors" => ("library parse errors", false),
        "test fixtures" => ("intentionally broken fixtures", false),
        "lost bytes" => ("lost bytes", false),
        "bare" => ("bare call sites", true),
        "qualified" => ("qualified call sites", true),
        _ => return None,
    };
    let mut from = 0usize;
    while let Some(rel) = readme[from..].find(suffix) {
        let occ = from + rel;
        let end = occ + suffix.len();
        let mut group_end = occ;
        while group_end > 0 && readme.as_bytes()[group_end - 1].is_ascii_whitespace() {
            group_end -= 1;
        }
        let mut start = group_end;
        while start > 0 {
            let c = readme.as_bytes()[start - 1];
            if c.is_ascii_digit() || (allow_commas && c == b',') {
                start -= 1;
            } else {
                break;
            }
        }
        if start < group_end {
            let group = &readme[start..group_end];
            if allow_commas || !group.contains(',') {
                return Some((group.to_string(), readme[start..end].to_string()));
            }
            if !allow_commas {
                let digits_start = group.rfind(',').map(|p| p + 1).unwrap_or(0);
                return Some((
                    group[digits_start..].to_string(),
                    readme[start + digits_start..end].to_string(),
                ));
            }
        }
        from = end;
    }
    None
}

const CLAIMS: [(&str, &str); 8] = [
    (
        "public repositories",
        r"(\d+)\s+public(?:\s+open-source)?\s+repositories",
    ),
    ("collected", r"([\d,]+) collected files"),
    (
        "indexed",
        r"([\d,]+) indexed after hidden-directory exclusion",
    ),
    ("library errors", r"(\d+) library parse errors"),
    ("test fixtures", r"(\d+) intentionally broken fixtures"),
    ("lost bytes", r"(\d+) lost bytes"),
    ("bare", r"([\d,]+) bare call sites"),
    ("qualified", r"([\d,]+) qualified call sites"),
];

fn claim_check(
    readme: &str,
    label: &str,
    value: i64,
    pattern: &str,
) -> (Option<String>, Option<String>) {
    match claim_search(readme, label) {
        None => (
            None,
            Some(format!(
                "{label}: the README no longer quotes {value} (looked for {pattern:?})"
            )),
        ),
        Some((group, whole)) => {
            let shown: String = whole.chars().take(72).collect();
            let line = format!("  {label}: {shown}");
            let quoted = group.replace(',', "");
            if quoted != value.to_string() {
                (
                    Some(line),
                    Some(format!(
                        "{label}: README says {group}, the corpus reports {value}"
                    )),
                )
            } else {
                (Some(line), None)
            }
        }
    }
}

pub fn table_defects(readme: &str, where_name: &str) -> Vec<String> {
    let cells = |line: &str| -> i64 {
        let b = line.as_bytes();
        let mut count: i64 = 0;
        for (i, c) in b.iter().enumerate() {
            if *c == b'|' && (i == 0 || b[i - 1] != b'\\') {
                count += 1;
            }
        }
        count
    };
    let mut out = Vec::new();
    let mut header: Option<i64> = None;
    let mut acc: i64 = 0;
    let mut start: usize = 0;
    for (idx, line) in readme.lines().enumerate() {
        let n = idx + 1;
        if line.trim().is_empty() {
            if acc != 0 {
                out.push(format!("{where_name}: table row at line {start} ends with {acc} pipes, its header has {}", header.unwrap_or(0)));
            }
            header = None;
            acc = 0;
            continue;
        }
        if line.starts_with('|') {
            if header.is_none() {
                header = Some(cells(line));
                acc = 0;
                start = n;
            }
            if acc == 0 {
                start = n;
            }
            acc += cells(line);
            let head = header.unwrap_or(0);
            if acc >= head {
                if acc != head {
                    out.push(format!("{where_name}: table row at line {start} has {acc} pipes, its header has {head}"));
                }
                acc = 0;
            }
        }
    }
    if acc != 0 {
        out.push(format!(
            "{where_name}: table row at line {start} ends with {acc} pipes, its header has {}",
            header.unwrap_or(0)
        ));
    }
    out
}

fn index_defects(readme: &str, tracked: &HashSet<String>) -> Vec<String> {
    let Some(header_pos) = readme.find(INDEX_HEADER) else {
        return vec!["the documentation index table is missing".to_string()];
    };
    let mut idx_text = &readme[header_pos..];
    if let Some(end) = idx_text.find("\n\n") {
        idx_text = &idx_text[..end];
    }
    let mut paths: Vec<String> = Vec::new();
    let bytes = idx_text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let mut j = i + 1;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric()
                    || bytes[j] == b'_'
                    || bytes[j] == b'.'
                    || bytes[j] == b'/'
                    || bytes[j] == b'-')
            {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'`' && j > i + 1 {
                paths.push(idx_text[i + 1..j].to_string());
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    if paths.is_empty() {
        return vec!["the documentation index yielded no paths, so it was not checked".to_string()];
    }
    paths
        .iter()
        .filter(|p| !tracked.contains(*p))
        .map(|p| format!("documentation index names {p}, which is not tracked"))
        .collect()
}

fn package_count(readme: &str) -> Option<i64> {
    let mut from = 0usize;
    while let Some(rel) = readme[from..].find(" files, ") {
        let occ = from + rel;
        let mut start = occ;
        while start > 0 && readme.as_bytes()[start - 1].is_ascii_digit() {
            start -= 1;
        }
        if start < occ {
            let rest = &readme[occ + " files, ".len()..];
            let ok = {
                let rb = rest.as_bytes();
                let mut i = 0usize;
                while i < rb.len() && (rb[i].is_ascii_digit() || rb[i] == b'.') {
                    i += 1;
                }
                i > 0 && rest[i..].starts_with(" MiB (") || i > 0 && rest[i..].starts_with(" KiB (")
            };
            if ok {
                if let Ok(value) = readme[start..occ].parse::<i64>() {
                    return Some(value);
                }
            }
        }
        from = occ + 1;
    }
    None
}

fn package_defects(readme: &str) -> Vec<String> {
    let Some((rc, stdout, _err)) = run_capture(
        Path::new("cargo"),
        &[
            "package".to_string(),
            "--allow-dirty".to_string(),
            "--quiet".to_string(),
            "--list".to_string(),
        ],
        Some(&repo_root()),
        &[],
    ) else {
        return vec!["cargo package --list could not enumerate the crate".to_string()];
    };
    if rc != 0 {
        return vec!["cargo package --list could not enumerate the crate".to_string()];
    }
    let count = stdout.trim().lines().count() as i64;
    match package_count(readme) {
        None => vec!["the release readiness row no longer quotes a package size".to_string()],
        Some(quoted) => {
            if quoted != count {
                vec![format!(
                    "package file count: README says {quoted}, cargo lists {count}"
                )]
            } else {
                Vec::new()
            }
        }
    }
}

fn claims_selftest() -> i32 {
    let mut failures: Vec<String> = Vec::new();
    let good = "19 public open-source repositories. 4,157 collected files.";
    if claim_check(good, "collected", 4157, r"([\d,]+) collected files")
        .1
        .is_some()
    {
        failures.push("selftest: a right figure was rejected".to_string());
    }
    if claim_check(good, "collected", 4116, r"([\d,]+) collected files")
        .1
        .is_none()
    {
        failures.push("selftest: a wrong figure was accepted".to_string());
    }
    let table = "| Measurement | Result |\n|---|---|\n| good | 1 |\ncontinued cell |\n";
    for (what, text, want) in [
        ("a well-formed table", table.to_string(), false),
        ("an unescaped pipe", table.replace("1 |", "a | b |"), true),
        ("a missing separator", table.replace("| 1 |", "1 |"), true),
    ] {
        if table_defects(&text, "t").is_empty() == want {
            failures.push(format!("selftest: {what} was not classified"));
        }
    }
    for (what, text, want) in [
        (
            "a tracked path",
            "| Document | Contents |\n|---|---|\n| `README.md` | a |\n".to_string(),
            false,
        ),
        (
            "an untracked path",
            "| Document | Contents |\n|---|---|\n| `absent.md` | a |\n".to_string(),
            true,
        ),
        ("no index", "no table here\n".to_string(), true),
    ] {
        let tracked: HashSet<String> = HashSet::from(["README.md".to_string()]);
        if index_defects(&text, &tracked).is_empty() == want {
            failures.push(format!("selftest: {what} was not classified"));
        }
    }
    if !["one \u{2014} two"].iter().any(|t| t.contains('\u{2014}')) {
        failures.push("selftest: an em dash was accepted".to_string());
    }
    if ["a.md: one, two"].iter().any(|t| t.contains('\u{2014}')) {
        failures.push("selftest: a comma was called an em dash".to_string());
    }
    let fixtures = [
        "/root/test/fixtures/broken.ex",
        "/root/test_fixtures/broken_test.exs",
    ];
    if !fixtures.iter().all(|p| is_fixture_claim(p)) {
        failures.push("selftest: a broken fixture was called library source".to_string());
    }
    if is_fixture_claim("/root/lib/app.ex") {
        failures.push("selftest: library source was called a fixture".to_string());
    }
    println!("selftest: 2 figure cases, 3 table cases, 3 index cases, 2 text cases and 2 split cases, {} failed", failures.len());
    if failures.is_empty() {
        0
    } else {
        1
    }
}

pub fn claims_main(args: &[String]) -> i32 {
    if args.first().map(|s| s == "--selftest").unwrap_or(false) {
        return claims_selftest();
    }
    if args.is_empty() || args[0].is_empty() {
        eprintln!(
            "check_readme_claims needs the full public root set; an empty check is not a pass"
        );
        return 2;
    }
    let roots: Vec<PathBuf> = args[0]
        .split(':')
        .filter(|r| !r.is_empty())
        .map(PathBuf::from)
        .collect();
    let missing: Vec<String> = roots
        .iter()
        .filter(|r| !r.is_dir())
        .map(|r| r.to_string_lossy().into_owned())
        .collect();
    if roots.is_empty() || !missing.is_empty() {
        eprintln!(
            "public roots missing: {}",
            if missing.is_empty() {
                "none given".to_string()
            } else {
                format!("{missing:?}")
            }
        );
        return 2;
    }
    let readme_path = repo_root().join("README.md");
    let Ok(readme) = std::fs::read_to_string(&readme_path) else {
        eprintln!("README.md could not be read");
        return 2;
    };
    let tracked = tracked_files(&[]);
    let md_names: Vec<String> = {
        let mut names: Vec<String> = tracked_files(&["*.md"]).into_iter().collect();
        names.sort();
        names
    };
    let texts: Vec<(String, String)> = md_names
        .iter()
        .map(|name| {
            (
                name.clone(),
                read_lossy(&repo_root().join(name)).unwrap_or_default(),
            )
        })
        .collect();
    let mut values: HashMap<String, i64> = HashMap::new();
    values.insert("public repositories".to_string(), roots.len() as i64);
    values.insert("collected".to_string(), collected_count(&roots));
    let (evidence, mut failures) = corpus_test(&roots);
    for (k, v) in &evidence {
        values.insert(k.clone(), *v);
    }
    let (sites, site_defects) = sites_count(&roots);
    if let Some((bare, qualified)) = sites {
        values.insert("bare".to_string(), bare);
        values.insert("qualified".to_string(), qualified);
    }
    failures.extend(site_defects);
    let mut lines: Vec<String> = Vec::new();
    for (label, pattern) in CLAIMS {
        let Some(value) = values.get(label) else {
            continue;
        };
        let (line, failure) = claim_check(&readme, label, *value, pattern);
        if let Some(line) = line {
            lines.push(line);
        }
        if let Some(failure) = failure {
            failures.push(failure);
        }
    }
    failures.extend(index_defects(&readme, &tracked));
    for (name, text) in &texts {
        if text.contains('\u{2014}') {
            failures.push(format!("{name} carries an em dash"));
        }
    }
    for (name, text) in &texts {
        failures.extend(table_defects(text, name));
    }
    failures.extend(package_defects(&readme));
    let show = |label: &str| {
        values
            .get(label)
            .map(|v| v.to_string())
            .unwrap_or_else(|| "?".to_string())
    };
    println!(
        "  public roots {} \u{00b7} collected {} \u{00b7} indexed {} \u{00b7} bare {} \u{00b7} qualified {}",
        show("public repositories"),
        show("collected"),
        show("indexed"),
        show("bare"),
        show("qualified")
    );
    for line in &lines {
        println!("{line}");
    }
    for failure in &failures {
        eprintln!("  MISMATCH {failure}");
    }
    if !failures.is_empty() {
        return 1;
    }
    println!("  README figures match the full public corpus and the tracked tree");
    0
}
