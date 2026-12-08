use crate::lsp::{
    frame_value, next_arg, path_uri, read_lossy, rss_mib, sources_ex, type_name, Client,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

const OVERSIZED_FRAME_BYTES: usize = 8 * 1024 * 1024;

fn is_keyword(name: &str) -> bool {
    matches!(
        name,
        "def"
            | "defp"
            | "defmacro"
            | "defmacrop"
            | "do"
            | "end"
            | "if"
            | "unless"
            | "fn"
            | "quote"
            | "defmodule"
            | "defprotocol"
            | "defimpl"
            | "defstruct"
            | "alias"
            | "import"
            | "require"
            | "use"
            | "else"
            | "rescue"
            | "catch"
            | "after"
            | "case"
            | "cond"
            | "try"
            | "receive"
            | "and"
            | "or"
            | "not"
            | "in"
            | "when"
    )
}

pub fn profile_value(name: &str) -> Value {
    match name {
        "vscode" => {
            serde_json::json!({"clientInfo": {"name": "Visual Studio Code", "version": "1.95.0"}, "capabilities": {"textDocument": {"synchronization": {"didSave": true}, "references": {"dynamicRegistration": true}, "definition": {"dynamicRegistration": true, "linkSupport": true}, "hover": {"contentFormat": ["markdown", "plaintext"]}, "documentSymbol": {"dynamicRegistration": true, "symbolKind": {"valueSet": [12]}}, "publishDiagnostics": {"relatedInformation": true}}, "workspace": {"workspaceFolders": true}}})
        }
        "neovim" => {
            serde_json::json!({"capabilities": {"textDocument": {"references": {"dynamicRegistration": true}, "hover": {"contentFormat": ["markdown", "plaintext"]}, "definition": {"dynamicRegistration": true}, "documentSymbol": {"dynamicRegistration": true}}, "workspace": {"workspaceFolders": true}}})
        }
        "emacs" => {
            serde_json::json!({"capabilities": {"textDocument": {"hover": {"contentFormat": ["markdown"]}, "references": {}, "definition": {}, "documentSymbol": {}}, "workspace": {"workspaceFolders": true}}})
        }
        _ => serde_json::json!({"capabilities": {}}),
    }
}

pub fn profile_names() -> Vec<String> {
    vec![
        "emacs".to_string(),
        "minimal".to_string(),
        "neovim".to_string(),
        "vscode".to_string(),
    ]
}

fn char_pos(line: &str, byte_index: usize) -> usize {
    line[..byte_index.min(line.len())].chars().count()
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

fn call_candidates(path: &Path, max_candidates: usize) -> Vec<(usize, usize, String)> {
    let text = match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => return Vec::new(),
    };
    let mut found = Vec::new();
    for (lineno, line) in text.lines().enumerate() {
        for (character, name) in call_matches(line) {
            if !is_keyword(&name) {
                found.push((lineno, character, name));
                if found.len() >= max_candidates {
                    return found;
                }
            }
        }
    }
    found
}

fn is_position(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Object(map)) => {
            map.get("line").and_then(|item| item.as_u64()).is_some()
                && map
                    .get("character")
                    .and_then(|item| item.as_u64())
                    .is_some()
        }
        _ => false,
    }
}

fn is_range(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Object(_)) => {
            is_position(value.and_then(|item| item.get("start")))
                && is_position(value.and_then(|item| item.get("end")))
        }
        _ => false,
    }
}

fn is_location(value: &Value) -> bool {
    value
        .get("uri")
        .and_then(|item| item.as_str())
        .map(|uri| uri.starts_with("file://"))
        .unwrap_or(false)
        && is_range(value.get("range"))
}

fn shape_problem(kind: &str, result: Option<&Value>) -> Option<String> {
    let is_null = match result {
        None => true,
        Some(Value::Null) => true,
        Some(_) => false,
    };
    let result = result.cloned().unwrap_or(Value::Null);
    match kind {
        "documentSymbol" => {
            if is_null {
                return Some("null (file should declare symbols)".to_string());
            }
            let Some(items) = result.as_array() else {
                return Some(format!("not a list: {}", type_name(&result)));
            };
            for entry in items {
                if !entry.is_object()
                    || entry.get("name").and_then(|value| value.as_str()).is_none()
                {
                    return Some("symbol without a string name".to_string());
                }
                if !is_range(entry.get("range")) {
                    return Some("symbol without a valid range/location".to_string());
                }
                if let Some(kind_value) = entry.get("kind") {
                    if kind_value.as_i64().is_none() && kind_value.as_u64().is_none() {
                        return Some("symbol kind is not an integer".to_string());
                    }
                }
            }
            None
        }
        "definition" => {
            if is_null {
                return Some("null (no definition found)".to_string());
            }
            let entries: Vec<Value> = match &result {
                Value::Array(items) => items.clone(),
                other => vec![other.clone()],
            };
            for entry in &entries {
                if is_location(entry) {
                    continue;
                }
                if entry
                    .get("targetUri")
                    .and_then(|value| value.as_str())
                    .is_some()
                    && is_range(entry.get("targetRange"))
                {
                    continue;
                }
                return Some("definition entry is neither a Location nor a link".to_string());
            }
            None
        }
        "references" => {
            if is_null {
                return Some("null (no references found)".to_string());
            }
            let Some(items) = result.as_array() else {
                return Some(format!("not a list: {}", type_name(&result)));
            };
            for entry in items {
                if !is_location(entry) {
                    return Some("reference entry is not a Location".to_string());
                }
            }
            None
        }
        "hover" => {
            if is_null {
                return Some("null (no hover found)".to_string());
            }
            if !result.is_object() {
                return Some(format!("not an object: {}", type_name(&result)));
            }
            let contents = result.get("contents").cloned().unwrap_or(Value::Null);
            match &contents {
                Value::String(_) => None,
                Value::Array(items) => {
                    for item in items {
                        if item.get("value").and_then(|value| value.as_str()).is_none() {
                            return Some("hover contents entry without a string value".to_string());
                        }
                    }
                    None
                }
                Value::Object(_) => {
                    let kind_ok = match contents.get("kind") {
                        None => true,
                        Some(value) => {
                            matches!(value.as_str(), Some("markdown") | Some("plaintext"))
                        }
                    };
                    if contents
                        .get("value")
                        .and_then(|value| value.as_str())
                        .is_some()
                        && kind_ok
                    {
                        None
                    } else {
                        Some("hover contents is neither string nor marked string".to_string())
                    }
                }
                _ => Some("hover contents is neither string nor marked string".to_string()),
            }
        }
        other => Some(format!("unknown kind {}", other)),
    }
}

struct Report {
    checks: Vec<(String, String, bool, String)>,
}

impl Report {
    fn new() -> Report {
        Report { checks: Vec::new() }
    }

    fn add(&mut self, section: &str, name: &str, ok: bool, detail: &str) -> bool {
        self.checks.push((
            section.to_string(),
            name.to_string(),
            ok,
            detail.to_string(),
        ));
        let mark = if ok { "PASS" } else { "FAIL" };
        if detail.is_empty() {
            println!("{} {}/{}", mark, section, name);
        } else {
            println!("{} {}/{} -- {}", mark, section, name, detail);
        }
        ok
    }

    fn failed_count(&self) -> usize {
        self.checks.iter().filter(|check| !check.2).count()
    }

    fn summary(&self) {
        let mut sections: Vec<String> = Vec::new();
        for check in &self.checks {
            if !sections.contains(&check.0) {
                sections.push(check.0.clone());
            }
        }
        for section in &sections {
            let rows: Vec<(String, String, bool, String)> = self
                .checks
                .iter()
                .filter(|check| &check.0 == section)
                .cloned()
                .collect();
            let bad = rows.iter().filter(|check| !check.2).count();
            println!(
                "section {}: {}/{} pass",
                section,
                rows.len() - bad,
                rows.len()
            );
        }
        println!(
            "conformance: {}/{} checks pass",
            self.checks.len() - self.failed_count(),
            self.checks.len()
        );
        println!(
            "conformance: {}",
            if self.failed_count() == 0 {
                "PASS"
            } else {
                "FAIL"
            }
        );
    }
}
struct Harness {
    argv: Vec<String>,
    root: PathBuf,
    timeout: f64,
    report: Report,
    probe: Option<PathBuf>,
}

fn pick_probe(root: &Path) -> Option<PathBuf> {
    for path in sources_ex(root, Some(60)) {
        let text = read_lossy(&path);
        if text.contains("defmodule") && !call_candidates(&path, 1).is_empty() {
            return Some(path);
        }
    }
    sources_ex(root, Some(1)).into_iter().next()
}

impl Harness {
    fn probe_path(&self) -> PathBuf {
        self.probe.clone().unwrap_or_default()
    }

    fn candidates(&self, limit: usize) -> Vec<(PathBuf, usize, usize)> {
        let mut out = Vec::new();
        let mut files: Vec<PathBuf> = Vec::new();
        if let Some(probe) = &self.probe {
            files.push(probe.clone());
        }
        for path in sources_ex(&self.root, Some(6)) {
            if Some(&path) != self.probe.as_ref() {
                files.push(path);
            }
        }
        for path in files {
            for (line, character, _name) in call_candidates(&path, 40) {
                out.push((path.clone(), line, character));
                if out.len() >= limit {
                    return out;
                }
            }
        }
        out
    }

    fn spawn(&self) -> Result<Client, String> {
        let mut client =
            Client::spawn(&self.argv, Duration::from_secs_f64(self.timeout.max(0.001)))?;
        client.next_id = 1_000_000;
        Ok(client)
    }

    fn initialize_params(&self, profile: &str) -> Value {
        let mut params = profile_value(profile);
        if let Some(object) = params.as_object_mut() {
            object.insert("processId".to_string(), Value::Null);
            object.insert("rootUri".to_string(), Value::String(path_uri(&self.root)));
            if profile != "minimal" {
                let root_name = self
                    .root
                    .file_name()
                    .map(|value| value.to_string_lossy().into_owned())
                    .unwrap_or_default();
                object.insert(
                    "workspaceFolders".to_string(),
                    serde_json::json!([{"uri": path_uri(&self.root), "name": root_name}]),
                );
            }
        }
        params
    }

    fn initialize(&self, client: &mut Client, profile: &str) -> Result<Value, String> {
        let timeout = Duration::from_secs_f64(self.timeout.max(60.0));
        client.request_envelope_timeout("initialize", self.initialize_params(profile), timeout)
    }

    fn capabilities_problem(&self, resp: &Value) -> Option<String> {
        if !resp.is_object() || resp.get("error").is_some() {
            let shown = resp.get("error").cloned().unwrap_or(Value::Null);
            return Some(format!("error reply: {}", shown));
        }
        if resp.get("jsonrpc").and_then(|value| value.as_str()) != Some("2.0")
            || resp.get("result").is_none()
        {
            return Some("response is not a JSON-RPC result envelope".to_string());
        }
        let result = &resp["result"];
        if !result.is_object() {
            return Some("initialize result is not an object".to_string());
        }
        let caps = match result.get("capabilities") {
            Some(value) if value.is_object() => value,
            _ => return Some("initialize result has no capabilities object".to_string()),
        };
        for provider in [
            "definitionProvider",
            "referencesProvider",
            "hoverProvider",
            "documentSymbolProvider",
        ] {
            let value = caps.get(provider).cloned().unwrap_or(Value::Null);
            if !crate::lsp::is_truthy(&value) {
                return Some(format!(
                    "capabilities.{} missing or falsy: {}",
                    provider, value
                ));
            }
        }
        if let Some(sync) = caps.get("textDocumentSync") {
            if !sync.is_number() && !sync.is_object() {
                return Some("capabilities.textDocumentSync has a bad type".to_string());
            }
        }
        None
    }

    fn open_probe(&self, client: &mut Client, path: &Path) {
        let text = read_lossy(path);
        let _ = client.notify("textDocument/didOpen", serde_json::json!({"textDocument": {"uri": path_uri(path), "languageId": "elixir", "version": 1, "text": text}}));
    }

    fn start_session(&self, profile: &str) -> Result<Client, String> {
        let mut client = self.spawn()?;
        let resp = self.initialize(&mut client, profile)?;
        if let Some(problem) = self.capabilities_problem(&resp) {
            client.cleanup();
            return Err(problem);
        }
        let _ = client.notify("initialized", serde_json::json!({}));
        let probe = self.probe_path();
        self.open_probe(&mut client, &probe);
        Ok(client)
    }

    fn valid_symbol(&self, client: &mut Client, path: &Path) -> Result<Value, String> {
        let resp = client.request_envelope(
            "textDocument/documentSymbol",
            serde_json::json!({"textDocument": {"uri": path_uri(path)}}),
        )?;
        if let Some(error) = resp.get("error") {
            return Err(format!("documentSymbol error: {}", error));
        }
        let result = resp.get("result").cloned().unwrap_or(Value::Null);
        if let Some(problem) = shape_problem("documentSymbol", Some(&result)) {
            if problem == "null (file should declare symbols)" {
                return Err("documentSymbol returned null".to_string());
            }
            if result == serde_json::json!([]) {
                return Ok(result);
            }
            return Err(format!("documentSymbol shape: {}", problem));
        }
        Ok(result)
    }

    fn valid_after(&self, client: &mut Client) -> Result<String, String> {
        let probe = self.probe_path();
        let symbols = self.valid_symbol(client, &probe)?;
        let count = symbols.as_array().map(|items| items.len()).unwrap_or(0);
        Ok(format!("valid documentSymbol answered ({} symbols)", count))
    }

    fn feature(&mut self, client: &mut Client, section: &str, feature: &str) {
        let mut tried = 0usize;
        let mut last = "no candidate positions".to_string();
        for (path, line, character) in self.candidates(25) {
            tried += 1;
            let mut params = serde_json::json!({"textDocument": {"uri": path_uri(&path)}, "position": {"line": line, "character": character}});
            if feature == "references" {
                params["context"] = serde_json::json!({"includeDeclaration": true});
            }
            let resp = match client.request_envelope(&format!("textDocument/{}", feature), params) {
                Ok(resp) => resp,
                Err(error) => {
                    last = error;
                    continue;
                }
            };
            if let Some(error) = resp.get("error") {
                last = format!("error {}", error);
                continue;
            }
            if shape_problem(feature, resp.get("result")).is_none() {
                let file_name = path
                    .file_name()
                    .map(|value| value.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.report.add(
                    section,
                    feature,
                    true,
                    &format!(
                        "{}:{}:{} after {} null/bad tries",
                        file_name,
                        line,
                        character,
                        tried - 1
                    ),
                );
                return;
            }
            let problem = shape_problem(feature, resp.get("result")).unwrap_or_default();
            last = problem;
        }
        self.report.add(
            section,
            feature,
            false,
            &format!("no legal non-null answer in {} tries ({})", tried, last),
        );
    }

    fn run_profiles(&mut self, profiles: &[String]) {
        for profile in profiles {
            let section = format!("profile/{}", profile);
            let mut client: Option<Client> = None;
            let outcome: Result<(), String> = (|| {
                let mut spawned = self.spawn()?;
                let resp = self.initialize(&mut spawned, profile)?;
                let problem = self.capabilities_problem(&resp);
                self.report.add(
                    &section,
                    "initialize",
                    problem.is_none(),
                    &problem
                        .clone()
                        .unwrap_or_else(|| "capabilities carry all four providers".to_string()),
                );
                client = Some(spawned);
                if problem.is_some() {
                    return Ok(());
                }
                let active = client.as_mut().unwrap();
                let _ = active.notify("initialized", serde_json::json!({}));
                let probe = self.probe_path();
                self.open_probe(active, &probe);
                let symbols = self.valid_symbol(active, &probe)?;
                let count = symbols.as_array().map(|items| items.len()).unwrap_or(0);
                let probe_name = probe
                    .file_name()
                    .map(|value| value.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.report.add(
                    &section,
                    "documentSymbol",
                    count > 0,
                    &format!("{} symbols in {}", count, probe_name),
                );
                self.feature(active, &section, "references");
                self.feature(active, &section, "definition");
                self.feature(active, &section, "hover");
                let edited = format!("{}\n# lsp-conformance edit\n", read_lossy(&probe));
                let _ = active.notify("textDocument/didChange", serde_json::json!({"textDocument": {"uri": path_uri(&probe), "version": 2}, "contentChanges": [{"text": edited}]}));
                let symbols = self.valid_symbol(active, &probe)?;
                let count = symbols.as_array().map(|items| items.len()).unwrap_or(0);
                self.report.add(
                    &section,
                    "didChange",
                    count > 0,
                    &format!("still {} symbols after edit", count),
                );
                let _ = active.notify(
                    "textDocument/didClose",
                    serde_json::json!({"textDocument": {"uri": path_uri(&probe)}}),
                );
                let resp = active.request_envelope("shutdown", Value::Null)?;
                let result_shown = resp.get("result").cloned().unwrap_or(Value::Null);
                let error_shown = resp.get("error").cloned().unwrap_or(Value::Null);
                let ok = resp.get("error").is_none() && result_shown.is_null();
                self.report.add(
                    &section,
                    "shutdown",
                    ok,
                    &format!("result={} error={}", result_shown, error_shown),
                );
                let _ = active.notify("exit", Value::Null);
                let rc = active.wait_exit(Duration::from_secs(10));
                self.report.add(
                    &section,
                    "exit",
                    rc == Some(0),
                    &format!(
                        "rc={}",
                        rc.map(|code| code.to_string())
                            .unwrap_or_else(|| "None".to_string())
                    ),
                );
                Ok(())
            })();
            if let Err(error) = outcome {
                self.report.add(&section, "lifecycle", false, &error);
            }
            if let Some(mut owned) = client {
                owned.cleanup();
            }
        }
    }
    fn framing_case(&mut self, label: &str, payload: &[u8], close_after: bool) {
        let mut clients: Vec<Client> = Vec::new();
        let outcome: Result<(), String> = (|| {
            let mut client = self.start_session("minimal")?;
            let _ = client.send_bytes(payload, "raw");
            let (exited, detail_exit) = if close_after {
                thread::sleep(Duration::from_millis(500));
                let mut exited = client.wait_exit(Duration::ZERO);
                if exited.is_none() {
                    client.close_stdin();
                    exited = client.wait_exit(Duration::from_secs(10));
                }
                let detail = format!(
                    "after stdin close rc={}",
                    exited
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "None".to_string())
                );
                (exited, detail)
            } else {
                let exited = client.wait_exit(Duration::from_secs(2));
                let detail = format!(
                    "rc={}",
                    exited
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "None".to_string())
                );
                (exited, detail)
            };
            let panic = client.stderr_text().contains("panicked");
            if let Some(code) = exited {
                let clean = code >= 0 && !panic;
                clients.push(client);
                let mut restarted = self.start_session("minimal")?;
                let valid = self.valid_after(&mut restarted);
                clients.push(restarted);
                let (detail, valid_ok) = match valid {
                    Ok(detail) => (detail, true),
                    Err(error) => (error, false),
                };
                self.report.add(
                    "malformed",
                    label,
                    clean && valid_ok,
                    &format!(
                        "clean exit {} panic={}; restarted: {}",
                        detail_exit, panic, detail
                    ),
                );
                return Ok(());
            }
            clients.push(client);
            if panic {
                self.report
                    .add("malformed", label, false, "server panicked on stderr");
                return Ok(());
            }
            let active = clients.last_mut().unwrap();
            match self.valid_after(active) {
                Ok(detail) => self.report.add(
                    "malformed",
                    label,
                    true,
                    &format!("absorbed (still running); {}", detail),
                ),
                Err(error) => self.report.add(
                    "malformed",
                    label,
                    false,
                    &format!("still running but no valid answer after: {}", error),
                ),
            };
            Ok(())
        })();
        if let Err(error) = outcome {
            self.report.add("malformed", label, false, &error);
        }
        for mut owned in clients {
            owned.cleanup();
        }
    }

    fn error_then_valid(
        &mut self,
        label: &str,
        action: &str,
        allowed_codes: &[i64],
        before_init: bool,
    ) {
        let mut owned_client: Option<Client> = None;
        let outcome: Result<(), String> = (|| {
            let mut client = if before_init {
                self.spawn()?
            } else {
                self.start_session("minimal")?
            };
            let resp = match action {
                "before-init" => {
                    let probe = self.probe_path();
                    client.request_envelope(
                        "textDocument/documentSymbol",
                        serde_json::json!({"textDocument": {"uri": path_uri(&probe)}}),
                    )?
                }
                "dup-init" => client
                    .request_envelope("initialize", serde_json::json!({"capabilities": {}}))?,
                "unknown-method" => {
                    client.request_envelope("conformance/noSuchMethod", serde_json::json!({}))?
                }
                _ => client.request_envelope(
                    "textDocument/documentSymbol",
                    Value::String("nope".to_string()),
                )?,
            };
            let mut code_text = "None".to_string();
            let mut code_value: Option<i64> = None;
            if let Some(error) = resp.get("error") {
                if let Some(code) = error.get("code").and_then(|value| {
                    value
                        .as_i64()
                        .or_else(|| value.as_u64().map(|number| number as i64))
                }) {
                    code_value = Some(code);
                    code_text = code.to_string();
                } else if let Some(code) = error.get("code") {
                    code_text = format!("{}", code);
                }
            }
            let mut ok_code = code_value
                .map(|code| allowed_codes.contains(&code))
                .unwrap_or(false);
            if before_init {
                let init = self.initialize(&mut client, "minimal")?;
                if self.capabilities_problem(&init).is_some() {
                    ok_code = false;
                    code_text = format!("{} (then initialize failed)", code_text);
                } else {
                    let _ = client.notify("initialized", serde_json::json!({}));
                    let probe = self.probe_path();
                    self.open_probe(&mut client, &probe);
                }
            }
            let valid = self.valid_after(&mut client);
            owned_client = Some(client);
            let (detail, valid_ok) = match valid {
                Ok(detail) => (detail, true),
                Err(error) => (error, false),
            };
            self.report.add(
                "malformed",
                label,
                ok_code && valid_ok,
                &format!("error code={}; {}", code_text, detail),
            );
            Ok(())
        })();
        if let Err(error) = outcome {
            self.report.add("malformed", label, false, &error);
        }
        if let Some(mut owned) = owned_client {
            owned.cleanup();
        }
    }

    fn run_malformed(&mut self) {
        fn framed(body: &[u8]) -> Vec<u8> {
            let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
            out.extend_from_slice(body);
            out
        }
        self.framing_case("invalid-json", &framed(b"this is not json at all"), false);
        self.framing_case("invalid-utf8", &framed(b"\xff\xfe\x00\x01bad"), false);
        self.framing_case(
            "bad-content-length",
            b"Content-Length: banana\r\n\r\n{}",
            false,
        );
        self.framing_case("missing-content-length", b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"capabilities\":{}}}\r\n\r\n", false);
        self.framing_case(
            "negative-content-length",
            b"Content-Length: -5\r\n\r\nhello",
            false,
        );
        let mut oversized_header = b"X-Pad: ".to_vec();
        oversized_header.extend_from_slice(&vec![b'a'; 70000]);
        oversized_header.extend_from_slice(b"\r\nContent-Length: 2\r\n\r\n{}");
        self.framing_case("oversized-header", &oversized_header, false);
        self.framing_case(
            "oversized-frame",
            b"Content-Length: 67108864\r\n\r\n{\"partial\":",
            true,
        );
        let mut oversized_body =
            b"{\"jsonrpc\":\"2.0\",\"method\":\"$/conformanceNoop\",\"params\":{\"pad\":\""
                .to_vec();
        oversized_body.extend_from_slice(&vec![b'a'; OVERSIZED_FRAME_BYTES]);
        oversized_body.extend_from_slice(b"\"}}");
        self.framing_case("oversized-complete-frame", &framed(&oversized_body), false);
        self.framing_case(
            "duplicate-content-length",
            b"Content-Length: 2\r\nContent-Length: 999\r\n\r\n{}",
            true,
        );
        self.framing_case("zero-content-length", b"Content-Length: 0\r\n\r\n", false);
        self.framing_case(
            "header-without-colon",
            b"garbage-line\r\nContent-Length: 2\r\n\r\n{}",
            false,
        );
        self.error_then_valid(
            "request-before-initialize",
            "before-init",
            &[-32002, -32600],
            true,
        );
        self.error_then_valid("duplicate-initialize", "dup-init", &[-32600, -32601], false);
        self.error_then_valid("unknown-method", "unknown-method", &[-32601, -32600], false);
        self.error_then_valid(
            "bad-params",
            "bad-params",
            &[-32600, -32601, -32602, -32603],
            false,
        );
        let probe = self.probe_path();
        let unknown_outcome: Result<(), String> = (|| {
            let mut client = self.start_session("minimal")?;
            let _ = client.send_value(
                &serde_json::json!({"jsonrpc": "2.0", "id": 987654321, "result": null}),
                "raw",
            );
            let _ = client.send_value(&serde_json::json!({"jsonrpc": "2.0", "id": 987654322, "error": {"code": -1, "message": "stray"}}), "raw");
            thread::sleep(Duration::from_millis(300));
            let detail = self.valid_after(&mut client)?;
            client.cleanup();
            self.report.add(
                "malformed",
                "unknown-id",
                true,
                &format!("stray responses ignored; {}", detail),
            );
            Ok(())
        })();
        if let Err(error) = unknown_outcome {
            self.report.add("malformed", "unknown-id", false, &error);
        }
        let cancel_outcome: Result<(), String> = (|| {
            let mut client = self.start_session("minimal")?;
            let _ = client.send_bytes(&frame_value(&serde_json::json!({"jsonrpc": "2.0", "id": 555001, "method": "textDocument/documentSymbol", "params": {"textDocument": {"uri": path_uri(&probe)}}} )), "raw");
            let _ = client.notify("$/cancelRequest", serde_json::json!({"id": 555001}));
            let _ = client.notify("$/cancelRequest", serde_json::json!({"id": 555999}));
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut replied = false;
            loop {
                if client.has_reply(555001) {
                    replied = true;
                    let _ = client.take_reply(555001);
                    break;
                }
                if Instant::now() >= deadline || !client.alive() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            let alive_now = client.alive();
            let detail = self.valid_after(&mut client)?;
            self.report.add(
                "malformed",
                "cancellation",
                alive_now,
                &format!(
                    "in-flight reply seen={}; {}",
                    crate::lsp::py_bool(replied),
                    detail
                ),
            );
            client.cleanup();
            Ok(())
        })();
        if let Err(error) = cancel_outcome {
            self.report.add("malformed", "cancellation", false, &error);
        }
    }

    fn run_recovery(&mut self) {
        let mut clients: Vec<Client> = Vec::new();
        let outcome: Result<bool, String> = (|| {
            let mut client = self.start_session("minimal")?;
            let probe = self.probe_path();
            for offset in 0..50 {
                client.send_bytes(&frame_value(&serde_json::json!({"jsonrpc": "2.0", "id": 770000 + offset, "method": "textDocument/documentSymbol", "params": {"textDocument": {"uri": path_uri(&probe)}}} )), "raw")?;
            }
            client.kill();
            let rc = client.wait_exit(Duration::from_secs(10));
            clients.push(client);
            let mut restarted = self.start_session("minimal")?;
            let detail = self.valid_after(&mut restarted)?;
            let ok = rc == Some(-9);
            clients.push(restarted);
            self.report.add(
                "recovery",
                "kill-mid-request-restart",
                ok,
                &format!(
                    "killed rc={}; restarted: {}",
                    rc.map(|code| code.to_string())
                        .unwrap_or_else(|| "None".to_string()),
                    detail
                ),
            );
            Ok(ok)
        })();
        if let Err(error) = outcome {
            self.report
                .add("recovery", "kill-mid-request-restart", false, &error);
        }
        for mut owned in clients {
            owned.cleanup();
        }
    }

    fn run_memory(&mut self, max_files: usize, bound_mib: f64, growth_bound_mib: f64) {
        let mut files: Vec<(PathBuf, String)> = Vec::new();
        for path in sources_ex(&self.root, None) {
            let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
            if size > 2_000_000 {
                continue;
            }
            let text = read_lossy(&path);
            if text.contains("defmodule") {
                files.push((path, text));
            }
            if files.len() >= max_files {
                break;
            }
        }
        let mut owned_client: Option<Client> = None;
        let outcome: Result<(), String> = (|| {
            let mut client = self.spawn()?;
            let resp = self.initialize(&mut client, "vscode")?;
            if let Some(problem) = self.capabilities_problem(&resp) {
                client.cleanup();
                return Err(problem);
            }
            let _ = client.notify("initialized", serde_json::json!({}));
            let pid = client.pid();
            let rss_before = rss_mib(pid);
            for (path, text) in &files {
                let _ = client.notify("textDocument/didOpen", serde_json::json!({"textDocument": {"uri": path_uri(path), "languageId": "elixir", "version": 1, "text": text}}));
            }
            let rss_open = rss_mib(pid);
            let mut answered = 0usize;
            let mut bad: Vec<String> = Vec::new();
            let mut sampled_peak = rss_open;
            for (path, _text) in &files {
                match self.valid_symbol(&mut client, path) {
                    Ok(result) => {
                        answered += 1;
                        if let Some(sampled) = rss_mib(pid) {
                            sampled_peak = Some(match sampled_peak {
                                Some(peak) => peak.max(sampled),
                                None => sampled,
                            });
                        }
                        if result
                            .as_array()
                            .map(|items| items.is_empty())
                            .unwrap_or(false)
                        {
                            bad.push(format!(
                                "{}: empty",
                                path.file_name()
                                    .map(|value| value.to_string_lossy().into_owned())
                                    .unwrap_or_default()
                            ));
                        }
                    }
                    Err(error) => bad.push(format!(
                        "{}: {}",
                        path.file_name()
                            .map(|value| value.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        error
                    )),
                }
            }
            let rss_after = rss_mib(pid);
            let alive = client.alive();
            owned_client = Some(client);
            if rss_before.is_none() || rss_open.is_none() || rss_after.is_none() {
                self.report.add(
                    "memory",
                    "rss-bound",
                    false,
                    "ps gave no RSS for the server pid",
                );
                return Ok(());
            }
            let before = rss_before.unwrap();
            let open = rss_open.unwrap();
            let after = rss_after.unwrap();
            let growth = after - before;
            let peak = [before, open, after, sampled_peak.unwrap_or(0.0)]
                .iter()
                .cloned()
                .fold(0.0f64, f64::max);
            let ok = alive
                && bad.is_empty()
                && answered == files.len()
                && peak <= bound_mib
                && growth <= growth_bound_mib;
            let mut detail = format!(
                "files={} answered={}/{} rss before={:.1}MiB open={:.1}MiB after={:.1}MiB sampled_peak={:.1}MiB peak={:.1}MiB bound={:.0}MiB growth={:.1}MiB growth_bound={:.0}MiB alive={}",
                files.len(),
                answered,
                files.len(),
                before,
                open,
                after,
                sampled_peak.unwrap_or(0.0),
                peak,
                bound_mib,
                growth,
                growth_bound_mib,
                alive
            );
            if !bad.is_empty() {
                detail.push_str(&format!(" bad={:?}", &bad[..bad.len().min(3)]));
            }
            self.report.add("memory", "rss-bound", ok, &detail);
            Ok(())
        })();
        if let Err(error) = outcome {
            self.report.add("memory", "rss-bound", false, &error);
        }
        if let Some(mut owned) = owned_client {
            owned.cleanup();
        }
    }
}
fn run_fake_conformance(
    exe: &Path,
    corpus: &Path,
    shim: &Path,
    mode: &str,
) -> (i32, String, String) {
    let server_arg = format!("{} --stdio", shim.display());
    let output = std::process::Command::new(exe)
        .arg("conformance")
        .arg(corpus)
        .arg("--server")
        .arg(&server_arg)
        .args(["--memory-files", "2", "--timeout", "10"])
        .env("LSP_FAKE_MODE", mode)
        .output();
    match output {
        Ok(output) => (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ),
        Err(error) => (-1, String::new(), error.to_string()),
    }
}

fn selftest() -> i32 {
    let mut failures: Vec<String> = Vec::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let exe = std::env::current_exe().unwrap_or_default();
        let base = std::env::temp_dir().join(format!(
            "bestowen-conformance-selftest-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        if let Err(error) = std::fs::create_dir_all(base.join("proj").join("lib")) {
            failures.push(format!("selftest setup: {}", error));
        } else {
            let shim = base.join("fake_lsp");
            let shim_text = format!(
                "#!/bin/sh\nexec \"{}\" __fake-conformance \"$@\"\n",
                exe.display()
            );
            let _ = std::fs::write(&shim, &shim_text);
            let _ = std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755));
            let corpus = base.join("proj");
            let _ = std::fs::write(
                corpus.join("lib").join("a.ex"),
                "defmodule A do\n  def go(x), do: x + 1\n  def run(v), do: go(v)\nend\n",
            );
            let _ = std::fs::write(
                corpus.join("lib").join("b.ex"),
                "defmodule B do\n  def back(v), do: A.go(v)\nend\n",
            );
            let (code, stdout, stderr) = run_fake_conformance(&exe, &corpus, &shim, "ok");
            if code != 0 || !stdout.contains("conformance: PASS") {
                failures.push(format!(
                    "well-behaved fake exited {}: {}",
                    code,
                    format!("{}{}", stderr, stdout)
                        .trim()
                        .chars()
                        .take(200)
                        .collect::<String>()
                ));
            }
            for case in [
                "oversized-complete-frame",
                "duplicate-content-length",
                "zero-content-length",
                "header-without-colon",
                "sampled_peak",
            ] {
                if !stdout.contains(case) {
                    failures.push(format!("well-behaved fake run missing case {}", case));
                }
            }
            let (code, stdout, _stderr) = run_fake_conformance(&exe, &corpus, &shim, "badshape");
            if code != 1 || !stdout.contains("hover") {
                failures.push(format!(
                    "bad-shape fake exited {}, expected 1 with a hover failure: {}",
                    code,
                    stdout.trim().chars().take(200).collect::<String>()
                ));
            }
            let (code, stdout, _stderr) = run_fake_conformance(&exe, &corpus, &shim, "panic");
            if code != 1 || !stdout.contains("invalid-json") || !stdout.contains("panic") {
                failures.push(format!(
                    "panicking fake exited {}, expected 1 naming invalid-json panic: {}",
                    code,
                    stdout.trim().chars().take(200).collect::<String>()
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
    println!(
        "selftest: passes a good fake, refuses bad-shape and panicking ones, {} failed",
        failures.len()
    );
    if failures.is_empty() {
        0
    } else {
        1
    }
}

fn default_corpus() -> PathBuf {
    if let Ok(value) = std::env::var("BESTOWEN_CORPUS") {
        if !value.is_empty() {
            let first = value.split(':').next().unwrap_or("");
            return PathBuf::from(first);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let candidate = PathBuf::from(home)
            .join("tests/differential/fixture");
        if candidate.is_dir() {
            return candidate;
        }
    }
    std::env::current_dir()
        .unwrap_or_default()
        .join("tests/differential/fixture")
}

pub fn main(args: &[String]) -> i32 {
    let mut corpus: Option<PathBuf> = None;
    let mut server: Option<String> = None;
    let mut profiles: Vec<String> = profile_names();
    let mut memory_files = 150usize;
    let mut rss_bound = 512.0f64;
    let mut rss_growth = 256.0f64;
    let mut timeout = 30.0f64;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--server" => match next_arg(args, &mut index, "--server") {
                Ok(value) => server = Some(value),
                Err(error) => {
                    eprintln!("{}", error);
                    return 2;
                }
            },
            "--profiles" => {
                let mut chosen: Vec<String> = Vec::new();
                while index + 1 < args.len() && !args[index + 1].starts_with("--") {
                    index += 1;
                    let value = args[index].clone();
                    if !profile_names().contains(&value) {
                        eprintln!("conformance: unknown profile {}", value);
                        return 2;
                    }
                    chosen.push(value);
                }
                if chosen.is_empty() {
                    eprintln!("conformance: --profiles requires a value");
                    return 2;
                }
                profiles = chosen;
            }
            "--memory-files" => match next_arg(args, &mut index, "--memory-files") {
                Ok(value) => match value.parse::<usize>() {
                    Ok(number) => memory_files = number,
                    Err(_) => {
                        eprintln!("invalid --memory-files value: {}", value);
                        return 2;
                    }
                },
                Err(error) => {
                    eprintln!("{}", error);
                    return 2;
                }
            },
            "--rss-bound-mib" => match next_arg(args, &mut index, "--rss-bound-mib") {
                Ok(value) => match value.parse::<f64>() {
                    Ok(number) => rss_bound = number,
                    Err(_) => {
                        eprintln!("invalid --rss-bound-mib value: {}", value);
                        return 2;
                    }
                },
                Err(error) => {
                    eprintln!("{}", error);
                    return 2;
                }
            },
            "--rss-growth-mib" => match next_arg(args, &mut index, "--rss-growth-mib") {
                Ok(value) => match value.parse::<f64>() {
                    Ok(number) => rss_growth = number,
                    Err(_) => {
                        eprintln!("invalid --rss-growth-mib value: {}", value);
                        return 2;
                    }
                },
                Err(error) => {
                    eprintln!("{}", error);
                    return 2;
                }
            },
            "--timeout" => match next_arg(args, &mut index, "--timeout") {
                Ok(value) => match value.parse::<f64>() {
                    Ok(number) => timeout = number,
                    Err(_) => {
                        eprintln!("invalid --timeout value: {}", value);
                        return 2;
                    }
                },
                Err(error) => {
                    eprintln!("{}", error);
                    return 2;
                }
            },
            "--selftest" => return selftest(),
            "--help" | "-h" => {
                println!("usage: bestowen-lsp conformance [CORPUS] [--server CMD] [--profiles NAME...] [--memory-files N] [--rss-bound-mib N] [--rss-growth-mib N] [--timeout SECONDS] [--selftest]");
                return 0;
            }
            other if other.starts_with("--") => {
                eprintln!("conformance: unknown argument {}", other);
                return 2;
            }
            other => {
                if corpus.is_some() {
                    eprintln!("conformance: unexpected argument {}", other);
                    return 2;
                }
                corpus = Some(PathBuf::from(other));
            }
        }
        index += 1;
    }
    let root_raw = corpus.unwrap_or_else(default_corpus);
    let root =
        std::fs::canonicalize(&root_raw).unwrap_or_else(|_| crate::lsp::absolute_path(&root_raw));
    if !root.is_dir() {
        eprintln!("conformance: corpus not found: {}", root.display());
        return 2;
    }
    let argv: Vec<String> = match &server {
        Some(command) => {
            let parts: Vec<String> = command
                .split_whitespace()
                .map(|value| value.to_string())
                .collect();
            if parts.is_empty() {
                eprintln!("conformance: empty --server command");
                return 2;
            }
            parts
        }
        None => {
            let binary = std::env::current_dir()
                .unwrap_or_default()
                .join("target/release/bestowen");
            if !binary.is_file() {
                eprintln!(
                    "conformance: server binary not found: {} (build it or pass --server)",
                    binary.display()
                );
                return 2;
            }
            vec![binary.to_string_lossy().into_owned(), "--stdio".to_string()]
        }
    };
    let probe = pick_probe(&root);
    if probe.is_none() {
        eprintln!("conformance: no .ex probe file under {}", root.display());
        return 2;
    }
    println!("server: {}", argv.join(" "));
    println!(
        "corpus: {} probe={}",
        root.display(),
        probe.as_ref().unwrap().display()
    );
    println!(
        "bounds: rss at most {:.0} MiB, growth at most {:.0} MiB, memory files {}",
        rss_bound, rss_growth, memory_files
    );
    let mut harness = Harness {
        argv,
        root,
        timeout,
        report: Report::new(),
        probe,
    };
    harness.run_profiles(&profiles);
    harness.run_malformed();
    harness.run_recovery();
    harness.run_memory(memory_files, rss_bound, rss_growth);
    let failed = harness.report.failed_count();
    harness.report.summary();
    if failed == 0 {
        0
    } else {
        1
    }
}
