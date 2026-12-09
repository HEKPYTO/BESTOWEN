use crate::client::{IdMode, Server};
use crate::util::{absolutize, walk_files};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const SETTLE_SECONDS: u64 = 25;

#[derive(Clone)]
pub(crate) struct CaptureSite {
    pub(crate) id: String,
    pub(crate) file: String,
    pub(crate) line: u64,
    pub(crate) character: u64,
}

fn parse_site(value: &Value) -> Result<CaptureSite, String> {
    let id = value.get("id").and_then(Value::as_str).unwrap_or_default();
    let file = value.get("file").and_then(Value::as_str);
    let line = value.get("line").and_then(Value::as_u64);
    let character = value.get("char").and_then(Value::as_u64);
    match (file, line, character) {
        (Some(file), Some(line), Some(character)) => Ok(CaptureSite {
            id: id.to_string(),
            file: file.to_string(),
            line,
            character,
        }),
        _ => Err(format!("bad site: {value:?}")),
    }
}

fn check_position(root: &Path, site: &CaptureSite, must_call: bool) -> Result<(), String> {
    let text = std::fs::read_to_string(root.join(&site.file))
        .map_err(|e| format!("cannot read {}: {e}", root.join(&site.file).display()))?;
    let lines: Vec<&str> = text.split('\n').collect();
    let line_text = lines.get(site.line as usize).copied().ok_or_else(|| {
        format!(
            "{}:{}:{} is not an identifier -- {:?}",
            site.file, site.line, site.character, ""
        )
    })?;
    let chars: Vec<char> = line_text.chars().collect();
    let start = site.character as usize;
    let valid_start =
        start < chars.len() && (chars[start].is_ascii_alphabetic() || chars[start] == '_');
    if !valid_start {
        return Err(format!(
            "{}:{}:{} is not an identifier -- {:?}",
            site.file, site.line, site.character, line_text
        ));
    }
    let mut end = start + 1;
    while end < chars.len()
        && (chars[end].is_ascii_alphanumeric() || chars[end] == '_' || chars[end] == '.')
    {
        end += 1;
    }
    if end < chars.len() && (chars[end] == '?' || chars[end] == '!') {
        end += 1;
    }
    if must_call {
        let rest: String = chars[end..].iter().collect();
        if !rest.starts_with('(') {
            return Err(format!(
                "{}:{}:{} is not a call -- {:?}",
                site.file, site.line, site.character, line_text
            ));
        }
    } else {
        let prefix: String = chars[..start].iter().collect();
        if !prefix.trim_start().starts_with("def") {
            return Err(format!(
                "{}:{}:{} is not a definition -- {:?}",
                site.file, site.line, site.character, line_text
            ));
        }
    }
    Ok(())
}

pub(crate) fn sources_of(root: &Path) -> Vec<PathBuf> {
    walk_files(root)
        .into_iter()
        .filter(|path| {
            let extension = path
                .extension()
                .map(|ext| ext.to_string_lossy().to_string())
                .unwrap_or_default();
            extension == "ex" || extension == "exs"
        })
        .filter(|path| {
            let relative = path.strip_prefix(root).unwrap_or(path);
            !relative.components().any(|part| {
                let text = part.as_os_str().to_string_lossy();
                text.starts_with('.')
                    || text == "_build"
                    || text == "deps"
                    || text == "node_modules"
            })
        })
        .collect()
}

pub(crate) struct WaitState {
    first_seen: Option<Instant>,
    ready: bool,
}

impl WaitState {
    pub(crate) fn new() -> Self {
        WaitState {
            first_seen: None,
            ready: false,
        }
    }
}

fn wait_until_answered(
    server: &mut Server,
    root: &Path,
    site: &CaptureSite,
    tries: usize,
    timeout_secs: f64,
    state: &mut WaitState,
) -> Result<bool, String> {
    if state.first_seen.is_none() {
        state.first_seen = Some(Instant::now());
    }
    let first_seen = state.first_seen.unwrap_or_else(Instant::now);
    let mut previous: Option<Vec<(String, u64, u64)>> = None;
    let mut stable = 0u32;
    for attempt in 0..tries {
        let answer =
            server.references(root, &site.file, site.line, site.character, timeout_secs)?;
        let description = match &answer {
            None => "no response".to_string(),
            Some(hits) => format!("{} reference(s)", hits.len()),
        };
        eprintln!("  attempt {attempt}: {description}");
        if matches!(&answer, Some(hits) if !hits.is_empty()) {
            state.ready = true;
        }
        let warm = first_seen.elapsed() >= Duration::from_secs(SETTLE_SECONDS);
        let settled_value =
            matches!(&answer, Some(hits) if !hits.is_empty()) || state.ready || warm;
        if answer.is_some() && answer == previous && settled_value {
            stable += 1;
            if stable >= 2 {
                return Ok(true);
            }
        } else {
            stable = 0;
        }
        previous = answer;
        if attempt + 1 < tries {
            std::thread::sleep(Duration::from_secs(5));
        }
    }
    Ok(false)
}

fn ask(
    server: &mut Server,
    root: &Path,
    sites: &[CaptureSite],
    results: &mut [Value],
    label: &str,
    timeout_secs: f64,
) -> Result<(), String> {
    for (site, result) in sites.iter().zip(results.iter_mut()) {
        let answer =
            server.references(root, &site.file, site.line, site.character, timeout_secs)?;
        let answer_json = match &answer {
            None => Value::Null,
            Some(hits) => json!(hits
                .iter()
                .map(|(file, line, character)| json!([file, line, character]))
                .collect::<Vec<Value>>()),
        };
        if let Some(object) = result.as_object_mut() {
            object.insert(label.to_string(), answer_json);
        }
        let count = match &answer {
            None => "no answer".to_string(),
            Some(hits) => hits.len().to_string(),
        };
        println!("  {label:<9} {:<26} {count}", site.id);
    }
    Ok(())
}

fn write_oracle(
    out: &Path,
    expert: &str,
    root: &Path,
    source_files: usize,
    results: &[Value],
) -> Result<(), String> {
    let expert_version = std::process::Command::new(expert)
        .arg("--version")
        .output()
        .map(|output| {
            let text = String::from_utf8_lossy(&output.stdout);
            text.trim().lines().last().unwrap_or("").to_string()
        })
        .unwrap_or_default();
    let corpus = root
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let oracle = json!({
        "expert_version": expert_version,
        "corpus": corpus,
        "source_files": source_files,
        "results": results,
    });
    let text = serde_json::to_string_pretty(&oracle).map_err(|e| e.to_string())?;
    std::fs::write(out, format!("{text}\n"))
        .map_err(|e| format!("cannot write {}: {e}", out.display()))
}

pub(crate) fn capture_usage() -> &'static str {
    "usage: harness-bench capture --expert PATH [--bestowen PATH] [options]\n  --expert PATH     oracle server binary (required); spawned with --stdio\n  --bestowen PATH   also record this server binary with --stdio\n  --fixture DIR     Mix project root (default tests/differential/fixture)\n  --sites PATH      probe positions (default tests/differential/sites.json)\n  --out PATH        oracle JSON (default tests/differential/expert-oracle.json)\n  --log PATH        expert stderr log (default /tmp/expert-differential.log)\n  --tries N         settle polls for the first probe (default 40)\n  --timeout SECONDS per-request timeout (default 1800)"
}

pub(crate) fn capture_main(args: &[String]) -> Result<i32, String> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{}", capture_usage());
        return Ok(0);
    }
    let flags = crate::util::parse_flags(
        args,
        &[
            "expert", "bestowen", "fixture", "sites", "out", "log", "tries", "timeout",
        ],
        &[],
    )?;
    let Some(expert) = flags.get_one("expert").filter(|value| !value.is_empty()) else {
        return Err("the following arguments are required: --expert".to_string());
    };
    let bestowen = flags.get_one("bestowen").filter(|value| !value.is_empty());
    let tries: usize = match flags.get_one("tries") {
        None => 40,
        Some(value) => value
            .parse::<usize>()
            .map_err(|_| format!("invalid value for --tries: '{value}'"))?,
    };
    let timeout_secs: f64 = match flags.get_one("timeout") {
        None => 1800.0,
        Some(value) => value
            .parse::<f64>()
            .map_err(|_| format!("invalid value for --timeout: '{value}'"))?,
    };
    let root = absolutize(Path::new(
        &flags
            .get_one("fixture")
            .unwrap_or_else(|| "tests/differential/fixture".to_string()),
    ));
    let sites_path = PathBuf::from(
        flags
            .get_one("sites")
            .unwrap_or_else(|| "tests/differential/sites.json".to_string()),
    );
    let out_path = PathBuf::from(
        flags
            .get_one("out")
            .unwrap_or_else(|| "tests/differential/expert-oracle.json".to_string()),
    );
    let log_path = PathBuf::from(
        flags
            .get_one("log")
            .unwrap_or_else(|| "/tmp/expert-differential.log".to_string()),
    );
    let sites_text = std::fs::read_to_string(&sites_path)
        .map_err(|e| format!("cannot read {}: {e}", sites_path.display()))?;
    let sites_data: Value = serde_json::from_str(&sites_text).map_err(|e| e.to_string())?;
    let probes = sites_data
        .get("probes")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("sites file has no probes list: {}", sites_path.display()))?;
    let definitions = sites_data
        .get("definitions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut sequence: Vec<(&'static str, CaptureSite)> = Vec::new();
    for site in probes {
        sequence.push(("probe", parse_site(site)?));
    }
    for site in &definitions {
        sequence.push(("definition", parse_site(site)?));
    }
    for (kind, site) in &sequence {
        check_position(&root, site, *kind == "probe")?;
    }
    let sources = sources_of(&root);
    let root_name = root
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    println!("{} source file(s) under {root_name}", sources.len());
    let sites_only: Vec<CaptureSite> = sequence.iter().map(|(_, site)| site.clone()).collect();
    let mut results: Vec<Value> = sequence
        .iter()
        .map(|(kind, site)| json!({"kind": kind, "id": site.id}))
        .collect();
    let mut expert_server = Server::spawn(
        &[expert.clone(), "--stdio".to_string()],
        &log_path,
        20,
        IdMode::StringC,
    )?;
    let expert_run = (|| -> Result<(), String> {
        expert_server.initialize(&root, &sources)?;
        let first = sites_only.first().ok_or("sites file has no probes")?;
        let mut state = WaitState::new();
        if !wait_until_answered(
            &mut expert_server,
            &root,
            first,
            tries,
            timeout_secs,
            &mut state,
        )? {
            return Err(format!(
                "expert never answered; the project build did not finish. See {}",
                log_path.display()
            ));
        }
        ask(
            &mut expert_server,
            &root,
            &sites_only,
            &mut results,
            "expert",
            timeout_secs,
        )
    })();
    expert_server.kill();
    expert_run?;
    write_oracle(&out_path, &expert, &root, sources.len(), &results)?;
    if let Some(bestowen_path) = &bestowen {
        let bestowen_log = PathBuf::from("/tmp/bestowen-differential.log");
        let mut ours = Server::spawn(
            &[bestowen_path.clone(), "--stdio".to_string()],
            &bestowen_log,
            20,
            IdMode::StringC,
        )?;
        let ours_run = (|| -> Result<(), String> {
            ours.initialize(&root, &sources)?;
            ask(
                &mut ours,
                &root,
                &sites_only,
                &mut results,
                "bestowen",
                timeout_secs,
            )
        })();
        ours.kill();
        ours_run?;
    }
    write_oracle(&out_path, &expert, &root, sources.len(), &results)?;
    let answered = results.iter().filter(|result| {
        result.get("kind").and_then(Value::as_str) == Some("probe")
            && result.get("expert").is_some_and(|value| !value.is_null())
    });
    let answered_count = answered.clone().count();
    let nonempty_count = answered
        .filter(|result| {
            result
                .get("expert")
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty())
        })
        .count();
    if answered_count > 0 && nonempty_count == 0 {
        eprintln!(
            "UNMEASURABLE: expert returned no references for any of the {answered_count} probes on {root_name}. It cannot index this project, so no parity number from it would mean anything. Refusing to write the oracle."
        );
        let _ = std::fs::remove_file(&out_path);
        return Ok(1);
    }
    println!("wrote {}", out_path.display());
    Ok(0)
}
