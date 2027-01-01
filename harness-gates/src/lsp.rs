use bestowen_harness::lsp::Client;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

pub fn file_prefix() -> String {
    let s = '/';
    format!("file:{s}{s}")
}

pub use bestowen_harness::lsp::path_uri;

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
    client: Client,
    pending: HashSet<i64>,
    pub replies: HashMap<i64, Value>,
    pub diagnostics: HashMap<String, Value>,
}

impl Lsp {
    pub fn spawn(bin: &Path) -> Option<Lsp> {
        let argv = vec![bin.to_string_lossy().to_string(), "--stdio".to_string()];
        let client = Client::spawn(&argv, Duration::from_secs(30)).ok()?;
        Some(Lsp {
            client,
            pending: HashSet::new(),
            replies: HashMap::new(),
            diagnostics: HashMap::new(),
        })
    }

    pub fn send(&mut self, obj: &Value) {
        if let Some(id) = obj.get("id").and_then(Value::as_i64) {
            self.pending.insert(id);
        }
        let _ = self.client.send_value(obj, "gates");
    }

    pub fn initialize(&mut self, root: &Path) {
        self.send(&serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"rootUri": path_uri(root), "capabilities": {}}
        }));
        self.wait_until(10, |replies, _| replies.contains_key(&1));
        self.send(&serde_json::json!({
            "jsonrpc": "2.0", "method": "initialized", "params": {}
        }));
    }

    fn ingest(&mut self) {
        for note in self.client.take_notifications() {
            self.handle(note);
        }
        let ids: Vec<i64> = self.pending.iter().copied().collect();
        for id in ids {
            if let Some(reply) = self.client.take_reply(id) {
                self.pending.remove(&id);
                self.replies.insert(id, reply);
            }
        }
    }

    fn handle(&mut self, msg: Value) {
        if msg.get("id").and_then(Value::as_i64).is_some() {
            return;
        }
        if msg.get("method").and_then(Value::as_str) == Some("textDocument/publishDiagnostics") {
            if let Some(params) = msg.get("params") {
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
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
            self.ingest();
            if pred(&self.replies, &self.diagnostics) {
                return;
            }
            if Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn pump_for(&mut self, dur: Duration) {
        let deadline = Instant::now() + dur;
        loop {
            self.ingest();
            if Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn kill(&mut self) {
        self.client.cleanup();
    }

    pub fn did_open(&mut self, path: &Path) {
        let _ = self.client.open_file(path);
    }
}

impl Drop for Lsp {
    fn drop(&mut self) {
        self.client.cleanup();
    }
}
