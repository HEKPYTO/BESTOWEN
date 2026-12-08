use crate::lsp::{is_truthy, next_arg, path_uri, Client};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

const A_EX: &str = "defmodule A do\n  def go(x), do: x + 1\nend\n";
const B_EX: &str = "defmodule B do\n  def run(v), do: A.go(v)\nend\n";

fn usage() {
    println!("usage: bestowen-lsp windows-check [--binary PATH] [--timeout SECONDS]");
}

fn require(condition: bool, message: &str) -> Result<(), String> {
    if condition {
        println!("ok: {}", message);
        Ok(())
    } else {
        Err(message.to_string())
    }
}

fn position_params(path: &Path, line: usize, character: usize) -> Value {
    serde_json::json!({"textDocument": {"uri": path_uri(path)}, "position": {"line": line, "character": character}})
}

fn symbol_names(items: &Value, out: &mut Vec<String>) {
    if let Some(array) = items.as_array() {
        for item in array {
            if item.is_object() {
                match item.get("name") {
                    Some(Value::String(name)) => out.push(name.clone()),
                    Some(other) => out.push(format!("{}", other)),
                    None => out.push("None".to_string()),
                }
                if let Some(children) = item.get("children") {
                    symbol_names(children, out);
                }
            }
        }
    }
}

fn py_list_repr(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|item| format!("'{}'", item)).collect();
    format!("[{}]", inner.join(", "))
}

fn do_checks(client: &mut Client, root: &Path, a_path: &Path, b_path: &Path) -> Result<(), String> {
    let def_char = A_EX.lines().nth(1).unwrap_or("").find("go(").unwrap_or(0);
    let call_char = B_EX.lines().nth(1).unwrap_or("").find("go(").unwrap_or(0);
    let resp = client.request_envelope(
        "initialize",
        serde_json::json!({"processId": null, "rootUri": path_uri(root), "capabilities": {}}),
    )?;
    require(
        resp.get("error").is_none(),
        "initialize answered without error",
    )?;
    let empty = serde_json::json!({});
    let result = resp.get("result").unwrap_or(&empty);
    let caps = result.get("capabilities").unwrap_or(&empty);
    for provider in [
        "definitionProvider",
        "referencesProvider",
        "hoverProvider",
        "documentSymbolProvider",
    ] {
        let present = caps.get(provider).map(is_truthy).unwrap_or(false);
        require(present, &format!("capabilities.{} present", provider))?;
    }
    let _ = client.notify("initialized", serde_json::json!({}));
    for (path, text) in [(a_path, A_EX), (b_path, B_EX)] {
        let _ = client.notify("textDocument/didOpen", serde_json::json!({"textDocument": {"uri": path_uri(path), "languageId": "elixir", "version": 1, "text": text}}));
    }
    let resp = client.request_envelope(
        "textDocument/definition",
        position_params(b_path, 1, call_char),
    )?;
    require(
        resp.get("error").is_none(),
        "definition answered without error",
    )?;
    let result = resp.get("result").cloned().unwrap_or(Value::Null);
    let locations: Vec<Value> = match &result {
        Value::Array(items) => items.clone(),
        other => vec![other.clone()],
    };
    require(
        !locations.is_empty() && locations.iter().all(|item| item.is_object()),
        "definition returns a location",
    )?;
    require(
        locations.iter().any(|item| {
            item.get("uri")
                .and_then(|value| value.as_str())
                .map(|uri| uri.ends_with("a.ex"))
                .unwrap_or(false)
        }),
        "definition points at a.ex",
    )?;
    let mut params = position_params(a_path, 1, def_char);
    params["context"] = serde_json::json!({"includeDeclaration": true});
    let resp = client.request_envelope("textDocument/references", params)?;
    require(
        resp.get("error").is_none(),
        "references answered without error",
    )?;
    let refs = resp.get("result").cloned().unwrap_or(Value::Null);
    let ref_text = match &refs {
        Value::Array(items) => format!("{}", items.len()),
        other => format!("{}", other),
    };
    require(
        matches!(refs, Value::Array(_))
            && refs
                .as_array()
                .map(|items| !items.is_empty())
                .unwrap_or(false),
        &format!("references returns {} locations", ref_text),
    )?;
    let resp =
        client.request_envelope("textDocument/hover", position_params(a_path, 1, def_char))?;
    require(resp.get("error").is_none(), "hover answered without error")?;
    let empty = serde_json::json!({});
    let hover_result = resp.get("result").unwrap_or(&empty);
    let contents = hover_result.get("contents").unwrap_or(&Value::Null);
    let text_value = match contents {
        Value::Object(_) => contents.get("value").cloned().unwrap_or(Value::Null),
        other => other.clone(),
    };
    require(
        text_value
            .as_str()
            .map(|text| !text.trim().is_empty())
            .unwrap_or(false),
        "hover returns non-empty contents",
    )?;
    let resp = client.request_envelope(
        "textDocument/documentSymbol",
        serde_json::json!({"textDocument": {"uri": path_uri(a_path)}}),
    )?;
    require(
        resp.get("error").is_none(),
        "documentSymbol answered without error",
    )?;
    let symbols = resp.get("result").cloned().unwrap_or(Value::Null);
    require(
        symbols
            .as_array()
            .map(|items| !items.is_empty())
            .unwrap_or(false),
        "documentSymbol returns symbols",
    )?;
    let mut names = Vec::new();
    symbol_names(&symbols, &mut names);
    require(
        names.iter().any(|name| name == "go"),
        &format!("documentSymbol includes go (got {})", py_list_repr(&names)),
    )?;
    let resp = client.request_envelope("shutdown", Value::Null)?;
    require(
        resp.get("error").is_none()
            && resp
                .get("result")
                .map(|value| value.is_null())
                .unwrap_or(false),
        "shutdown answered null",
    )?;
    let _ = client.notify("exit", Value::Null);
    let rc = client.wait_exit(Duration::from_secs(10));
    require(
        rc == Some(0),
        &format!(
            "exit rc=0 (got {})",
            rc.map(|code| code.to_string())
                .unwrap_or_else(|| "None".to_string())
        ),
    )?;
    Ok(())
}

pub fn main(args: &[String]) -> i32 {
    let mut binary_arg: Option<String> = None;
    let mut timeout = 30.0f64;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--binary" => match next_arg(args, &mut index, "--binary") {
                Ok(value) => binary_arg = Some(value),
                Err(error) => {
                    eprintln!("{}", error);
                    return 2;
                }
            },
            "--timeout" => match next_arg(args, &mut index, "--timeout") {
                Ok(value) => match value.parse::<f64>() {
                    Ok(parsed) => timeout = parsed,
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
            "--help" | "-h" => {
                usage();
                return 0;
            }
            other => {
                eprintln!("windows-check: unknown argument {}", other);
                return 2;
            }
        }
        index += 1;
    }
    let binary: PathBuf = match binary_arg {
        Some(value) => PathBuf::from(value),
        None => {
            let exe = if cfg!(windows) { ".exe" } else { "" };
            std::env::current_dir()
                .unwrap_or_default()
                .join("target")
                .join("release")
                .join(format!("bestowen{}", exe))
        }
    };
    if !binary.is_file() {
        eprintln!("windows_lsp_check: binary not found: {}", binary.display());
        return 2;
    }
    let mut failures: Vec<String> = Vec::new();
    let result = run_with_temp(&binary, timeout);
    if let Err(error) = result {
        failures.push(error);
    }
    for failure in &failures {
        eprintln!("FAIL: {}", failure);
    }
    println!(
        "windows_lsp_check: {}",
        if failures.is_empty() { "PASS" } else { "FAIL" }
    );
    if failures.is_empty() {
        0
    } else {
        1
    }
}

fn run_with_temp(binary: &Path, timeout: f64) -> Result<(), String> {
    let root = std::env::temp_dir().join(format!("bestowen-windows-check-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let a_path = root.join("a.ex");
    let b_path = root.join("b.ex");
    let write_result = std::fs::write(&a_path, A_EX).and_then(|_| std::fs::write(&b_path, B_EX));
    let result = match write_result {
        Ok(()) => {
            let argv = vec![binary.to_string_lossy().into_owned(), "--stdio".to_string()];
            match Client::spawn(&argv, Duration::from_secs_f64(timeout.max(0.001))) {
                Ok(mut client) => {
                    let outcome = do_checks(&mut client, &root, &a_path, &b_path);
                    client.cleanup();
                    outcome
                }
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error.to_string()),
    };
    let _ = std::fs::remove_dir_all(&root);
    result
}
