use crate::lsp::{next_arg, path_uri, percentile, read_lossy, sources, Client};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Clone)]
struct Probe {
    file: String,
    line: usize,
    character: usize,
}

struct MeasureArgs {
    corpus: String,
    sites: Option<String>,
    repeats: usize,
    edits: usize,
    binary: String,
    phases: bool,
}

fn position_params(path: &Path, line: usize, character: usize) -> Value {
    serde_json::json!({"textDocument": {"uri": path_uri(path)}, "position": {"line": line, "character": character}, "context": {"includeDeclaration": false}})
}

fn timed(
    client: &mut Client,
    root: &Path,
    probes: &[Probe],
    repeats: usize,
    label: &str,
    method: &str,
    positional: bool,
) -> Result<(), String> {
    let mut samples: Vec<f64> = Vec::new();
    for probe in probes {
        for _repeat in 0..repeats {
            let target = root.join(&probe.file);
            let params = if positional {
                position_params(&target, probe.line, probe.character)
            } else {
                serde_json::json!({"textDocument": {"uri": path_uri(&target)}})
            };
            let started = Instant::now();
            client.request_envelope(method, params)?;
            samples.push(started.elapsed().as_secs_f64() * 1000.0);
        }
    }
    if !samples.is_empty() {
        println!(
            "{:16} n={}  median {:.2} ms  p95 {:.2} ms  max {:.2} ms",
            label,
            samples.len(),
            percentile(&samples, 0.5),
            percentile(&samples, 0.95),
            samples.iter().cloned().fold(0.0f64, f64::max)
        );
    }
    Ok(())
}

fn run_measure(client: &mut Client, args: &MeasureArgs, root: &Path) -> Result<i32, String> {
    let files = sources(root);
    if files.is_empty() {
        return Err(format!("no Elixir sources under {}", root.display()));
    }
    client.initialize(root)?;
    let started = Instant::now();
    for path in &files {
        client.open_file(path)?;
    }
    client.request_envelope("textDocument/references", position_params(&files[0], 0, 0))?;
    let load_ms = started.elapsed().as_secs_f64() * 1000.0;
    let root_name = root
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.display().to_string());
    println!(
        "{}: {} files opened, first answer in {:.0} ms",
        root_name,
        files.len(),
        load_ms
    );
    if args.phases {
        for note in client.drain_notes() {
            println!("  {}", note);
        }
    }
    let Some(sites_path) = &args.sites else {
        println!("no --sites given; load only");
        return Ok(0);
    };
    let sites_text = std::fs::read_to_string(sites_path).map_err(|error| error.to_string())?;
    let sites_value: Value =
        serde_json::from_str(&sites_text).map_err(|error| error.to_string())?;
    let probes: Vec<Probe> = sites_value
        .get("probes")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .map(|item| Probe {
                    file: item
                        .get("file")
                        .and_then(|value| value.as_str())
                        .unwrap_or("")
                        .to_string(),
                    line: item
                        .get("line")
                        .and_then(|value| value.as_u64())
                        .unwrap_or(0) as usize,
                    character: item
                        .get("char")
                        .and_then(|value| value.as_u64())
                        .unwrap_or(0) as usize,
                })
                .collect()
        })
        .unwrap_or_default();
    let mut latencies: Vec<f64> = Vec::new();
    for probe in &probes {
        let target = root.join(&probe.file);
        if !target.is_file() {
            continue;
        }
        for _repeat in 0..args.repeats {
            let started = Instant::now();
            client.request_envelope(
                "textDocument/references",
                position_params(&target, probe.line, probe.character),
            )?;
            latencies.push(started.elapsed().as_secs_f64() * 1000.0);
        }
    }
    if !latencies.is_empty() {
        println!(
            "references warm: n={}  median {:.2} ms  p95 {:.2} ms  max {:.2} ms",
            latencies.len(),
            percentile(&latencies, 0.5),
            percentile(&latencies, 0.95),
            latencies.iter().cloned().fold(0.0f64, f64::max)
        );
    }
    timed(
        client,
        root,
        &probes,
        args.repeats,
        "definition",
        "textDocument/definition",
        true,
    )?;
    timed(
        client,
        root,
        &probes,
        args.repeats,
        "hover",
        "textDocument/hover",
        true,
    )?;
    timed(
        client,
        root,
        &probes,
        args.repeats,
        "documentSymbol",
        "textDocument/documentSymbol",
        false,
    )?;
    let mut editable = Vec::new();
    editable.extend(
        files
            .iter()
            .filter(|path| {
                std::fs::metadata(path)
                    .map(|meta| meta.len() > 0)
                    .unwrap_or(false)
            })
            .cloned(),
    );
    if let (Some(target), Some(first_probe)) = (editable.first(), probes.first()) {
        let base = read_lossy(target);
        let mut edits: Vec<f64> = Vec::new();
        for index in 0..args.edits {
            let suffix = if index % 2 == 0 { "\n" } else { " " };
            client.edit(target, &format!("{}{}", base, suffix), 100 + index as i64)?;
            let started = Instant::now();
            client.request_envelope(
                "textDocument/references",
                position_params(
                    &root.join(&first_probe.file),
                    first_probe.line,
                    first_probe.character,
                ),
            )?;
            edits.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        if !edits.is_empty() {
            println!(
                "warm edit + query: n={}  median {:.2} ms  p95 {:.2} ms  max {:.2} ms",
                edits.len(),
                percentile(&edits, 0.5),
                percentile(&edits, 0.95),
                edits.iter().cloned().fold(0.0f64, f64::max)
            );
        }
    }
    for note in client.shutdown_session() {
        println!("  {}", note);
    }
    Ok(0)
}

pub fn main(args: &[String]) -> i32 {
    let mut parsed = MeasureArgs {
        corpus: String::new(),
        sites: None,
        repeats: 3,
        edits: 15,
        binary: "target/release/bestowen".to_string(),
        phases: false,
    };
    let mut have_corpus = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--sites" => match next_arg(args, &mut index, "--sites") {
                Ok(value) => parsed.sites = Some(value),
                Err(error) => {
                    eprintln!("{}", error);
                    return 2;
                }
            },
            "--repeats" => match next_arg(args, &mut index, "--repeats") {
                Ok(value) => match value.parse::<usize>() {
                    Ok(number) => parsed.repeats = number,
                    Err(_) => {
                        eprintln!("invalid --repeats value: {}", value);
                        return 2;
                    }
                },
                Err(error) => {
                    eprintln!("{}", error);
                    return 2;
                }
            },
            "--edits" => match next_arg(args, &mut index, "--edits") {
                Ok(value) => match value.parse::<usize>() {
                    Ok(number) => parsed.edits = number,
                    Err(_) => {
                        eprintln!("invalid --edits value: {}", value);
                        return 2;
                    }
                },
                Err(error) => {
                    eprintln!("{}", error);
                    return 2;
                }
            },
            "--binary" => match next_arg(args, &mut index, "--binary") {
                Ok(value) => parsed.binary = value,
                Err(error) => {
                    eprintln!("{}", error);
                    return 2;
                }
            },
            "--phases" => parsed.phases = true,
            "--help" | "-h" => {
                println!("usage: bestowen-lsp measure CORPUS [--sites PATH] [--repeats N] [--edits N] [--binary PATH] [--phases]");
                return 0;
            }
            other if other.starts_with("--") => {
                eprintln!("measure: unknown argument {}", other);
                return 2;
            }
            other => {
                if have_corpus {
                    eprintln!("measure: unexpected argument {}", other);
                    return 2;
                }
                parsed.corpus = other.to_string();
                have_corpus = true;
            }
        }
        index += 1;
    }
    if !have_corpus {
        eprintln!("usage: bestowen-lsp measure CORPUS [--sites PATH] [--repeats N] [--edits N] [--binary PATH] [--phases]");
        return 2;
    }
    let root = PathBuf::from(&parsed.corpus);
    if !root.is_dir() {
        eprintln!("no such corpus: {}", root.display());
        return 2;
    }
    let argv = vec![parsed.binary.clone(), "--stdio".to_string()];
    let mut client = match Client::spawn(&argv, Duration::from_secs(300)) {
        Ok(client) => client,
        Err(error) => {
            eprintln!("{}", error);
            return 1;
        }
    };
    let code_before = sources(&root).is_empty();
    if code_before {
        eprintln!("no Elixir sources under {}", root.display());
        return 2;
    }
    match run_measure(&mut client, &parsed, &root) {
        Ok(code) => {
            if code == 0 {
                client.cleanup();
            }
            code
        }
        Err(error) => {
            eprintln!("{}", error);
            client.cleanup();
            1
        }
    }
}
