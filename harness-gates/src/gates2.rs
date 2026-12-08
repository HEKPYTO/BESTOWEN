use crate::gates::parse_defmodule_line;
use crate::lsp::{path_uri, Lsp};
use crate::probe_scope::is_test_path_str;
use crate::text::*;
use crate::{
    category_of, cli_bin, collect_elixir_files, corpus_label, exception_find, load_exceptions,
    make_tempdir, read_lossy, rel_file, require_binary, resolve_path, run_capture, self_exe,
    server_bin,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

pub fn source_expectation(src: &str) -> (HashSet<String>, HashSet<String>) {
    let mut modules: HashSet<String> = HashSet::new();
    let mut functions: HashSet<String> = HashSet::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut quoted: Vec<usize> = Vec::new();
    let mut pending: Vec<usize> = Vec::new();
    for line in strip_strings(src).lines() {
        if line.trim().is_empty() {
            continue;
        }
        let indent = indent_chars(line);
        while stack
            .last()
            .map(|(ind, _n)| *ind >= indent)
            .unwrap_or(false)
        {
            stack.pop();
        }
        if !pending.is_empty() && contains_do_word(line) {
            quoted.push(pending.pop().unwrap());
            continue;
        }
        while quoted.last().map(|ind| *ind >= indent).unwrap_or(false) {
            quoted.pop();
        }
        while pending.last().map(|ind| *ind > indent).unwrap_or(false) {
            pending.pop();
        }
        if !quoted.is_empty() || !pending.is_empty() {
            continue;
        }
        if line_starts_word(line, "quote") {
            if contains_do_word(line) {
                quoted.push(indent);
            } else {
                pending.push(indent);
            }
            continue;
        }
        if let Some((mut name, end)) = parse_defmodule_line(line) {
            if line[end..].trim_start().starts_with('(') {
                if let Some(dot) = name.rfind('.') {
                    name.truncate(dot);
                }
            }
            let parent = stack.last().map(|(_i, n)| n.clone()).unwrap_or_default();
            let qualified = if parent.is_empty() {
                name
            } else {
                format!("{parent}.{name}")
            };
            modules.insert(qualified.clone());
            stack.push((indent, qualified));
            continue;
        }
        if let Some(fname) = def_line_name(line, false, false) {
            if fname != "unquote" {
                functions.insert(fname);
            }
        }
    }
    (modules, functions)
}

fn flatten_names(v: &Value, out: &mut Vec<String>) {
    if let Some(items) = v.as_array() {
        for item in items {
            if let Some(name) = item.get("name").and_then(|x| x.as_str()) {
                out.push(name.to_string());
            }
            if let Some(children) = item.get("children") {
                flatten_names(children, out);
            }
        }
    }
}

const SELFTEST_SRC: &str = "defmodule Real do\n  def real_fn, do: :ok\n\n  @schema ~S{\n    defmodule Fake do\n      def fake_fn, do: :nope\n    end\n  }\n\n  @doc \"\"\"\n  defmodule HeredocFake do\n    def heredoc_fn, do: :nope\n  end\n  \"\"\"\n\n  @quoted \"\ndefmodule QuotedFake do\n  def quoted_fn, do: :nope\nend\n\"\n\n  @sigil ~s(defmodule SigilFake do\n    def sigil_fn, do: :nope\n  end)\nend\n";
const OPENER_SRC: &str = "defmodule OpenerReal do\n  @text ~s{open { defmodule OpenerFake do\n    def opener_fn, do: :nope\n  }\n  def after_fn, do: :ok\nend\n";
const DYNAMIC_SRC: &str = "defmodule Outer.Inner.concat([Foo, Bar]) do\n  defmodule Nested do\n    def nested_fn, do: :ok\n  end\n\n  def dyn_fn, do: :ok\nend\n";
const QUOTE_SRC: &str = "defmodule Real do\n  quote bind_quoted: [\n    x: 1\n  ] do\n    defp do_match(x), do: x\n  end\n\n  def after, do: :ok\nend\n";

fn docsymbol_selftest() -> i32 {
    let mut failures = 0i32;
    let (modules, functions) = source_expectation(SELFTEST_SRC);
    if modules != HashSet::from(["Real".to_string()]) {
        eprintln!(
            "selftest: modules {:?}, expected ['Real']",
            sorted_vec(&modules)
        );
        failures += 1;
    }
    if functions != HashSet::from(["real_fn".to_string()]) {
        eprintln!(
            "selftest: functions {:?}, expected ['real_fn']",
            sorted_vec(&functions)
        );
        failures += 1;
    }
    let (modules, functions) = source_expectation(OPENER_SRC);
    if modules != HashSet::from(["OpenerReal".to_string()])
        || functions != HashSet::from(["after_fn".to_string()])
    {
        eprintln!("selftest: opener in sigil gave modules {:?}, functions {:?}, expected ['OpenerReal'] and ['after_fn']", sorted_vec(&modules), sorted_vec(&functions));
        failures += 1;
    }
    let (modules, functions) = source_expectation(DYNAMIC_SRC);
    let want_modules: HashSet<String> =
        HashSet::from(["Outer.Inner".to_string(), "Outer.Inner.Nested".to_string()]);
    if modules != want_modules
        || functions != HashSet::from(["dyn_fn".to_string(), "nested_fn".to_string()])
    {
        eprintln!(
            "selftest: dynamic defmodule gave modules {:?}, functions {:?}",
            sorted_vec(&modules),
            sorted_vec(&functions)
        );
        failures += 1;
    }
    let (modules, functions) = source_expectation(QUOTE_SRC);
    if modules != HashSet::from(["Real".to_string()])
        || functions != HashSet::from(["after".to_string()])
    {
        eprintln!("selftest: multi-line quote gave modules {:?}, functions {:?}, expected ['Real'] and ['after']", sorted_vec(&modules), sorted_vec(&functions));
        failures += 1;
    }
    if strip_strings(SELFTEST_SRC).lines().count() != SELFTEST_SRC.lines().count() {
        eprintln!("selftest: stripped line count differs; line numbers moved");
        failures += 1;
    }
    println!("selftest: declarations inside a sigil, a heredoc and a quoted string are data, not counted; a sigil opener does not nest; a dynamic defmodule drops only its final segment; a quote block whose do is on a later line hides its declarations");
    if failures != 0 {
        1
    } else {
        0
    }
}

fn sorted_vec(set: &HashSet<String>) -> Vec<String> {
    let mut out: Vec<String> = set.iter().cloned().collect();
    out.sort();
    out
}

fn check_root(base: &Path, files: &[PathBuf]) -> (i64, i64, i64) {
    let mut checked: i64 = 0;
    let mut empty: i64 = 0;
    let mut wrong: i64 = 0;
    let Some(mut client) = Lsp::spawn(&server_bin()) else {
        return (0, files.len() as i64, 0);
    };
    client.initialize(base);
    for (i, path) in files.iter().enumerate() {
        client.did_open(path);
        client.send(&serde_json::json!({
            "jsonrpc": "2.0", "id": 100 + i as i64, "method": "textDocument/documentSymbol",
            "params": {"textDocument": {"uri": path_uri(path)}}
        }));
    }
    let want = files.len() + 1;
    client.wait_until(180, |replies, _d| replies.len() >= want);
    client.pump_for(std::time::Duration::from_millis(500));
    client.kill();
    for (i, path) in files.iter().enumerate() {
        let text = read_lossy(path).unwrap_or_default();
        let (modules, functions) = source_expectation(&text);
        if modules.is_empty() && functions.is_empty() {
            continue;
        }
        let file_name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some(reply) = client.replies.get(&(100 + i as i64)) else {
            empty += 1;
            eprintln!("  {file_name}: no reply at all");
            continue;
        };
        let result = reply.get("result");
        if let Some(Value::Array(items)) = result {
            if items.is_empty() {
                empty += 1;
                eprintln!("  {file_name}: the server returned an empty symbol tree");
                continue;
            }
        }
        checked += 1;
        let mut names: Vec<String> = Vec::new();
        if let Some(result_value) = result {
            flatten_names(result_value, &mut names);
        }
        let got: HashSet<String> = names.into_iter().filter(|n| !n.is_empty()).collect();
        let missing_modules: Vec<String> = sorted_vec(&modules.difference(&got).cloned().collect());
        let missing_functions: Vec<String> =
            sorted_vec(&functions.difference(&got).cloned().collect());
        if !missing_modules.is_empty() || !missing_functions.is_empty() {
            wrong += 1;
            eprintln!(
                "  {file_name}: not in the symbol tree -- modules {:?}, functions {:?}",
                &missing_modules[..missing_modules.len().min(3)],
                &missing_functions[..missing_functions.len().min(3)]
            );
        }
    }
    (checked, empty, wrong)
}

pub fn verify_document_symbol_main(args: &[String]) -> i32 {
    if args.first().map(|s| s == "--selftest").unwrap_or(false) {
        return docsymbol_selftest();
    }
    if !require_binary(&server_bin()) {
        return 2;
    }
    if args.len() != 1 {
        eprintln!("usage: verify_document_symbol root[:root...]");
        return 2;
    }
    let given: Vec<&str> = args[0]
        .split(':')
        .filter(|p| !p.trim().is_empty())
        .collect();
    if given.is_empty() {
        println!("no corpus given; skipping the documentSymbol check");
        return 0;
    }
    let resolved: Vec<PathBuf> = given.iter().map(|g| resolve_path(Path::new(g))).collect();
    let roots: Vec<PathBuf> = resolved.iter().filter(|r| r.is_dir()).cloned().collect();
    if roots.len() != given.len() {
        eprintln!(
            "skipping {} root(s) that are not directories",
            given.len() - roots.len()
        );
    }
    let mut total_files: i64 = 0;
    let mut total_checked: i64 = 0;
    let mut total_empty: i64 = 0;
    let mut total_wrong: i64 = 0;
    let mut skipped_roots: i64 = 0;
    for base in &roots {
        let files = collect_elixir_files(base);
        if files.is_empty() {
            skipped_roots += 1;
            continue;
        }
        let (checked, empty, wrong) = check_root(base, &files);
        total_files += files.len() as i64;
        total_checked += checked;
        total_empty += empty;
        total_wrong += wrong;
    }
    print!("roots: {}   files: {total_files}   with declarations: {total_checked}   no symbols returned: {total_empty}   disagreeing with the source: {total_wrong}", roots.len());
    if skipped_roots != 0 {
        print!("   roots with no sources: {skipped_roots}");
    }
    println!();
    if total_checked == 0 {
        eprintln!("no file with declarations was checked");
        return 2;
    }
    if total_empty != 0 {
        eprintln!(
            "{total_empty} file(s) returned nothing; the server answers every file it is given"
        );
        return 1;
    }
    if total_wrong != 0 {
        1
    } else {
        0
    }
}

#[derive(Clone)]
pub struct Finding {
    pub file: String,
    pub line: Option<i64>,
    pub column: Option<i64>,
    pub message: String,
}

pub fn is_intentional_fixture(path: &str) -> bool {
    path.split(['/', '\\'])
        .any(|p| p == "fixtures" || p == "test_fixtures")
}

pub fn measure_zero(
    root: &str,
    library_only: bool,
    exceptions: &[Value],
) -> (i64, Vec<Finding>, BTreeMap<String, i64>, i64) {
    let mut index_files: i64 = 0;
    let mut active: Vec<Finding> = Vec::new();
    let mut classified: BTreeMap<String, i64> = BTreeMap::new();
    let mut ignored_test: i64 = 0;
    for sub in ["index", "check"] {
        let argv: Vec<String> = if sub == "index" {
            vec![sub.to_string(), root.to_string(), "--json".to_string()]
        } else {
            vec![
                sub.to_string(),
                root.to_string(),
                "--format".to_string(),
                "json".to_string(),
            ]
        };
        let Some((rc, stdout, _err)) = run_capture(&cli_bin(), &argv, None, &[]) else {
            eprintln!("{root}: {sub} exited -1");
            return (-1, Vec::new(), BTreeMap::new(), 0);
        };
        let allowed = if sub == "check" {
            rc == 0 || rc == 1
        } else {
            rc == 0
        };
        if !allowed {
            eprintln!("{root}: {sub} exited {rc}");
            return (-1, Vec::new(), BTreeMap::new(), 0);
        }
        let payload: Value = match serde_json::from_str(&stdout) {
            Ok(v) => v,
            Err(exc) => {
                eprintln!("{root}: {sub} did not emit JSON: {exc}");
                return (-1, Vec::new(), BTreeMap::new(), 0);
            }
        };
        if sub == "index" {
            index_files = payload.get("files").and_then(|v| v.as_i64()).unwrap_or(0);
        } else {
            let Some(findings) = payload.as_array() else {
                eprintln!("{root}: {sub} did not emit JSON: expected a list");
                return (-1, Vec::new(), BTreeMap::new(), 0);
            };
            let label = corpus_label(Path::new(root));
            for finding in findings {
                let file = finding
                    .get("file")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let rel = rel_file(Path::new(root), &file);
                if library_only && (is_test_path_str(&file) || is_intentional_fixture(&file)) {
                    ignored_test += 1;
                    continue;
                }
                let f_line = finding.get("line").and_then(|v| v.as_i64());
                let f_col = finding.get("column").and_then(|v| v.as_i64());
                let f_msg = finding
                    .get("message")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let entry = exception_find(
                    exceptions,
                    "zero_findings",
                    &label,
                    &rel,
                    f_line,
                    f_col,
                    None,
                    None,
                    f_msg.as_deref(),
                );
                match entry {
                    Some(entry_value) => {
                        *classified.entry(category_of(entry_value)).or_insert(0) += 1;
                    }
                    None => active.push(Finding {
                        file: rel,
                        line: f_line,
                        column: f_col,
                        message: f_msg.unwrap_or_default(),
                    }),
                }
            }
        }
    }
    (index_files, active, classified, ignored_test)
}

fn opt_display(v: Option<i64>) -> String {
    v.map(|x| x.to_string())
        .unwrap_or_else(|| "None".to_string())
}

fn zero_selftest() -> i32 {
    let mut failures: Vec<String> = Vec::new();
    let tmp = make_tempdir("zero-");
    let root = tmp.join("fixture-org").join("fixture-repo");
    let _ = std::fs::create_dir_all(root.join("lib"));
    let _ = std::fs::write(
        root.join("lib/a.ex"),
        "defmodule A do\n  def go, do: :ok\nend\n",
    );
    let root_str = root.to_string_lossy().into_owned();
    let empty_exceptions: Vec<Value> = Vec::new();
    let (files, active, classified, ignored) = measure_zero(&root_str, false, &empty_exceptions);
    if files != 1 || !active.is_empty() || !classified.is_empty() || ignored != 0 {
        failures.push(format!(
            "a clean root read {files} files and {} findings ({classified:?} classified, {ignored} test ignored), expected (1, [], {{}}, 0)",
            active.len()
        ));
    }
    let _ = std::fs::write(
        root.join("lib/b.ex"),
        "defmodule B do\n  def go, do: A.absent_function(1)\nend\n",
    );
    let (files, active, classified, ignored) = measure_zero(&root_str, false, &empty_exceptions);
    let _ = files;
    if active.len() != 1 || !classified.is_empty() || ignored != 0 {
        failures.push(format!(
            "a root with an unresolved call reported {} active findings ({classified:?} classified, {ignored} test ignored), expected 1 active -- an unclassified finding must fail this checker",
            active.len()
        ));
    }
    let broken = root.join("test/fixtures/broken.ex");
    let _ = std::fs::create_dir_all(broken.parent().unwrap());
    let _ = std::fs::write(&broken, "defmodule Broken do\n  def go do\n");
    let (_f, active, _c, _i) = measure_zero(&root_str, false, &empty_exceptions);
    let fixture: Vec<Finding> = active
        .iter()
        .filter(|f| f.file.ends_with("broken.ex"))
        .cloned()
        .collect();
    if active.len() != 2 || fixture.is_empty() {
        failures.push(format!(
            "a broken fixture beside a real finding read {} active findings, expected the real finding and the fixture both active by default (no automatic fixture ignore)",
            active.len()
        ));
    }
    if let Some(f0) = fixture.first() {
        let entry = serde_json::json!({
            "kind": "zero_findings",
            "corpus": corpus_label(&root),
            "file": f0.file,
            "line": f0.line,
            "column": f0.column,
            "message": f0.message,
            "category": "selftest_fixture",
            "reason": "selftest: exact classified finding must pass"
        });
        let (_f, active2, classified2, _i) =
            measure_zero(&root_str, false, std::slice::from_ref(&entry));
        if active2.len() != 1 || classified2.get("selftest_fixture") != Some(&1) {
            failures.push(format!(
                "an exactly classified fixture read {} active, {classified2:?} classified, expected 1 active (the lib/ finding) and the fixture classified",
                active2.len()
            ));
        }
        let mut wrong_entry = entry.clone();
        let wrong_line = f0.line.unwrap_or(0) + 100;
        wrong_entry["line"] = Value::from(wrong_line);
        let (_f, active3, classified3, _i) =
            measure_zero(&root_str, false, std::slice::from_ref(&wrong_entry));
        if active3.len() != 2 || !classified3.is_empty() {
            failures.push(format!(
                "a manifest entry at the wrong line classified {classified3:?} and left {} active, expected nothing classified -- matching must be exact",
                active3.len()
            ));
        }
    }
    let test_call = root.join("test/broken_call.ex");
    let _ = std::fs::write(
        &test_call,
        "defmodule T do\n  def go, do: A.absent_function(1)\nend\n",
    );
    let (_f, active, _c, ignored) = measure_zero(&root_str, false, &empty_exceptions);
    if active.len() != 3 || ignored != 0 {
        failures.push(format!(
            "a finding under test/ read {} active ({ignored} test ignored), expected it active by default beside the lib/ and fixture findings",
            active.len()
        ));
    }
    let (_f, active, classified, ignored) = measure_zero(&root_str, true, &empty_exceptions);
    if active.len() != 1 || !classified.is_empty() || ignored != 2 {
        failures.push(format!(
            "--library-only read {} active ({classified:?} classified, {ignored} test ignored), expected the lib/ finding active and the test/ and fixture findings ignored",
            active.len()
        ));
    }
    let missing = tmp.join("does-not-exist");
    let (files, active, classified, ignored) =
        measure_zero(&missing.to_string_lossy(), false, &empty_exceptions);
    if files != -1 || !active.is_empty() || !classified.is_empty() || ignored != 0 {
        failures.push(format!(
            "a missing root read ({files}, {active:?}, {classified:?}, {ignored}), expected the (-1, [], {{}}, 0) unreadable sentinel",
            active = active.len()
        ));
    }
    for f in &failures {
        eprintln!("selftest: {f}");
    }
    println!(
        "selftest: clean root, a root with a real finding, a broken fixture active by default and classified by an exact manifest entry, a wrong-line entry classifying nothing, a test/ finding active by default and ignored under --library-only, a missing root, {} failed",
        failures.len()
    );
    let _ = std::fs::remove_dir_all(&tmp);
    if failures.is_empty() {
        0
    } else {
        1
    }
}

pub fn zero_findings_main(args: &[String]) -> i32 {
    let library_only = args.iter().any(|a| a == "--library-only");
    let rest: Vec<String> = args
        .iter()
        .filter(|a| *a != "--library-only")
        .cloned()
        .collect();
    if rest == ["--selftest"] {
        return zero_selftest();
    }
    if !require_binary(&cli_bin()) {
        return 2;
    }
    let mut given: Vec<String> = Vec::new();
    for arg in &rest {
        for part in arg.split(':') {
            if !part.is_empty() && Path::new(part).is_dir() {
                given.push(part.to_string());
            }
        }
    }
    if given.is_empty() {
        println!("no corpus given; skipping the per-root sweep");
        return 0;
    }
    let exceptions = load_exceptions();
    if library_only {
        println!("scope: library-only (findings under test/, tests/, test_fixtures/ ignored and counted separately)");
    } else {
        println!("scope: all files (findings pass only via an exact entry in scripts/gate_exceptions.json)");
    }
    println!("  {:34} {:>6} {:>9}", "root", "files", "findings");
    let mut unreadable = false;
    let mut findings_total: i64 = 0;
    let mut total_files: i64 = 0;
    let mut total_classified: BTreeMap<String, i64> = BTreeMap::new();
    let mut total_ignored: i64 = 0;
    for root in &given {
        let (files, active, classified, ignored) = measure_zero(root, library_only, &exceptions);
        if files == -1 {
            unreadable = true;
            continue;
        }
        total_files += files;
        findings_total += active.len() as i64;
        for (cat, count) in &classified {
            *total_classified.entry(cat.clone()).or_insert(0) += *count;
        }
        total_ignored += ignored;
        let shown: String = {
            let chars: Vec<char> = root.chars().collect();
            let skip = chars.len().saturating_sub(34);
            chars[skip..].iter().collect()
        };
        println!("  {shown:34} {files:6} {:9}", active.len());
        for (category, count) in &classified {
            println!("    classified {count} finding(s) [{category}] (gate_exceptions.json)");
        }
        if ignored != 0 {
            println!("    ignored {ignored} finding(s) under test paths (library-only scope: test/, tests/, test_fixtures/)");
        }
        for finding in &active {
            println!(
                "    UNCLASSIFIED {}:{}:{} {}",
                finding.file,
                opt_display(finding.line),
                opt_display(finding.column),
                finding.message
            );
        }
    }
    println!("  {:34} {total_files:6} {findings_total:9}", "total");
    let n_classified: i64 = total_classified.values().sum();
    if n_classified != 0 {
        let by: Vec<String> = total_classified
            .iter()
            .map(|(c, n)| format!("{c} x{n}"))
            .collect();
        println!(
            "  classified {n_classified} finding(s) total ({})",
            by.join(", ")
        );
    }
    if total_ignored != 0 {
        println!("  ignored {total_ignored} test-path finding(s) total (library-only scope)");
    }
    if unreadable {
        eprintln!("a root could not be read; the zeros above mean nothing");
        return 2;
    }
    if findings_total != 0 {
        1
    } else {
        0
    }
}

fn broken_run(root_arg: &Path) -> Option<(i32, String, String)> {
    run_capture(
        &self_exe(),
        &[
            "broken_project_check".to_string(),
            root_arg.to_string_lossy().into_owned(),
        ],
        None,
        &[],
    )
}

fn broken_selftest() -> i32 {
    let mut failures: Vec<String> = Vec::new();
    let base = make_tempdir("broken-st-");
    let one = base.join("one");
    let _ = std::fs::create_dir_all(one.join("lib"));
    let _ = std::fs::write(
        one.join("lib/a.ex"),
        "defmodule A do\n  def go, do: :ok\nend\n",
    );
    match broken_run(&one) {
        Some((rc, _o, _e)) => {
            if rc != 2 {
                failures.push(format!("a single-file corpus exited {rc}, expected 2"));
            }
        }
        None => failures.push("a single-file corpus could not run".to_string()),
    }
    let ok = base.join("ok");
    let _ = std::fs::create_dir_all(ok.join("lib"));
    let _ = std::fs::write(
        ok.join("lib/a.ex"),
        "defmodule A do\n  def go, do: :ok\nend\n",
    );
    let _ = std::fs::write(
        ok.join("lib/b.ex"),
        "defmodule B do\n  def go, do: B.missing(1)\nend\n",
    );
    match broken_run(&ok) {
        Some((rc, out, err)) => {
            if rc != 0 {
                failures.push(format!(
                    "a well-formed two-file corpus exited {rc}: {}",
                    err.trim().chars().take(80).collect::<String>()
                ));
            }
            if !out.contains("of 2") || !out.contains("answered after the break") {
                failures.push(
                    "a well-formed run did not report every file answering after the break"
                        .to_string(),
                );
            }
            if !out.contains("other files with diagnostics: 1") {
                let line = out
                    .lines()
                    .find(|l| l.contains("other files"))
                    .unwrap_or("<no line>");
                failures.push(format!("the other file did not keep its finding through the break, or the property never ran: {}", line.trim()));
            }
        }
        None => failures.push("a well-formed corpus could not run".to_string()),
    }
    let nomod = base.join("nomod");
    let _ = std::fs::create_dir_all(nomod.join("lib"));
    let _ = std::fs::write(nomod.join("lib/a.ex"), "# no module here\n");
    let _ = std::fs::write(nomod.join("lib/b.ex"), "# nor here\n");
    match broken_run(&nomod) {
        Some((rc, _o, _e)) => {
            if rc != 2 {
                failures.push(format!(
                    "a corpus with nothing to break exited {rc}, expected 2"
                ));
            }
        }
        None => failures.push("a corpus with nothing to break could not run".to_string()),
    }
    for f in &failures {
        eprintln!("selftest: {f}");
    }
    println!(
        "selftest: refuses what it cannot test, passes what it can, {} failed",
        failures.len()
    );
    let _ = std::fs::remove_dir_all(&base);
    if failures.is_empty() {
        0
    } else {
        1
    }
}

pub fn broken_main(args: &[String]) -> i32 {
    if args.first().map(|s| s == "--selftest").unwrap_or(false) {
        return broken_selftest();
    }
    if args.is_empty() || args.len() > 2 {
        eprintln!("usage: broken_project_check root [file|--leaf]");
        return 2;
    }
    let mut explicit: Option<PathBuf> = None;
    let mut leaf = false;
    for a in &args[1..] {
        if a == "--leaf" {
            leaf = true;
        } else {
            explicit = Some(PathBuf::from(a));
        }
    }
    if explicit.is_some() && args.len() > 2 {
        eprintln!("usage: broken_project_check root [file|--leaf]");
        return 2;
    }
    let root = PathBuf::from(&args[0]);
    let files: Vec<PathBuf> = collect_elixir_files(&root)
        .into_iter()
        .filter(|p| {
            let rel = p.strip_prefix(&root).unwrap_or(p.as_path());
            !rel.components()
                .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
        })
        .collect();
    if files.len() < 2 {
        eprintln!("need at least two files");
        return 2;
    }
    let base_tmp = make_tempdir("broken-");
    let work = base_tmp.join("p");
    for path in &files {
        let rel = path.strip_prefix(&root).unwrap_or(path.as_path());
        let target = work.join(rel);
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::copy(path, &target);
    }
    let declaring: Vec<PathBuf> = files
        .iter()
        .filter(|p| {
            read_lossy(p)
                .map(|t| t.contains("defmodule "))
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    let victim: Option<PathBuf> = if let Some(exp) = &explicit {
        if declaring.contains(exp) {
            Some(exp.clone())
        } else {
            eprintln!("{} does not declare a module to break", exp.display());
            let _ = std::fs::remove_dir_all(&base_tmp);
            return 2;
        }
    } else if leaf && !declaring.is_empty() {
        declaring
            .iter()
            .min_by_key(|p| read_lossy(p).map(|t| t.chars().count()).unwrap_or(0))
            .cloned()
    } else {
        declaring.first().cloned()
    };
    let Some(victim) = victim else {
        eprintln!("no file declares a module to break");
        let _ = std::fs::remove_dir_all(&base_tmp);
        return 2;
    };
    let rel_victim = victim
        .strip_prefix(&root)
        .unwrap_or(victim.as_path())
        .to_path_buf();
    let broken_path = work.join(&rel_victim);
    let text = read_lossy(&broken_path).unwrap_or_default();
    let patched = match text.find("defmodule ") {
        Some(pos) => format!(
            "{}defmodule ((( {}",
            &text[..pos],
            &text[pos + "defmodule ".len()..]
        ),
        None => text.clone(),
    };
    if patched == text {
        eprintln!(
            "{} has no `defmodule ` to break",
            victim
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        );
        let _ = std::fs::remove_dir_all(&base_tmp);
        return 2;
    }
    let _ = std::fs::write(&broken_path, patched);
    let Some(mut client) = Lsp::spawn(&server_bin()) else {
        let _ = std::fs::remove_dir_all(&base_tmp);
        return 2;
    };
    client.send(&serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"processId": null, "rootUri": path_uri(&work), "capabilities": {}}
    }));
    client.wait_until(30, |replies, _d| replies.contains_key(&1));
    client.send(&serde_json::json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
    for path in &files {
        let rel = path.strip_prefix(&root).unwrap_or(path.as_path());
        client.did_open(&work.join(rel));
    }
    let mut asked: Vec<i64> = Vec::new();
    for (i, path) in files.iter().enumerate() {
        let rel = path.strip_prefix(&root).unwrap_or(path.as_path());
        let ident = 2 + i as i64;
        asked.push(ident);
        client.send(&serde_json::json!({
            "jsonrpc": "2.0", "id": ident, "method": "textDocument/documentSymbol",
            "params": {"textDocument": {"uri": path_uri(&work.join(rel))}}
        }));
    }
    let asked_clone = asked.clone();
    client.wait_until(120, |replies, _d| {
        asked_clone.iter().all(|id| replies.contains_key(id))
    });
    client.pump_for(std::time::Duration::from_millis(500));
    client.kill();
    let answered = asked
        .iter()
        .filter(|id| client.replies.contains_key(id))
        .count();
    let victim_name = victim
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let with_findings: Vec<&String> = client
        .diagnostics
        .iter()
        .filter(|(_u, d)| match d {
            Value::Array(items) => !items.is_empty(),
            Value::Null => false,
            other => !other.is_null(),
        })
        .map(|(u, _d)| u)
        .collect();
    let broken_here: Vec<&&String> = with_findings
        .iter()
        .filter(|u| u.contains(&victim_name))
        .collect();
    let others: Vec<&&String> = with_findings
        .iter()
        .filter(|u| !u.contains(&victim_name))
        .collect();
    println!("broke {victim_name}");
    println!(
        "  files that still answered after the break: {answered} of {}",
        asked.len()
    );
    println!(
        "  broken file has diagnostics: {}",
        if broken_here.is_empty() {
            "False"
        } else {
            "True"
        }
    );
    println!(
        "  other files with diagnostics: {} of {}",
        others.len(),
        client.diagnostics.len().saturating_sub(broken_here.len())
    );
    if others.is_empty() {
        eprintln!("  note: this corpus has no findings of its own, so the 'other files still get theirs' half did not run. What is verified is that the broken file reports and every file still answers");
    }
    let _ = std::fs::remove_dir_all(&base_tmp);
    if answered != asked.len() {
        eprintln!(
            "  {} file(s) stopped answering once one was broken",
            asked.len() - answered
        );
        return 1;
    }
    if broken_here.is_empty() {
        eprintln!("  the broken file produced nothing, so this proves nothing");
        return 1;
    }
    0
}

const UNCLOSED_CASES: [(&str, &str); 7] = [
    ("statement: call", "f(1\n"),
    ("statement: grouped", "x = (1\n"),
    ("statement: list", "[1\n"),
    ("statement: tuple", "{1\n"),
    ("in a do block", "def f do\n  (1\nend\n"),
    (
        "in a do block, list",
        "defmodule A do\n  def f, do: [1\nend\n",
    ),
    ("module header", "defmodule ((( A do\nend\n"),
];

pub fn unclosed_main(_args: &[String]) -> i32 {
    let work = make_tempdir("unclosed-");
    let mut silent: i64 = 0;
    for (label, src) in UNCLOSED_CASES {
        let path = work.join("t.ex");
        let _ = std::fs::write(&path, src);
        let stdout = run_capture(
            &cli_bin(),
            &["parse".to_string(), path.to_string_lossy().into_owned()],
            None,
            &[],
        )
        .map(|(_rc, out, _err)| out)
        .unwrap_or_default();
        let nodes = stdout.matches("node:ErrorNode").count();
        let reported = stdout.matches("unexpected").count();
        let mark = if reported == 0 {
            "SILENT".to_string()
        } else {
            format!("{reported} diagnostic(s), {nodes} node(s)")
        };
        let first_line = src.lines().next().unwrap_or("");
        println!("  {label:22} {mark:34} {first_line:?}");
        if reported == 0 {
            silent += 1;
        }
    }
    println!("silent: {silent} of {}", UNCLOSED_CASES.len());
    let _ = std::fs::remove_dir_all(&work);
    if silent != 0 {
        1
    } else {
        0
    }
}
