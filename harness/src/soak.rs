use crate::lsp::{
    fmt_g, fmt_opt_float_py, is_truthy, next_arg, path_uri, percentile, read_lossy, rss_mib,
    sources, Client,
};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MARKER: &str = "# bestowen-soak cycle\n";
const FEATURES: [&str; 4] = ["references", "definition", "hover", "documentSymbol"];
const DEFAULT_CLIENTS: usize = 2;
const DEFAULT_DURATION_SECONDS: f64 = 60.0;

#[derive(Clone)]
struct Probe {
    name: String,
    def_path: PathBuf,
    def_line: usize,
    caller: (PathBuf, usize, usize),
    caller_files: Vec<PathBuf>,
    n_callers: usize,
}

#[derive(Clone)]
enum SoakErr {
    Empty(String),
    Other(String),
    ProbeNone(String),
}

impl SoakErr {
    fn message(&self) -> &str {
        match self {
            SoakErr::Empty(text) => text,
            SoakErr::Other(text) => text,
            SoakErr::ProbeNone(text) => text,
        }
    }

    fn is_empty(&self) -> bool {
        matches!(self, SoakErr::Empty(_))
    }
}

fn other_error(text: String) -> SoakErr {
    SoakErr::Other(text)
}

struct SoakClient {
    server: Client,
    ident: i64,
    versions: HashMap<PathBuf, i64>,
    texts: HashMap<PathBuf, String>,
}

impl SoakClient {
    fn new(
        binary: &str,
        timeout: f64,
        root: &Path,
        files: &[PathBuf],
    ) -> Result<SoakClient, SoakErr> {
        let argv = vec![binary.to_string(), "--stdio".to_string()];
        let server = Client::spawn(&argv, Duration::from_secs_f64(timeout.max(0.001)))
            .map_err(other_error)?;
        let mut texts: HashMap<PathBuf, String> = HashMap::new();
        for path in files {
            texts.insert(path.clone(), read_lossy(path));
        }
        let mut client = SoakClient {
            server,
            ident: 100,
            versions: HashMap::new(),
            texts,
        };
        if let Err(error) = client.server.initialize(root) {
            client.server.kill();
            return Err(other_error(error));
        }
        for path in files {
            if let Err(error) = client.server.open_file(path) {
                client.server.kill();
                return Err(other_error(error));
            }
            client.versions.insert(path.clone(), 1);
        }
        Ok(client)
    }

    fn pid(&self) -> u32 {
        self.server.pid()
    }

    fn close(&mut self) {
        let _ = self.server.shutdown_session();
        if self.server.alive() {
            self.server.kill();
        }
    }

    fn kill(&mut self) {
        self.server.kill();
    }

    fn request(&mut self, method: &str, params: Value) -> Result<(Value, f64), SoakErr> {
        self.ident += 1;
        let started = Instant::now();
        let resp = self
            .server
            .request_envelope(method, params)
            .map_err(other_error)?;
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        if let Some(error) = resp.get("error") {
            return Err(other_error(format!(
                "{} returned an error: {}",
                method, error
            )));
        }
        Ok((resp.get("result").cloned().unwrap_or(Value::Null), ms))
    }

    fn position(
        &mut self,
        method: &str,
        path: &Path,
        line: usize,
        character: usize,
        extra: Option<Value>,
    ) -> Result<(Value, f64), SoakErr> {
        let mut params = serde_json::json!({"textDocument": {"uri": path_uri(path)}, "position": {"line": line, "character": character}});
        if let Some(extra_object) = extra {
            if let (Some(target), Some(source)) = (params.as_object_mut(), extra_object.as_object())
            {
                for (key, value) in source {
                    target.insert(key.clone(), value.clone());
                }
            }
        }
        self.request(method, params)
    }

    fn edit(&mut self, path: &Path, text: &str) -> Result<(), SoakErr> {
        let version = self.versions.get(path).cloned().unwrap_or(1) + 1;
        self.versions.insert(path.to_path_buf(), version);
        self.texts.insert(path.to_path_buf(), text.to_string());
        self.server.edit(path, text, version).map_err(other_error)
    }

    fn alive(&mut self) -> Result<(), SoakErr> {
        match self.server.poll_exit() {
            Some(code) => Err(other_error(format!("server exited rc={}", code))),
            None => Ok(()),
        }
    }
}

fn char_pos(line: &str, byte_index: usize) -> usize {
    line[..byte_index.min(line.len())].chars().count()
}

fn parse_def_name(line: &str) -> Option<(usize, String)> {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() && (bytes[index] == b' ' || bytes[index] == b'\t') {
        index += 1;
    }
    if index + 3 >= bytes.len() || &bytes[index..index + 3] != b"def" {
        return None;
    }
    let mut cursor = index + 3;
    if cursor >= bytes.len() || (bytes[cursor] != b' ' && bytes[cursor] != b'\t') {
        return None;
    }
    while cursor < bytes.len() && (bytes[cursor] == b' ' || bytes[cursor] == b'\t') {
        cursor += 1;
    }
    if cursor >= bytes.len() || !(bytes[cursor].is_ascii_lowercase() || bytes[cursor] == b'_') {
        return None;
    }
    let start = cursor;
    while cursor < bytes.len()
        && (bytes[cursor].is_ascii_lowercase()
            || bytes[cursor].is_ascii_digit()
            || bytes[cursor] == b'_')
    {
        cursor += 1;
    }
    if cursor < bytes.len() && (bytes[cursor] == b'?' || bytes[cursor] == b'!') {
        cursor += 1;
    }
    Some((char_pos(line, start), line[start..cursor].to_string()))
}

fn call_matches(line: &str) -> Vec<(usize, String)> {
    let bytes = line.as_bytes();
    let mut found = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_lowercase() || byte == b'_' {
            let start = index;
            index += 1;
            while index < bytes.len()
                && (bytes[index].is_ascii_lowercase()
                    || bytes[index].is_ascii_digit()
                    || bytes[index] == b'_')
            {
                index += 1;
            }
            if index < bytes.len() && (bytes[index] == b'?' || bytes[index] == b'!') {
                index += 1;
            }
            let name = line[start..index].to_string();
            let mut cursor = index;
            while cursor < bytes.len() && (bytes[cursor] == b' ' || bytes[cursor] == b'\t') {
                cursor += 1;
            }
            if cursor < bytes.len() && bytes[cursor] == b'(' {
                found.push((char_pos(line, start), name));
                index = cursor + 1;
            }
        } else {
            index += 1;
        }
    }
    found
}

type Site = (PathBuf, usize, usize);

#[derive(Clone, Copy, PartialEq)]
enum Block {
    Module,
    Def,
    MacroDef,
    Quote,
    Other,
}

fn first_word(trimmed: &str) -> &str {
    trimmed.split_whitespace().next().unwrap_or("")
}

fn block_kind(trimmed: &str) -> Block {
    match first_word(trimmed) {
        "defmodule" | "defprotocol" | "defimpl" => Block::Module,
        "def" | "defp" => Block::Def,
        "defmacro" | "defmacrop" => Block::MacroDef,
        "quote" => Block::Quote,
        _ => Block::Other,
    }
}

fn is_end_line(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    bytes.len() >= 3
        && &bytes[..3] == b"end"
        && (bytes.len() == 3 || !(bytes[3].is_ascii_alphanumeric() || bytes[3] == b'_'))
}

fn opens_block(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    bytes.len() >= 2
        && &bytes[bytes.len() - 2..] == b"do"
        && (bytes.len() == 2 || bytes[bytes.len() - 3] == b' ' || bytes[bytes.len() - 3] == b'\t')
}

fn find_candidates(texts: &[(PathBuf, String)]) -> Vec<Probe> {
    let mut defs: HashMap<String, Vec<Site>> = HashMap::new();
    let mut callers: HashMap<String, Vec<Site>> = HashMap::new();
    let mut caller_order: Vec<String> = Vec::new();
    for (path, text) in texts {
        let mut stack: Vec<(Block, usize)> = Vec::new();
        let mut pending: Option<(Block, usize)> = None;
        let mut heredoc = false;
        for (lineno, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            let indent = line.len() - line.trim_start().len();
            let odd_quotes = trimmed.matches("\"\"\"").count() % 2 == 1;
            if heredoc {
                if odd_quotes {
                    heredoc = false;
                }
                continue;
            }
            if odd_quotes {
                heredoc = true;
                continue;
            }
            if trimmed.starts_with('#') {
                continue;
            }
            if is_end_line(trimmed) {
                if let Some(position) = stack
                    .iter()
                    .rposition(|(_, opener_indent)| *opener_indent == indent)
                {
                    stack.truncate(position);
                }
            }
            let plain_def_line = matches!(first_word(trimmed), "def" | "defp");
            if let Some((character, name)) = parse_def_name(line) {
                if name != "unquote" && stack.iter().all(|(kind, _)| *kind == Block::Module) {
                    defs.entry(name)
                        .or_default()
                        .push((path.clone(), lineno, character));
                }
            }
            let caller_ok = !stack
                .iter()
                .any(|(kind, _)| matches!(kind, Block::Quote | Block::MacroDef))
                && (plain_def_line || stack.iter().any(|(kind, _)| *kind == Block::Def));
            if caller_ok {
                for (character, name) in call_matches(line) {
                    let byte_start = line
                        .char_indices()
                        .nth(character)
                        .map(|(index, _)| index)
                        .unwrap_or(line.len());
                    let prefix = line[..byte_start].trim_end();
                    if prefix.ends_with("def") || prefix.ends_with("defp") {
                        continue;
                    }
                    if !callers.contains_key(&name) {
                        caller_order.push(name.clone());
                    }
                    callers
                        .entry(name)
                        .or_default()
                        .push((path.clone(), lineno, character));
                }
            }
            let opener_line = matches!(
                first_word(trimmed),
                "def" | "defp" | "defmacro" | "defmacrop" | "defmodule" | "defprotocol" | "defimpl"
            );
            if opens_block(trimmed) {
                if opener_line || pending.is_none() {
                    stack.push((block_kind(trimmed), indent));
                } else if let Some(open) = pending.take() {
                    stack.push(open);
                }
                pending = None;
            } else if matches!(
                first_word(trimmed),
                "def" | "defp" | "defmacro" | "defmacrop"
            ) && !trimmed.contains("do:")
            {
                pending = Some((block_kind(trimmed), indent));
            } else if plain_def_line {
                pending = None;
            }
        }
    }
    let mut candidates = Vec::new();
    for name in caller_order {
        let sites = match callers.get(&name) {
            Some(sites) => sites,
            None => continue,
        };
        let def_sites = match defs.get(&name) {
            Some(sites) if sites.len() == 1 => sites,
            _ => continue,
        };
        let (def_path, def_line, _def_char) = &def_sites[0];
        let cross: Vec<Site> = sites
            .iter()
            .filter(|site| &site.0 != def_path)
            .cloned()
            .collect();
        let Some(caller) = cross.into_iter().next() else {
            continue;
        };
        let mut caller_files: Vec<PathBuf> = Vec::new();
        for site in sites {
            if !caller_files.contains(&site.0) {
                caller_files.push(site.0.clone());
            }
        }
        caller_files.sort_by_key(|path| path.to_string_lossy().into_owned());
        candidates.push(Probe {
            name: name.clone(),
            def_path: def_path.clone(),
            def_line: *def_line,
            caller,
            caller_files,
            n_callers: sites.len(),
        });
    }
    candidates.sort_by(|left, right| {
        right
            .n_callers
            .cmp(&left.n_callers)
            .then_with(|| left.name.cmp(&right.name))
    });
    candidates
}

fn py_str(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        other => format!("{}", other),
    }
}

fn hover_text(result: &Value) -> String {
    if !is_truthy(result) {
        return String::new();
    }
    if let Some(items) = result.as_array() {
        return items.iter().map(hover_text).collect();
    }
    if let Some(contents) = result.get("contents") {
        return match contents {
            Value::Object(_) => py_str(contents.get("value").unwrap_or(&Value::Null)),
            Value::String(text) => text.clone(),
            _ => String::new(),
        };
    }
    if result.is_object() {
        return py_str(result.get("value").unwrap_or(&Value::Null));
    }
    String::new()
}

fn symbol_value_names(symbols: &Value, out: &mut Vec<Value>) {
    if let Some(items) = symbols.as_array() {
        for item in items {
            if item.is_object() {
                out.push(item.get("name").cloned().unwrap_or(Value::Null));
                if let Some(children) = item.get("children") {
                    symbol_value_names(children, out);
                }
            }
        }
    }
}

fn record(map: &mut HashMap<String, Vec<f64>>, enabled: bool, feature: &str, ms: f64) {
    if enabled {
        map.entry(feature.to_string()).or_default().push(ms);
    }
}

fn check_all(
    client: &mut SoakClient,
    probe: &Probe,
    latencies: &mut HashMap<String, Vec<f64>>,
    record_enabled: bool,
) -> Result<(), SoakErr> {
    let (caller_path, caller_line, caller_char) = &probe.caller;
    let (result, ms) = client.position(
        "textDocument/references",
        caller_path,
        *caller_line,
        *caller_char,
        Some(serde_json::json!({"context": {"includeDeclaration": false}})),
    )?;
    record(latencies, record_enabled, "references", ms);
    if !is_truthy(&result) {
        return Err(SoakErr::Empty(
            "references answered empty at a known caller".to_string(),
        ));
    }
    let (result, ms) = client.position(
        "textDocument/definition",
        caller_path,
        *caller_line,
        *caller_char,
        None,
    )?;
    record(latencies, record_enabled, "definition", ms);
    if !is_truthy(&result) {
        return Err(SoakErr::Empty(
            "definition answered empty at a known caller".to_string(),
        ));
    }
    let (result, ms) = client.position(
        "textDocument/hover",
        caller_path,
        *caller_line,
        *caller_char,
        None,
    )?;
    record(latencies, record_enabled, "hover", ms);
    if hover_text(&result).is_empty() {
        return Err(SoakErr::Empty(
            "hover answered empty at a known caller".to_string(),
        ));
    }
    let (result, ms) = client.request(
        "textDocument/documentSymbol",
        serde_json::json!({"textDocument": {"uri": path_uri(&probe.def_path)}}),
    )?;
    record(latencies, record_enabled, "documentSymbol", ms);
    let mut names = Vec::new();
    symbol_value_names(&result, &mut names);
    if !names
        .iter()
        .any(|name| name.as_str() == Some(probe.name.as_str()))
    {
        return Err(SoakErr::Empty(format!(
            "documentSymbol does not list {} in its def file",
            probe.name
        )));
    }
    Ok(())
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn contains_word(text: &str, word: &str) -> bool {
    let bytes = text.as_bytes();
    let mut start = 0;
    while let Some(found) = text[start..].find(word) {
        let position = start + found;
        let end = position + word.len();
        let before_ok = position == 0 || !is_word_byte(bytes[position - 1]);
        let after_ok = end >= bytes.len() || !is_word_byte(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        start = position + 1;
    }
    false
}

fn replace_def_name(text: &str, old: &str, new: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut last = 0usize;
    let mut index = 0usize;
    while index + 3 <= bytes.len() {
        if &bytes[index..index + 3] == b"def" && (index == 0 || !is_word_byte(bytes[index - 1])) {
            let mut cursor = index + 3;
            let after_def = cursor;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor > after_def && text[cursor..].starts_with(old) {
                let end = cursor + old.len();
                if end >= bytes.len() || !is_word_byte(bytes[end]) {
                    out.push_str(&text[last..cursor]);
                    out.push_str(new);
                    last = end;
                    index = end;
                    continue;
                }
            }
        }
        index += 1;
    }
    out.push_str(&text[last..]);
    out
}

fn replace_call_name(text: &str, old: &str, new: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut last = 0usize;
    let mut index = 0usize;
    while index + old.len() <= bytes.len() {
        if bytes[index..].starts_with(old.as_bytes())
            && (index == 0 || !is_word_byte(bytes[index - 1]))
        {
            let end = index + old.len();
            let mut cursor = end;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor < bytes.len() && bytes[cursor] == b'(' {
                out.push_str(&text[last..index]);
                out.push_str(new);
                last = end;
                index = end;
                continue;
            }
        }
        index += 1;
    }
    out.push_str(&text[last..]);
    out
}

fn rename_phase(
    client: &mut SoakClient,
    probe: &Probe,
    texts: &[(PathBuf, String)],
) -> Result<(String, usize), SoakErr> {
    let old = probe.name.clone();
    let mut new = format!("{}_soak", old);
    while texts.iter().any(|(_path, text)| contains_word(text, &new)) {
        new.push_str("_soak");
    }
    let mut touched: Vec<PathBuf> = vec![probe.def_path.clone()];
    for path in &probe.caller_files {
        if path != &probe.def_path {
            touched.push(path.clone());
        }
    }
    let mut originals: HashMap<PathBuf, String> = HashMap::new();
    for path in &touched {
        let original = client.texts.get(path).cloned().unwrap_or_default();
        originals.insert(path.clone(), original.clone());
        let renamed = replace_call_name(&replace_def_name(&original, &old, &new), &old, &new);
        client.edit(path, &renamed)?;
    }
    let mut renamed_probe = probe.clone();
    renamed_probe.name = new.clone();
    let mut dummy: HashMap<String, Vec<f64>> = HashMap::new();
    let check_result = check_all(client, &renamed_probe, &mut dummy, false);
    for path in &touched {
        if let Some(original) = originals.get(path) {
            let _ = client.edit(path, original);
        }
    }
    check_result?;
    Ok((new, touched.len()))
}
fn latency_stats(samples: &[f64]) -> Value {
    if samples.is_empty() {
        return serde_json::json!({"n": 0, "p50_ms": null, "p95_ms": null, "max_ms": null});
    }
    serde_json::json!({
        "n": samples.len(),
        "p50_ms": percentile(samples, 0.5),
        "p95_ms": percentile(samples, 0.95),
        "max_ms": samples.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
    })
}

fn check_p95_ceiling(feature: &str, samples: &[f64], max_p95: Option<f64>) -> bool {
    let Some(bound) = max_p95 else {
        return false;
    };
    if samples.is_empty() {
        return false;
    }
    let p95 = percentile(samples, 0.95);
    if p95 <= bound {
        return false;
    }
    println!(
        "soak: FAIL p95 {} {:.2} ms exceeds bound {:.2} ms (n={})",
        feature,
        p95,
        bound,
        samples.len()
    );
    true
}

fn fmt_mib(value: Option<f64>) -> String {
    match value {
        Some(number) => format!("{:.1}", number),
        None => "unmeasured".to_string(),
    }
}

fn rss_slope(samples: &[Value]) -> Option<f64> {
    let count = samples.len() as f64;
    if samples.len() < 2 {
        return None;
    }
    let mut sx = 0.0;
    let mut sy = 0.0;
    let mut sxx = 0.0;
    let mut sxy = 0.0;
    for sample in samples {
        let t = sample
            .get("t_s")
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0);
        let rss = sample
            .get("rss_mib")
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0);
        sx += t;
        sy += rss;
        sxx += t * t;
        sxy += t * rss;
    }
    let denominator = count * sxx - sx * sx;
    if denominator == 0.0 {
        return None;
    }
    Some(((count * sxy - sx * sy) / denominator) * 3600.0)
}

fn pressure_text(text: &str, mib: f64) -> String {
    let head = "\n# bestowen-soak pressure ";
    let wanted = (mib * 1024.0 * 1024.0) as usize;
    let padding = wanted.saturating_sub(head.len());
    format!("{}{}{}{}", text, head, "x".repeat(padding), "\n")
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

struct ClientStat {
    id: usize,
    cycles: usize,
    queries: usize,
    crashes: usize,
    empty_answers: usize,
    restarts: usize,
    error: Option<String>,
    crash_recoveries: usize,
    memory_pressure_mib: f64,
    rss_before: Option<f64>,
    rss_after: Option<f64>,
    rss_peak: Option<f64>,
    rss_samples: Vec<Value>,
    latencies: HashMap<String, Vec<f64>>,
    run_start: Option<Instant>,
}

impl ClientStat {
    fn sample_rss(
        &mut self,
        pid: u32,
        max_rss: Option<f64>,
        max_growth: f64,
    ) -> Result<(), SoakErr> {
        let rss = match rss_mib(pid) {
            Some(rss) => rss,
            None => return Ok(()),
        };
        let start = self.run_start.unwrap_or_else(Instant::now);
        self.rss_samples.push(
            serde_json::json!({"t_s": round3(start.elapsed().as_secs_f64()), "rss_mib": rss}),
        );
        self.rss_peak = Some(match self.rss_peak {
            Some(peak) => peak.max(rss),
            None => rss,
        });
        if let Some(bound) = max_rss {
            if rss > bound {
                return Err(other_error(format!(
                    "rss peak {:.1} MiB exceeds bound {:.0} MiB",
                    rss, bound
                )));
            }
        }
        if let Some(before) = self.rss_before {
            if rss - before > max_growth {
                return Err(other_error(format!(
                    "rss growth {:.1} MiB exceeds bound {:.0} MiB",
                    rss - before,
                    max_growth
                )));
            }
        }
        Ok(())
    }
}

struct DurationJob {
    binary: String,
    timeout: f64,
    root: PathBuf,
    files: Arc<Vec<PathBuf>>,
    probe: Probe,
    disk_texts: Arc<Vec<(PathBuf, String)>>,
    queries: usize,
    max_growth: f64,
    max_rss: Option<f64>,
    sample_seconds: f64,
    crash_recovery: bool,
    memory_pressure: Option<f64>,
    stop: Arc<AtomicBool>,
    deadline: Instant,
}

fn duration_inner(
    client: &mut SoakClient,
    restarted: &mut Option<SoakClient>,
    stat: &mut ClientStat,
    job: &DurationJob,
) -> Result<(), SoakErr> {
    let probe = &job.probe;
    check_all(client, probe, &mut stat.latencies, false)?;
    stat.rss_before = rss_mib(client.pid());
    stat.rss_peak = stat.rss_before;
    stat.run_start = Some(Instant::now());
    let run_start = stat.run_start.unwrap();
    let mut last_rss = run_start;
    if let Some(before) = stat.rss_before {
        stat.rss_samples
            .push(serde_json::json!({"t_s": 0.0, "rss_mib": before}));
        if let Some(bound) = job.max_rss {
            if before > bound {
                return Err(other_error(format!(
                    "rss peak {:.1} MiB exceeds bound {:.0} MiB",
                    before, bound
                )));
            }
        }
    }
    let def_path = probe.def_path.clone();
    while !job.stop.load(Ordering::SeqCst) && Instant::now() < job.deadline {
        let current = client.texts.get(&def_path).cloned().unwrap_or_default();
        let toggled = if current.ends_with(MARKER) {
            current[..current.len() - MARKER.len()].to_string()
        } else {
            format!("{}{}", current, MARKER)
        };
        client.edit(&def_path, &toggled)?;
        for _round in 0..job.queries {
            if job.stop.load(Ordering::SeqCst) {
                break;
            }
            check_all(client, probe, &mut stat.latencies, true)?;
            stat.queries += 1;
        }
        stat.cycles += 1;
        client.alive()?;
        let now = Instant::now();
        if now.duration_since(last_rss).as_secs_f64() >= job.sample_seconds {
            last_rss = now;
            stat.sample_rss(client.pid(), job.max_rss, job.max_growth)?;
        }
    }
    if let Some(mib) = job.memory_pressure {
        if !job.stop.load(Ordering::SeqCst) {
            let pre_pressure = client.texts.get(&def_path).cloned().unwrap_or_default();
            client.edit(&def_path, &pressure_text(&pre_pressure, mib))?;
            let mut pressure_result = check_all(client, probe, &mut stat.latencies, true);
            if pressure_result.is_ok() {
                stat.queries += 1;
                pressure_result = stat.sample_rss(client.pid(), job.max_rss, job.max_growth);
            }
            let restore_result = client.edit(&def_path, &pre_pressure);
            pressure_result?;
            restore_result?;
            check_all(client, probe, &mut stat.latencies, false)?;
            stat.memory_pressure_mib = mib;
        }
    }
    stat.rss_after = rss_mib(client.pid());
    if let Some(after) = stat.rss_after {
        stat.rss_samples.push(
            serde_json::json!({"t_s": round3(run_start.elapsed().as_secs_f64()), "rss_mib": after}),
        );
        stat.rss_peak = Some(match stat.rss_peak {
            Some(peak) => peak.max(after),
            None => after,
        });
    }
    if job.stop.load(Ordering::SeqCst) {
        return Ok(());
    }
    if job.crash_recovery {
        client.kill();
        if client
            .server
            .wait_exit(Duration::from_secs_f64(job.timeout.max(0.001)))
            .is_none()
        {
            return Err(other_error(
                "server did not exit after kill for crash recovery".to_string(),
            ));
        }
        let fresh = SoakClient::new(&job.binary, job.timeout, &job.root, &job.files)?;
        *client = fresh;
        check_all(client, probe, &mut stat.latencies, false)?;
        stat.crash_recoveries += 1;
    }
    rename_phase(client, probe, &job.disk_texts)?;
    check_all(client, probe, &mut stat.latencies, false)?;
    client.close();
    let mut restarted_client = SoakClient::new(&job.binary, job.timeout, &job.root, &job.files)?;
    let restart_result = check_all(&mut restarted_client, probe, &mut stat.latencies, false);
    *restarted = Some(restarted_client);
    restart_result?;
    stat.restarts += 1;
    if let Some(active) = restarted.as_mut() {
        active.close();
    }
    Ok(())
}

fn duration_worker(index: usize, mut client: SoakClient, job: Arc<DurationJob>) -> ClientStat {
    let mut latencies: HashMap<String, Vec<f64>> = HashMap::new();
    for feature in FEATURES {
        latencies.insert(feature.to_string(), Vec::new());
    }
    let mut stat = ClientStat {
        id: index,
        cycles: 0,
        queries: 0,
        crashes: 0,
        empty_answers: 0,
        restarts: 0,
        error: None,
        crash_recoveries: 0,
        memory_pressure_mib: 0.0,
        rss_before: None,
        rss_after: None,
        rss_peak: None,
        rss_samples: Vec::new(),
        latencies,
        run_start: None,
    };
    let mut restarted: Option<SoakClient> = None;
    match duration_inner(&mut client, &mut restarted, &mut stat, &job) {
        Ok(()) => {}
        Err(SoakErr::Empty(message)) => {
            stat.empty_answers += 1;
            stat.error = Some(message);
            job.stop.store(true, Ordering::SeqCst);
        }
        Err(SoakErr::Other(message) | SoakErr::ProbeNone(message)) => {
            if message.contains("exited") {
                stat.crashes += 1;
            }
            stat.error = Some(message);
            job.stop.store(true, Ordering::SeqCst);
        }
    }
    if stat.rss_after.is_none() && client.server.alive() {
        stat.rss_after = rss_mib(client.pid());
    }
    if let (Some(start), Some(after)) = (stat.run_start, stat.rss_after) {
        let elapsed = round3(start.elapsed().as_secs_f64());
        let last_t = stat
            .rss_samples
            .last()
            .and_then(|sample| sample.get("t_s"))
            .and_then(|value| value.as_f64());
        if last_t.map(|last| elapsed > last).unwrap_or(true) {
            stat.rss_samples
                .push(serde_json::json!({"t_s": elapsed, "rss_mib": after}));
        }
    }
    if let Some(mut active) = restarted.take() {
        active.close();
    }
    if client.server.alive() {
        client.kill();
    }
    stat
}
fn relative_display(path: &Path, root: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(relative) => relative.display().to_string(),
        Err(_) => path.display().to_string(),
    }
}

fn kill_holder(holder: &mut Option<SoakClient>) {
    if let Some(client) = holder.as_mut() {
        if client.server.alive() {
            client.kill();
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn cycle_body(
    root: &Path,
    binary: &str,
    cycles: usize,
    queries: usize,
    timeout: f64,
    files: &[PathBuf],
    disk_texts: &[(PathBuf, String)],
    candidates: &[Probe],
    client_holder: &mut Option<SoakClient>,
    restarted_holder: &mut Option<SoakClient>,
) -> Result<(Option<f64>, Option<f64>, HashMap<String, Vec<f64>>), SoakErr> {
    let client = SoakClient::new(binary, timeout, root, files)?;
    *client_holder = Some(client);
    let mut latencies: HashMap<String, Vec<f64>> = HashMap::new();
    for feature in FEATURES {
        latencies.insert(feature.to_string(), Vec::new());
    }
    let (rss_before, rss_after, probe) = {
        let active = client_holder.as_mut().unwrap();
        let mut probe: Option<Probe> = None;
        let mut last_empty = "None".to_string();
        for candidate in candidates.iter().take(25) {
            match check_all(active, candidate, &mut latencies, false) {
                Ok(()) => {
                    probe = Some(candidate.clone());
                    break;
                }
                Err(error) if error.is_empty() => {
                    last_empty = error.message().to_string();
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        let Some(probe) = probe else {
            return Err(SoakErr::ProbeNone(format!(
                "lsp_soak: no candidate answered all four features; last empty: {}",
                last_empty
            )));
        };
        let caller_path = probe.caller.0.clone();
        let caller_line = probe.caller.1;
        println!(
            "probe: {} def {}:{} caller {}:{} callers={}",
            probe.name,
            relative_display(&probe.def_path, root),
            probe.def_line + 1,
            relative_display(&caller_path, root),
            caller_line + 1,
            probe.n_callers
        );
        let rss_before = rss_mib(active.pid());
        let def_path = probe.def_path.clone();
        for _cycle in 0..cycles {
            let current = active.texts.get(&def_path).cloned().unwrap_or_default();
            let toggled = if current.ends_with(MARKER) {
                current[..current.len() - MARKER.len()].to_string()
            } else {
                format!("{}{}", current, MARKER)
            };
            active.edit(&def_path, &toggled)?;
            for _round in 0..queries {
                check_all(active, &probe, &mut latencies, true)?;
            }
            active.alive()?;
        }
        let rss_after = rss_mib(active.pid());
        let (new_name, touched_count) = rename_phase(active, &probe, disk_texts)?;
        println!(
            "rename: {} -> {} across {} files by didChange, then renamed back: ok",
            probe.name, new_name, touched_count
        );
        check_all(active, &probe, &mut latencies, false)?;
        active.close();
        (rss_before, rss_after, probe)
    };
    *restarted_holder = Some(SoakClient::new(binary, timeout, root, files)?);
    {
        let active = restarted_holder.as_mut().unwrap();
        check_all(active, &probe, &mut latencies, false)?;
        println!("restart: server restarted, reopened all files, all four features answered: ok");
        active.close();
    }
    Ok((rss_before, rss_after, latencies))
}
fn run_cycle(
    root: &Path,
    binary: &str,
    cycles: usize,
    queries: usize,
    timeout: f64,
    max_growth: f64,
    max_p95: Option<f64>,
) -> i32 {
    let files = sources(root);
    if files.is_empty() {
        eprintln!("lsp_soak: no Elixir sources under {}", root.display());
        return 2;
    }
    let disk_texts: Vec<(PathBuf, String)> = files
        .iter()
        .map(|path| (path.clone(), read_lossy(path)))
        .collect();
    let candidates = find_candidates(&disk_texts);
    if candidates.is_empty() {
        eprintln!(
            "lsp_soak: no def with a cross-file caller under {}",
            root.display()
        );
        return 2;
    }
    println!(
        "lsp_soak: {} files={} binary={} cycles={} queries={} timeout={:.0}s",
        root.display(),
        files.len(),
        binary,
        cycles,
        queries,
        timeout
    );
    println!("rss bound: growth at most {:.0} MiB", max_growth);
    let mut client_holder: Option<SoakClient> = None;
    let mut restarted_holder: Option<SoakClient> = None;
    let result = cycle_body(
        root,
        binary,
        cycles,
        queries,
        timeout,
        &files,
        &disk_texts,
        &candidates,
        &mut client_holder,
        &mut restarted_holder,
    );
    kill_holder(&mut client_holder);
    kill_holder(&mut restarted_holder);
    let (rss_before, rss_after, latencies) = match result {
        Ok(values) => values,
        Err(SoakErr::ProbeNone(message)) => {
            eprintln!("{}", message);
            return 2;
        }
        Err(error) => {
            eprintln!("soak: FAIL {}", error.message());
            return 1;
        }
    };
    let mut failed = false;
    match (rss_before, rss_after) {
        (Some(before), Some(after)) => {
            let growth = after - before;
            println!(
                "rss: before {:.1} MiB after {:.1} MiB growth {:.1} MiB (bound {:.0} MiB)",
                before, after, growth, max_growth
            );
            if growth > max_growth {
                eprintln!(
                    "soak: FAIL rss growth {:.1} MiB exceeds bound {:.0} MiB",
                    growth, max_growth
                );
                failed = true;
            }
        }
        _ => println!("rss: unmeasured (ps gave no value)"),
    }
    for feature in FEATURES {
        let samples = latencies.get(feature).cloned().unwrap_or_default();
        if !samples.is_empty() {
            println!(
                "{}: n={} p50 {:.2} ms p95 {:.2} ms max {:.2} ms",
                feature,
                samples.len(),
                percentile(&samples, 0.5),
                percentile(&samples, 0.95),
                samples.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
            );
        }
    }
    for feature in FEATURES {
        let samples = latencies.get(feature).cloned().unwrap_or_default();
        failed = check_p95_ceiling(feature, &samples, max_p95) || failed;
    }
    println!("soak: {}", if failed { "FAIL" } else { "PASS" });
    if failed {
        1
    } else {
        0
    }
}
#[allow(clippy::too_many_arguments)]
fn run_duration(
    root: &Path,
    binary: &str,
    queries: usize,
    timeout: f64,
    max_growth: f64,
    clients_n: usize,
    duration: f64,
    json_path: Option<String>,
    max_rss: Option<f64>,
    max_leak: Option<f64>,
    sample_seconds: f64,
    crash_recovery: bool,
    memory_pressure: Option<f64>,
    max_p95: Option<f64>,
) -> i32 {
    let files = sources(root);
    if files.is_empty() {
        eprintln!("lsp_soak: no Elixir sources under {}", root.display());
        return 2;
    }
    let disk_texts: Vec<(PathBuf, String)> = files
        .iter()
        .map(|path| (path.clone(), read_lossy(path)))
        .collect();
    let candidates = find_candidates(&disk_texts);
    if candidates.is_empty() {
        eprintln!(
            "lsp_soak: no def with a cross-file caller under {}",
            root.display()
        );
        return 2;
    }
    println!(
        "lsp_soak: {} files={} binary={} clients={} duration={:.0}s queries={} timeout={:.0}s crash_recovery={} memory_pressure_mib={}",
        root.display(),
        files.len(),
        binary,
        clients_n,
        duration,
        queries,
        timeout,
        crate::lsp::py_bool(crash_recovery),
        fmt_opt_float_py(memory_pressure)
    );
    println!(
        "rss bound: growth at most {:.0} MiB per client, peak at most {} MiB, leak slope at most {} MiB/h, sampled every {}s",
        max_growth,
        fmt_opt_float_py(max_rss),
        fmt_opt_float_py(max_leak),
        fmt_g(sample_seconds)
    );
    let started = Instant::now();
    let stop = Arc::new(AtomicBool::new(false));
    let mut exit_code = 0i32;
    let mut created_clients: Vec<SoakClient> = Vec::new();
    let mut creation_failed = false;
    for _index in 0..clients_n {
        match SoakClient::new(binary, timeout, root, &files) {
            Ok(client) => created_clients.push(client),
            Err(error) => {
                eprintln!("soak: FAIL {}", error.message());
                exit_code = 1;
                creation_failed = true;
                break;
            }
        }
    }
    let mut clients: Option<Vec<SoakClient>> = Some(created_clients);
    let mut probe: Option<Probe> = None;
    let mut stats: Vec<ClientStat> = Vec::new();
    if !creation_failed {
        let mut last_empty = "None".to_string();
        let mut probe_error: Option<SoakErr> = None;
        let mut dummy: HashMap<String, Vec<f64>> = HashMap::new();
        for candidate in candidates.iter().take(25) {
            match check_all(
                &mut clients.as_mut().unwrap()[0],
                candidate,
                &mut dummy,
                false,
            ) {
                Ok(()) => {
                    probe = Some(candidate.clone());
                    break;
                }
                Err(error) if error.is_empty() => last_empty = error.message().to_string(),
                Err(error) => {
                    probe_error = Some(error);
                    break;
                }
            }
        }
        if let Some(error) = probe_error {
            eprintln!("soak: FAIL {}", error.message());
            exit_code = 1;
        } else if let Some(selected) = &probe {
            let caller_path = selected.caller.0.clone();
            let caller_line = selected.caller.1;
            println!(
                "probe: {} def {}:{} caller {}:{} callers={}",
                selected.name,
                relative_display(&selected.def_path, root),
                selected.def_line + 1,
                relative_display(&caller_path, root),
                caller_line + 1,
                selected.n_callers
            );
            let job = Arc::new(DurationJob {
                binary: binary.to_string(),
                timeout,
                root: root.to_path_buf(),
                files: Arc::new(files.clone()),
                probe: selected.clone(),
                disk_texts: Arc::new(disk_texts.clone()),
                queries,
                max_growth,
                max_rss,
                sample_seconds,
                crash_recovery,
                memory_pressure,
                stop: stop.clone(),
                deadline: Instant::now() + Duration::from_secs_f64(duration),
            });
            let mut handles = Vec::new();
            for (index, client) in clients.take().unwrap().into_iter().enumerate() {
                let job_clone = job.clone();
                handles.push(std::thread::spawn(move || {
                    duration_worker(index, client, job_clone)
                }));
            }
            for handle in handles {
                match handle.join() {
                    Ok(stat) => stats.push(stat),
                    Err(_) => exit_code = 1,
                }
            }
            stats.sort_by_key(|stat| stat.id);
        } else {
            eprintln!(
                "lsp_soak: no candidate answered all four features; last empty: {}",
                last_empty
            );
            exit_code = 2;
        }
    }
    if stats.is_empty() {
        if let Some(list) = clients.as_mut() {
            for client in list.iter_mut() {
                if client.server.alive() {
                    client.kill();
                }
            }
        }
    }
    let elapsed = started.elapsed().as_secs_f64();
    let mut public: Vec<Value> = Vec::new();
    let mut failed = exit_code != 0;
    for stat in &stats {
        let before = stat.rss_before;
        let after = stat.rss_after;
        let peak = stat.rss_peak;
        let growth = match (before, after) {
            (Some(before_value), Some(after_value)) => Some(after_value - before_value),
            _ => None,
        };
        let peak_growth = match (before, peak) {
            (Some(before_value), Some(peak_value)) => Some(peak_value - before_value),
            _ => None,
        };
        let slope = rss_slope(&stat.rss_samples);
        let mut latency_row = serde_json::Map::new();
        for feature in FEATURES {
            let samples = stat.latencies.get(feature).cloned().unwrap_or_default();
            latency_row.insert(feature.to_string(), latency_stats(&samples));
        }
        let mut row = serde_json::Map::new();
        row.insert("id".to_string(), serde_json::json!(stat.id));
        row.insert("cycles".to_string(), serde_json::json!(stat.cycles));
        row.insert("queries".to_string(), serde_json::json!(stat.queries));
        row.insert("crashes".to_string(), serde_json::json!(stat.crashes));
        row.insert(
            "empty_answers".to_string(),
            serde_json::json!(stat.empty_answers),
        );
        row.insert("restarts".to_string(), serde_json::json!(stat.restarts));
        row.insert(
            "error".to_string(),
            match &stat.error {
                Some(error) => Value::String(error.clone()),
                None => Value::Null,
            },
        );
        row.insert(
            "crash_recoveries".to_string(),
            serde_json::json!(stat.crash_recoveries),
        );
        row.insert(
            "memory_pressure_mib".to_string(),
            serde_json::json!(stat.memory_pressure_mib),
        );
        row.insert(
            "rss_before_mib".to_string(),
            match before {
                Some(value) => serde_json::json!(value),
                None => Value::Null,
            },
        );
        row.insert(
            "rss_after_mib".to_string(),
            match after {
                Some(value) => serde_json::json!(value),
                None => Value::Null,
            },
        );
        row.insert(
            "rss_peak_mib".to_string(),
            match peak {
                Some(value) => serde_json::json!(value),
                None => Value::Null,
            },
        );
        row.insert(
            "rss_samples".to_string(),
            Value::Array(stat.rss_samples.clone()),
        );
        row.insert(
            "rss_growth_mib".to_string(),
            match growth {
                Some(value) => serde_json::json!(value),
                None => Value::Null,
            },
        );
        row.insert(
            "rss_peak_growth_mib".to_string(),
            match peak_growth {
                Some(value) => serde_json::json!(value),
                None => Value::Null,
            },
        );
        row.insert(
            "rss_slope_mib_per_hour".to_string(),
            match slope {
                Some(value) => serde_json::json!(value),
                None => Value::Null,
            },
        );
        row.insert("latencies".to_string(), Value::Object(latency_row.clone()));
        public.push(Value::Object(row));
        if stat.error.is_some() || stat.empty_answers > 0 || stat.crashes > 0 {
            failed = true;
        }
        for value in [growth, peak_growth].into_iter().flatten() {
            if value > max_growth {
                failed = true;
            }
        }
        if let (Some(peak_value), Some(bound)) = (peak, max_rss) {
            if peak_value > bound {
                failed = true;
            }
        }
        if let (Some(slope_value), Some(bound)) = (slope, max_leak) {
            if slope_value > bound {
                failed = true;
            }
        }
        let slope_text = match slope {
            Some(value) => format!("{:.2}", value),
            None => "unmeasured".to_string(),
        };
        let mut line = format!(
            "client {}: cycles={} queries={} crashes={} empty_answers={} restarts={} crash_recoveries={} memory_pressure_mib={} rss_before={} MiB rss_after={} MiB rss_growth={} MiB rss_peak={} MiB rss_slope={} MiB/h rss_samples={}",
            stat.id,
            stat.cycles,
            stat.queries,
            stat.crashes,
            stat.empty_answers,
            stat.restarts,
            stat.crash_recoveries,
            fmt_g(stat.memory_pressure_mib),
            fmt_mib(before),
            fmt_mib(after),
            fmt_mib(growth),
            fmt_mib(peak),
            slope_text,
            stat.rss_samples.len()
        );
        if let Some(error) = &stat.error {
            line.push_str(&format!(" error={}", error));
        }
        println!("{}", line);
        for feature in FEATURES {
            let entry = latency_row.get(feature).cloned().unwrap_or(Value::Null);
            let count = entry.get("n").and_then(|value| value.as_u64()).unwrap_or(0);
            if count > 0 {
                println!(
                    "client {} {}: n={} p50 {:.2} ms p95 {:.2} ms max {:.2} ms",
                    stat.id,
                    feature,
                    count,
                    entry
                        .get("p50_ms")
                        .and_then(|value| value.as_f64())
                        .unwrap_or(0.0),
                    entry
                        .get("p95_ms")
                        .and_then(|value| value.as_f64())
                        .unwrap_or(0.0),
                    entry
                        .get("max_ms")
                        .and_then(|value| value.as_f64())
                        .unwrap_or(0.0)
                );
            }
        }
    }
    let mut pooled: HashMap<String, Vec<f64>> = HashMap::new();
    for feature in FEATURES {
        let mut values = Vec::new();
        for stat in &stats {
            if let Some(samples) = stat.latencies.get(feature) {
                values.extend(samples.iter().cloned());
            }
        }
        pooled.insert(feature.to_string(), values);
    }
    let mut aggregate_latencies = serde_json::Map::new();
    for feature in FEATURES {
        aggregate_latencies.insert(
            feature.to_string(),
            latency_stats(
                pooled
                    .get(feature)
                    .map(|values| values.as_slice())
                    .unwrap_or(&[]),
            ),
        );
    }
    let total_cycles: usize = stats.iter().map(|stat| stat.cycles).sum();
    let total_queries: usize = stats.iter().map(|stat| stat.queries).sum();
    let total_crashes: usize = stats.iter().map(|stat| stat.crashes).sum();
    let total_empty: usize = stats.iter().map(|stat| stat.empty_answers).sum();
    let total_restarts: usize = stats.iter().map(|stat| stat.restarts).sum();
    let total_recoveries: usize = stats.iter().map(|stat| stat.crash_recoveries).sum();
    let aggregate = serde_json::json!({
        "clients": clients_n,
        "cycles": total_cycles,
        "queries": total_queries,
        "crashes": total_crashes,
        "empty_answers": total_empty,
        "restarts": total_restarts,
        "crash_recoveries": total_recoveries,
        "memory_pressure_mib_per_client": match memory_pressure {
            Some(value) => serde_json::json!(value),
            None => Value::Null,
        },
        "elapsed_seconds": elapsed,
        "latencies": Value::Object(aggregate_latencies.clone())
    });
    if !stats.is_empty() {
        println!(
            "aggregate: clients={} cycles={} queries={} crashes={} empty_answers={} restarts={} crash_recoveries={} elapsed={:.1}s",
            clients_n, total_cycles, total_queries, total_crashes, total_empty, total_restarts, total_recoveries, elapsed
        );
        for feature in FEATURES {
            let entry = aggregate_latencies
                .get(feature)
                .cloned()
                .unwrap_or(Value::Null);
            let count = entry.get("n").and_then(|value| value.as_u64()).unwrap_or(0);
            if count > 0 {
                println!(
                    "aggregate {}: n={} p50 {:.2} ms p95 {:.2} ms max {:.2} ms",
                    feature,
                    count,
                    entry
                        .get("p50_ms")
                        .and_then(|value| value.as_f64())
                        .unwrap_or(0.0),
                    entry
                        .get("p95_ms")
                        .and_then(|value| value.as_f64())
                        .unwrap_or(0.0),
                    entry
                        .get("max_ms")
                        .and_then(|value| value.as_f64())
                        .unwrap_or(0.0)
                );
            }
        }
    }
    for feature in FEATURES {
        let samples = pooled
            .get(feature)
            .map(|values| values.as_slice())
            .unwrap_or(&[]);
        failed = check_p95_ceiling(feature, samples, max_p95) || failed;
    }
    if failed && exit_code == 0 {
        exit_code = 1;
    }
    if let Some(json_path) = &json_path {
        let probe_json = match &probe {
            Some(selected) => serde_json::json!({"name": selected.name}),
            None => Value::Null,
        };
        let result = serde_json::json!({
            "mode": "duration",
            "clients_requested": clients_n,
            "duration_seconds": duration,
            "elapsed_seconds": elapsed,
            "queries_per_cycle": queries,
            "timeout_seconds": timeout,
            "rss_bound_mib_per_client": max_growth,
            "max_rss_mib": match max_rss {
                Some(value) => serde_json::json!(value),
                None => Value::Null,
            },
            "max_leak_mib_per_hour": match max_leak {
                Some(value) => serde_json::json!(value),
                None => Value::Null,
            },
            "max_p95_ms": match max_p95 {
                Some(value) => serde_json::json!(value),
                None => Value::Null,
            },
            "sample_seconds": sample_seconds,
            "crash_recovery": crash_recovery,
            "memory_pressure_mib_per_client": match memory_pressure {
                Some(value) => serde_json::json!(value),
                None => Value::Null,
            },
            "probe": probe_json,
            "clients": Value::Array(public),
            "aggregate": aggregate,
            "pass": exit_code == 0,
            "exit_code": exit_code
        });
        let path = PathBuf::from(json_path);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let text = format!(
            "{}\n",
            serde_json::to_string_pretty(&result).unwrap_or_default()
        );
        match std::fs::write(&path, text) {
            Ok(()) => println!("json: {}", path.display()),
            Err(error) => {
                eprintln!("soak: FAIL {}", error);
                println!("soak: FAIL");
                return 1;
            }
        }
    }
    println!("soak: {}", if exit_code == 0 { "PASS" } else { "FAIL" });
    exit_code
}

#[allow(clippy::too_many_arguments)]
fn run_dispatch(
    root: &Path,
    binary: &str,
    cycles: usize,
    queries: usize,
    timeout: f64,
    max_growth: f64,
    clients: usize,
    duration: Option<f64>,
    json_path: Option<String>,
    max_rss: Option<f64>,
    max_leak: Option<f64>,
    sample_seconds: f64,
    crash_recovery: bool,
    memory_pressure: Option<f64>,
    max_p95: Option<f64>,
) -> i32 {
    if duration.is_some() || clients != 1 || crash_recovery || memory_pressure.is_some() {
        run_duration(
            root,
            binary,
            queries,
            timeout,
            max_growth,
            clients,
            duration.unwrap_or(DEFAULT_DURATION_SECONDS),
            json_path,
            max_rss,
            max_leak,
            sample_seconds,
            crash_recovery,
            memory_pressure,
            max_p95,
        )
    } else {
        run_cycle(root, binary, cycles, queries, timeout, max_growth, max_p95)
    }
}
fn run_fake_soak(
    exe: &Path,
    fixture: &Path,
    shim: &Path,
    mode: &str,
    timeout: &str,
    extra: &[&str],
) -> (i32, String, String, Duration) {
    let started = Instant::now();
    let output = std::process::Command::new(exe)
        .arg("soak")
        .arg(fixture)
        .args([
            "--binary",
            &shim.to_string_lossy(),
            "--cycles",
            "2",
            "--queries",
            "1",
            "--timeout",
            timeout,
        ])
        .args(extra)
        .env("SOAK_FAKE_MODE", mode)
        .output();
    let elapsed = started.elapsed();
    match output {
        Ok(output) => (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
            elapsed,
        ),
        Err(error) => (-1, String::new(), error.to_string(), elapsed),
    }
}

fn wait_child_exit(child: &mut std::process::Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_status)) => return true,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                return child
                    .try_wait()
                    .map(|value| value.is_some())
                    .unwrap_or(false)
            }
        }
    }
}

fn selftest() -> i32 {
    let mut failures: Vec<String> = Vec::new();
    let linear: Vec<Value> = vec![
        serde_json::json!({"t_s": 0.0, "rss_mib": 100.0}),
        serde_json::json!({"t_s": 10.0, "rss_mib": 110.0}),
        serde_json::json!({"t_s": 20.0, "rss_mib": 120.0}),
    ];
    if rss_slope(&linear) != Some(3600.0) {
        failures.push("least-squares slope of 1 MiB per 10s is not 3600 MiB/h".to_string());
    }
    if rss_slope(&linear[..1]).is_some() {
        failures.push("slope with one sample is not None".to_string());
    }
    let flat: Vec<Value> = vec![
        serde_json::json!({"t_s": 5.0, "rss_mib": 100.0}),
        serde_json::json!({"t_s": 5.0, "rss_mib": 110.0}),
    ];
    if rss_slope(&flat).is_some() {
        failures.push("slope with zero time spread is not None".to_string());
    }
    let pressured = pressure_text("defmodule A do\n", 1.0);
    if pressured.len() < "defmodule A do\n".len() + 1024 * 1024
        || !pressured.starts_with("defmodule A do\n")
    {
        failures.push("pressure text does not pad past 1 MiB over the original text".to_string());
    }
    let renamed = replace_call_name(
        "# hi \u{2014} there\ngo(1) and go_fast(2)\n",
        "go",
        "go_soak",
    );
    if renamed != "# hi \u{2014} there\ngo_soak(1) and go_fast(2)\n" {
        failures.push("replace_call_name does not rename across multibyte text".to_string());
    }
    if let Ok(mut sleeper) = std::process::Command::new("sleep").arg("60").spawn() {
        let _ = sleeper.kill();
        if !wait_child_exit(&mut sleeper, Duration::from_secs(5)) {
            failures.push("killed sleeper did not exit within the wait bound".to_string());
            let _ = sleeper.kill();
            let _ = sleeper.wait();
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let exe = std::env::current_exe().unwrap_or_default();
        let base =
            std::env::temp_dir().join(format!("bestowen-soak-selftest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        if std::fs::create_dir_all(base.join("proj").join("lib")).is_ok() {
            let shim = base.join("fake_lsp");
            let shim_text = format!("#!/bin/sh\nexec \"{}\" __fake-soak \"$@\"\n", exe.display());
            let _ = std::fs::write(&shim, &shim_text);
            let _ = std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755));
            let fixture = base.join("proj");
            let _ = std::fs::write(
                fixture.join("lib").join("a.ex"),
                "defmodule A do\n  def go(x), do: x\nend\n",
            );
            let _ = std::fs::write(
                fixture.join("lib").join("b.ex"),
                "defmodule B do\n  def go2, do: A.go(1)\nend\n",
            );
            let _ = std::fs::write(
                fixture.join("lib").join("big.ex"),
                "# soak padding pad pad pad pad pad\n".repeat(6000),
            );
            let json_path = base.join("soak.json");
            let json_arg = json_path.to_string_lossy().into_owned();
            let (code, stdout, stderr, _elapsed) =
                run_fake_soak(&exe, &fixture, &shim, "ok", "10", &[]);
            if code != 0 {
                failures.push(format!(
                    "well-behaved fake exited {}: {}",
                    code,
                    format!("{}{}", stderr, stdout)
                        .trim()
                        .chars()
                        .take(160)
                        .collect::<String>()
                ));
            }
            if !stdout.contains("soak: PASS") || !stdout.contains("rss bound") {
                failures.push("well-behaved fake did not report PASS and the bound".to_string());
            }
            let (code, _stdout, _stderr, _elapsed) =
                run_fake_soak(&exe, &fixture, &shim, "empty", "10", &[]);
            if code != 1 {
                failures.push(format!("empty-references fake exited {}, expected 1", code));
            }
            let (code, _stdout, _stderr, _elapsed) =
                run_fake_soak(&exe, &fixture, &shim, "die", "10", &[]);
            if code == 0 {
                failures.push("dying fake exited 0, expected a failure".to_string());
            }
            let (code, _stdout, stderr, elapsed) =
                run_fake_soak(&exe, &fixture, &shim, "hang", "5", &[]);
            if code != 1 {
                failures.push(format!("hanging fake exited {}, expected 1", code));
            }
            if elapsed > Duration::from_secs(20) {
                failures.push(format!(
                    "hanging fake took {:.0}s, expected exit within the 5s deadline",
                    elapsed.as_secs_f64()
                ));
            }
            if !stderr.contains("timeout") || !stderr.contains("sending") {
                failures.push(format!(
                    "hanging fake did not fail on the bounded send: {}",
                    stderr.trim().chars().take(160).collect::<String>()
                ));
            }
            let (code, stdout, stderr, elapsed) = run_fake_soak(
                &exe,
                &fixture,
                &shim,
                "ok",
                "10",
                &["--clients", "2", "--duration", "3", "--json", &json_arg],
            );
            if code != 0 {
                failures.push(format!(
                    "multi-client fake exited {}: {}",
                    code,
                    format!("{}{}", stderr, stdout)
                        .trim()
                        .chars()
                        .take(160)
                        .collect::<String>()
                ));
            }
            if !stdout.contains("clients=2")
                || !stdout.contains("client 0:")
                || !stdout.contains("client 1:")
                || !stdout.contains("soak: PASS")
            {
                failures.push("multi-client fake did not report both clients and PASS".to_string());
            }
            if elapsed > Duration::from_secs(25) {
                failures.push(format!(
                    "multi-client fake took {:.0}s, expected near 3s duration bound",
                    elapsed.as_secs_f64()
                ));
            }
            match std::fs::read_to_string(&json_path)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            {
                Some(data) => {
                    let rows = data
                        .get("clients")
                        .and_then(|value| value.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let aggregate = data.get("aggregate").cloned().unwrap_or(Value::Null);
                    let restart_sum: u64 = rows
                        .iter()
                        .map(|row| {
                            row.get("restarts")
                                .and_then(|value| value.as_u64())
                                .unwrap_or(0)
                        })
                        .sum();
                    if rows.len() != 2
                        || aggregate.get("crashes").and_then(|value| value.as_u64()) != Some(0)
                        || aggregate
                            .get("empty_answers")
                            .and_then(|value| value.as_u64())
                            != Some(0)
                        || restart_sum != 2
                        || rows.iter().any(|row| {
                            row.get("cycles")
                                .and_then(|value| value.as_u64())
                                .unwrap_or(0)
                                == 0
                        })
                    {
                        failures.push(format!(
                            "multi-client JSON wrong: {}",
                            Value::String(data.to_string())
                                .to_string()
                                .chars()
                                .take(160)
                                .collect::<String>()
                        ));
                    }
                }
                None => failures.push("multi-client JSON unreadable".to_string()),
            }
            let (code, stdout, stderr, _elapsed) = run_fake_soak(
                &exe,
                &fixture,
                &shim,
                "ok",
                "10",
                &[
                    "--clients",
                    "2",
                    "--duration",
                    "3",
                    "--sample-seconds",
                    "1",
                    "--max-rss-mib",
                    "4096",
                    "--max-leak-mib-per-hour",
                    "100000000",
                    "--json",
                    &json_arg,
                ],
            );
            if code != 0 {
                failures.push(format!(
                    "sampled fake exited {}: {}",
                    code,
                    format!("{}{}", stderr, stdout)
                        .trim()
                        .chars()
                        .take(160)
                        .collect::<String>()
                ));
            }
            match std::fs::read_to_string(&json_path)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            {
                Some(sampled) => {
                    let rows = sampled
                        .get("clients")
                        .and_then(|value| value.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let samples_ok = rows.iter().all(|row| {
                        row.get("rss_samples")
                            .and_then(|value| value.as_array())
                            .map(|items| items.len() >= 2)
                            .unwrap_or(false)
                    });
                    let slopes_ok = rows.iter().all(|row| {
                        !row.get("rss_slope_mib_per_hour")
                            .map(|value| value.is_null())
                            .unwrap_or(true)
                    });
                    if sampled.get("max_rss_mib").and_then(|value| value.as_f64()) != Some(4096.0)
                        || sampled
                            .get("sample_seconds")
                            .and_then(|value| value.as_f64())
                            != Some(1.0)
                        || !samples_ok
                        || !slopes_ok
                    {
                        failures.push(format!(
                            "sampled JSON wrong: {}",
                            sampled.to_string().chars().take(160).collect::<String>()
                        ));
                    }
                }
                None => failures.push("sampled JSON unreadable".to_string()),
            }
            let (code, stdout, stderr, _elapsed) = run_fake_soak(
                &exe,
                &fixture,
                &shim,
                "ok",
                "10",
                &[
                    "--clients",
                    "1",
                    "--duration",
                    "2",
                    "--sample-seconds",
                    "1",
                    "--max-rss-mib",
                    "1",
                ],
            );
            if code != 1 || !(format!("{}{}", stdout, stderr).contains("rss peak")) {
                failures.push(format!(
                    "peak-bound fake exited {}, expected 1 naming rss peak: {}",
                    code,
                    stdout.trim().chars().take(160).collect::<String>()
                ));
            }
            let (code, stdout, _stderr, _elapsed) = run_fake_soak(
                &exe,
                &fixture,
                &shim,
                "grow",
                "10",
                &[
                    "--clients",
                    "1",
                    "--duration",
                    "3",
                    "--sample-seconds",
                    "0.5",
                    "--max-rss-mib",
                    "100000",
                    "--max-rss-growth-mib",
                    "100000",
                    "--max-leak-mib-per-hour",
                    "1000",
                ],
            );
            if code != 1 || !stdout.contains("rss_slope") {
                failures.push(format!(
                    "leak-slope fake exited {}, expected 1 with rss_slope: {}",
                    code,
                    stdout.trim().chars().take(160).collect::<String>()
                ));
            }
            let (code, stdout, _stderr, _elapsed) = run_fake_soak(
                &exe,
                &fixture,
                &shim,
                "slow",
                "10",
                &["--clients", "1", "--duration", "2", "--max-p95-ms", "50"],
            );
            if code != 1
                || !stdout.contains("soak: FAIL p95 references")
                || !stdout.contains("exceeds bound 50.00 ms")
                || !stdout.contains("(n=")
            {
                failures.push(format!(
                    "p95-ceiling slow fake exited {}, expected 1 naming the violating feature: {}",
                    code,
                    stdout.trim().chars().take(160).collect::<String>()
                ));
            }
            let (code, stdout, _stderr, _elapsed) = run_fake_soak(
                &exe,
                &fixture,
                &shim,
                "slow",
                "10",
                &["--clients", "1", "--duration", "2", "--max-p95-ms", "1000"],
            );
            if code != 0 || stdout.contains("soak: FAIL p95") {
                failures.push(format!(
                    "p95-ceiling within-bound fake exited {}, expected 0: {}",
                    code,
                    stdout.trim().chars().take(160).collect::<String>()
                ));
            }
            let (code, stdout, _stderr, _elapsed) =
                run_fake_soak(&exe, &fixture, &shim, "ok", "10", &["--duration", "2"]);
            if code != 0 || !stdout.contains("clients=2") {
                failures.push("duration-only fake did not default to 2 clients".to_string());
            }
            let (code, stdout, _stderr, _elapsed) = run_fake_soak(
                &exe,
                &fixture,
                &shim,
                "empty",
                "10",
                &["--clients", "2", "--duration", "5"],
            );
            if code != 1 || !stdout.contains("soak: FAIL") {
                failures.push(format!(
                    "empty multi-client fake exited {}, expected 1/FAIL",
                    code
                ));
            }
            let (code, stdout, stderr, _elapsed) = run_fake_soak(
                &exe,
                &fixture,
                &shim,
                "ok",
                "10",
                &[
                    "--clients",
                    "2",
                    "--duration",
                    "2",
                    "--sample-seconds",
                    "1",
                    "--max-rss-mib",
                    "4096",
                    "--crash-recovery",
                    "--memory-pressure-mib",
                    "1",
                    "--json",
                    &json_arg,
                ],
            );
            if code != 0 {
                failures.push(format!(
                    "stress fake exited {}: {}",
                    code,
                    format!("{}{}", stderr, stdout)
                        .trim()
                        .chars()
                        .take(160)
                        .collect::<String>()
                ));
            }
            if stdout.matches("crash_recoveries=1").count() != 2
                || !stdout.contains("memory_pressure_mib=1 ")
            {
                failures.push(
                    "stress fake did not report one crash recovery and 1 MiB pressure per client"
                        .to_string(),
                );
            }
            match std::fs::read_to_string(&json_path)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            {
                Some(stressed) => {
                    let rows = stressed
                        .get("clients")
                        .and_then(|value| value.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let aggregate_ok = stressed
                        .get("aggregate")
                        .and_then(|value| value.get("crash_recoveries"))
                        .and_then(|value| value.as_u64())
                        == Some(2);
                    let rows_ok = rows.iter().all(|row| {
                        row.get("crash_recoveries").and_then(|value| value.as_u64()) == Some(1)
                            && row
                                .get("memory_pressure_mib")
                                .and_then(|value| value.as_f64())
                                == Some(1.0)
                    });
                    if stressed
                        .get("crash_recovery")
                        .and_then(|value| value.as_bool())
                        != Some(true)
                        || stressed
                            .get("memory_pressure_mib_per_client")
                            .and_then(|value| value.as_f64())
                            != Some(1.0)
                        || !aggregate_ok
                        || !rows_ok
                    {
                        failures.push(format!(
                            "stress JSON wrong: {}",
                            stressed.to_string().chars().take(160).collect::<String>()
                        ));
                    }
                }
                None => failures.push("stress JSON unreadable".to_string()),
            }
            let ambig_root = base.join("ambig");
            let ambig = ambig_root.join("lib");
            let _ = std::fs::create_dir_all(&ambig);
            let _ = std::fs::write(
                ambig.join("a.ex"),
                "defmodule A do\n  def go(x), do: x\nend\n",
            );
            let _ = std::fs::write(ambig.join("b.ex"), "defmodule B do\n  def c1, do: A.go(1)\n  def c2, do: A.dup(1)\n  def c3, do: C.dup(2)\n  def c4, do: E.gen(1)\n  def c5, do: E.gen(2)\n  def c6, do: E.gen(3)\n  def c7, do: E.gen(4)\nend\n");
            let _ = std::fs::write(
                ambig.join("c.ex"),
                "defmodule C do\n  def dup(x), do: x\nend\n",
            );
            let _ = std::fs::write(
                ambig.join("d.ex"),
                "defmodule D do\n  def dup(x), do: x\nend\n",
            );
            let _ = std::fs::write(ambig.join("e.ex"), "defmodule E do\n  defmacro maker do\n    quote do\n      def gen(x), do: x\n    end\n  end\nend\n");
            let _ = std::fs::write(ambig.join("f.ex"), "defmodule F do\n  def tfield, do: \"field\"\n  typedstruct do\n    tfield(:seq, integer())\n  end\nend\n");
            let _ = std::fs::write(ambig.join("g.ex"), "defmodule G do\n  typedstruct do\n    tfield(:seq, integer())\n    tfield(:type, String.t())\n  end\nend\n");
            let (code, stdout, stderr, _elapsed) =
                run_fake_soak(&exe, &ambig_root, &shim, "ok", "10", &[]);
            if code != 0
                || !stdout.contains("probe: go ")
                || stdout.contains("probe: dup")
                || stdout.contains("probe: gen")
                || stdout.contains("probe: tfield")
            {
                failures.push(format!(
                    "ambiguous probe fake did not select the unique go probe: exit {}: {}",
                    code,
                    format!("{}{}", stderr, stdout)
                        .trim()
                        .chars()
                        .take(160)
                        .collect::<String>()
                ));
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }
    #[cfg(not(unix))]
    failures.push("selftest requires a unix shell shim".to_string());
    for failure in &failures {
        eprintln!("selftest: {}", failure);
    }
    println!("selftest: passes a good fake, refuses empty, dying and hanging ones, checks 2-client duration bounds, probe selection, stress recovery/pressure and p95 ceiling, {} failed", failures.len());
    if failures.is_empty() {
        0
    } else {
        1
    }
}

pub fn main(args: &[String]) -> i32 {
    let mut corpus: Option<String> = None;
    let mut cycles = 20usize;
    let mut queries = 2usize;
    let mut clients_opt: Option<usize> = None;
    let mut duration_opt: Option<f64> = None;
    let mut json_opt: Option<String> = None;
    let mut binary = "target/release/bestowen".to_string();
    let mut timeout = 30.0f64;
    let mut max_growth = 64.0f64;
    let mut max_rss: Option<f64> = None;
    let mut max_leak: Option<f64> = None;
    let mut max_p95: Option<f64> = None;
    let mut sample_opt: Option<f64> = None;
    let mut crash_recovery = false;
    let mut crash_set = false;
    let mut memory_pressure: Option<f64> = None;
    let mut selftest_flag = false;
    let mut index = 0usize;
    macro_rules! take_value {
        ($flag:expr) => {
            match next_arg(args, &mut index, $flag) {
                Ok(value) => value,
                Err(error) => {
                    eprintln!("{}", error);
                    return 2;
                }
            }
        };
    }
    while index < args.len() {
        match args[index].as_str() {
            "--cycles" => {
                let value = take_value!("--cycles");
                match value.parse::<usize>() {
                    Ok(number) => cycles = number,
                    Err(_) => {
                        eprintln!("invalid --cycles value: {}", value);
                        return 2;
                    }
                }
            }
            "--queries" => {
                let value = take_value!("--queries");
                match value.parse::<usize>() {
                    Ok(number) => queries = number,
                    Err(_) => {
                        eprintln!("invalid --queries value: {}", value);
                        return 2;
                    }
                }
            }
            "--clients" => {
                let value = take_value!("--clients");
                match value.parse::<i64>() {
                    Ok(number) if number >= 0 => clients_opt = Some(number as usize),
                    Ok(_) => clients_opt = Some(0),
                    Err(_) => {
                        eprintln!("invalid --clients value: {}", value);
                        return 2;
                    }
                }
            }
            "--duration" => {
                let value = take_value!("--duration");
                match value.parse::<f64>() {
                    Ok(number) => duration_opt = Some(number),
                    Err(_) => {
                        eprintln!("invalid --duration value: {}", value);
                        return 2;
                    }
                }
            }
            "--json" => json_opt = Some(take_value!("--json")),
            "--binary" => binary = take_value!("--binary"),
            "--timeout" => {
                let value = take_value!("--timeout");
                match value.parse::<f64>() {
                    Ok(number) => timeout = number,
                    Err(_) => {
                        eprintln!("invalid --timeout value: {}", value);
                        return 2;
                    }
                }
            }
            "--max-rss-growth-mib" => {
                let value = take_value!("--max-rss-growth-mib");
                match value.parse::<f64>() {
                    Ok(number) => max_growth = number,
                    Err(_) => {
                        eprintln!("invalid --max-rss-growth-mib value: {}", value);
                        return 2;
                    }
                }
            }
            "--max-rss-mib" => {
                let value = take_value!("--max-rss-mib");
                match value.parse::<f64>() {
                    Ok(number) => max_rss = Some(number),
                    Err(_) => {
                        eprintln!("invalid --max-rss-mib value: {}", value);
                        return 2;
                    }
                }
            }
            "--max-leak-mib-per-hour" => {
                let value = take_value!("--max-leak-mib-per-hour");
                match value.parse::<f64>() {
                    Ok(number) => max_leak = Some(number),
                    Err(_) => {
                        eprintln!("invalid --max-leak-mib-per-hour value: {}", value);
                        return 2;
                    }
                }
            }
            "--max-p95-ms" => {
                let value = take_value!("--max-p95-ms");
                match value.parse::<f64>() {
                    Ok(number) => max_p95 = Some(number),
                    Err(_) => {
                        eprintln!("invalid --max-p95-ms value: {}", value);
                        return 2;
                    }
                }
            }
            "--sample-seconds" => {
                let value = take_value!("--sample-seconds");
                match value.parse::<f64>() {
                    Ok(number) => sample_opt = Some(number),
                    Err(_) => {
                        eprintln!("invalid --sample-seconds value: {}", value);
                        return 2;
                    }
                }
            }
            "--crash-recovery" => {
                crash_recovery = true;
                crash_set = true;
            }
            "--memory-pressure-mib" => {
                let value = take_value!("--memory-pressure-mib");
                match value.parse::<f64>() {
                    Ok(number) => memory_pressure = Some(number),
                    Err(_) => {
                        eprintln!("invalid --memory-pressure-mib value: {}", value);
                        return 2;
                    }
                }
            }
            "--selftest" => selftest_flag = true,
            "--help" | "-h" => {
                println!("usage: bestowen-lsp soak CORPUS [--cycles N] [--queries Q] [--clients N] [--duration S] [--json PATH] [--binary PATH] [--timeout S] [--max-rss-growth-mib N] [--max-rss-mib N] [--max-leak-mib-per-hour N] [--max-p95-ms N] [--sample-seconds S] [--crash-recovery] [--memory-pressure-mib N] [--selftest]");
                return 0;
            }
            other if other.starts_with("--") => {
                eprintln!("soak: unknown argument {}", other);
                return 2;
            }
            other => {
                if corpus.is_some() {
                    eprintln!("soak: unexpected argument {}", other);
                    return 2;
                }
                corpus = Some(other.to_string());
            }
        }
        index += 1;
    }
    if selftest_flag {
        return selftest();
    }
    let Some(corpus_text) = corpus else {
        eprintln!("usage: bestowen-lsp soak CORPUS [options]");
        return 2;
    };
    let duration_mode_set = clients_opt.is_some()
        || duration_opt.is_some()
        || max_rss.is_some()
        || max_leak.is_some()
        || max_p95.is_some()
        || sample_opt.is_some()
        || crash_set
        || memory_pressure.is_some();
    let clients = if duration_mode_set {
        clients_opt.unwrap_or(DEFAULT_CLIENTS)
    } else {
        1
    };
    let duration = if duration_mode_set {
        Some(duration_opt.unwrap_or(DEFAULT_DURATION_SECONDS))
    } else {
        None
    };
    let sample_seconds = sample_opt.unwrap_or(10.0);
    if clients < 1 || duration.map(|value| value <= 0.0).unwrap_or(false) {
        eprintln!("lsp_soak: clients and duration must be positive");
        return 2;
    }
    if cycles < 1 || queries < 1 || timeout <= 0.0 {
        eprintln!("lsp_soak: cycles, queries and timeout must be positive");
        return 2;
    }
    if max_rss.map(|value| value <= 0.0).unwrap_or(false)
        || max_leak.map(|value| value < 0.0).unwrap_or(false)
        || max_p95.map(|value| value <= 0.0).unwrap_or(false)
        || sample_seconds <= 0.0
        || memory_pressure.map(|value| value <= 0.0).unwrap_or(false)
    {
        eprintln!("lsp_soak: bounds must be positive and leak bound non-negative");
        return 2;
    }
    let root_raw = PathBuf::from(&corpus_text);
    if !root_raw.is_dir() {
        eprintln!("lsp_soak: no such corpus: {}", root_raw.display());
        return 2;
    }
    let binary_path = PathBuf::from(&binary);
    if binary.contains('/') {
        if !binary_path.exists() {
            eprintln!(
                "lsp_soak: no such binary: {} (run cargo build --release --bin bestowen first)",
                binary
            );
            return 2;
        }
    } else {
        let on_path = std::env::var_os("PATH")
            .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(&binary).is_file()))
            .unwrap_or(false);
        if !on_path {
            eprintln!("lsp_soak: binary not on PATH: {}", binary);
            return 2;
        }
    }
    let root = std::fs::canonicalize(&root_raw).unwrap_or(root_raw);
    run_dispatch(
        &root,
        &binary,
        cycles,
        queries,
        timeout,
        max_growth,
        clients,
        duration,
        json_opt,
        max_rss,
        max_leak,
        sample_seconds,
        crash_recovery,
        memory_pressure,
        max_p95,
    )
}
