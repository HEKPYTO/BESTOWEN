use crate::lsp::{frame_value, path_uri, run_capture_timeout, sources_ex, Bytes, Client};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const SERVER: &str = "target/release/bestowen";
const CLI: &str = "target/release/bestowen-cli";

fn cases() -> Vec<(String, Bytes, bool)> {
    let initialize = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"capabilities": {}}});
    let initialized_then = |request: serde_json::Value| {
        let mut bytes = frame_value(&initialize);
        bytes.extend_from_slice(&frame_value(
            &serde_json::json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
        ));
        bytes.extend_from_slice(&frame_value(&request));
        bytes
    };
    let mut valid_then_garbage = frame_value(&initialize);
    valid_then_garbage.extend_from_slice(b"\xff\xfe garbage");
    vec![
        (
            "garbage bytes".to_string(),
            b"this is not lsp at all\r\n\r\n".to_vec(),
            false,
        ),
        (
            "no content-length".to_string(),
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\r\n\r\n".to_vec(),
            false,
        ),
        (
            "truncated header".to_string(),
            b"Content-Length: 999\r\n\r\n{\"jsonrpc\"".to_vec(),
            true,
        ),
        ("null byte".to_string(), b"\x00\x00\x00\x00".to_vec(), true),
        ("valid then garbage".to_string(), valid_then_garbage, true),
        (
            "params null".to_string(),
            initialized_then(
                serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "textDocument/documentSymbol", "params": null}),
            ),
            true,
        ),
        (
            "params wrong type".to_string(),
            initialized_then(
                serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "textDocument/documentSymbol", "params": "nope"}),
            ),
            true,
        ),
        (
            "params omitted".to_string(),
            initialized_then(
                serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "textDocument/documentSymbol"}),
            ),
            true,
        ),
        (
            "unknown method".to_string(),
            frame_value(
                &serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "no/such/method", "params": {}}),
            ),
            true,
        ),
    ]
}

fn cli_cases(failures: &mut Vec<String>) {
    let corpus = "tests/differential/fixture";
    let cases: Vec<(&str, Vec<String>, i32)> = vec![
        (
            "index",
            vec![
                CLI.to_string(),
                "index".to_string(),
                "/nope/nope".to_string(),
            ],
            2,
        ),
        (
            "index a file",
            vec![
                CLI.to_string(),
                "index".to_string(),
                format!("{}/mix.exs", corpus),
            ],
            2,
        ),
        (
            "check",
            vec![
                CLI.to_string(),
                "check".to_string(),
                "/nope/nope".to_string(),
            ],
            2,
        ),
        (
            "parse missing",
            vec![CLI.to_string(), "parse".to_string(), "/nope.ex".to_string()],
            2,
        ),
        (
            "parse binary",
            vec![CLI.to_string(), "parse".to_string(), "/bin/ls".to_string()],
            2,
        ),
        (
            "parse empty",
            vec![
                CLI.to_string(),
                "parse".to_string(),
                "/dev/null".to_string(),
            ],
            0,
        ),
        (
            "references bad pos",
            vec![
                CLI.to_string(),
                "references".to_string(),
                corpus.to_string(),
                "nonsense".to_string(),
            ],
            2,
        ),
        (
            "references unknown file",
            vec![
                CLI.to_string(),
                "references".to_string(),
                corpus.to_string(),
                "lib/zzz.ex:1:1".to_string(),
            ],
            2,
        ),
        (
            "sites missing",
            vec![
                CLI.to_string(),
                "sites".to_string(),
                "/nope/nope".to_string(),
            ],
            2,
        ),
    ];
    for (label, argv, want) in cases {
        let done = run_capture_timeout(&argv, Duration::from_secs(60));
        if done.timed_out {
            failures.push(format!("cli {}: HUNG", label));
            continue;
        }
        let err = done.stderr.trim();
        if err.contains("panicked") {
            failures.push(format!("cli {}: panicked", label));
        } else if done.code != Some(want) {
            failures.push(format!(
                "cli {}: exit {}, expected {}",
                label,
                done.code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "None".to_string()),
                want
            ));
        } else if want != 0 && err.is_empty() {
            failures.push(format!(
                "cli {}: failed with no message, which is indistinguishable from a crash",
                label
            ));
        }
    }
}

pub fn check_server_case(
    binary: &str,
    args: &[&str],
    env: Option<(&str, &str)>,
    label: &str,
    payload: &[u8],
    expect_alive: bool,
) -> Option<String> {
    let mut command = Command::new(binary);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some((key, value)) = env {
        command.env(key, value);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return Some(format!("server {label}: spawn failed {error}")),
    };
    let mut stdin_handle = child.stdin.take();
    if let Some(stdin) = stdin_handle.as_mut() {
        let _ = stdin.write_all(payload);
        let _ = stdin.flush();
    }
    if expect_alive {
        thread::sleep(Duration::from_millis(600));
        if !matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill();
            let _ = child.wait();
            return Some(format!("server {label}: exited on input it should have absorbed -- a malformed request must not end the session"));
        }
        drop(stdin_handle.take());
    }

    let mut stderr_handle = child.stderr.take();
    let stderr_thread = thread::spawn(move || {
        let mut bytes = Bytes::new();
        if let Some(handle) = stderr_handle.as_mut() {
            let _ = handle.read_to_end(&mut bytes);
        }
        bytes
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut hung = false;
    loop {
        match child.try_wait() {
            Ok(Some(_status)) => break,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => {
                hung = true;
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    drop(stdin_handle.take());
    if hung {
        let _ = stderr_thread.join();
        return Some(if expect_alive {
            format!("server {label}: HUNG after answering")
        } else {
            format!("server {label}: still running on framing it cannot recover from; the spec says exit")
        });
    }
    let stderr_bytes = stderr_thread.join().unwrap_or_default();
    let text = String::from_utf8_lossy(&stderr_bytes);
    if text.contains("panicked") {
        return Some(format!("server {label}: panicked"));
    }
    None
}

fn server_cases(failures: &mut Vec<String>) {
    for (label, payload, expect_alive) in cases() {
        if let Some(failure) =
            check_server_case(SERVER, &["--stdio"], None, &label, &payload, expect_alive)
        {
            failures.push(failure);
        }
    }
}

fn load_case(failures: &mut Vec<String>) {
    let root_raw = PathBuf::from("tests/differential/fixture");
    let root = std::fs::canonicalize(&root_raw).unwrap_or(root_raw);
    let files = sources_ex(&root, None);
    if files.is_empty() {
        failures.push("load: no fixture files to drive".to_string());
        return;
    }
    let argv = vec![SERVER.to_string(), "--stdio".to_string()];
    let mut client = match Client::spawn(&argv, Duration::from_secs(30)) {
        Ok(client) => client,
        Err(error) => {
            failures.push(format!("load: {}", error));
            return;
        }
    };
    if let Err(error) = client.initialize(&root) {
        failures.push(format!("load: {}", error));
        client.cleanup();
        return;
    }
    for path in &files {
        if let Err(error) = client.open_file(path) {
            failures.push(format!("load: {}", error));
            client.cleanup();
            return;
        }
    }
    let sent: Vec<i64> = (200..600).collect();
    for id in &sent {
        let file = &files[(*id as usize) % files.len()];
        let _ = client.request_with_id(
            *id,
            "textDocument/documentSymbol",
            serde_json::json!({"textDocument": {"uri": path_uri(file)}}),
        );
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if sent.iter().all(|id| client.has_reply(*id)) {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let missing: Vec<i64> = sent
        .iter()
        .cloned()
        .filter(|id| !client.has_reply(*id))
        .collect();
    let mut empty: Vec<i64> = Vec::new();
    for id in &sent {
        if let Some(reply) = client.take_reply(*id) {
            let truthy = reply
                .get("result")
                .map(crate::lsp::is_truthy)
                .unwrap_or(false);
            if !truthy {
                empty.push(*id);
            }
        }
    }
    let alive = client.alive();
    client.kill();
    if !missing.is_empty() {
        failures.push(format!(
            "load: {} of {} interleaved requests were never answered, first is id {}",
            missing.len(),
            sent.len(),
            missing[0]
        ));
    }
    if !empty.is_empty() {
        failures.push(format!("load: {} interleaved requests came back empty although every fixture file declares symbols", empty.len()));
    }
    if !alive {
        failures.push("load: the server did not survive the burst".to_string());
    }
}

pub fn main(args: &[String]) -> i32 {
    if args.first().map(|value| value.as_str()) == Some("--selftest") {
        println!("selftest: this harness has no oracle of its own -- it asserts that the binaries do not crash, hang or panic, which is checked by running them, not by inspecting this file");
        return 0;
    }
    let mut failures: Vec<String> = Vec::new();
    cli_cases(&mut failures);
    server_cases(&mut failures);
    load_case(&mut failures);
    for failure in &failures {
        eprintln!("  FAIL {}", failure);
    }
    let total = cases().len() + 9 + 1;
    println!(
        "  {} malformed inputs across the CLI and the server, {} failures",
        total,
        failures.len()
    );
    if failures.is_empty() {
        0
    } else {
        1
    }
}
