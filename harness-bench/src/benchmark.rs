use crate::measure::{measure, Record};
use crate::shell::shell_split;
use crate::stats::{bootstrap_ci, ci_value, median, percentile, stat_string};
use crate::util::{absolutize, name_valid, walk_files, Flags, Site};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const SKIP: [&str; 7] = [
    "_build",
    "_deps",
    "deps",
    ".git",
    "node_modules",
    ".elixir_ls",
    ".lexical",
];

pub(crate) fn parse_tools(specs: &[String]) -> Result<Vec<(String, Vec<String>)>, String> {
    let mut tools = Vec::new();
    let mut seen = HashSet::new();
    for spec in specs {
        let Some((name, command)) = spec.split_once('=') else {
            return Err(format!("tool spec must look like NAME=COMMAND: '{spec}'"));
        };
        if !name_valid(name) {
            return Err(format!("tool spec must look like NAME=COMMAND: '{spec}'"));
        }
        if seen.contains(name) {
            return Err(format!("duplicate tool name: {name}"));
        }
        let argv = shell_split(command)?;
        if argv.is_empty() {
            return Err(format!("tool spec has an empty command: '{spec}'"));
        }
        seen.insert(name.to_string());
        tools.push((name.to_string(), argv));
    }
    Ok(tools)
}

pub(crate) fn parse_sites(specs: &[String]) -> Result<Vec<(String, PathBuf)>, String> {
    let mut sites = Vec::new();
    let mut seen = HashSet::new();
    for spec in specs {
        let Some((name, path)) = spec.split_once('=') else {
            return Err(format!("sites spec must look like NAME=PATH: '{spec}'"));
        };
        if !name_valid(name) {
            return Err(format!("sites spec must look like NAME=PATH: '{spec}'"));
        }
        if path.trim().is_empty() {
            return Err(format!("sites spec has an empty path: '{spec}'"));
        }
        if seen.contains(name) {
            return Err(format!("duplicate sites name: {name}"));
        }
        seen.insert(name.to_string());
        sites.push((name.to_string(), PathBuf::from(path)));
    }
    Ok(sites)
}

pub(crate) fn load_sites(path: &Path, root: &Path) -> Result<(Vec<Value>, Vec<Site>), String> {
    let text = std::fs::read_to_string(path).map_err(|_| {
        format!(
            "sites file missing: {} (regenerate with: cargo run --release --example sites -- {} --probes 60 --out {})",
            path.display(),
            root.display(),
            path.display()
        )
    })?;
    let data: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let Some(probes) = data.get("probes").and_then(Value::as_array) else {
        return Err(format!("sites file has no probes list: {}", path.display()));
    };
    if probes.is_empty() {
        return Err(format!("sites file has no probes list: {}", path.display()));
    }
    let root_resolved = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut cache: HashMap<String, Option<Vec<String>>> = HashMap::new();
    let mut bad: Vec<String> = Vec::new();
    let mut sites = Vec::new();
    for site in probes {
        let file = site.get("file").and_then(Value::as_str).map(str::to_string);
        let line = site.get("line").and_then(Value::as_i64);
        let character = site.get("char").and_then(Value::as_i64);
        let (Some(file), Some(line), Some(character)) = (file, line, character) else {
            bad.push(format!("{site:?}"));
            continue;
        };
        if !cache.contains_key(&file) {
            let target = root.join(&file);
            let lines = if target.is_file() {
                match target.canonicalize() {
                    Ok(canonical) if canonical.starts_with(&root_resolved) => {
                        std::fs::read(&target).ok().map(|bytes| {
                            String::from_utf8_lossy(&bytes)
                                .split('\n')
                                .map(str::to_string)
                                .collect()
                        })
                    }
                    _ => None,
                }
            } else {
                None
            };
            cache.insert(file.clone(), lines);
        }
        let lines = cache.get(&file).cloned().flatten();
        let valid = match &lines {
            Some(lines) => {
                line >= 0
                    && character >= 0
                    && (line as usize) < lines.len()
                    && (character as usize) <= lines[line as usize].chars().count()
            }
            None => false,
        };
        if valid {
            sites.push(Site {
                file: file.clone(),
                line: line as u64,
                character: character as u64,
            });
        } else {
            bad.push(format!("{file}:{line}:{character}"));
        }
    }
    if !bad.is_empty() {
        return Err(format!(
            "sites file {} has {} probe(s) outside corpus {}, first: {}",
            path.display(),
            bad.len(),
            root.display(),
            bad[0]
        ));
    }
    Ok((probes.clone(), sites))
}

pub(crate) fn sources(root: &Path) -> Vec<PathBuf> {
    walk_files(root)
        .into_iter()
        .filter(|path| path.extension().map(|ext| ext == "ex").unwrap_or(false))
        .filter(|path| {
            let relative = path.strip_prefix(root).unwrap_or(path);
            !relative.components().any(|part| {
                let text = part.as_os_str().to_string_lossy();
                SKIP.contains(&text.as_ref())
            })
        })
        .collect()
}

fn is_definition_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    for keyword in [
        "def",
        "defp",
        "defmacro",
        "defmacrop",
        "defmodule",
        "defprotocol",
        "defimpl",
    ] {
        if let Some(rest) = trimmed.strip_prefix(keyword) {
            match rest.chars().next() {
                None => return true,
                Some(c) if !(c.is_ascii_alphanumeric() || c == '_') => return true,
                _ => {}
            }
        }
    }
    false
}

fn first_call_byte(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    for i in 0..bytes.len() {
        let byte = bytes[i];
        if !(byte.is_ascii_lowercase() || byte == b'_') {
            continue;
        }
        if i > 0 {
            let prev = bytes[i - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'.' || prev == b':' {
                continue;
            }
        }
        let mut end = i + 1;
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
            end += 1;
        }
        if end < bytes.len() && (bytes[end] == b'?' || bytes[end] == b'!') {
            end += 1;
        }
        let mut probe = end;
        while probe < bytes.len() && (bytes[probe] == b' ' || bytes[probe] == b'\t') {
            probe += 1;
        }
        if probe < bytes.len() && bytes[probe] == b'(' {
            return Some(i);
        }
    }
    None
}

pub(crate) fn generated_probes(
    root: &Path,
    files: &[PathBuf],
    limit: usize,
) -> (Vec<Value>, Vec<Site>) {
    let mut values = Vec::new();
    let mut sites = Vec::new();
    for path in files {
        if sites.len() >= limit {
            break;
        }
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };
        let text = String::from_utf8_lossy(&bytes);
        for (number, line) in text.split('\n').enumerate() {
            if is_definition_line(line) {
                continue;
            }
            if let Some(byte_index) = first_call_byte(line) {
                let relative = path
                    .strip_prefix(root)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .replace('\\', "/");
                let character = line[..byte_index].chars().count() as u64;
                sites.push(Site {
                    file: relative.clone(),
                    line: number as u64,
                    character,
                });
                values.push(json!({
                    "file": relative,
                    "line": number as u64,
                    "char": character,
                }));
                break;
            }
        }
    }
    (values, sites)
}

fn per_probe(record: &Record) -> Vec<Option<f64>> {
    if record.samples.is_empty() {
        return Vec::new();
    }
    let width = record.samples[0].len();
    (0..width)
        .map(|index| {
            let values: Vec<f64> = record
                .samples
                .iter()
                .filter_map(|row| row.get(index).cloned().flatten())
                .collect();
            median(&values)
        })
        .collect()
}

type Measured = Vec<(String, Vec<Option<f64>>)>;

fn shared_all(records: &[(String, Record)]) -> (Vec<usize>, Measured) {
    let mut measured = Vec::new();
    for (name, record) in records {
        let values = per_probe(record);
        if !values.is_empty() {
            measured.push((name.clone(), values));
        }
    }
    if measured.is_empty() {
        return (Vec::new(), measured);
    }
    let width = measured[0].1.len();
    let mut indexes = Vec::new();
    for index in 0..width {
        if measured.iter().all(|(_, values)| values[index].is_some()) {
            indexes.push(index);
        }
    }
    (indexes, measured)
}

fn paired_comparison(
    bestowen_values: &[f64],
    other_values: &[f64],
    confidence: f64,
    draws: usize,
    min_effect_ms: f64,
) -> Value {
    let differences: Vec<f64> = bestowen_values
        .iter()
        .zip(other_values.iter())
        .map(|(best, other)| best - other)
        .collect();
    let interval = bootstrap_ci(&differences, confidence, draws, 7331);
    let median_diff = median(&differences);
    let mut verdict = "not_distinguishable";
    if let (Some((lower, upper)), Some(diff)) = (interval, median_diff) {
        if differences.len() >= 2 {
            if 0.0 > upper && -min_effect_ms >= diff {
                verdict = "win";
            } else if lower > 0.0 && diff >= min_effect_ms {
                verdict = "loss";
            }
        }
    }
    let ci = match interval {
        Some((lower, upper)) => json!({
            "confidence": confidence,
            "bootstrap": draws,
            "lower_ms": lower,
            "upper_ms": upper,
        }),
        None => Value::Null,
    };
    json!({
        "median_diff_ms": median_diff,
        "ci": ci,
        "n": differences.len(),
        "min_effect_ms": min_effect_ms,
        "verdict": verdict,
    })
}

fn show(name: &str, record: &Record) -> String {
    if record.asked == 0 && record.cold_ms.is_empty() {
        let label = if record.timed_out {
            "TIMEOUT"
        } else {
            "FAILED"
        };
        let error = record.error.as_deref().unwrap_or("no non-empty answer");
        return format!("  {name:<9} {label:<8} {error}");
    }
    let p95 = match percentile(&record.answered_ms, 0.95) {
        Some(value) => format!("{value:.1} ms"),
        None => "n/a".to_string(),
    };
    let cold = stat_string(&record.cold_ms, 0);
    let warm = stat_string(&record.answered_ms, 1);
    let mut line = format!(
        "  {name:<9} cold {cold:<34} warm {warm:<34} p95 {p95:<26} answered {}/{} empty {} null {}",
        record.answered, record.asked, record.empty, record.null
    );
    if let Some(concurrent) = &record.concurrent {
        let p95 = concurrent.get("p95_ms").and_then(Value::as_f64);
        let p95_text = match p95 {
            Some(value) => format!("{value:.1} ms"),
            None => "n/a".to_string(),
        };
        line.push_str(&format!(
            "\n             concurrent {} clients p95 {} errors {} answered {}/{} empty {} null {}",
            concurrent
                .get("clients")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            p95_text,
            concurrent
                .get("errors")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            concurrent
                .get("answered")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            concurrent.get("asked").and_then(Value::as_u64).unwrap_or(0),
            concurrent.get("empty").and_then(Value::as_u64).unwrap_or(0),
            concurrent.get("null").and_then(Value::as_u64).unwrap_or(0),
        ));
    }
    if let Some(error) = &record.error {
        line.push_str(&format!("\n             [partial: {error}]"));
    }
    line
}

pub(crate) fn benchmark_usage() -> &'static str {
    "usage: harness-bench benchmark --tool NAME=COMMAND --corpus DIR [options]\n  --tool NAME=COMMAND   repeatable; COMMAND is split into words, quote args or env assignments inside it\n  --corpus DIR          repeatable, required\n  --sites NAME=PATH     repeatable; curated probes for the corpus whose basename is NAME\n  --probes N            generated probe positions per corpus (default 30)\n  --cold-rounds N       cold starts per tool per corpus (default 3)\n  --warm-repeats N      warm passes over the probe sequence (default 15)\n  --concurrent-clients N  concurrent clients against the warmed server, identical probes (default 0 = off, maximum 64)\n  --concurrent-repeats N  probe-sequence passes per concurrent client (default 15)\n  --strict-answers        also fail on empty/null answers (default off; errors always fail)\n  --timeout SECONDS     wall-clock cap per tool per corpus (default 600)\n  --logs DIR            server stderr logs (default /tmp/bestowen-benchmark)\n  --out PATH            JSON report (default /tmp/bestowen-benchmark/lsp.json)\n  --bootstrap N         bootstrap resamples per interval (default 2000)\n  --confidence LEVEL    in (0, 1) exclusive (default 0.95)\n  --min-effect-ms MS    minimum median paired difference for a verdict (default 0.5)"
}

fn int_flag(flags: &Flags, key: &str, default: u64) -> Result<u64, String> {
    match flags.get_one(key) {
        None => Ok(default),
        Some(value) => value
            .parse::<u64>()
            .map_err(|_| format!("invalid value for --{key}: '{value}'")),
    }
}

pub(crate) fn benchmark_main(args: &[String]) -> Result<i32, String> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{}", benchmark_usage());
        return Ok(0);
    }
    let flags = crate::util::parse_flags(
        args,
        &[
            "tool",
            "corpus",
            "sites",
            "probes",
            "cold-rounds",
            "warm-repeats",
            "timeout",
            "logs",
            "out",
            "bootstrap",
            "confidence",
            "min-effect-ms",
            "concurrent-clients",
            "concurrent-repeats",
        ],
        &["strict-answers"],
    )?;
    let tool_specs = flags.get_all("tool");
    let corpus_specs = flags.get_all("corpus");
    if tool_specs.is_empty() || corpus_specs.is_empty() {
        return Err("the following arguments are required: --tool, --corpus".to_string());
    }
    let probes = int_flag(&flags, "probes", 30)? as usize;
    let cold_rounds = int_flag(&flags, "cold-rounds", 3)? as u32;
    let warm_repeats = int_flag(&flags, "warm-repeats", 15)? as u32;
    let timeout = int_flag(&flags, "timeout", 600)?;
    let bootstrap = int_flag(&flags, "bootstrap", 2000)? as usize;
    let confidence: f64 = match flags.get_one("confidence") {
        None => 0.95,
        Some(value) => value
            .parse::<f64>()
            .map_err(|_| format!("invalid value for --confidence: '{value}'"))?,
    };
    let min_effect_ms: f64 = match flags.get_one("min-effect-ms") {
        None => 0.5,
        Some(value) => value
            .parse::<f64>()
            .map_err(|_| format!("invalid value for --min-effect-ms: '{value}'"))?,
    };
    let concurrent_clients_raw = int_flag(&flags, "concurrent-clients", 0)?;
    if concurrent_clients_raw > 64 {
        return Err(format!(
            "--concurrent-clients must be between 1 and 64 (0 disables it), got {concurrent_clients_raw}"
        ));
    }
    let concurrent_clients = u32::try_from(concurrent_clients_raw)
        .map_err(|_| "--concurrent-clients is too large".to_string())?;
    let concurrent_repeats_raw = int_flag(&flags, "concurrent-repeats", 15)?;
    let concurrent_repeats = u32::try_from(concurrent_repeats_raw)
        .map_err(|_| "--concurrent-repeats is too large".to_string())?;
    if concurrent_clients > 0 && concurrent_repeats == 0 {
        return Err(
            "--concurrent-repeats must be at least 1 when --concurrent-clients is set".to_string(),
        );
    }
    let strict_answers = flags.get_bool("strict-answers");
    if !(confidence > 0.0 && confidence < 1.0) || bootstrap == 0 || min_effect_ms < 0.0 {
        return Err(
            "need 0 --confidence 1 exclusive, --bootstrap and --min-effect-ms non-negative, bootstrap at least 1"
                .to_string(),
        );
    }
    let tools = parse_tools(&tool_specs)?;
    let sites_map = parse_sites(&flags.get_all("sites"))?;
    let corpus_names: Vec<String> = corpus_specs
        .iter()
        .map(|corpus| {
            absolutize(Path::new(corpus))
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default()
        })
        .collect();
    let unmatched: Vec<String> = sites_map
        .iter()
        .map(|(name, _)| name.clone())
        .filter(|name| !corpus_names.contains(name))
        .collect();
    if !unmatched.is_empty() {
        return Err(format!(
            "--sites name(s) match no corpus basename {corpus_names:?}: {unmatched:?}"
        ));
    }
    if !sites_map.is_empty() {
        let mut seen = HashSet::new();
        if corpus_names.iter().any(|name| !seen.insert(name.clone())) {
            return Err(format!(
                "--sites maps by corpus basename but corpus basenames repeat: {corpus_names:?}"
            ));
        }
    }
    let logs = PathBuf::from(
        flags
            .get_one("logs")
            .unwrap_or_else(|| "/tmp/bestowen-benchmark".to_string()),
    );
    std::fs::create_dir_all(&logs)
        .map_err(|e| format!("cannot create logs dir {}: {e}", logs.display()))?;
    let out_path = PathBuf::from(
        flags
            .get_one("out")
            .unwrap_or_else(|| "/tmp/bestowen-benchmark/lsp.json".to_string()),
    );
    let mut corpora: Vec<Value> = Vec::new();
    let mut failed = 0u32;
    let mut wins = 0u32;
    let mut losses = 0u32;
    let mut undecided = 0u32;
    for corpus in &corpus_specs {
        let root = absolutize(Path::new(corpus));
        let files = sources(&root);
        let root_name = root
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let site_path = sites_map
            .iter()
            .find(|(name, _)| *name == root_name)
            .map(|(_, path)| path.clone());
        let (site_values, sites) = match &site_path {
            Some(path) => load_sites(path, &root)?,
            None => generated_probes(&root, &files, probes),
        };
        let mut opened = files.clone();
        let mut known: HashSet<PathBuf> = files.iter().map(|path| absolutize(path)).collect();
        for site in &sites {
            let probe_path = root.join(&site.file);
            let key = absolutize(&probe_path);
            if !known.contains(&key) {
                known.insert(key);
                opened.push(probe_path);
            }
        }
        println!(
            "\ncorpus {} -- {} .ex files, {} probe positions",
            root.display(),
            files.len(),
            sites.len()
        );
        if let Some(path) = &site_path {
            println!("  probe positions from {}", path.display());
        }
        if opened.len() != files.len() {
            println!(
                "  opening {} files including every probe file",
                opened.len()
            );
        }
        if files.is_empty() || sites.is_empty() {
            println!("  SKIPPED: no Elixir sources or no call sites to probe");
            failed += 1;
            continue;
        }
        let mut entry = Map::new();
        entry.insert("root".to_string(), json!(root.display().to_string()));
        entry.insert("files".to_string(), json!(files.len()));
        entry.insert("opened_files".to_string(), json!(opened.len()));
        entry.insert(
            "probe_file".to_string(),
            site_path
                .as_ref()
                .map(|path| json!(path.display().to_string()))
                .unwrap_or(Value::Null),
        );
        entry.insert("probe_positions".to_string(), json!(site_values));
        let mut tools_map = Map::new();
        let mut records: Vec<(String, Record)> = Vec::new();
        for (name, argv) in &tools {
            println!(
                "  {name}: {cold_rounds} cold starts (fresh process each), then the {} probe positions asked {warm_repeats} times",
                sites.len()
            );
            let log_path = logs.join(format!("{name}-{root_name}.log"));
            let record = measure(
                argv,
                &root,
                &opened,
                &sites,
                cold_rounds,
                warm_repeats,
                &log_path,
                timeout,
                concurrent_clients,
                concurrent_repeats,
            );
            println!("{}", show(name, &record));
            let concurrent = record.concurrent.as_ref();
            let c_errors = concurrent
                .and_then(|value| value.get("errors"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let c_empty = concurrent
                .and_then(|value| value.get("empty"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let c_null = concurrent
                .and_then(|value| value.get("null"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let bad_errors = record.errors > 0 || c_errors > 0 || record.error.is_some();
            let bad_answers = record.empty > 0 || record.null > 0 || c_empty > 0 || c_null > 0;
            if bad_errors || (strict_answers && bad_answers) {
                failed += 1;
                println!(
                    "  {name}: FAILED nonzero counters errors {} warm empty {} null {} concurrent errors {} empty {} null {} strict_answers {} error {}",
                    record.errors, record.empty, record.null, c_errors, c_empty, c_null, strict_answers, record.error.as_deref().unwrap_or("-")
                );
            }
            if record.asked == 0 && record.cold_ms.is_empty() {
                failed += 1;
            }
            tools_map.insert(name.clone(), record.to_json());
            records.push((name.clone(), record));
        }
        entry.insert("tools".to_string(), Value::Object(tools_map));
        let (indexes, measured) = shared_all(&records);
        let measured_map: HashMap<String, Vec<Option<f64>>> = measured
            .iter()
            .map(|(n, v)| (n.clone(), v.clone()))
            .collect();
        entry.insert("shared_probe_indexes".to_string(), json!(indexes));
        let mut cold_map = Map::new();
        for (name, record) in &records {
            if !record.cold_ms.is_empty() {
                cold_map.insert(
                    name.clone(),
                    json!({
                        "median_ms": median(&record.cold_ms),
                        "ci": ci_value(&record.cold_ms, confidence, bootstrap),
                        "n": record.cold_ms.len(),
                        "values_ms": record.cold_ms,
                    }),
                );
            }
        }
        entry.insert("cold".to_string(), Value::Object(cold_map.clone()));
        let mut paired_map = Map::new();
        if !indexes.is_empty() {
            if let Some(best) = measured_map.get("bestowen") {
                let best_values: Vec<f64> =
                    indexes.iter().map(|i| best[*i].unwrap_or(0.0)).collect();
                for (other_name, other_values) in &measured {
                    if other_name == "bestowen" {
                        continue;
                    }
                    let other_shared: Vec<f64> = indexes
                        .iter()
                        .map(|i| other_values[*i].unwrap_or(0.0))
                        .collect();
                    paired_map.insert(
                        other_name.clone(),
                        paired_comparison(
                            &best_values,
                            &other_shared,
                            confidence,
                            bootstrap,
                            min_effect_ms,
                        ),
                    );
                }
            }
        }
        let verdicts: Vec<String> = paired_map
            .values()
            .filter_map(|value| {
                value
                    .get("verdict")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect();
        let entry_wins = verdicts.iter().filter(|v| *v == "win").count() as u32;
        let entry_losses = verdicts.iter().filter(|v| *v == "loss").count() as u32;
        let entry_undecided = verdicts
            .iter()
            .filter(|v| *v == "not_distinguishable")
            .count() as u32;
        entry.insert("paired".to_string(), Value::Object(paired_map.clone()));
        entry.insert("wins".to_string(), json!(entry_wins));
        entry.insert("losses".to_string(), json!(entry_losses));
        entry.insert("not_distinguishable".to_string(), json!(entry_undecided));
        wins += entry_wins;
        losses += entry_losses;
        undecided += entry_undecided;
        let mut shared_map = Map::new();
        if !indexes.is_empty() {
            for (name, _) in &records {
                if let Some(values) = measured_map.get(name) {
                    let shared_values: Vec<f64> =
                        indexes.iter().map(|i| values[*i].unwrap_or(0.0)).collect();
                    shared_map.insert(
                        name.clone(),
                        json!({
                            "median_ms": median(&shared_values),
                            "ci": ci_value(&shared_values, confidence, bootstrap),
                            "min_ms": shared_values.iter().cloned().fold(f64::INFINITY, f64::min),
                            "max_ms": shared_values.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
                            "n": shared_values.len(),
                            "values_ms": shared_values,
                        }),
                    );
                }
            }
            println!(
                "  the {} probe(s) every measured tool answered -- the only",
                indexes.len()
            );
            println!("  fair comparison, since rows above are over subsets:");
            for (name, _) in &records {
                if let Some(shared) = shared_map.get(name) {
                    let values: Vec<f64> = shared
                        .get("values_ms")
                        .and_then(Value::as_array)
                        .map(|items| items.iter().filter_map(Value::as_f64).collect())
                        .unwrap_or_default();
                    let mut line = format!("    {name:<12} {}", stat_string(&values, 1));
                    if let Some(ci) = shared.get("ci") {
                        if !ci.is_null() {
                            let lower = ci.get("lower_ms").and_then(Value::as_f64).unwrap_or(0.0);
                            let upper = ci.get("upper_ms").and_then(Value::as_f64).unwrap_or(0.0);
                            line.push_str(&format!("  CI [{lower:.1}, {upper:.1}] ms"));
                        }
                    }
                    println!("{line}");
                }
            }
            for (name, _) in &records {
                if name == "bestowen" {
                    continue;
                }
                if let Some(paired) = paired_map.get(name) {
                    let diff = paired
                        .get("median_diff_ms")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0);
                    let ci = paired.get("ci");
                    let lower = ci
                        .and_then(|c| c.get("lower_ms"))
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0);
                    let upper = ci
                        .and_then(|c| c.get("upper_ms"))
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0);
                    let verdict = paired.get("verdict").and_then(Value::as_str).unwrap_or("");
                    let label = match verdict {
                        "win" => "bestowen faster (win)",
                        "loss" => "bestowen slower (loss)",
                        _ => "not distinguishable",
                    };
                    println!(
                        "    vs {name:<10} median paired diff {diff:+.1} ms, {}% CI [{lower:+.1}, {upper:+.1}] ms over {} shared probes -- {label}",
                        confidence * 100.0,
                        paired.get("n").and_then(Value::as_u64).unwrap_or(0)
                    );
                }
            }
        } else {
            println!("  no probe was answered by every measured tool here, so");
            println!("  there is no shared latency comparison on this corpus.");
        }
        entry.insert("shared".to_string(), Value::Object(shared_map));
        if !cold_map.is_empty() {
            println!("  cold starts, kept separate from warm (no verdict):");
            for (name, _) in &records {
                if let Some(cold) = cold_map.get(name) {
                    let med = cold.get("median_ms").and_then(Value::as_f64).unwrap_or(0.0);
                    let n = cold.get("n").and_then(Value::as_u64).unwrap_or(0);
                    let mut line = format!("    {name:<12} median {med:.0} ms (n={n})");
                    if let Some(ci) = cold.get("ci") {
                        if !ci.is_null() {
                            let lower = ci.get("lower_ms").and_then(Value::as_f64).unwrap_or(0.0);
                            let upper = ci.get("upper_ms").and_then(Value::as_f64).unwrap_or(0.0);
                            line.push_str(&format!("  CI [{lower:.0}, {upper:.0}] ms"));
                        }
                    }
                    println!("{line}");
                }
            }
        }
        corpora.push(Value::Object(entry));
    }
    let mut report = Map::new();
    let tool_names: Vec<String> = tools.iter().map(|(name, _)| name.clone()).collect();
    report.insert("tool_names".to_string(), json!(tool_names));
    let mut sites_files = Map::new();
    for (name, path) in &sites_map {
        sites_files.insert(name.clone(), json!(path.display().to_string()));
    }
    report.insert("sites_files".to_string(), Value::Object(sites_files));
    report.insert("cold_rounds".to_string(), json!(cold_rounds));
    report.insert("warm_repeats".to_string(), json!(warm_repeats));
    report.insert("confidence".to_string(), json!(confidence));
    report.insert("bootstrap".to_string(), json!(bootstrap));
    report.insert("min_effect_ms".to_string(), json!(min_effect_ms));
    report.insert("concurrent_clients".to_string(), json!(concurrent_clients));
    report.insert("concurrent_repeats".to_string(), json!(concurrent_repeats));
    report.insert("strict_answers".to_string(), json!(strict_answers));
    report.insert("corpora".to_string(), json!(corpora));
    report.insert("wins".to_string(), json!(wins));
    report.insert("losses".to_string(), json!(losses));
    report.insert("not_distinguishable".to_string(), json!(undecided));
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create out dir {}: {e}", parent.display()))?;
        }
    }
    let text = serde_json::to_string_pretty(&Value::Object(report)).map_err(|e| e.to_string())?;
    std::fs::write(&out_path, format!("{text}\n"))
        .map_err(|e| format!("cannot write {}: {e}", out_path.display()))?;
    println!("\nraw numbers: {}", out_path.display());
    println!("missing comparisons: {failed}");
    println!("wins: {wins}  losses: {losses}  not_distinguishable: {undecided}");
    Ok(if failed > 0 { 1 } else { 0 })
}
