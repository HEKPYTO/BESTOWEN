use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub type Bytes = Vec<u8>;

const MAX_PENDING_NOTIFICATIONS: usize = 4096;

pub fn frame_bytes(body: &[u8]) -> Bytes {
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out
}

pub fn frame_value(value: &Value) -> Bytes {
    let body = serde_json::to_vec(value).unwrap_or_default();
    frame_bytes(&body)
}

pub fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    }
}

pub fn path_uri(path: &Path) -> String {
    let abs = absolute_path(path);
    let text = abs.to_string_lossy();
    let mut out = String::from("file://");
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b':' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{:02X}", byte)),
        }
    }
    out
}

pub fn read_lossy(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => String::new(),
    }
}

fn collect_sources(dir: &Path, root: &Path, include_exs: bool, out: &mut Vec<PathBuf>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort_by_key(|path| path.to_string_lossy().into_owned());
    for path in paths {
        if path.is_dir() {
            collect_sources(&path, root, include_exs, out);
        } else if path.is_file() {
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("");
            if extension != "ex" && !(include_exs && extension == "exs") {
                continue;
            }
            let relative = path.strip_prefix(root).unwrap_or(&path);
            if relative
                .components()
                .any(|part| part.as_os_str().to_string_lossy().starts_with('.'))
            {
                continue;
            }
            let full = path.to_string_lossy();
            if full.contains("/_build/")
                || full.contains("/deps/")
                || full.contains("/node_modules/")
            {
                continue;
            }
            out.push(path);
        }
    }
}

pub fn sources(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect_sources(root, root, true, &mut out);
    out.sort_by_key(|path| path.to_string_lossy().into_owned());
    out
}

pub fn sources_ex(root: &Path, limit: Option<usize>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect_sources(root, root, false, &mut out);
    out.sort_by_key(|path| path.to_string_lossy().into_owned());
    if let Some(limit) = limit {
        out.truncate(limit);
    }
    out
}

pub fn percentile(values: &[f64], q: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut ordered = values.to_vec();
    ordered.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let index = ((ordered.len() as f64) * q) as usize;
    ordered[index.min(ordered.len() - 1)]
}

pub fn rss_mib(pid: u32) -> Option<f64> {
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let first = text.split_whitespace().next()?;
    first.parse::<f64>().ok().map(|value| value / 1024.0)
}

pub fn fmt_g(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e15 {
        format!("{:.0}", value)
    } else {
        format!("{}", value)
    }
}

pub fn fmt_opt_float_py(value: Option<f64>) -> String {
    match value {
        None => "None".to_string(),
        Some(number) if number == number.trunc() => format!("{:.1}", number),
        Some(number) => format!("{}", number),
    }
}

pub fn py_bool(value: bool) -> &'static str {
    if value {
        "True"
    } else {
        "False"
    }
}

pub fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_i64() || number.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

pub fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|value| value != 0.0).unwrap_or(false),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

pub fn status_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return -signal;
        }
    }
    -1
}

pub fn id_key(value: &Value) -> String {
    match value {
        Value::String(text) => format!("s:{}", text),
        Value::Number(number) => format!("n:{}", number),
        other => format!("v:{}", other),
    }
}

pub fn next_arg(args: &[String], index: &mut usize, flag: &str) -> Result<String, String> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("{} requires a value", flag))
}
pub struct Capture {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

pub fn run_capture_timeout(argv: &[String], timeout: Duration) -> Capture {
    let spawned = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            return Capture {
                code: None,
                stdout: String::new(),
                stderr: error.to_string(),
                timed_out: false,
            }
        }
    };
    let mut stdout_handle = child.stdout.take();
    let mut stderr_handle = child.stderr.take();
    let stdout_thread = thread::spawn(move || {
        let mut bytes = Bytes::new();
        if let Some(handle) = stdout_handle.as_mut() {
            let _ = handle.read_to_end(&mut bytes);
        }
        bytes
    });
    let stderr_thread = thread::spawn(move || {
        let mut bytes = Bytes::new();
        if let Some(handle) = stderr_handle.as_mut() {
            let _ = handle.read_to_end(&mut bytes);
        }
        bytes
    });
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status_code(status)),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => {
                timed_out = true;
                let _ = child.kill();
                match child.wait() {
                    Ok(status) => break Some(status_code(status)),
                    Err(_) => break None,
                }
            }
        }
    };
    let stdout_bytes = stdout_thread.join().unwrap_or_default();
    let stderr_bytes = stderr_thread.join().unwrap_or_default();
    Capture {
        code,
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        timed_out,
    }
}

enum WriteJob {
    Bytes(Bytes, mpsc::Sender<Result<(), String>>),
    Close(mpsc::Sender<()>),
}

pub struct Client {
    child: std::process::Child,
    process_id: u32,
    writer: Option<mpsc::Sender<WriteJob>>,
    replies: Arc<Mutex<HashMap<String, Value>>>,
    notifications: Arc<Mutex<Vec<Value>>>,
    stderr_lines: Arc<Mutex<Vec<String>>>,
    stderr_done: Arc<AtomicBool>,
    pub next_id: i64,
    pub timeout: Duration,
    exit_code: Option<i32>,
}
impl Client {
    pub fn spawn(argv: &[String], timeout: Duration) -> Result<Client, String> {
        if argv.is_empty() {
            return Err("empty server command".to_string());
        }
        let mut child = Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("spawn {}: {}", argv[0], error))?;
        let process_id = child.id();
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "server stdin missing".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "server stdout missing".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "server stderr missing".to_string())?;
        let (writer_tx, writer_rx) = mpsc::channel::<WriteJob>();
        let reader_tx = writer_tx.clone();
        thread::spawn(move || {
            let receiver = writer_rx;
            while let Ok(job) = receiver.recv() {
                match job {
                    WriteJob::Bytes(bytes, ack) => {
                        let result = stdin
                            .write_all(&bytes)
                            .and_then(|_| stdin.flush())
                            .map_err(|error| error.to_string());
                        let _ = ack.send(result);
                    }
                    WriteJob::Close(ack) => {
                        drop(stdin);
                        let _ = ack.send(());
                        break;
                    }
                }
            }
        });
        let replies: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::new()));
        let reader_replies = replies.clone();
        let notifications: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let reader_notifications = notifications.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut length: Option<usize> = None;
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) => return,
                        Ok(_) => {}
                        Err(_) => return,
                    }
                    let text = line.trim();
                    if text.is_empty() {
                        break;
                    }
                    if text.to_ascii_lowercase().starts_with("content-length:") {
                        if let Some((_, value)) = text.split_once(':') {
                            length = value.trim().parse::<usize>().ok();
                        }
                    }
                }
                let Some(length) = length else { continue };
                let mut body = vec![0u8; length];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                let message: Value = match serde_json::from_slice(&body) {
                    Ok(message) => message,
                    Err(_) => return,
                };
                if message.get("id").is_some() && message.get("method").is_some() {
                    let reply = serde_json::json!({"jsonrpc": "2.0", "id": message["id"].clone(), "result": null});
                    let (ack_tx, _ack_rx) = mpsc::channel::<Result<(), String>>();
                    let _ = reader_tx.send(WriteJob::Bytes(frame_value(&reply), ack_tx));
                } else if let Some(id) = message.get("id") {
                    if let Ok(mut map) = reader_replies.lock() {
                        map.insert(id_key(id), message);
                    }
                } else if message.get("method").is_some() {
                    if let Ok(mut queue) = reader_notifications.lock() {
                        if queue.len() >= MAX_PENDING_NOTIFICATIONS {
                            queue.remove(0);
                        }
                        queue.push(message);
                    }
                }
            }
        });
        let stderr_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let stderr_done = Arc::new(AtomicBool::new(false));
        let thread_lines = stderr_lines.clone();
        let thread_done = stderr_done.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            loop {
                let mut line: Bytes = Vec::new();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => break,
                }
                let trimmed = String::from_utf8_lossy(&line).trim().to_string();
                if !trimmed.is_empty() {
                    if let Ok(mut lines) = thread_lines.lock() {
                        lines.push(trimmed);
                    }
                }
            }
            thread_done.store(true, Ordering::SeqCst);
        });
        Ok(Client {
            child,
            process_id,
            writer: Some(writer_tx),
            replies,
            notifications,
            stderr_lines,
            stderr_done,
            next_id: 0,
            timeout,
            exit_code: None,
        })
    }

    pub fn pid(&self) -> u32 {
        self.process_id
    }

    pub fn poll_exit(&mut self) -> Option<i32> {
        if let Some(code) = self.exit_code {
            return Some(code);
        }
        match self.child.try_wait() {
            Ok(Some(status)) => {
                let code = status_code(status);
                self.exit_code = Some(code);
                Some(code)
            }
            _ => None,
        }
    }

    pub fn alive(&mut self) -> bool {
        self.poll_exit().is_none()
    }

    pub fn wait_exit(&mut self, timeout: Duration) -> Option<i32> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(code) = self.poll_exit() {
                return Some(code);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
    }

    pub fn cleanup(&mut self) {
        if self.alive() {
            self.kill();
        }
        let _ = self.wait_exit(Duration::from_secs(5));
    }

    pub fn close_stdin(&mut self) {
        if let Some(tx) = self.writer.take() {
            let (ack_tx, ack_rx) = mpsc::channel::<()>();
            let _ = tx.send(WriteJob::Close(ack_tx));
            let _ = ack_rx.recv_timeout(Duration::from_secs(2));
        }
    }
    pub fn send_bytes(&mut self, bytes: &[u8], label: &str) -> Result<(), String> {
        let tx = match self.writer.as_ref() {
            Some(tx) => tx.clone(),
            None => return Err(format!("send failed for {}: stdin closed", label)),
        };
        let (ack_tx, ack_rx) = mpsc::channel::<Result<(), String>>();
        tx.send(WriteJob::Bytes(bytes.to_vec(), ack_tx))
            .map_err(|_| format!("send failed for {}", label))?;
        match ack_rx.recv_timeout(self.timeout) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(format!("send failed for {}: {}", label, error)),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
                "timeout after {:.0}s sending {} (server stopped reading stdin)",
                self.timeout.as_secs_f64(),
                label
            )),
            Err(_) => Err(format!("send failed for {}", label)),
        }
    }

    pub fn send_value(&mut self, value: &Value, label: &str) -> Result<(), String> {
        self.send_bytes(&frame_value(value), label)
    }

    pub fn await_reply(
        &mut self,
        id: i64,
        label: &str,
        timeout: Duration,
    ) -> Result<Value, String> {
        let key = format!("n:{}", id);
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(mut map) = self.replies.lock() {
                if let Some(reply) = map.remove(&key) {
                    drop(map);
                    let _ = self.take_notifications();
                    return Ok(reply);
                }
            }
            if let Some(code) = self.poll_exit() {
                return Err(format!(
                    "server exited rc={} awaiting {} id={}",
                    code, label, id
                ));
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "timeout after {:.0}s awaiting {} id={}",
                    timeout.as_secs_f64(),
                    label,
                    id
                ));
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn request_envelope_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let payload =
            serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send_value(&payload, method)?;
        self.await_reply(id, method, timeout)
    }

    pub fn request_envelope(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let timeout = self.timeout;
        self.request_envelope_timeout(method, params, timeout)
    }

    pub fn request_with_id(&mut self, id: i64, method: &str, params: Value) -> Result<(), String> {
        let payload =
            serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send_value(&payload, method)
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let payload = serde_json::json!({"jsonrpc": "2.0", "method": method, "params": params});
        self.send_value(&payload, method)
    }

    pub fn has_reply(&self, id: i64) -> bool {
        let key = format!("n:{}", id);
        self.replies
            .lock()
            .map(|map| map.contains_key(&key))
            .unwrap_or(false)
    }

    pub fn take_reply(&self, id: i64) -> Option<Value> {
        let key = format!("n:{}", id);
        self.replies
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&key))
    }

    pub fn take_notifications(&self) -> Vec<Value> {
        self.notifications
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default()
    }

    pub fn initialize(&mut self, root: &Path) -> Result<Value, String> {
        let params =
            serde_json::json!({"processId": null, "rootUri": path_uri(root), "capabilities": {}});
        let timeout = std::cmp::max(self.timeout, Duration::from_secs(60));
        let response = self.request_envelope_timeout("initialize", params, timeout)?;
        let _ = self.notify("initialized", serde_json::json!({}));
        Ok(response)
    }

    pub fn open_file_text(&mut self, path: &Path, text: &str, version: i64) -> Result<(), String> {
        self.notify("textDocument/didOpen", serde_json::json!({"textDocument": {"uri": path_uri(path), "languageId": "elixir", "version": version, "text": text}}))
    }

    pub fn open_file(&mut self, path: &Path) -> Result<(), String> {
        let text = read_lossy(path);
        self.open_file_text(path, &text, 1)
    }

    pub fn edit(&mut self, path: &Path, text: &str, version: i64) -> Result<(), String> {
        self.notify("textDocument/didChange", serde_json::json!({"textDocument": {"uri": path_uri(path), "version": version}, "contentChanges": [{"text": text}]}))
    }

    pub fn shutdown_session(&mut self) -> Vec<String> {
        let _ = self.request_envelope("shutdown", serde_json::json!({}));
        let _ = self.notify("exit", serde_json::json!({}));
        let _ = self.wait_exit(Duration::from_secs(10));
        self.wait_stderr();
        self.drain_notes()
    }

    pub fn drain_notes(&mut self) -> Vec<String> {
        match self.stderr_lines.lock() {
            Ok(mut lines) => std::mem::take(&mut *lines),
            Err(_) => Vec::new(),
        }
    }

    pub fn wait_stderr(&self) {
        if self.stderr_done.load(Ordering::SeqCst) {
            return;
        }
        let limit = if self.exit_code.is_some() {
            Duration::from_secs(1)
        } else {
            Duration::from_millis(50)
        };
        let deadline = Instant::now() + limit;
        while !self.stderr_done.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn stderr_text(&self) -> String {
        self.wait_stderr();
        match self.stderr_lines.lock() {
            Ok(lines) => lines.join("\n"),
            Err(_) => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn awaiting_a_reply_drops_queued_notifications() {
        let notification = frame_value(&serde_json::json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {"uri": "file:///a.ex", "diagnostics": []},
        }));
        let reply = frame_value(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": null,
        }));
        let argv = vec![
            "sh".to_string(),
            "-c".to_string(),
            "printf '%s' \"$1\"; printf '%s' \"$2\"; cat >/dev/null".to_string(),
            "sh".to_string(),
            String::from_utf8(notification).expect("notification frame"),
            String::from_utf8(reply).expect("reply frame"),
        ];
        let mut client = Client::spawn(&argv, Duration::from_secs(5)).expect("fake server");
        let response = client.request_envelope("test", serde_json::json!({}));
        assert!(response.is_ok(), "a framed reply must arrive: {response:?}");
        assert!(
            client.take_notifications().is_empty(),
            "awaiting a reply must drain queued notifications"
        );
        client.cleanup();
    }
}
