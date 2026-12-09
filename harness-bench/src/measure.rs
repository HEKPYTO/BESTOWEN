use crate::client::{IdMode, Server};
use crate::proc;
use crate::stats::{median, percentile};
use crate::util::Site;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Record {
    pub(crate) command: Vec<String>,
    pub(crate) cold_ms: Vec<f64>,
    pub(crate) answered_ms: Vec<f64>,
    pub(crate) asked: u64,
    pub(crate) answered: u64,
    pub(crate) empty: u64,
    pub(crate) null: u64,
    pub(crate) errors: u64,
    pub(crate) cold_asked: u64,
    pub(crate) cold_empty: u64,
    pub(crate) cold_null: u64,
    pub(crate) cold_timeouts: u64,
    pub(crate) cold_rounds_done: u64,
    pub(crate) error: Option<String>,
    pub(crate) timed_out: bool,
    pub(crate) load_before: Option<f64>,
    pub(crate) load_after: Option<f64>,
    pub(crate) elapsed_s: f64,
    pub(crate) samples: Vec<Vec<Option<f64>>>,
    pub(crate) rss_kb: Option<u64>,
    pub(crate) peak_rss_kb: Option<u64>,
    pub(crate) cpu_time_s: Option<f64>,
    pub(crate) concurrent: Option<Value>,
}

impl Record {
    pub(crate) fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("command".to_string(), json!(self.command));
        map.insert("cold_ms".to_string(), json!(self.cold_ms));
        map.insert("answered_ms".to_string(), json!(self.answered_ms));
        map.insert("asked".to_string(), json!(self.asked));
        map.insert("answered".to_string(), json!(self.answered));
        map.insert("empty".to_string(), json!(self.empty));
        map.insert("null".to_string(), json!(self.null));
        map.insert("errors".to_string(), json!(self.errors));
        map.insert("cold_asked".to_string(), json!(self.cold_asked));
        map.insert("cold_empty".to_string(), json!(self.cold_empty));
        map.insert("cold_null".to_string(), json!(self.cold_null));
        map.insert("cold_timeouts".to_string(), json!(self.cold_timeouts));
        map.insert("cold_rounds_done".to_string(), json!(self.cold_rounds_done));
        map.insert(
            "error".to_string(),
            self.error.clone().map(Value::String).unwrap_or(Value::Null),
        );
        map.insert("timed_out".to_string(), json!(self.timed_out));
        map.insert(
            "load_before".to_string(),
            self.load_before.map(|v| json!(v)).unwrap_or(Value::Null),
        );
        map.insert("load_after".to_string(), json!(self.load_after));
        map.insert("elapsed_s".to_string(), json!(self.elapsed_s));
        map.insert("samples".to_string(), json!(self.samples));
        map.insert("rss_kb".to_string(), json!(self.rss_kb));
        map.insert("warm_p50_ms".to_string(), json!(median(&self.answered_ms)));
        map.insert(
            "warm_p95_ms".to_string(),
            json!(percentile(&self.answered_ms, 0.95)),
        );
        map.insert("peak_rss_kb".to_string(), json!(self.peak_rss_kb));
        map.insert("cpu_time_s".to_string(), json!(self.cpu_time_s));
        map.insert(
            "concurrent".to_string(),
            self.concurrent.clone().unwrap_or(Value::Null),
        );
        Value::Object(map)
    }
}

fn spawn_server(
    argv: &[String],
    log: &Path,
    deadline: Instant,
    expired: Arc<AtomicBool>,
) -> Result<(Server, Arc<AtomicBool>), String> {
    let server = Server::spawn(argv, log, 1, IdMode::IntOffset)?;
    let pid = server.pid();
    let cancel = Arc::new(AtomicBool::new(false));
    let thread_cancel = Arc::clone(&cancel);
    thread::spawn(move || {
        let now = Instant::now();
        if deadline > now {
            thread::sleep(deadline - now);
        }
        if !thread_cancel.load(Ordering::Relaxed) {
            expired.store(true, Ordering::Relaxed);
            proc::kill_tree(pid);
        }
    });
    Ok((server, cancel))
}

fn stop_server(server: &Server, cancel: &AtomicBool) -> (Option<u64>, Option<f64>) {
    let rss = proc::rss_kb(server.pid());
    let cpu = proc::cpu_time_s(server.pid());
    cancel.store(true, Ordering::Relaxed);
    server.kill();
    (rss, cpu)
}

fn note_stop(record: &mut Record, server: &Server, cancel: &AtomicBool) {
    let (rss, cpu) = stop_server(server, cancel);
    if rss.is_some() {
        record.rss_kb = rss;
    }
    record.cpu_time_s = cpu;
}

fn apply_peak(record: &mut Record, peak: &Mutex<u64>) {
    if let Ok(guarded) = peak.lock() {
        if *guarded > 0 {
            record.peak_rss_kb = Some(*guarded);
        }
    }
}

fn finish_sampling(
    record: &mut Record,
    peak: &Arc<Mutex<u64>>,
    stop: &AtomicBool,
    handle: &mut Option<thread::JoinHandle<()>>,
) {
    stop.store(true, Ordering::Relaxed);
    if let Some(handle) = handle.take() {
        let _ = handle.join();
    }
    apply_peak(record, peak);
}

fn run_concurrent(
    server: &Server,
    root: &Path,
    sites: &[Site],
    clients: u32,
    repeats: u32,
) -> Value {
    let barrier = Arc::new(Barrier::new(clients as usize));
    let results = thread::scope(|scope| {
        let mut handles = Vec::new();
        for client in 0..clients {
            let barrier = Arc::clone(&barrier);
            handles.push(scope.spawn(move || {
                barrier.wait();
                let mut asked = 0u64;
                let mut answered = 0u64;
                let mut errors = 0u64;
                let mut empty = 0u64;
                let mut null = 0u64;
                let mut latencies = Vec::new();
                for _ in 0..repeats {
                    for site in sites {
                        asked += 1;
                        let began = Instant::now();
                        match server.references_measured(
                            root,
                            &site.file,
                            site.line,
                            site.character,
                            60.0,
                        ) {
                            Ok(Some(hits)) if !hits.is_empty() => {
                                answered += 1;
                                latencies.push(began.elapsed().as_secs_f64() * 1000.0);
                            }
                            Ok(Some(_)) => empty += 1,
                            Ok(None) => null += 1,
                            Err(_) => errors += 1,
                        }
                    }
                }
                (
                    client, asked, answered, errors, empty, null, false, latencies,
                )
            }));
        }
        let mut out = Vec::new();
        for (id, handle) in handles.into_iter().enumerate() {
            match handle.join() {
                Ok(row) => out.push(row),
                Err(_) => out.push((id as u32, 0, 0, 1, 0, 0, true, Vec::new())),
            }
        }
        out
    });
    let mut per_client = Vec::new();
    let mut asked = 0u64;
    let mut answered = 0u64;
    let mut errors = 0u64;
    let mut empty = 0u64;
    let mut null_count = 0u64;
    let mut all = Vec::new();
    for (client, c_asked, c_answered, c_errors, c_empty, c_null, panicked, latencies) in &results {
        asked += *c_asked;
        answered += *c_answered;
        errors += *c_errors;
        empty += *c_empty;
        null_count += *c_null;
        all.extend(latencies.iter().cloned());
        per_client.push(json!({
            "client": client,
            "asked": c_asked,
            "answered": c_answered,
            "errors": c_errors,
            "empty": c_empty,
            "null": c_null,
            "panicked": panicked,
            "p50_ms": median(latencies),
            "p95_ms": percentile(latencies, 0.95),
            "values_ms": latencies,
        }));
    }
    json!({
        "clients": clients,
        "repeats_per_client": repeats,
        "probes_per_pass": sites.len(),
        "asked": asked,
        "answered": answered,
        "errors": errors,
        "empty": empty,
        "null": null_count,
        "p50_ms": median(&all),
        "p95_ms": percentile(&all, 0.95),
        "per_client": per_client,
    })
}

fn wait_ready(
    server: &mut Server,
    root: &Path,
    sites: &[Site],
    timeout_secs: f64,
    began: Instant,
    record: &mut Record,
) -> Option<f64> {
    if sites.is_empty() {
        return None;
    }
    let deadline = began + Duration::from_secs_f64(timeout_secs.max(0.0));
    let mut position = 0usize;
    while Instant::now() < deadline {
        for offset in 0..sites.len() {
            let site = &sites[(position + offset) % sites.len()];
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .as_secs_f64();
            if remaining <= 0.0 {
                return None;
            }
            record.cold_asked += 1;
            match server.references_measured(
                root,
                &site.file,
                site.line,
                site.character,
                remaining.min(60.0),
            ) {
                Err(_) => {
                    record.cold_timeouts += 1;
                    if !server.is_alive() {
                        return None;
                    }
                }
                Ok(Some(hits)) if !hits.is_empty() => {
                    return Some(began.elapsed().as_secs_f64());
                }
                Ok(Some(_)) => record.cold_empty += 1,
                Ok(None) => record.cold_null += 1,
            }
        }
        position += sites.len();
        thread::sleep(Duration::from_millis(200));
    }
    None
}

fn up(
    server: &mut Server,
    root: &Path,
    files: &[PathBuf],
    sites: &[Site],
    deadline: Instant,
    began: Instant,
    record: &mut Record,
) -> Result<Option<f64>, String> {
    server.initialize(root, files)?;
    let timeout = deadline.saturating_duration_since(began).as_secs_f64();
    Ok(wait_ready(server, root, sites, timeout, began, record))
}

fn finalize(record: &mut Record, started: Instant, timeout: u64, files_len: usize, log: &Path) {
    record.elapsed_s = started.elapsed().as_secs_f64();
    record.timed_out = record.elapsed_s >= timeout as f64;
    if record.timed_out && record.cold_ms.is_empty() {
        record.error = Some(format!(
            "TIMEOUT after {timeout}s with {files_len} files open; no non-empty answer -- see {}",
            log.display()
        ));
    }
    record.load_after = proc::load1();
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn measure(
    argv: &[String],
    root: &Path,
    files: &[PathBuf],
    sites: &[Site],
    cold_rounds: u32,
    warm_repeats: u32,
    log: &Path,
    timeout: u64,
    concurrent_clients: u32,
    concurrent_repeats: u32,
) -> Record {
    let mut record = Record {
        command: argv.to_vec(),
        load_before: proc::load1(),
        ..Record::default()
    };
    let started = Instant::now();
    let deadline = started + Duration::from_secs(timeout);
    let expired = Arc::new(AtomicBool::new(false));
    let began = Instant::now();
    let (mut server, cancel) = match spawn_server(argv, log, deadline, Arc::clone(&expired)) {
        Ok(pair) => pair,
        Err(error) => {
            record.error = Some(error);
            finalize(&mut record, started, timeout, files.len(), log);
            return record;
        }
    };
    let mut cancel = cancel;
    let current_pid = Arc::new(AtomicU32::new(server.pid()));
    let sample_stop = Arc::new(AtomicBool::new(false));
    let peak = Arc::new(Mutex::new(0u64));
    let mut sampler_handle = {
        let current_pid = Arc::clone(&current_pid);
        let sample_stop = Arc::clone(&sample_stop);
        let peak = Arc::clone(&peak);
        Some(thread::spawn(move || {
            while !sample_stop.load(Ordering::Relaxed) {
                let pid = current_pid.load(Ordering::Relaxed);
                if pid != 0 {
                    if let Some(rss) = proc::rss_kb(pid) {
                        if let Ok(mut guarded) = peak.lock() {
                            if rss > *guarded {
                                *guarded = rss;
                            }
                        }
                    }
                }
                thread::sleep(Duration::from_millis(25));
            }
        }))
    };
    match up(
        &mut server,
        root,
        files,
        sites,
        deadline,
        began,
        &mut record,
    ) {
        Err(error) => {
            record.error = Some(error);
            note_stop(&mut record, &server, &cancel);
            finish_sampling(&mut record, &peak, &sample_stop, &mut sampler_handle);
            finalize(&mut record, started, timeout, files.len(), log);
            return record;
        }
        Ok(None) => {
            record.error = Some(format!(
                "cold start 1 of {cold_rounds}: no non-empty answer within {timeout}s; the engine never finished building -- see {}",
                log.display()
            ));
            record.samples = Vec::new();
            note_stop(&mut record, &server, &cancel);
            finish_sampling(&mut record, &peak, &sample_stop, &mut sampler_handle);
            finalize(&mut record, started, timeout, files.len(), log);
            return record;
        }
        Ok(Some(ready)) => {
            record.cold_ms.push(ready * 1000.0);
            record.cold_rounds_done = 1;
        }
    }
    let mut failed = false;
    for round in 1..cold_rounds {
        note_stop(&mut record, &server, &cancel);
        let began = Instant::now();
        let spawned = spawn_server(argv, log, deadline, Arc::clone(&expired));
        let (new_server, new_cancel) = match spawned {
            Ok(pair) => pair,
            Err(error) => {
                record.error = Some(error);
                failed = true;
                break;
            }
        };
        server = new_server;
        cancel = new_cancel;
        current_pid.store(server.pid(), Ordering::Relaxed);
        match up(
            &mut server,
            root,
            files,
            sites,
            deadline,
            began,
            &mut record,
        ) {
            Err(error) => {
                record.error = Some(error);
                failed = true;
                break;
            }
            Ok(None) => {
                record.error = Some(format!(
                    "cold start {} of {cold_rounds}: no non-empty answer within {timeout}s",
                    round + 1
                ));
                failed = true;
                break;
            }
            Ok(Some(ready)) => {
                record.cold_ms.push(ready * 1000.0);
                record.cold_rounds_done = u64::from(round + 1);
            }
        }
    }
    if failed {
        note_stop(&mut record, &server, &cancel);
        finish_sampling(&mut record, &peak, &sample_stop, &mut sampler_handle);
        finalize(&mut record, started, timeout, files.len(), log);
        return record;
    }
    let mut stop = false;
    for _ in 0..warm_repeats {
        if stop {
            break;
        }
        let mut row = Vec::new();
        for site in sites {
            if Instant::now() > deadline {
                record.error = Some(format!(
                    "warm pass reached the {timeout}s deadline after {} of {warm_repeats} repeats",
                    record.samples.len()
                ));
                stop = true;
                break;
            }
            let began = Instant::now();
            match server.references_measured(root, &site.file, site.line, site.character, 60.0) {
                Err(error) => {
                    record.error = Some(error);
                    record.errors += 1;
                    stop = true;
                    break;
                }
                Ok(answer) => {
                    let elapsed = began.elapsed().as_secs_f64() * 1000.0;
                    let answered = matches!(&answer, Some(hits) if !hits.is_empty());
                    let is_null = answer.is_none();
                    row.push(if answered { Some(elapsed) } else { None });
                    record.asked += 1;
                    if answered {
                        record.answered += 1;
                        record.answered_ms.push(elapsed);
                    } else if is_null {
                        record.null += 1;
                    } else {
                        record.empty += 1;
                    }
                }
            }
        }
        if !stop {
            record.samples.push(row);
        }
    }
    if concurrent_clients > 0 && !stop {
        record.concurrent = Some(run_concurrent(
            &server,
            root,
            sites,
            concurrent_clients,
            concurrent_repeats,
        ));
    }
    note_stop(&mut record, &server, &cancel);
    finish_sampling(&mut record, &peak, &sample_stop, &mut sampler_handle);
    finalize(&mut record, started, timeout, files.len(), log);
    record
}
