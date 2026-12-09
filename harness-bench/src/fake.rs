use crate::proc;
use serde_json::{json, Value};
use std::io::{BufReader, Write};

pub(crate) fn fake_main(args: &[String]) -> i32 {
    if args.iter().any(|arg| arg == "--version") {
        println!("fake-lsp 0.0.0");
        return 0;
    }
    let refs_mode = std::env::var("FAKE_REFS_MODE").unwrap_or_default();
    let mut refs_seen = 0u64;
    if refs_mode == "die-after-first" {
        if let Ok(state_path) = std::env::var("FAKE_FAIL_STATE") {
            let count: u64 = std::fs::read_to_string(&state_path)
                .ok()
                .and_then(|text| text.trim().parse().ok())
                .unwrap_or(0);
            let next = count + 1;
            let _ = std::fs::write(&state_path, next.to_string());
            if next > 1 {
                std::process::exit(1);
            }
        }
    }
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut writer = stdout.lock();
    while let Some(message) = proc::read_message(&mut reader) {
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        if method == "exit" {
            break;
        }
        let Some(id) = message.get("id").cloned() else {
            continue;
        };
        if method == "textDocument/references" {
            refs_seen += 1;
            if refs_mode == "error" && refs_seen > 1 {
                let reply = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": "fake error"}});
                if proc::write_message(&mut writer, &reply).is_err() {
                    break;
                }
                let _ = writer.flush();
                continue;
            }
        }
        let uri = message
            .pointer("/params/textDocument/uri")
            .and_then(Value::as_str)
            .unwrap_or("file:///fake.ex")
            .to_string();
        let line = message
            .pointer("/params/position/line")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let character = message
            .pointer("/params/position/character")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let range = json!({
            "start": {"line": line, "character": character},
            "end": {"line": line, "character": character},
        });
        let result = match method {
            "initialize" => json!({
                "capabilities": {
                    "definitionProvider": true,
                    "referencesProvider": true,
                    "hoverProvider": true,
                    "documentSymbolProvider": true,
                }
            }),
            "textDocument/references" if refs_mode == "null" && refs_seen > 1 => Value::Null,
            "textDocument/references" if refs_mode == "empty" && refs_seen > 1 => json!([]),
            "textDocument/references" | "textDocument/definition" => {
                json!([{"uri": uri, "range": range}])
            }
            "textDocument/hover" => json!({
                "contents": {"kind": "markdown", "value": "fake hover"},
                "range": range,
            }),
            "textDocument/documentSymbol" => json!([{
                "name": "Fake",
                "kind": 12,
                "range": range,
                "selectionRange": range,
            }]),
            _ => Value::Null,
        };
        let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
        if proc::write_message(&mut writer, &reply).is_err() {
            break;
        }
        let _ = writer.flush();
    }
    0
}
