use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

pub fn file_prefix() -> String {
    let s = '/';
    format!("file:{s}{s}")
}

pub fn path_uri(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut out = file_prefix();
    if !text.starts_with('/') {
        out.push('/');
    }
    for &b in text.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'/' | b'-'
                    | b'.'
                    | b'_'
                    | b'~'
                    | b':'
                    | b'@'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
            );
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn uri_to_path_str(uri: &str) -> String {
    let prefix = file_prefix();
    uri.strip_prefix(&prefix).unwrap_or(uri).to_string()
}

pub fn loc_parts(v: &Value) -> (String, Option<i64>, Option<i64>) {
    let uri = v
        .get("uri")
        .and_then(|x| x.as_str())
        .or_else(|| v.get("targetUri").and_then(|x| x.as_str()))
        .unwrap_or("")
        .to_string();
    let span = v.get("range").or_else(|| v.get("targetSelectionRange"));
    let line = span
        .and_then(|r| r.get("start"))
        .and_then(|s| s.get("line"))
        .and_then(|x| x.as_i64());
    let character = span
        .and_then(|r| r.get("start"))
        .and_then(|s| s.get("character"))
        .and_then(|x| x.as_i64());
    (uri, line, character)
}

pub fn result_object(v: &Value) -> Option<&Value> {
    match v {
        Value::Object(_) => Some(v),
        Value::Array(items) => items.first(),
        _ => None,
    }
}

pub struct Lsp {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Value>,
    pub replies: HashMap<i64, Value>,
    pub diagnostics: HashMap<String, Value>,
}

impl Lsp {
    pub fn spawn(bin: &Path) -> Option<Lsp> {
        let mut child = Command::new(bin)
            .arg("--stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take()?;
        let (tx, rx) = channel::<Value>();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut content_length: usize = 0;
                let mut header_line = String::new();
                loop {
                    header_line.clear();
                    match reader.read_line(&mut header_line) {
                        Ok(0) => return,
                        Ok(_) => {}
                        Err(_) => return,
                    }
                    if header_line == "\r\n" || header_line == "\n" || header_line.is_empty() {
                        break;
                    }
                    let lower = header_line.to_ascii_lowercase();
                    if let Some(rest) = lower.strip_prefix("content-length:") {
                        content_length = rest.trim().parse().unwrap_or(0);
                    }
                }
                if content_length == 0 {
                    continue;
                }
                let mut body = vec![0u8; content_length];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                if let Ok(value) = serde_json::from_slice::<Value>(&body) {
                    if tx.send(value).is_err() {
                        return;
                    }
                }
            }
        });
        Some(Lsp {
            child,
            stdin,
            rx,
            replies: HashMap::new(),
            diagnostics: HashMap::new(),
        })
    }

    pub fn send(&mut self, obj: &Value) {
        if let Some(stdin) = self.stdin.as_mut() {
            let body = serde_json::to_string(obj).unwrap_or_default();
            let frame = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
            let _ = stdin.write_all(frame.as_bytes());
            let _ = stdin.flush();
        }
    }

    pub fn initialize(&mut self, root: &Path) {
        self.send(&serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"rootUri": path_uri(root), "capabilities": {}}
        }));
        self.send(&serde_json::json!({
            "jsonrpc": "2.0", "method": "initialized", "params": {}
        }));
    }

    fn handle(&mut self, msg: Value) {
        if let Some(id) = msg.get("id").and_then(|x| x.as_i64()) {
            self.replies.insert(id, msg);
            return;
        }
        if msg.get("method").and_then(|x| x.as_str()) == Some("textDocument/publishDiagnostics") {
            if let Some(params) = msg.get("params") {
                let uri = params
                    .get("uri")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let diags = params.get("diagnostics").cloned().unwrap_or(Value::Null);
                self.diagnostics.insert(uri, diags);
            }
        }
    }

    pub fn wait_until<F>(&mut self, timeout_secs: u64, pred: F)
    where
        F: Fn(&HashMap<i64, Value>, &HashMap<String, Value>) -> bool,
    {
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        loop {
            if pred(&self.replies, &self.diagnostics) {
                return;
            }
            match self.rx.recv_timeout(Duration::from_millis(10)) {
                Ok(msg) => self.handle(msg),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if Instant::now() >= deadline {
                return;
            }
        }
    }

    pub fn pump_for(&mut self, dur: Duration) {
        let deadline = Instant::now() + dur;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return;
            }
            match self
                .rx
                .recv_timeout(remaining.min(Duration::from_millis(20)))
            {
                Ok(msg) => self.handle(msg),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    pub fn did_open(&mut self, path: &Path) {
        let text = std::fs::read_to_string(path).unwrap_or_else(|_| {
            let bytes = std::fs::read(path).unwrap_or_default();
            String::from_utf8_lossy(&bytes).into_owned()
        });
        self.send(&serde_json::json!({
            "jsonrpc": "2.0", "method": "textDocument/didOpen",
            "params": {"textDocument": {"uri": path_uri(path), "languageId": "elixir", "version": 1, "text": text}}
        }));
    }
}

impl Drop for Lsp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
