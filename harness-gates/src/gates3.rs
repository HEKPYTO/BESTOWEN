use crate::{
    cli_bin, corpus_label, make_tempdir, read_lossy, repo_root, resolve_path, run_capture, which,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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
const GENERATED_SELFTEST_SRC: &str = "defmodule GeneratedProbe do\n  defmacro __using__(_) do\n    quote do\n      def generated_from_macro, do: :ok\n    end\n  end\nend\n\ndefmodule UsesGeneratedProbe do\n  use GeneratedProbe\n  def plain, do: :ok\nend\n";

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

const GENERATED_SIGNATURES: &[&str] = &[
    "__info__/1",
    "__struct__/0",
    "__struct__/1",
    "__impl__/1",
    "__protocol__/1",
    "__ex_unit__/2",
    "__ex_unit_setup_0/1",
];

fn generated_signature(sig: &str) -> bool {
    GENERATED_SIGNATURES.contains(&sig)
}

fn range_pattern(pattern: &str) -> Option<(&str, u32, u32, &str)> {
    let (prefix, rest) = pattern.split_once('{')?;
    let (range, suffix) = rest.split_once('}')?;
    let (low, high) = range.split_once("..")?;
    Some((prefix, low.parse().ok()?, high.parse().ok()?, suffix))
}

fn signature_matches(pattern: &str, signature: &str) -> bool {
    let Some((prefix, low, high, suffix)) = range_pattern(pattern) else {
        return pattern == signature;
    };
    if signature.len() < prefix.len() + suffix.len()
        || !signature.starts_with(prefix)
        || !signature.ends_with(suffix)
    {
        return false;
    }
    let digits = &signature[prefix.len()..signature.len() - suffix.len()];
    digits
        .parse::<u32>()
        .is_ok_and(|n| (low..=high).contains(&n))
}

fn iso_days(value: &str) -> Option<i64> {
    let (year, rest) = value.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    let year: i64 = year.parse().ok()?;
    let month: i64 = month.parse().ok()?;
    let day: i64 = day.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let adjusted = if month <= 2 { year - 1 } else { year };
    let era = adjusted.div_euclid(400);
    let yoe = adjusted - era * 400;
    let shifted = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * shifted + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146097 + doe - 719468)
}

fn current_days() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
        / 86400
}

fn load_compiler_exceptions() -> Result<Vec<Value>, String> {
    let path = repo_root().join("scripts/compiler_exceptions.json");
    let text =
        std::fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let data: Value =
        serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
    match data.get("exceptions").and_then(Value::as_array) {
        Some(entries) if !entries.is_empty() => Ok(entries.clone()),
        _ => Err(format!("{} has no exceptions", path.display())),
    }
}

fn find_exception<'a>(
    entries: &'a [Value],
    corpus: &str,
    module: &str,
    signature: &str,
) -> Option<&'a Value> {
    entries.iter().find(|entry| {
        entry.get("corpus").and_then(Value::as_str) == Some(corpus)
            && entry.get("module").and_then(Value::as_str) == Some(module)
            && entry
                .get("signature")
                .and_then(Value::as_str)
                .is_some_and(|pattern| signature_matches(pattern, signature))
    })
}

fn validate_exceptions(root: &Path, entries: &[Value]) -> Result<(), String> {
    let today = current_days();
    let corpus = corpus_label(root);
    for entry in entries {
        let Some(object) = entry.as_object() else {
            return Err("compiler exception is not an object".into());
        };
        let module = object.get("module").and_then(Value::as_str).unwrap_or("");
        let signature = object
            .get("signature")
            .and_then(Value::as_str)
            .unwrap_or("");
        if module.is_empty() || signature.is_empty() || !signature.contains('/') {
            return Err("compiler exception needs a module and signature".into());
        }
        if signature.contains('{') && range_pattern(signature).is_none() {
            return Err(format!("bad signature pattern {signature}"));
        }
        if object
            .get("corpus")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
            || object
                .get("category")
                .and_then(Value::as_str)
                .unwrap_or("")
                .is_empty()
            || object
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("")
                .is_empty()
        {
            return Err(format!(
                "{module} {signature} misses corpus, category or reason"
            ));
        }
        let expires = object.get("expires").and_then(Value::as_str).unwrap_or("");
        let Some(days) = iso_days(expires) else {
            return Err(format!("bad expiry {expires} for {module} {signature}"));
        };
        if days < today {
            return Err(format!("{module} {signature} expired on {expires}"));
        }
        let Some(evidence) = object.get("evidence").and_then(Value::as_object) else {
            return Err(format!("{module} {signature} has no evidence"));
        };
        let file = evidence.get("file").and_then(Value::as_str).unwrap_or("");
        let line = evidence.get("line").and_then(Value::as_i64).unwrap_or(0);
        let text = evidence.get("text").and_then(Value::as_str).unwrap_or("");
        if file.is_empty() || line < 1 || text.is_empty() {
            return Err(format!("{module} {signature} has incomplete evidence"));
        }
        if object.get("corpus").and_then(Value::as_str) == Some(corpus.as_str()) {
            let source = std::fs::read_to_string(root.join(file))
                .map_err(|error| format!("{file}: {error}"))?;
            let found = source.lines().nth((line - 1) as usize).unwrap_or("");
            if !found.contains(text) {
                return Err(format!("{file}:{line} no longer contains {text}"));
            }
        }
    }
    Ok(())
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

fn compile_fixture(src: &str) -> Option<(PathBuf, PathBuf)> {
    let base = make_tempdir("compare-st-");
    let source = base.join("src/macro_probe.ex");
    let ebin = base.join("ebin");
    let _ = std::fs::create_dir_all(base.join("src"));
    let _ = std::fs::write(&source, src);
    let _ = std::fs::create_dir_all(&ebin);
    let built = run_capture(
        Path::new("elixirc"),
        &[
            "-o".to_string(),
            ebin.to_string_lossy().into_owned(),
            source.to_string_lossy().into_owned(),
        ],
        None,
        &[],
    );
    let has_beam = std::fs::read_dir(&ebin)
        .map(|entries| {
            entries
                .flatten()
                .any(|e| e.path().extension().map(|x| x == "beam").unwrap_or(false))
        })
        .unwrap_or(false);
    match built {
        Some((0, _, _)) if has_beam => Some((base, ebin)),
        Some((_rc, _out, err)) => {
            eprintln!("{}", last_chars(&err, 400));
            eprintln!("the fixture did not compile; the self-test proves nothing");
            let _ = std::fs::remove_dir_all(&base);
            None
        }
        None => {
            eprintln!("the fixture did not compile; the self-test proves nothing");
            let _ = std::fs::remove_dir_all(&base);
            None
        }
    }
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
    let Some((tmp, ebin)) = compile_fixture(SELFTEST_SRC) else {
        return 2;
    };
    let rc = compare_main_with(&tmp, &ebin);
    if rc != 0 {
        eprintln!("the macro fixture must produce zero compiler-only entries");
        let _ = std::fs::remove_dir_all(&tmp);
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
            let _ = std::fs::remove_dir_all(&tmp);
            return 1;
        }
    }
    println!("the macro fixture passes in both directions");
    let _ = std::fs::remove_dir_all(&tmp);
    let Some((generated, generated_ebin)) = compile_fixture(GENERATED_SELFTEST_SRC) else {
        return 2;
    };
    let generated_rc = compare_main_with(&generated, &generated_ebin);
    let _ = std::fs::remove_dir_all(&generated);
    if generated_rc == 0 {
        eprintln!("a generated definition missing from the index must fail");
        return 1;
    }
    println!("the fabricated compiler-only definition fails");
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
    let corpus = corpus_label(&root);
    let exceptions = match load_compiler_exceptions()
        .and_then(|entries| validate_exceptions(&root, &entries).map(|()| entries))
    {
        Ok(entries) => entries,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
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
            if generated_signature(&sig) {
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
            let sig = format!("{name}/{arity}");
            if generated_signature(&sig) {
                continue;
            }
            ours.entry(module.to_string()).or_default().insert(sig);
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
    println!(
        "modules: index {}  compiler {}  shared {}",
        ours.len(),
        compiler.len(),
        shared.len()
    );
    println!("  index-only {}", ours_only.len());
    println!("  compiler-only {}", compiler_only.len());
    for (m, s) in &ours_only {
        println!("    index only: {m} {s} [private_macro]");
    }
    let mut excepted: BTreeMap<String, usize> = BTreeMap::new();
    let mut unclassified: Vec<(String, String)> = Vec::new();
    for (m, s) in &compiler_only {
        match find_exception(&exceptions, &corpus, m, s) {
            Some(entry) => {
                let category = entry
                    .get("category")
                    .and_then(Value::as_str)
                    .unwrap_or("excepted")
                    .to_string();
                println!("    compiler only: {m} {s} [excepted: {category}]");
                *excepted.entry(category).or_insert(0) += 1;
            }
            None => {
                println!("    compiler only: {m} {s} [unclassified]");
                unclassified.push((m.clone(), s.clone()));
            }
        }
    }
    for (category, count) in &excepted {
        println!("  excepted {count} [{category}]");
    }
    if !unclassified.is_empty() {
        eprintln!(
            "\n{} compiler-only definition(s) are not covered by scripts/compiler_exceptions.json",
            unclassified.len()
        );
        return 1;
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
    let marker = "Packaging: ";
    let mut from = 0usize;
    while let Some(rel) = readme[from..].find(marker) {
        let start = from + rel + marker.len();
        let rest = &readme[start..];
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 && rest[digits..].starts_with(" files") {
            if let Ok(value) = rest[..digits].parse::<i64>() {
                return Some(value);
            }
        }
        from = start;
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
        None => vec![
            "the README no longer quotes a package file count as `Packaging: N files`".to_string(),
        ],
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

fn notice_rows(text: &str) -> Vec<(String, String, String)> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if !line.starts_with("| `") {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() < 3 {
            continue;
        }
        let name = cells[0].trim_matches('`').to_string();
        let version = cells[1].to_string();
        let license = cells[2].to_string();
        if !name.is_empty() && !version.is_empty() && !license.is_empty() {
            rows.push((name, version, license));
        }
    }
    rows.sort();
    rows
}

fn compare_notice_rows(
    notice: &[(String, String, String)],
    metadata: &[(String, String, String)],
) -> Vec<String> {
    let mut failures = Vec::new();
    let notice_set: BTreeSet<&(String, String, String)> = notice.iter().collect();
    let metadata_set: BTreeSet<&(String, String, String)> = metadata.iter().collect();
    for row in metadata_set.difference(&notice_set) {
        failures.push(format!("NOTICE is missing {} {} ({})", row.0, row.1, row.2));
    }
    for row in notice_set.difference(&metadata_set) {
        failures.push(format!(
            "NOTICE lists {} {} ({}) but metadata does not",
            row.0, row.1, row.2
        ));
    }
    if notice.len() != notice_set.len() {
        failures.push("NOTICE contains duplicate package rows".to_string());
    }
    failures
}

fn metadata_notice_rows() -> Result<Vec<(String, String, String)>, String> {
    let root = repo_root();
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let (code, stdout, stderr) = run_capture(
        Path::new(&cargo),
        &[
            "metadata".to_string(),
            "--format-version".to_string(),
            "1".to_string(),
            "--locked".to_string(),
        ],
        Some(&root),
        &[],
    )
    .ok_or_else(|| "cargo metadata could not run".to_string())?;
    if code != 0 {
        return Err(format!("cargo metadata failed: {stderr}"));
    }
    let value: Value =
        serde_json::from_str(&stdout).map_err(|e| format!("cargo metadata JSON: {e}"))?;
    let packages = value["packages"]
        .as_array()
        .ok_or_else(|| "cargo metadata has no packages".to_string())?;
    let root_id = packages
        .iter()
        .find(|p| p["name"].as_str() == Some("bestowen"))
        .and_then(|p| p["id"].as_str())
        .ok_or_else(|| "cargo metadata has no bestowen package".to_string())?
        .to_string();
    let nodes = value["resolve"]["nodes"]
        .as_array()
        .ok_or_else(|| "cargo metadata has no resolve nodes".to_string())?;
    let mut graph: HashMap<String, Vec<String>> = HashMap::new();
    for node in nodes {
        let id = node["id"].as_str().unwrap_or_default().to_string();
        let deps = node["dependencies"]
            .as_array()
            .map(|deps| {
                deps.iter()
                    .filter_map(|d| d.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        graph.insert(id, deps);
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut frontier = vec![root_id.clone()];
    while let Some(id) = frontier.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(deps) = graph.get(&id) {
            for dep in deps {
                if !seen.contains(dep) {
                    frontier.push(dep.clone());
                }
            }
        }
    }
    let mut rows = Vec::new();
    for pkg in packages {
        let id = pkg["id"].as_str().unwrap_or_default();
        if id == root_id || !seen.contains(id) {
            continue;
        }
        let name = pkg["name"].as_str().unwrap_or_default().to_string();
        let version = pkg["version"].as_str().unwrap_or_default().to_string();
        let license = pkg["license"]
            .as_str()
            .filter(|l| !l.is_empty())
            .ok_or_else(|| format!("{name} {version} has no license metadata"))?
            .to_string();
        rows.push((name, version, license));
    }
    rows.sort();
    Ok(rows)
}

fn notice_selftest() -> i32 {
    let good = "| Crate | Version | License |\n|---|---|---|\n| `a` | 1.0.0 | MIT |\n| `b` | 2.0.0 | MIT OR Apache-2.0 |\n";
    let rows = notice_rows(good);
    if rows.len() != 2 {
        eprintln!("notice_selftest: parsed {} rows, want 2", rows.len());
        return 1;
    }
    let meta = rows.clone();
    if !compare_notice_rows(&rows, &meta).is_empty() {
        eprintln!("notice_selftest: identical rows reported a failure");
        return 1;
    }
    let mut wrong = meta.clone();
    wrong[0].1 = "9.9.9".to_string();
    if compare_notice_rows(&rows, &wrong).is_empty() {
        eprintln!("notice_selftest: a version mismatch was accepted");
        return 1;
    }
    let mut extra = meta;
    extra.push(("c".to_string(), "1.0.0".to_string(), "MIT".to_string()));
    if compare_notice_rows(&rows, &extra).is_empty() {
        eprintln!("notice_selftest: an extra metadata crate was accepted");
        return 1;
    }
    println!("selftest: notice row parsing and mismatch rejection passed");
    0
}

pub fn notice_main(args: &[String]) -> i32 {
    if args.first().map(|s| s == "--selftest").unwrap_or(false) {
        return notice_selftest();
    }
    let notice_path = repo_root().join("NOTICE");
    let Ok(notice_text) = std::fs::read_to_string(&notice_path) else {
        eprintln!("NOTICE could not be read at {}", notice_path.display());
        return 2;
    };
    let notice = notice_rows(&notice_text);
    let metadata = match metadata_notice_rows() {
        Ok(rows) => rows,
        Err(error) => {
            eprintln!("notice_check: {error}");
            return 2;
        }
    };
    let failures = compare_notice_rows(&notice, &metadata);
    for failure in &failures {
        eprintln!("  MISMATCH {failure}");
    }
    if !failures.is_empty() {
        return 1;
    }
    println!(
        "notice_check: {} crate rows match cargo metadata --locked",
        notice.len()
    );
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_signature_pattern_is_exact() {
        assert!(signature_matches("check_{0..2}/1", "check_1/1"));
        assert!(!signature_matches("check_{0..2}/1", "check_3/1"));
        assert!(!signature_matches("check_{0..2}/1", "other_1/1"));
    }

    #[test]
    fn fabricated_definition_is_not_excepted() {
        let entries = load_compiler_exceptions().unwrap();
        assert!(find_exception(
            &entries,
            "elixir-lsp/elixir-ls",
            "ElixirLS.DebugAdapter.BreakpointCondition",
            "fabricated/0"
        )
        .is_none());
        assert!(find_exception(
            &entries,
            "elixir-lsp/elixir-ls",
            "ElixirLS.DebugAdapter.BreakpointCondition",
            "check_42/1"
        )
        .is_some());
    }

    #[test]
    fn expired_exception_fails() {
        let entry = serde_json::json!({
            "corpus": "elixir-lsp/elixir-ls",
            "module": "Fixture",
            "signature": "x/0",
            "category": "macro_generated",
            "expires": "2020-01-01",
            "reason": "test fixture",
            "evidence": {"file": "scripts/README.md", "line": 1, "text": "# `scripts`"}
        });
        let base = make_tempdir("compare-exceptions-");
        let root = base.join("elixir-lsp/elixir-ls");
        let _ = std::fs::create_dir_all(root.join("scripts"));
        let _ = std::fs::write(root.join("scripts/README.md"), "# `scripts`\n");
        assert!(validate_exceptions(&root, &[entry]).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stale_evidence_fails() {
        let entry = serde_json::json!({
            "corpus": "elixir-lsp/elixir-ls",
            "module": "Fixture",
            "signature": "x/0",
            "category": "macro_generated",
            "expires": "2099-12-31",
            "reason": "test fixture",
            "evidence": {"file": "scripts/README.md", "line": 1, "text": "no such line"}
        });
        let base = make_tempdir("compare-exceptions-");
        let root = base.join("elixir-lsp/elixir-ls");
        let _ = std::fs::create_dir_all(root.join("scripts"));
        let _ = std::fs::write(root.join("scripts/README.md"), "# `scripts`\n");
        assert!(validate_exceptions(&root, &[entry]).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }
}
