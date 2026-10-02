//! End-to-end test of the language server.
//!
//! A language server that compiles and answers nothing is worth nothing, and
//! no unit test can tell the difference. This spawns the real binary and
//! speaks the real protocol to it: `Content-Length` framing, `initialize`,
//! `documentSymbol`, `definition`, `references`, `hover`, `shutdown`.
//!
//! The fixture is two files that call each other, so a cross-file
//! `definition` either resolves to the right file or the test fails.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{json, Value};

/// Frame one message the way the protocol requires.
fn frame(body: &str) -> String {
    format!("Content-Length: {}\r\n\r\n{body}", body.len())
}

/// Read one framed message, returning its parsed body.
///
/// Reads headers to the blank line, then exactly `Content-Length` bytes. A
/// short read is a failure, not a silently truncated message.
fn read_message(reader: &mut BufReader<ChildStdout>) -> Value {
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("reading headers");
        assert!(read > 0, "server closed the connection mid-message");
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length:") {
            length = value.trim().parse().expect("a numeric Content-Length");
        }
    }
    let mut body = vec![0u8; length];
    reader
        .read_exact(&mut body)
        .expect("reading the message body");
    serde_json::from_slice(&body).expect("the body is not JSON")
}

struct Session {
    child: Child,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
}

impl Session {
    fn start() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_bestowen"))
            .arg("--stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("the server binary should start");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        Session {
            child,
            stdin,
            reader: BufReader::new(stdout),
        }
    }

    fn send(&mut self, body: Value) {
        write!(self.stdin, "{}", frame(&body.to_string())).expect("writing to the server");
        self.stdin.flush().expect("flushing");
    }

    /// Send a request and read until the matching response arrives.
    fn request(&mut self, id: i64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let message = read_message(&mut self.reader);
            // Notifications arrive interleaved; only the response matters.
            if message.get("id").and_then(Value::as_i64) == Some(id) {
                return message;
            }
        }
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    /// Read messages until one is a notification with this method.
    fn wait_for(&mut self, method: &str) -> Value {
        loop {
            let message = read_message(&mut self.reader);
            if message.get("method").and_then(Value::as_str) == Some(method) {
                return message;
            }
        }
    }

    fn initialize(&mut self, root: &Path) -> Value {
        let response = self.request(
            1,
            "initialize",
            json!({
                "processId": null,
                "rootUri": path_to_uri(&root.to_string_lossy()),
                "capabilities": {},
            }),
        );
        self.notify("initialized", json!({}));
        response
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn path_to_uri(path: &str) -> String {
    let mut out = String::from("file://");
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// A two-file project where one file calls into the other.
fn fixture() -> PathBuf {
    let root = std::env::temp_dir().join(format!("bestowen-lsp-{}", std::process::id()));
    let lib = root.join("lib");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&lib).expect("creating the fixture directory");

    std::fs::write(
        lib.join("helper.ex"),
        "defmodule Helper do\n  @moduledoc \"the helper\"\n  @doc \"runs it\"\n  def run(x), do: x\nend\n",
    )
    .expect("writing helper.ex");
    std::fs::write(
        lib.join("caller.ex"),
        "defmodule Caller do\n  alias Helper\n  def go(v), do: Helper.run(v)\nend\n",
    )
    .expect("writing caller.ex");
    root
}

#[test]
fn the_server_answers_the_four_features() {
    let root = fixture();
    let mut session = Session::start();

    // 1. It initializes and advertises what it actually implements.
    let init = session.initialize(&root);
    let capabilities = init
        .pointer("/result/capabilities")
        .expect("a capabilities object");
    for key in [
        "documentSymbolProvider",
        "definitionProvider",
        "referencesProvider",
        "hoverProvider",
    ] {
        assert_eq!(
            capabilities.get(key).and_then(Value::as_bool),
            Some(true),
            "the server advertises {key}"
        );
    }

    let caller = path_to_uri(&root.join("lib/caller.ex").to_string_lossy());
    let helper = path_to_uri(&root.join("lib/helper.ex").to_string_lossy());

    // 2. It sees the files on disk without being told to open them.
    let symbols = session.request(
        2,
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": caller}}),
    );
    let symbols = symbols["result"].as_array().expect("a symbol array");
    assert_eq!(symbols.len(), 1, "one module in caller.ex");
    assert_eq!(symbols[0]["name"], json!("Caller"));

    // 3. Cross-file definition lands on the other file. The call is on line 2
    //    (0-based); in `  def go(v), do: Helper.run(v)` the name `run` starts
    //    at character 24.
    let definition = session.request(
        3,
        "textDocument/definition",
        json!({
            "textDocument": {"uri": caller},
            "position": {"line": 2, "character": 24},
        }),
    );
    let uri = definition["result"]["uri"]
        .as_str()
        .expect("a definition location");
    assert!(
        uri.ends_with("helper.ex"),
        "definition should cross into helper.ex, got {uri} (wanted {helper})"
    );

    // 4. References finds the call site.
    let found = session.request(
        4,
        "textDocument/references",
        json!({
            "textDocument": {"uri": caller},
            "position": {"line": 2, "character": 24},
            "context": {"includeDeclaration": false},
        }),
    );
    let found = found["result"].as_array().expect("a reference array");
    assert!(!found.is_empty(), "the call site should be found");
    assert!(
        found[0]["uri"].as_str().unwrap().ends_with("caller.ex"),
        "the only reference is in caller.ex"
    );

    // 5. Hover shows the signature and the module's documentation.
    let hover = session.request(
        5,
        "textDocument/hover",
        json!({
            "textDocument": {"uri": caller},
            "position": {"line": 2, "character": 24},
        }),
    );
    let text = hover["result"]["contents"]["value"]
        .as_str()
        .expect("hover text");
    assert!(text.contains("Helper.run/1"), "hover text was {text:?}");
    // The function's own `@doc`, not the module's `@moduledoc`: hovering a
    // definition must not quote the module header.
    assert!(
        text.contains("runs it"),
        "hover should carry the @doc, got {text:?}"
    );
    assert!(
        !text.contains("the helper"),
        "hover quoted the moduledoc: {text:?}"
    );

    // 6. And it shuts down cleanly.
    let shutdown = session.request(6, "shutdown", json!(null));
    assert!(shutdown.get("error").is_none(), "shutdown must not error");
    session.notify("exit", json!(null));
}

#[test]
fn opening_broken_code_publishes_a_diagnostic() {
    // The whole product promise: keep answering while the file does not
    // compile. A truncated `def` must produce a squiggle, not a dead server.
    let root = fixture();
    let mut session = Session::start();
    session.initialize(&root);

    let broken = root.join("lib/broken.ex");
    std::fs::write(&broken, "defmodule Broken do\n  def f(\n").expect("writing broken.ex");
    let uri = path_to_uri(&broken.to_string_lossy());

    session.notify(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri,
                "languageId": "elixir",
                "version": 1,
                "text": "defmodule Broken do\n  def f(\n",
            }
        }),
    );

    let published = session.wait_for("textDocument/publishDiagnostics");
    let diagnostics = published["params"]["diagnostics"]
        .as_array()
        .expect("diagnostics");
    let for_broken: Vec<&Value> = diagnostics
        .iter()
        .filter(|d| d["source"] == json!("bestowen"))
        .collect();
    assert!(
        !for_broken.is_empty(),
        "a truncated def must produce a diagnostic, got {diagnostics:?}"
    );

    // And it keeps serving after the error.
    let symbols = session.request(
        7,
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": uri}}),
    );
    assert!(
        symbols.get("error").is_none(),
        "the server must survive a broken file"
    );
    let _ = std::fs::remove_dir_all(&root);
}
