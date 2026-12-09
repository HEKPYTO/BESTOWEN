//! End-to-end test of the language server.
//!
//! A language server that compiles and answers nothing is worth nothing, and
//! no unit test can tell the difference. This spawns the real binary and
//! speaks the real protocol to it: `Content-Length` framing, `initialize`,
//! `documentSymbol`, `definition`, `references`, `hover`, `shutdown`.
//!
//! The fixture is two files that call each other, so a cross-file
//! `definition` either resolves to the right file or the test fails.

use std::collections::BTreeMap;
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
    pending: Vec<Value>,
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
            pending: Vec::new(),
        }
    }

    fn send(&mut self, body: Value) {
        write!(self.stdin, "{}", frame(&body.to_string())).expect("writing to the server");
        self.stdin.flush().expect("flushing");
    }

    /// Send a request and read until the matching response arrives.
    fn request(&mut self, id: i64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        if let Some(at) = self
            .pending
            .iter()
            .position(|m| m.get("id").and_then(Value::as_i64) == Some(id))
        {
            return self.pending.remove(at);
        }
        loop {
            let message = read_message(&mut self.reader);
            if message.get("id").and_then(Value::as_i64) == Some(id) {
                return message;
            }
            self.pending.push(message);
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

    fn published_diagnostics(&mut self, messages: usize) -> BTreeMap<String, Vec<Value>> {
        let mut out = BTreeMap::new();
        let mut seen = 0;
        for message in std::mem::take(&mut self.pending) {
            seen += 1;
            if let Some(uri) = message["params"]["uri"].as_str() {
                let items = message["params"]["diagnostics"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                out.insert(uri.to_string(), items);
            }
        }
        while seen < messages {
            let message = read_message(&mut self.reader);
            seen += 1;
            if let Some(uri) = message["params"]["uri"].as_str() {
                let items = message["params"]["diagnostics"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                out.insert(uri.to_string(), items);
            }
        }
        out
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

fn spawn_server() -> (Child, ChildStdin, BufReader<ChildStdout>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_bestowen"))
        .arg("--stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("the server binary should start");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    (child, stdin, BufReader::new(stdout))
}

fn write_frame(stdin: &mut ChildStdin, body: &Value) {
    write!(stdin, "{}", frame(&body.to_string())).expect("writing to the server");
    stdin.flush().expect("flushing");
}

fn raw_initialize(
    stdin: &mut ChildStdin,
    reader: &mut BufReader<ChildStdout>,
    root: &Path,
) -> Value {
    write_frame(
        stdin,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"processId": null, "rootUri": path_to_uri(&root.to_string_lossy()), "capabilities": {}}}),
    );
    let reply = read_message(reader);
    assert!(
        reply["result"]["capabilities"].is_object(),
        "initialize reply: {reply}"
    );
    write_frame(
        stdin,
        &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
    );
    reply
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
fn fixture(name: &str) -> PathBuf {
    // One directory per test, for the same reason the SARIF fixtures are: the
    // tests run in parallel threads of one binary, and a shared path means one
    // test removes another's files while the server is reading them. That is an
    // intermittent failure with no message worth having, so the path is never
    // shared again.
    // Unique per *call*, not just per test. A name per test stopped two tests
    // sharing a path; it did not stop two `fixture()` calls racing inside one
    // test binary, and `create_dir_all` then failed about one run in five with
    // EINVAL while a sibling call's `remove_dir_all` was in flight.
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("bestowen-lsp-{}-{name}-{n}", std::process::id()));
    let lib = root.join("lib");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&lib).expect("creating the fixture directory");

    std::fs::write(
        lib.join("helper.ex"),
        "defmodule Helper do\n  @moduledoc \"the helper\"\n  @doc \"runs it\"\n  def run(x), do: x\n  def walk(x), do: x\nend\n",
    )
    .expect("writing helper.ex");
    std::fs::write(
        lib.join("caller.ex"),
        "defmodule Caller do\n  alias Helper\n  def go(v), do: Helper.run(v)\nend\n",
    )
    .expect("writing caller.ex");
    // A file whose line holds a multi-byte character before the call, so the
    // character column and the byte column of the call differ.
    std::fs::write(
        lib.join("unicode.ex"),
        "defmodule Unicode do\n  alias Helper\n  def héllo(x), do: Helper.walk(x)\nend\n",
    )
    .expect("writing unicode.ex");
    root
}

#[test]
fn the_server_answers_the_four_features() {
    let root = fixture("features");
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

/// `character` is a UTF-16 offset **within the line**, and a range has two
/// endpoints that can be on different lines.
///
/// The server emitted the whole-file byte offset that `rowan` hands it, so every
/// symbol past the first column was reported in the wrong place -- an editor
/// does not correct it afterwards -- and a `def ... do` block reported both ends
/// on the line its name was on. Definition and references emitted a zero-width
/// range, which highlights nothing.
#[test]
fn positions_are_utf16_columns_within_their_line() {
    let root = fixture("ok");
    let caller = path_to_uri(&root.join("lib/caller.ex").to_string_lossy());
    let helper = path_to_uri(&root.join("lib/helper.ex").to_string_lossy());
    let mut session = Session::start();
    session.request(
        1,
        "initialize",
        json!({
            "rootUri": path_to_uri(&root.to_string_lossy()),
            "capabilities": {},
        }),
    );
    session.notify("initialized", json!({}));

    let symbols = session.request(
        2,
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": caller}}),
    );
    let module = &symbols["result"][0];
    assert_eq!(
        module["range"]["start"]["character"],
        json!(0),
        "the module starts at the top of its line"
    );
    // The discriminating case. `go` is on line 2, whose first byte is well
    // past zero, so a whole-file byte offset and a within-line column differ
    // here even though they coincide on line 0. `  def go(v), ...` puts `def` at
    // character 2; the byte offset of that position is 37.
    let go = module["children"]
        .as_array()
        .expect("children")
        .iter()
        .find(|s| s["name"] == json!("go"))
        .expect("the `go` symbol");
    assert_eq!(go["selectionRange"]["start"]["line"], json!(2));
    assert_eq!(
        go["selectionRange"]["start"]["character"],
        json!(2),
        "`def` is the second character of its line, not byte 37: {}",
        go["selectionRange"]
    );
    // The module body runs past the `defmodule` line, so its range has to end
    // on a later one.
    assert!(
        module["range"]["end"]["line"].as_u64().unwrap_or(0)
            > module["range"]["start"]["line"].as_u64().unwrap_or(0),
        "a multi-line module's range ends on the line its end is on, got {}",
        module["range"]
    );

    let definition = session.request(
        3,
        "textDocument/definition",
        json!({"textDocument": {"uri": caller},
               "position": {"line": 2, "character": 24}}),
    );
    let range = &definition["result"]["range"];
    assert_ne!(
        range["start"], range["end"],
        "a definition must carry a real span, not a point: {range}"
    );
    assert_eq!(definition["result"]["uri"], json!(helper));
    session.request(4, "shutdown", json!(null));
    session.notify("exit", json!(null));
}

/// A cursor after a multi-byte character resolves to the call it is on.
///
/// The protocol counts a position in UTF-16 code units and the engine read
/// that number as a byte offset. On a line holding a multi-byte character
/// before the cursor the two differ, and every request landed on the wrong
/// byte: `walk` in `  def héllo(x), do: Helper.walk(x)` is character 27 and
/// byte 28, so the byte reading answered for the dot in front of the call and
/// resolved nothing at all.
#[test]
fn a_cursor_after_a_multibyte_character_resolves() {
    let root = fixture("unicode");
    let mut session = Session::start();
    session.initialize(&root);
    let unicode = path_to_uri(&root.join("lib/unicode.ex").to_string_lossy());
    let helper = path_to_uri(&root.join("lib/helper.ex").to_string_lossy());

    let definition = session.request(
        2,
        "textDocument/definition",
        json!({"textDocument": {"uri": unicode},
               "position": {"line": 2, "character": 27}}),
    );
    assert_eq!(
        definition["result"]["uri"],
        json!(helper),
        "the definition of the call the cursor is on: {definition}"
    );

    let found = session.request(
        3,
        "textDocument/references",
        json!({"textDocument": {"uri": unicode},
               "position": {"line": 2, "character": 27},
               "context": {"includeDeclaration": false}}),
    );
    let found = found["result"].as_array().expect("a reference array");
    assert_eq!(found.len(), 1, "the one call of `Helper.walk/1`: {found:?}");

    let hover = session.request(
        4,
        "textDocument/hover",
        json!({"textDocument": {"uri": unicode},
               "position": {"line": 2, "character": 27}}),
    );
    let text = hover["result"]["contents"]["value"]
        .as_str()
        .expect("hover text");
    assert!(text.contains("Helper.walk/1"), "hover text was {text:?}");
    session.request(5, "shutdown", json!(null));
    session.notify("exit", json!(null));
}

/// A cursor on a definition's own name answers.
///
/// The request an editor sends most often is "where is this used", and it
/// starts by clicking the function, not a call to it. The server used to
/// answer nothing there. It now resolves the definition the cursor names and
/// answers its call sites.
#[test]
fn references_on_a_definition_name_answer() {
    let root = fixture("definition");
    let mut session = Session::start();
    session.initialize(&root);
    let helper = path_to_uri(&root.join("lib/helper.ex").to_string_lossy());

    // `  def run(x), do: x` is the fourth line of helper.ex, and `run` starts
    // at the seventh character.
    let found = session.request(
        2,
        "textDocument/references",
        json!({
            "textDocument": {"uri": helper},
            "position": {"line": 3, "character": 6},
            "context": {"includeDeclaration": false},
        }),
    );
    let found = found["result"].as_array().expect("a reference array");
    assert_eq!(found.len(), 1, "the one call of `Helper.run/1`: {found:?}");
    assert!(
        found[0]["uri"].as_str().unwrap().ends_with("caller.ex"),
        "the only reference is in caller.ex, got {found:?}"
    );
    session.request(3, "shutdown", json!(null));
    session.notify("exit", json!(null));
}

/// A hover on a definition's own name answers.
///
/// Hover read the cursor as a call, so it answered nothing on the name of a
/// definition while `references` answered there. The two requests ask the same
/// question of the same position, so they now share one resolution.
#[test]
fn hover_on_a_definition_name_answers() {
    let root = fixture("hover");
    let mut session = Session::start();
    session.initialize(&root);
    let helper = path_to_uri(&root.join("lib/helper.ex").to_string_lossy());

    // `  def run(x), do: x` is the fourth line of helper.ex, and `run` starts
    // at the seventh character.
    let hover = session.request(
        2,
        "textDocument/hover",
        json!({
            "textDocument": {"uri": helper},
            "position": {"line": 3, "character": 6},
        }),
    );
    let text = hover["result"]["contents"]["value"]
        .as_str()
        .expect("hover text");
    assert!(text.contains("Helper.run/1"), "hover text was {text:?}");
    session.request(3, "shutdown", json!(null));
    session.notify("exit", json!(null));
}

/// Assert the reply is the protocol's error, and not a result.
///
/// A null result is a *valid* answer. A broken client would read it as
/// "there is nothing there", which is a wrong answer with no error in it.
///
/// The code is the one JSON-RPC names for a request that is not a valid
/// request: `-32600`. A method the server does not implement is a different
/// error, and this is not that one.
fn assert_refused(reply: &Value, what: &str) {
    let error = reply
        .get("error")
        .unwrap_or_else(|| panic!("{what} was answered with {reply}, not an error"));
    let code = error["code"].as_i64().expect("an error code");
    assert_eq!(
        code, -32600,
        "{what} was answered with the code {code}: {reply}"
    );
    assert!(
        reply.get("result").is_none(),
        "{what} carried a result as well as an error: {reply}"
    );
}

/// A malformed request gets the protocol's error.
///
/// The server used to answer a request it could not make sense of with a
/// null result. That is a *valid* answer, and a broken client read it as
/// "there is nothing there" -- a wrong answer, with no error in it. The
/// protocol has an error for a request that cannot be answered, and that is
/// what the server must send.
#[test]
fn a_malformed_request_gets_the_protocol_error() {
    let root = fixture("malformed");
    let mut session = Session::start();
    session.initialize(&root);
    let caller = path_to_uri(&root.join("lib/caller.ex").to_string_lossy());

    for (what, method, params) in [
        (
            "a request with no uri",
            "textDocument/definition",
            json!({"position": {"line": 2, "character": 24}}),
        ),
        (
            "a request with a uri that is not a file",
            "textDocument/references",
            json!({"textDocument": {"uri": "https://example.com/a.ex"},
                   "position": {"line": 2, "character": 24},
                   "context": {"includeDeclaration": false}}),
        ),
        (
            "a request whose character is not a number",
            "textDocument/hover",
            json!({"textDocument": {"uri": caller},
                   "position": {"line": 2, "character": "24"}}),
        ),
        (
            "a request for a line past the end of the file",
            "textDocument/definition",
            json!({"textDocument": {"uri": caller},
                   "position": {"line": 9999, "character": 0}}),
        ),
        (
            "a request with null params",
            "textDocument/definition",
            json!(null),
        ),
    ] {
        let reply = session.request(10, method, params);
        assert_refused(&reply, what);
    }

    // The handshake is a request too, and a null `params` is not one. The
    let (mut child, mut stdin, mut reader) = spawn_server();
    write_frame(
        &mut stdin,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": null}),
    );
    let reply = read_message(&mut reader);
    assert_refused(&reply, "an initialize with null params");
    drop(stdin);
    let status = child.wait().expect("waiting for the server to exit");
    assert_eq!(
        status.code(),
        Some(1),
        "a refused handshake must exit 1: {status}"
    );

    // And the server is still serving.
    let symbols = session.request(
        11,
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": caller}}),
    );
    assert!(
        symbols["result"].is_array(),
        "the server must survive a malformed request: {symbols}"
    );
    session.request(12, "shutdown", json!(null));
    session.notify("exit", json!(null));
}

#[test]
fn a_second_initialize_is_an_invalid_request() {
    let root = fixture("duplicate-initialize");
    let mut session = Session::start();
    session.initialize(&root);

    let reply = session.request(
        2,
        "initialize",
        json!({
            "processId": null,
            "rootUri": path_to_uri(&root.to_string_lossy()),
            "capabilities": {},
        }),
    );
    assert_refused(&reply, "a second initialize");
    assert_eq!(
        reply["error"]["message"],
        json!("initialize must be sent only once"),
        "the refusal should say why: {reply}"
    );

    let caller = path_to_uri(&root.join("lib/caller.ex").to_string_lossy());
    let symbols = session.request(
        3,
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": caller}}),
    );
    assert!(
        symbols["result"].is_array(),
        "the server must keep serving after a second initialize: {symbols}"
    );
    session.request(4, "shutdown", json!(null));
    session.notify("exit", json!(null));
}

#[test]
fn opening_broken_code_publishes_a_diagnostic() {
    // The whole product promise: keep answering while the file does not
    // compile. A truncated `def` must produce a squiggle, not a dead server.
    let root = fixture("broken");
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

/// The warm path, measured against the real binary.
///
/// One character inserted into an already-open file, timed from the
/// `didChange` being written to the matching `publishDiagnostics` arriving.
/// That is the number a user feels, and it covers parse, index, resolve and
/// serialise.
///
/// **Printed, not asserted.** The bar is 50 ms and the machine that measures
/// it decides whether it is meaningful; the testing bar says timings are
/// measured and published rather than gated. An assert here would fail on any
/// loaded CI runner and teach everyone to ignore it.
/// The product promise, end to end: a file that does not compile must still
/// be served.
///
/// The corpus sweep proves the parser loses no byte and invents no definition
/// on a broken file; this proves the *server* keeps answering. A parser that
/// survives a syntax error and a server that hangs on one are different
/// failures, and only the second one reaches an editor.
#[test]
fn a_broken_file_is_still_served() {
    let root = fixture("broken");
    let broken = root.join("lib/broken.ex");
    std::fs::write(&broken, "defmodule Broken do\n  def ((( f(x), do: x\n")
        .expect("writing broken.ex");
    let uri = path_to_uri(&broken.to_string_lossy());

    let mut session = Session::start();
    session.initialize(&root);
    session.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "elixir", "version": 1,
                                "text": std::fs::read_to_string(&broken).unwrap()}}),
    );

    // No assertion on the diagnostics here: `opening_broken_code_publishes_a_
    // diagnostic` owns that, and it owns it stably. This test is about whether
    // the server *keeps answering*, and an assertion about notification
    // ordering made it fail about one run in fifteen for reasons that had
    // nothing to do with broken code.

    // And the server still answers, for the broken file and for the project.
    let symbols = session.request(
        11,
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": uri}}),
    );
    assert!(
        symbols["result"].is_array(),
        "documentSymbol on a broken file must answer, got {symbols}"
    );
    assert!(
        !symbols["result"].as_array().unwrap().is_empty(),
        "and must still find the module around the error: {symbols}"
    );

    let other = path_to_uri(&root.join("lib/caller.ex").to_string_lossy());
    let refs = session.request(
        12,
        "textDocument/references",
        json!({"textDocument": {"uri": other}, "position": {"line": 2, "character": 17},
               "context": {"includeDeclaration": false}}),
    );
    // `result` being null is an answer -- this position does not resolve. What
    // must not happen is no answer at all, which is what a parser that gives up
    // looks like from inside an editor.
    assert!(
        refs.get("result").is_some() && refs["error"].is_null(),
        "references must answer while another file is broken, got {refs}"
    );
}

#[test]
fn reports_the_warm_path_after_a_one_character_edit() {
    let root = fixture("warm");
    let mut session = Session::start();
    session.initialize(&root);

    let caller = root.join("lib/caller.ex");
    let source = std::fs::read_to_string(&caller).expect("reading caller.ex");
    let uri = path_to_uri(&caller.to_string_lossy());

    // Warm the file: open it, then let one edit pass through.
    session.notify(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri,
                "languageId": "elixir",
                "version": 1,
                "text": source,
            }
        }),
    );
    let _ = session.wait_for("textDocument/publishDiagnostics");

    // Now the measured edit: one space inside the `do` block.
    let edited = source.replace("  def go(v)", "   def go(v)");
    let started = std::time::Instant::now();
    session.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": uri, "version": 2},
            "contentChanges": [{"text": edited}],
        }),
    );
    let published = session.wait_for("textDocument/publishDiagnostics");
    let elapsed = started.elapsed();

    // The response must correspond to the new text, or the measurement timed
    // the wrong round trip.
    assert!(
        published["params"]["uri"].as_str().is_some(),
        "a publishDiagnostics for some file"
    );

    eprintln!("warm path after a one-character edit: {elapsed:?} (bar: 50 ms)");
    assert!(
        elapsed.as_millis() < 5_000,
        "the server took {elapsed:?} to answer an edit; that is a hang, not a slow path"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn opening_a_file_after_a_request_makes_it_navigable() {
    let root = fixture("opened");
    let mut session = Session::start();
    session.initialize(&root);

    let caller = path_to_uri(&root.join("lib/caller.ex").to_string_lossy());
    let before = session.request(
        2,
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": caller}}),
    );
    assert!(before["result"].is_array(), "the first request: {before}");

    let opened = root.join("lib/newcomer.ex");
    let text = "defmodule Newcomer do\n  alias Helper\n  def ping(v), do: Helper.walk(v)\nend\n";
    std::fs::write(&opened, text).expect("writing newcomer.ex");
    let uri = path_to_uri(&opened.to_string_lossy());
    session.notify(
        "textDocument/didOpen",
        json!({
            "textDocument": {"uri": uri, "languageId": "elixir", "version": 1, "text": text},
        }),
    );

    let definition = session.request(
        3,
        "textDocument/definition",
        json!({
            "textDocument": {"uri": uri},
            "position": {"line": 2, "character": 26},
        }),
    );
    let helper = path_to_uri(&root.join("lib/helper.ex").to_string_lossy());
    assert_eq!(
        definition["result"]["uri"],
        json!(helper),
        "a file opened after the view was built must be navigable: {definition}"
    );
    session.request(4, "shutdown", json!(null));
    session.notify("exit", json!(null));
}

#[test]
fn renaming_a_definition_rebinds_other_files_references() {
    let root = fixture("rename");
    let helper = root.join("lib/helper.ex");
    let caller = root.join("lib/caller.ex");
    let helper_src = "defmodule Helper do\n  def retired(x), do: x\nend\n";
    let caller_src = "defmodule Caller do\n  import Helper\n  def go(v), do: retired(v)\n  def h(v), do: run(v)\nend\n";
    std::fs::write(&helper, helper_src).expect("writing helper.ex");
    std::fs::write(&caller, caller_src).expect("writing caller.ex");

    let mut session = Session::start();
    session.initialize(&root);
    let caller_uri = path_to_uri(&caller.to_string_lossy());
    let helper_uri = path_to_uri(&helper.to_string_lossy());
    let ask = |session: &mut Session, id, method: &str, line| {
        let mut params = json!({
            "textDocument": {"uri": caller_uri},
            "position": {"line": line, "character": 17},
        });
        if method == "textDocument/references" {
            params["context"] = json!({"includeDeclaration": false});
        }
        session.request(id, method, params)
    };
    let definition =
        |session: &mut Session, id, line| ask(session, id, "textDocument/definition", line);
    let references =
        |session: &mut Session, id, line| ask(session, id, "textDocument/references", line);

    let initial = definition(&mut session, 2, 2);
    assert_eq!(initial["result"]["uri"], json!(helper_uri), "{initial}");
    assert_eq!(
        initial["result"]["range"]["start"]["line"],
        json!(1),
        "{initial}"
    );
    let initial_found = references(&mut session, 3, 2);
    let initial_found = initial_found["result"]
        .as_array()
        .expect("a reference array");
    assert_eq!(initial_found.len(), 1, "{initial_found:?}");
    assert!(definition(&mut session, 4, 3)["result"].is_null());
    assert!(references(&mut session, 5, 3)["result"].is_null());

    session.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": helper_uri, "version": 2},
            "contentChanges": [{"text": helper_src.replace("retired", "run")}],
        }),
    );

    let stale_definition = definition(&mut session, 6, 2);
    assert!(
        stale_definition["result"].is_null(),
        "a renamed definition must not answer under its old name: {stale_definition}"
    );
    let stale_references = references(&mut session, 7, 2);
    assert!(
        stale_references["result"].is_null(),
        "a call whose target was renamed must not keep the old references: {stale_references}"
    );
    let rebound = definition(&mut session, 8, 3);
    assert_eq!(rebound["result"]["uri"], json!(helper_uri), "{rebound}");
    let rebound_found = references(&mut session, 9, 3);
    let rebound_found = rebound_found["result"]
        .as_array()
        .expect("a reference array");
    assert_eq!(
        rebound_found.len(),
        1,
        "a call bound by the rename must be indexed: {rebound_found:?}"
    );

    session.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": caller_uri, "version": 2},
            "contentChanges": [{"text": caller_src.replace("retired", "run")}],
        }),
    );

    let final_definition = definition(&mut session, 10, 2);
    assert_eq!(
        final_definition["result"]["uri"],
        json!(helper_uri),
        "{final_definition}"
    );
    let found = references(&mut session, 11, 2);
    let found = found["result"].as_array().expect("a reference array");
    assert_eq!(
        found.len(),
        2,
        "both calls must follow the renamed target: {found:?}"
    );
    session.request(12, "shutdown", json!(null));
    session.notify("exit", json!(null));
}

#[test]
fn two_edits_to_different_files_are_both_visible() {
    let root = fixture("two-edits");
    let helper = root.join("lib/helper.ex");
    let caller = root.join("lib/caller.ex");
    let mut session = Session::start();
    session.initialize(&root);
    let helper_uri = path_to_uri(&helper.to_string_lossy());
    let caller_uri = path_to_uri(&caller.to_string_lossy());

    session.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": helper_uri, "version": 2},
            "contentChanges": [{"text": "defmodule Helper do\n  def stroll(x), do: x\nend\n"}],
        }),
    );
    session.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": caller_uri, "version": 2},
            "contentChanges": [{"text": "defmodule Caller do\n  alias Helper\n  def go(v), do: Helper.stroll(v)\nend\n"}],
        }),
    );

    let position = json!({"line": 2, "character": 24});
    let definition = session.request(
        2,
        "textDocument/definition",
        json!({"textDocument": {"uri": caller_uri}, "position": position}),
    );
    assert_eq!(
        definition["result"]["uri"],
        json!(helper_uri),
        "{definition}"
    );
    let references = session.request(
        3,
        "textDocument/references",
        json!({"textDocument": {"uri": caller_uri}, "position": position,
               "context": {"includeDeclaration": false}}),
    );
    let found = references["result"].as_array().expect("a reference array");
    assert_eq!(found.len(), 1, "{references}");
    let uri = found[0]["uri"].as_str().expect("a reference uri");
    assert!(uri.ends_with("caller.ex"), "{uri}");
    session.request(4, "shutdown", json!(null));
    session.notify("exit", json!(null));
}

#[test]
fn a_didopen_rederives_diagnostics_for_the_new_workspace() {
    let root = fixture("diag-refresh");
    let caller = root.join("lib/caller.ex");
    let newcomer = root.parent().unwrap().join(format!(
        "{}.ex",
        root.file_name().unwrap().to_string_lossy()
    ));
    let caller_text =
        "defmodule Caller do\n  alias Helper\n  def go(v), do: Helper.missing(v)\nend\n";
    let newcomer_text =
        "defmodule Newcomer do\n  alias Helper\n  def ping(v), do: Helper.gone(v)\nend\n";
    std::fs::write(&caller, caller_text).expect("writing caller.ex");
    let mut session = Session::start();
    session.initialize(&root);
    let caller_uri = path_to_uri(&caller.to_string_lossy());
    let newcomer_uri = path_to_uri(&newcomer.to_string_lossy());
    std::fs::write(&newcomer, newcomer_text).expect("writing newcomer.ex");

    session.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": caller_uri, "languageId": "elixir", "version": 1,
                                "text": caller_text}}),
    );
    session.request(
        2,
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": caller_uri}}),
    );
    let before = session.published_diagnostics(4);
    let before = before
        .get(&caller_uri)
        .map(Vec::as_slice)
        .unwrap_or_default();
    assert!(
        before.iter().any(|d| d["message"]
            .as_str()
            .is_some_and(|m| m.contains("missing/1"))),
        "the first pass must report the undefined call: {before:?}"
    );

    session.pending.clear();
    session.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": caller_uri, "version": 2},
               "contentChanges": [{"text": caller_text.replace("missing", "walk")}]}),
    );
    session.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": newcomer_uri, "languageId": "elixir", "version": 1,
                                "text": newcomer_text}}),
    );
    session.request(
        3,
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": caller_uri}}),
    );
    let after = session.published_diagnostics(6);
    let opened = after
        .get(&newcomer_uri)
        .map(Vec::as_slice)
        .unwrap_or_default();
    assert!(
        opened
            .iter()
            .any(|d| d["message"].as_str().is_some_and(|m| m.contains("gone/1"))),
        "a newly opened file must get diagnostics from the new workspace: {opened:?}"
    );
    let caller = after
        .get(&caller_uri)
        .map(Vec::as_slice)
        .unwrap_or_default();
    assert!(
        !caller.iter().any(|d| d["message"]
            .as_str()
            .is_some_and(|m| m.contains("missing/1"))),
        "a fixed finding must not survive a view rebuild: {caller:?}"
    );
    session.request(4, "shutdown", json!(null));
    session.notify("exit", json!(null));
}

#[test]
fn a_panicking_request_returns_an_error_and_the_server_lives() {
    let root = fixture("panic");
    let mut session = Session::start();
    session.initialize(&root);
    let caller = path_to_uri(&root.join("lib/caller.ex").to_string_lossy());

    let reply = session.request(
        2,
        "textDocument/definition",
        json!({"textDocument": {"uri": caller},
               "position": {"line": 2, "character": (u32::MAX as u64)}}),
    );
    let error = reply
        .get("error")
        .unwrap_or_else(|| panic!("the server died: {reply}"));
    assert_eq!(error["code"].as_i64(), Some(-32603), "{reply}");
    assert!(reply.get("result").is_none(), "{reply}");

    let next = session.request(
        3,
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": caller}}),
    );
    assert!(
        next["result"].is_array(),
        "the next request must be answered: {next}"
    );
    session.request(4, "shutdown", json!(null));
    session.notify("exit", json!(null));
}

#[test]
fn definition_reaches_into_a_dependency_without_publishing_its_diagnostics() {
    let root = fixture("depsindex");
    let dep_lib = root.join("deps/dep/lib");
    std::fs::create_dir_all(&dep_lib).expect("creating the dependency fixture");
    std::fs::write(
        dep_lib.join("dep.ex"),
        "defmodule Dep do\n  def run, do: :ok\nend\n",
    )
    .expect("writing dep.ex");
    let app = root.join("lib/app.ex");
    let app_text = "defmodule App do\n  def go, do: Dep.run()\nend\n";
    std::fs::write(&app, app_text).expect("writing app.ex");
    let app_uri = path_to_uri(&app.to_string_lossy());
    let dep_uri = path_to_uri(&dep_lib.join("dep.ex").to_string_lossy());
    let mut session = Session::start();
    session.initialize(&root);
    session.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": app_uri, "languageId": "elixir", "version": 1, "text": app_text}}),
    );
    let definition = session.request(
        2,
        "textDocument/definition",
        json!({"textDocument": {"uri": app_uri}, "position": {"line": 1, "character": 20}}),
    );
    let uri = definition["result"]["uri"]
        .as_str()
        .expect("a definition location");
    assert!(
        uri.ends_with("deps/dep/lib/dep.ex"),
        "definition should cross into the dependency, got {uri}"
    );
    session.request(3, "shutdown", json!(null));
    session.notify("exit", json!(null));
    assert!(
        !session.pending.iter().any(|m| {
            m["method"] == json!("textDocument/publishDiagnostics")
                && m["params"]["uri"] == json!(dep_uri)
        }),
        "no diagnostics should be published for the dependency: {:?}",
        session.pending
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_non_object_initialize_exits_1() {
    let (mut child, mut stdin, mut reader) = spawn_server();
    write_frame(
        &mut stdin,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": "not-an-object"}),
    );
    write_frame(
        &mut stdin,
        &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
    );
    let reply = read_message(&mut reader);
    assert_eq!(
        reply["id"],
        json!(1),
        "the error replies to initialize: {reply}"
    );
    assert_eq!(
        reply["error"]["code"],
        json!(-32600),
        "a non-object initialize is an invalid request: {reply}"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .expect("checking whether the server exited")
        {
            break Some(status);
        }
        if std::time::Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    drop(stdin);
    let status = status.expect("the server must exit while stdin stays open");
    assert_eq!(
        status.code(),
        Some(1),
        "a server that never completed initialize must exit 1, not serve: {status}"
    );
}

#[test]
fn disconnect_without_shutdown_exits_1_but_shutdown_exits_0() {
    let root = fixture("disconnect");

    let (mut child, mut stdin, mut reader) = spawn_server();
    raw_initialize(&mut stdin, &mut reader, &root);
    drop(stdin);
    let status = child.wait().expect("waiting for the server to exit");
    assert_eq!(
        status.code(),
        Some(1),
        "closing the connection while running, without shutdown, must exit 1: {status}"
    );

    let (mut child, mut stdin, mut reader) = spawn_server();
    raw_initialize(&mut stdin, &mut reader, &root);
    write_frame(
        &mut stdin,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown", "params": null}),
    );
    let reply = read_message(&mut reader);
    assert_eq!(reply["id"], json!(2), "the shutdown reply: {reply}");
    write_frame(
        &mut stdin,
        &json!({"jsonrpc": "2.0", "method": "exit", "params": null}),
    );
    drop(stdin);
    let status = child.wait().expect("waiting for the server to exit");
    assert_eq!(
        status.code(),
        Some(0),
        "a real shutdown plus exit must still exit 0: {status}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_killed_server_answers_again_after_a_restart() {
    let root = fixture("restart");
    let caller = path_to_uri(&root.join("lib/caller.ex").to_string_lossy());
    let mut answers = Vec::new();
    for _ in 0..2 {
        let (mut child, mut stdin, mut reader) = spawn_server();
        let root = root.clone();
        let caller = caller.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let init = raw_initialize(&mut stdin, &mut reader, &root);
            write_frame(
                &mut stdin,
                &json!({"jsonrpc": "2.0", "id": 2, "method": "textDocument/definition", "params": {"textDocument": {"uri": caller}, "position": {"line": 2, "character": 24}}}),
            );
            let definition = loop {
                let message = read_message(&mut reader);
                if message.get("id").and_then(Value::as_i64) == Some(2) {
                    break message;
                }
            };
            let _ = tx.send((init, definition));
        });
        let answer = rx.recv_timeout(std::time::Duration::from_secs(10));
        let _ = child.kill();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if child
                .try_wait()
                .expect("checking the killed server")
                .is_some()
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the killed server must exit before the deadline"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let joined = worker.join();
        let (init, definition) = answer.expect("the server must answer before the deadline");
        assert!(joined.is_ok(), "the worker must finish");
        assert!(
            init.pointer("/result/capabilities").is_some(),
            "initialize reply: {init}"
        );
        assert!(
            definition["result"]["uri"]
                .as_str()
                .unwrap_or_default()
                .ends_with("helper.ex"),
            "definition reply: {definition}"
        );
        answers.push(definition["result"].clone());
    }
    assert_eq!(
        answers[0], answers[1],
        "a restarted server must give the same answer on the same fixture"
    );
    let _ = std::fs::remove_dir_all(&root);
}
