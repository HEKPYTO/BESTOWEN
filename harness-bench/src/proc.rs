use serde_json::Value;
use std::io::{BufRead, Write};
use std::path::Path;
use std::process::Command;

pub(crate) fn load1() -> Option<f64> {
    if let Ok(text) = std::fs::read_to_string("/proc/loadavg") {
        if let Some(first) = text.split_whitespace().next() {
            if let Ok(value) = first.parse::<f64>() {
                return Some(value);
            }
        }
    }
    if let Ok(output) = Command::new("sysctl").args(["-n", "vm.loadavg"]).output() {
        let text = String::from_utf8_lossy(&output.stdout);
        let cleaned: String = text.chars().filter(|c| *c != '{' && *c != '}').collect();
        if let Some(first) = cleaned.split_whitespace().next() {
            if let Ok(value) = first.parse::<f64>() {
                return Some(value);
            }
        }
    }
    None
}

pub(crate) fn rss_kb(pid: u32) -> Option<u64> {
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace().next()?.parse::<u64>().ok()
}

pub(crate) fn cpu_time_s(pid: u32) -> Option<f64> {
    let output = Command::new("ps")
        .args(["-o", "time=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    parse_cpu_time(text.split_whitespace().next()?)
}

fn parse_cpu_time(raw: &str) -> Option<f64> {
    let mut total = 0.0;
    let mut factor = 1.0;
    for part in raw.split(':').rev() {
        let value: f64 = part.parse().ok()?;
        total += value * factor;
        factor *= 60.0;
    }
    Some(total)
}

pub(crate) fn kill_tree(pid: u32) {
    let mut descendants = Vec::new();
    let mut frontier = vec![pid];
    while let Some(parent) = frontier.pop() {
        if let Ok(output) = Command::new("pgrep")
            .args(["-P", &parent.to_string()])
            .output()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            for token in text.split_whitespace() {
                if let Ok(child) = token.parse::<u32>() {
                    descendants.push(child);
                    frontier.push(child);
                }
            }
        }
    }
    for child in descendants.iter().rev() {
        let _ = Command::new("kill")
            .args(["-9", &child.to_string()])
            .status();
    }
    let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
}

pub(crate) fn read_message(reader: &mut dyn BufRead) -> Option<Value> {
    loop {
        let mut length: Option<usize> = None;
        loop {
            let mut line = String::new();
            let read = reader.read_line(&mut line).ok()?;
            if read == 0 {
                return None;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                break;
            }
            if trimmed.to_ascii_lowercase().starts_with("content-length:") {
                if let Some((_, value)) = trimmed.split_once(':') {
                    length = value.trim().parse::<usize>().ok();
                }
            }
        }
        let Some(length) = length else {
            continue;
        };
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).ok()?;
        if let Ok(value) = serde_json::from_slice::<Value>(&body) {
            return Some(value);
        }
    }
}

pub(crate) fn write_message(writer: &mut dyn Write, value: &Value) -> Result<(), String> {
    let body = serde_json::to_string(value).map_err(|e| e.to_string())?;
    writer
        .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
        .and_then(|_| writer.write_all(body.as_bytes()))
        .and_then(|_| writer.flush())
        .map_err(|e| e.to_string())
}

pub(crate) fn note(message: &Value) {
    let text = message
        .pointer("/params/message")
        .and_then(Value::as_str)
        .unwrap_or("");
    if text.starts_with("Received request textDocument")
        || text.starts_with("ebin paths")
        || text.starts_with('[')
    {
        return;
    }
    let shown: String = text.chars().take(180).collect();
    if let Some(method) = message.get("method").and_then(Value::as_str) {
        eprintln!("{method} {shown}");
    }
}

pub(crate) fn relative_hit(root: &Path, uri: &str) -> String {
    let path = uri.strip_prefix("file://").unwrap_or(uri);
    let root_text = root.to_string_lossy();
    let prefix = format!("{root_text}/");
    if let Some(rest) = path.strip_prefix(&prefix) {
        return rest.to_string();
    }
    path.to_string()
}
