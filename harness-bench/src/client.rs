use crate::proc;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum IdMode {
    IntOffset,
    StringC,
}

pub(crate) type Hits = Vec<(String, u64, u64)>;

pub(crate) struct Server {
    writer: Arc<Mutex<ChildStdin>>,
    responses: Arc<Mutex<HashMap<String, Value>>>,
    child: Arc<Mutex<Child>>,
    pid: u32,
    sent: AtomicI64,
    poll: Duration,
    mode: IdMode,
}

fn id_key(id: &Value) -> String {
    serde_json::to_string(id).unwrap_or_else(|_| String::new())
}

impl Server {
    pub(crate) fn spawn(
        argv: &[String],
        log: &Path,
        poll_ms: u64,
        mode: IdMode,
    ) -> Result<Server, String> {
        if argv.is_empty() {
            return Err("empty server command".to_string());
        }
        if let Some(parent) = log.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let stderr = File::create(log)
            .map_err(|e| format!("cannot open server log {}: {e}", log.display()))?;
        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr);
        if std::env::var_os("HEX_OFFLINE").is_none() {
            command.env("HEX_OFFLINE", "1");
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("failed to launch {}: {e}", argv[0]))?;
        let pid = child.id();
        let stdin = child.stdin.take().ok_or("server stdin missing")?;
        let stdout = child.stdout.take().ok_or("server stdout missing")?;
        let writer = Arc::new(Mutex::new(stdin));
        let responses: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::new()));
        let thread_writer = Arc::clone(&writer);
        let thread_responses = Arc::clone(&responses);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Some(message) = proc::read_message(&mut reader) {
                let has_id = message.get("id").is_some();
                let has_method = message.get("method").is_some();
                if has_id && has_method {
                    let reply = json!({
                        "jsonrpc": "2.0",
                        "id": message.get("id").cloned().unwrap_or(Value::Null),
                        "result": null,
                    });
                    if let Ok(mut guarded) = thread_writer.lock() {
                        let _ = proc::write_message(&mut *guarded, &reply);
                    }
                } else if has_id {
                    let key = id_key(message.get("id").unwrap_or(&Value::Null));
                    if let Ok(mut guarded) = thread_responses.lock() {
                        guarded.insert(key, message);
                    }
                } else {
                    proc::note(&message);
                }
            }
        });
        Ok(Server {
            writer,
            responses,
            child: Arc::new(Mutex::new(child)),
            pid,
            sent: AtomicI64::new(0),
            poll: Duration::from_millis(poll_ms),
            mode,
        })
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    pub(crate) fn is_alive(&self) -> bool {
        match self.child.lock() {
            Ok(mut child) => matches!(child.try_wait(), Ok(None)),
            Err(_) => false,
        }
    }

    pub(crate) fn kill(&self) {
        proc::kill_tree(self.pid);
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
        }
    }

    fn raw(&self, value: &Value) -> Result<(), String> {
        let mut guarded = self
            .writer
            .lock()
            .map_err(|_| "server exited; see its stderr log".to_string())?;
        proc::write_message(&mut *guarded, value)
            .map_err(|_| "server exited; see its stderr log".to_string())
    }

    pub(crate) fn request(
        &self,
        method: &str,
        params: Value,
        timeout_secs: f64,
    ) -> Result<Value, String> {
        let sent = self.sent.fetch_add(1, Ordering::Relaxed) + 1;
        let request_id = match self.mode {
            IdMode::IntOffset => json!(1_000_000 + sent),
            IdMode::StringC => json!(format!("c{}", sent)),
        };
        self.raw(&json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": method,
            "params": params,
        }))?;
        let key = id_key(&request_id);
        let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs.max(0.0));
        loop {
            if let Ok(mut guarded) = self.responses.lock() {
                if let Some(response) = guarded.remove(&key) {
                    return Ok(response);
                }
            }
            if !self.is_alive() {
                return Err("server exited; see its stderr log".to_string());
            }
            if Instant::now() >= deadline {
                return Err(format!("timed out waiting for {method}"));
            }
            thread::sleep(self.poll);
        }
    }

    pub(crate) fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.raw(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
    }

    pub(crate) fn initialize(
        &self,
        root: &Path,
        files: &[std::path::PathBuf],
    ) -> Result<Value, String> {
        let uri = format!("file://{}", root.display());
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let result = self.request(
            "initialize",
            json!({
                "processId": null,
                "rootUri": uri,
                "workspaceFolders": [{"uri": uri, "name": name}],
                "capabilities": {},
            }),
            60.0,
        )?;
        self.notify("initialized", json!({}))?;
        for path in files {
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": format!("file://{}", path.display()),
                        "languageId": "elixir",
                        "version": 1,
                        "text": text,
                    }
                }),
            )?;
        }
        Ok(result)
    }
    pub(crate) fn references(
        &self,
        root: &Path,
        file: &str,
        line: u64,
        character: u64,
        timeout_secs: f64,
    ) -> Result<Option<Hits>, String> {
        self.references_impl(root, file, line, character, timeout_secs, false)
    }

    pub(crate) fn references_measured(
        &self,
        root: &Path,
        file: &str,
        line: u64,
        character: u64,
        timeout_secs: f64,
    ) -> Result<Option<Hits>, String> {
        self.references_impl(root, file, line, character, timeout_secs, true)
    }

    fn references_impl(
        &self,
        root: &Path,
        file: &str,
        line: u64,
        character: u64,
        timeout_secs: f64,
        server_error_as_err: bool,
    ) -> Result<Option<Hits>, String> {
        let response = self.request(
            "textDocument/references",
            json!({
                "textDocument": {"uri": format!("file://{}", root.join(file).display())},
                "position": {"line": line, "character": character},
                "context": {"includeDeclaration": false},
            }),
            timeout_secs,
        )?;
        let result = response.get("result").cloned().unwrap_or(Value::Null);
        if server_error_as_err {
            if let Some(error) = response.get("error") {
                return Err(format!("server error for references: {error}"));
            }
        }
        if result.is_null() {
            return Ok(None);
        }
        let Some(items) = result.as_array() else {
            return Ok(None);
        };
        let mut hits = BTreeSet::new();
        for item in items {
            let uri = item.get("uri").and_then(Value::as_str).unwrap_or("");
            let start = item.pointer("/range/start");
            let hit_line = start
                .and_then(|v| v.get("line"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let hit_char = start
                .and_then(|v| v.get("character"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            hits.insert((proc::relative_hit(root, uri), hit_line, hit_char));
        }
        Ok(Some(hits.into_iter().collect()))
    }

    fn positioned(
        &self,
        method: &str,
        root: &Path,
        file: &str,
        line: u64,
        character: u64,
        timeout_secs: f64,
    ) -> Result<Value, String> {
        let response = self.request(
            method,
            json!({
                "textDocument": {"uri": format!("file://{}", root.join(file).display())},
                "position": {"line": line, "character": character},
            }),
            timeout_secs,
        )?;
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    pub(crate) fn definition(
        &self,
        root: &Path,
        file: &str,
        line: u64,
        character: u64,
        timeout_secs: f64,
    ) -> Result<Value, String> {
        self.positioned(
            "textDocument/definition",
            root,
            file,
            line,
            character,
            timeout_secs,
        )
    }

    pub(crate) fn hover(
        &self,
        root: &Path,
        file: &str,
        line: u64,
        character: u64,
        timeout_secs: f64,
    ) -> Result<Value, String> {
        self.positioned(
            "textDocument/hover",
            root,
            file,
            line,
            character,
            timeout_secs,
        )
    }

    pub(crate) fn document_symbol(
        &self,
        root: &Path,
        file: &str,
        timeout_secs: f64,
    ) -> Result<Value, String> {
        let response = self.request(
            "textDocument/documentSymbol",
            json!({
                "textDocument": {"uri": format!("file://{}", root.join(file).display())},
            }),
            timeout_secs,
        )?;
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }
}
