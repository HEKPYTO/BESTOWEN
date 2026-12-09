use crate::lsp::{frame_value, Bytes};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::time::Duration;

pub fn def_names(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut names = Vec::new();
    let mut index = 0;
    while bytes.len() >= index + 3 {
        if &bytes[index..index + 3] == b"def" {
            let mut cursor = index + 3;
            let mut skipped = 0;
            while cursor < bytes.len()
                && (bytes[cursor] == b' '
                    || bytes[cursor] == b'\t'
                    || bytes[cursor] == b'\n'
                    || bytes[cursor] == b'\r')
            {
                cursor += 1;
                skipped += 1;
            }
            if skipped > 0
                && bytes.len() > cursor
                && (bytes[cursor].is_ascii_lowercase() || bytes[cursor] == b'_')
            {
                let start = cursor;
                while cursor < bytes.len()
                    && (bytes[cursor].is_ascii_lowercase()
                        || bytes[cursor].is_ascii_digit()
                        || bytes[cursor] == b'_')
                {
                    cursor += 1;
                }
                names.push(text[start..cursor].to_string());
                index = cursor;
                continue;
            }
        }
        index += 1;
    }
    names
}

fn send_message(writer: &mut BufWriter<std::io::Stdout>, value: &Value) {
    let _ = writer.write_all(&frame_value(value));
    let _ = writer.flush();
}

fn reply(writer: &mut BufWriter<std::io::Stdout>, id: &Value, result: Value) {
    send_message(
        writer,
        &serde_json::json!({"jsonrpc": "2.0", "id": id.clone(), "result": result}),
    );
}

fn fail(writer: &mut BufWriter<std::io::Stdout>, id: &Value, code: i64, message: &str) {
    send_message(
        writer,
        &serde_json::json!({"jsonrpc": "2.0", "id": id.clone(), "error": {"code": code, "message": message}}),
    );
}

fn read_simple(reader: &mut BufReader<std::io::Stdin>) -> Option<Value> {
    let mut length: Option<usize> = None;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => return None,
            Ok(_) => {}
            Err(_) => return None,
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
    let length = length?;
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

pub fn soak_server() -> i32 {
    let mode = std::env::var("SOAK_FAKE_MODE").unwrap_or_else(|_| "ok".to_string());
    let mut reader = BufReader::new(std::io::stdin());
    let stdout = std::io::stdout();
    let mut writer = BufWriter::new(stdout);
    let mut references_seen: i64 = 0;
    let mut retained: Vec<Bytes> = Vec::new();
    let mut symbol_by_uri: HashMap<String, String> = HashMap::new();
    while let Some(message) = read_simple(&mut reader) {
        let method = message
            .get("method")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string();
        if method == "exit" {
            break;
        }
        if message.get("id").is_none() {
            if method == "textDocument/didOpen" || method == "textDocument/didChange" {
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                let document = params.get("textDocument").cloned().unwrap_or(Value::Null);
                let uri = document
                    .get("uri")
                    .and_then(|value| value.as_str())
                    .unwrap_or("")
                    .to_string();
                let mut text = document
                    .get("text")
                    .and_then(|value| value.as_str())
                    .unwrap_or("")
                    .to_string();
                if let Some(changes) = params
                    .get("contentChanges")
                    .and_then(|value| value.as_array())
                {
                    if let Some(first) = changes.first() {
                        text = first
                            .get("text")
                            .and_then(|value| value.as_str())
                            .unwrap_or("")
                            .to_string();
                    }
                }
                if let Some(name) = def_names(&text).into_iter().next() {
                    symbol_by_uri.insert(uri, name);
                }
            }
            continue;
        }
        let id = message["id"].clone();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let document = params.get("textDocument").cloned().unwrap_or(Value::Null);
        let uri = document
            .get("uri")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string();
        let position = params
            .get("position")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({"line": 0, "character": 0}));
        let location =
            serde_json::json!({"uri": uri, "range": {"start": position.clone(), "end": position}});
        let result = match method.as_str() {
            "initialize" => serde_json::json!({"capabilities": {}}),
            "shutdown" => Value::Null,
            "textDocument/references" => {
                references_seen += 1;
                if mode == "die" {
                    std::process::exit(3);
                }
                if mode == "grow" {
                    let mut chunk = vec![0u8; 1024 * 1024];
                    for byte in chunk.iter_mut().step_by(4096) {
                        *byte = 1;
                    }
                    retained.push(chunk);
                    std::thread::sleep(Duration::from_millis(50));
                }
                if mode == "slow" {
                    std::thread::sleep(Duration::from_millis(60));
                }
                if mode == "empty" && references_seen > 1 {
                    serde_json::json!([])
                } else {
                    serde_json::json!([location])
                }
            }
            "textDocument/definition" => location,
            "textDocument/hover" => {
                serde_json::json!({"contents": {"kind": "markdown", "value": "go/1"}})
            }
            "textDocument/documentSymbol" => {
                let name = symbol_by_uri
                    .get(&uri)
                    .cloned()
                    .unwrap_or_else(|| "go".to_string());
                serde_json::json!([{"name": name, "kind": 12, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 2, "character": 3}}, "selectionRange": {"start": {"line": 1, "character": 6}, "end": {"line": 1, "character": 8}}, "children": []}])
            }
            _ => Value::Null,
        };
        reply(&mut writer, &id, result);
        if mode == "hang" && method == "initialize" {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
    0
}

pub fn conformance_server() -> i32 {
    let mode = std::env::var("LSP_FAKE_MODE").unwrap_or_else(|_| "ok".to_string());
    let mut reader = BufReader::new(std::io::stdin());
    let stdout = std::io::stdout();
    let mut writer = BufWriter::new(stdout);
    let mut texts: HashMap<String, String> = HashMap::new();
    let mut initialized = false;
    let mut shutdown = false;
    loop {
        let mut length: Option<i64> = None;
        loop {
            let mut line: Bytes = Vec::new();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) => std::process::exit(if shutdown { 0 } else { 1 }),
                Ok(_) => {}
                Err(_) => std::process::exit(1),
            }
            if line.len() > 65536 {
                std::process::exit(1);
            }
            let text = String::from_utf8_lossy(&line);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                break;
            }
            if trimmed.to_ascii_lowercase().starts_with("content-length:") {
                let raw = trimmed.split_once(':').map(|pair| pair.1).unwrap_or("");
                match raw.trim().parse::<i64>() {
                    Ok(value) if value >= 0 => length = Some(value),
                    _ => std::process::exit(1),
                }
            }
        }
        let Some(length) = length else {
            std::process::exit(1);
        };
        let mut body = vec![0u8; length as usize];
        if reader.read_exact(&mut body).is_err() {
            std::process::exit(1);
        }
        let message: Value = match String::from_utf8(body)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
        {
            Some(message) => message,
            None => {
                if mode == "panic" {
                    eprintln!("thread 'main' panicked at fake: invalid json");
                    let _ = std::io::stderr().flush();
                    std::process::exit(101);
                }
                fail(&mut writer, &Value::Null, -32700, "parse error");
                continue;
            }
        };
        let method = message
            .get("method")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string();
        if method == "exit" {
            std::process::exit(if shutdown { 0 } else { 1 });
        }
        if message.get("id").is_none() {
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            let empty = serde_json::json!({});
            let document = params.get("textDocument").unwrap_or(&empty);
            let uri = document
                .get("uri")
                .and_then(|value| value.as_str())
                .unwrap_or("")
                .to_string();
            if method == "textDocument/didOpen" {
                let text = document
                    .get("text")
                    .and_then(|value| value.as_str())
                    .unwrap_or("")
                    .to_string();
                texts.insert(uri, text);
            } else if method == "textDocument/didChange" {
                if let Some(changes) = params
                    .get("contentChanges")
                    .and_then(|value| value.as_array())
                {
                    if let Some(last) = changes.last() {
                        let text = last
                            .get("text")
                            .and_then(|value| value.as_str())
                            .unwrap_or("")
                            .to_string();
                        texts.insert(uri, text);
                    }
                }
            } else if method == "textDocument/didClose" {
                texts.remove(&uri);
            }
            continue;
        }
        let id = message["id"].clone();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        if method != "initialize" && !initialized {
            fail(&mut writer, &id, -32002, "server not initialized");
            continue;
        }
        match method.as_str() {
            "initialize" => {
                if initialized {
                    fail(&mut writer, &id, -32600, "already initialized");
                } else {
                    initialized = true;
                    reply(
                        &mut writer,
                        &id,
                        serde_json::json!({"capabilities": {"definitionProvider": true, "referencesProvider": true, "hoverProvider": true, "documentSymbolProvider": true, "textDocumentSync": {"openClose": true, "change": 1}}}),
                    );
                }
            }
            "shutdown" => {
                shutdown = true;
                reply(&mut writer, &id, Value::Null);
            }
            "textDocument/documentSymbol" => {
                if !params.is_object() {
                    fail(&mut writer, &id, -32602, "params must be an object");
                    continue;
                }
                let empty = serde_json::json!({});
                let document = params.get("textDocument").unwrap_or(&empty);
                let uri = document
                    .get("uri")
                    .and_then(|value| value.as_str())
                    .unwrap_or("")
                    .to_string();
                let text = texts.get(&uri).cloned().unwrap_or_default();
                let mut symbols: Vec<Value> = def_names(&text)
                    .iter()
                    .map(|name| serde_json::json!({"name": name, "kind": 12, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 3}}, "selectionRange": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 3}}, "children": []}))
                    .collect();
                if symbols.is_empty() {
                    symbols.push(serde_json::json!({"name": "go", "kind": 12, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}}, "selectionRange": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}}, "children": []}));
                }
                reply(&mut writer, &id, Value::Array(symbols));
            }
            "textDocument/references" | "textDocument/definition" => {
                let empty = serde_json::json!({});
                let source = if params.is_object() { &params } else { &empty };
                let document = source.get("textDocument").unwrap_or(&empty);
                let uri = document
                    .get("uri")
                    .and_then(|value| value.as_str())
                    .unwrap_or("");
                let position = source
                    .get("position")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({"line": 0, "character": 0}));
                let location = serde_json::json!({"uri": uri, "range": {"start": position.clone(), "end": position}});
                if method.ends_with("references") {
                    reply(&mut writer, &id, serde_json::json!([location]));
                } else {
                    reply(&mut writer, &id, location);
                }
            }
            "textDocument/hover" => {
                if mode == "badshape" {
                    reply(&mut writer, &id, serde_json::json!("oops"));
                } else {
                    reply(
                        &mut writer,
                        &id,
                        serde_json::json!({"contents": {"kind": "markdown", "value": "Fake.go/1"}}),
                    );
                }
            }
            _ => fail(
                &mut writer,
                &id,
                -32601,
                &format!("unsupported request {}", method),
            ),
        }
    }
}

pub fn protocol_server() -> i32 {
    let mode = std::env::var("PROTOCOL_FAKE_MODE").unwrap_or_default();
    match mode.as_str() {
        "slow-exit" => {
            std::thread::sleep(Duration::from_millis(600));
            0
        }
        "hang" => loop {
            std::thread::sleep(Duration::from_secs(1));
        },
        _ => 2,
    }
}
