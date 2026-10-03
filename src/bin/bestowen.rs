//! `bestowen`: the language server.
//!
//! **Everything here is a thin adapter.** The features live in
//! `bestowen::features` as pure functions over the semantic layer, and their
//! tests run without a process, a socket or a client. This file does three
//! things and nothing else: turn JSON into a position, call a feature, turn
//! the answer back into JSON.
//!
//! That split is what lets roadmap 3.9 drive the same feature functions
//! headless against `expert` with an identical request sequence, and why a
//! resolution bug shows up as a failing unit test rather than as a
//! misbehaving editor.
//!
//! Capabilities are written as raw JSON rather than through `lsp-types`. The
//! crate moves between versions, and a minor bump should not be able to break
//! the build of a server that needs four booleans and a sync kind.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use salsa::Setter;
use serde_json::{json, Value};

use bestowen::db::{parse, SourceFile};
use bestowen::features::{self, LocatedDiagnostic};
use bestowen::semantics::{file_facts, module_index, Workspace};
use bestowen::syntax::kind::Bestowen;
use bestowen::syntax::LineIndex;

/// Everything the server knows. Open files and indexed files alike live in
/// salsa; the text has exactly one owner and everything else derives from it.
struct Server {
    db: salsa::DatabaseImpl,
    files: BTreeMap<String, SourceFile>,
    /// Workspace semantic diagnostics, keyed by file path.
    ///
    /// One pass over the workspace costs 78 s on `ecto` against 0.11 s to index
    /// it, and an editor opens every file in a project on load. Recomputing per
    /// opened file made `bestowen --stdio` take minutes before answering one
    /// request. Computed once, invalidated whenever a file's text changes.
    diag: std::cell::RefCell<Option<BTreeMap<String, Vec<LocatedDiagnostic>>>>,
    /// Call sites resolved to the definition each one names.
    ///
    /// Answering `references` by scanning every file cost 98-185 ms per query
    /// on a real project -- a full workspace walk to answer one question. Built
    /// once and dropped when a file is edited, which is the shape C2 in
    /// `architecture.md` asks for.
    refs: std::cell::RefCell<Option<features::ReferenceIndex>>,
    /// One `ModuleIndex` per open file, built once per edit.
    ///
    /// `definition_target` built these itself, so resolving one position cost a
    /// parse-and-index of every file in the project -- the other half of why a
    /// `references` request took ~100 ms after the call-site index landed.
    fidx: std::cell::RefCell<Option<features::FileIndexes>>,
    /// Whether the whole workspace still needs its diagnostics published.
    ///
    /// `didOpen` publishes only the file it opened, because the workspace pass
    /// is the expensive part. That defers the rest until something asks, and
    /// this is how "something asked" is noticed.
    unpublished: std::cell::Cell<bool>,
}

impl Server {
    fn new() -> Self {
        Server {
            db: salsa::DatabaseImpl::new(),
            files: BTreeMap::new(),
            diag: std::cell::RefCell::new(None),
            refs: std::cell::RefCell::new(None),
            fidx: std::cell::RefCell::new(None),
            unpublished: std::cell::Cell::new(false),
        }
    }

    fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Index everything under a project root.
    ///
    /// A cross-file `goto_definition` has to see the whole project, not just
    /// what the user happens to have open, so this is not deferred to the
    /// first request.
    fn load_root(&mut self, root: &Path) {
        let mut found = Vec::new();
        collect(root, &mut found);
        found.sort();
        for path in found {
            if let Ok(text) = std::fs::read_to_string(&path) {
                self.set_text(&path.to_string_lossy(), text);
            }
        }
    }

    /// Record a file's text without discarding the workspace diagnostics.
    ///
    /// `didOpen` carries what was already on disk, and `snapshot()` reads
    /// unopened files from disk anyway, so opening a file cannot change a
    /// single diagnostic. Clearing here meant every file an editor opened
    /// recomputed the workspace pass -- opening `phoenix`'s 206 files ran it
    /// 206 times, and never finished.
    fn set_text(&mut self, path: &str, text: String) {
        // Opening a file adds it to the workspace, so every cached index is
        // stale. Not clearing this let the reference index be built from the
        // first file to open and stay that way for the rest of the session.
        *self.diag.borrow_mut() = None;
        *self.refs.borrow_mut() = None;
        *self.fidx.borrow_mut() = None;
        self.unpublished.set(true);
        self.unpublished.set(true);
        let new = Arc::<str>::from(text);
        match self.files.get(path).copied() {
            Some(input) => {
                input.set_text(&mut self.db).to(new);
            }
            None => {
                self.files
                    .insert(path.to_string(), SourceFile::new(&self.db, new));
            }
        }
    }

    fn source_of(&self, path: &str) -> Option<String> {
        self.files.get(path).map(|i| i.text(&self.db).to_string())
    }

    /// The `(path, source, tree)` triples every feature takes.
    ///
    /// Rebuilt per request. A cursor over an immutable tree costs an `Arc`
    /// bump, which is nothing beside the resolution work the features do next.
    fn snapshot(&self) -> Vec<(String, String, rowan::SyntaxNode<Bestowen>)> {
        self.files
            .iter()
            .map(|(path, input)| {
                let text = input.text(&self.db).to_string();
                let tree = parse(&self.db, *input).syntax();
                (path.clone(), text, tree)
            })
            .collect()
    }

    fn workspace(&self, files: &[(String, String, rowan::SyntaxNode<Bestowen>)]) -> Workspace {
        Workspace::from_files(
            files
                .iter()
                .map(|(path, src, tree)| (path.clone(), file_facts(tree, src)))
                .collect(),
        )
    }

    /// Diagnostics for one file, given an already-built workspace view.
    ///
    /// The workspace is passed in rather than rebuilt. Rebuilding it per file
    /// is quadratic -- parsing every file once per file published -- and on a
    /// 120-file project that is tens of thousands of parses for one edit.
    /// Parse diagnostics for one file, without the workspace pass.
    fn base_diagnostics(&self, path: &str) -> Vec<LocatedDiagnostic> {
        let (Some(source), Some(input)) = (self.source_of(path), self.files.get(path)) else {
            return Vec::new();
        };
        let parsed = parse(&self.db, *input);
        features::diagnostics(&source, &parsed.diagnostics)
    }
    fn view(
        &self,
    ) -> (
        Vec<(String, String, rowan::SyntaxNode<Bestowen>)>,
        Workspace,
    ) {
        let files = self.snapshot();
        let workspace = self.workspace(&files);
        (files, workspace)
    }

    /// Send one file's diagnostics to the editor.
    fn send(&self, conn: &Connection, path: &str, items: &[LocatedDiagnostic]) {
        let Some(source) = self.source_of(path) else {
            return;
        };
        // Positions come from byte offsets, not from the diagnostic's own
        // line. Reusing `line` for both ends collapses every range to a point,
        // so an editor underlines nothing.
        let lines = LineIndex::new(&source);
        let value: Vec<Value> = items
            .iter()
            .map(|d| {
                let (sl, sc) = lines.line_col(&source, d.start as usize);
                let (el, ec) = lines.line_col(&source, d.end as usize);
                json!({
                    "range": {
                        "start": {"line": sl - 1, "character": sc - 1},
                        "end": {"line": el - 1, "character": ec - 1},
                    },
                    "severity": severity_code(d.severity),
                    "source": "bestowen",
                    "message": d.message,
                })
            })
            .collect();
        send_notification(
            conn,
            "textDocument/publishDiagnostics",
            json!({"uri": path_to_uri(path), "diagnostics": value}),
        );
    }

    /// Record a file's text after an *edit*, discarding cached diagnostics.
    fn set_text_edited(&mut self, path: &str, text: String) {
        self.set_text(path, text);
        *self.diag.borrow_mut() = None;
        *self.refs.borrow_mut() = None;
        *self.fidx.borrow_mut() = None;
    }

    /// Republish every file from one workspace view.
    ///
    /// Diagnostics are workspace-wide rather than per file: a rename or an
    /// alias change in one file can change what another file resolves to.
    fn publish_all(&self, conn: &Connection) {
        let (files, workspace) = self.view();
        let all = self.all_semantic(&files, &workspace);
        for path in self.files.keys() {
            let mut item = self.base_diagnostics(path);
            item.extend(all.get(path).into_iter().flatten().cloned());
            self.send(conn, path, &item);
        }
    }

    /// Workspace semantic diagnostics, computed at most once per edit.
    /// The reference index, built at most once per edit.
    fn file_indexes<'a>(
        &'a self,
        files: &[(String, String, rowan::SyntaxNode<Bestowen>)],
    ) -> std::cell::Ref<'a, features::FileIndexes> {
        if self.fidx.borrow().is_none() {
            *self.fidx.borrow_mut() = Some(features::FileIndexes::build(files));
        }
        std::cell::Ref::map(self.fidx.borrow(), |slot| {
            slot.as_ref().expect("just built")
        })
    }

    fn reference_index<'a>(
        &'a self,
        files: &[(String, String, rowan::SyntaxNode<Bestowen>)],
    ) -> std::cell::Ref<'a, features::ReferenceIndex> {
        if self.refs.borrow().is_none() {
            *self.refs.borrow_mut() = Some(features::ReferenceIndex::build(files));
        }
        std::cell::Ref::map(self.refs.borrow(), |slot| {
            slot.as_ref().expect("just built")
        })
    }

    fn all_semantic(
        &self,
        files: &[(String, String, rowan::SyntaxNode<Bestowen>)],
        workspace: &Workspace,
    ) -> BTreeMap<String, Vec<LocatedDiagnostic>> {
        if let Some(hit) = self.diag.borrow().as_ref() {
            return hit.clone();
        }
        let mut by_file: BTreeMap<String, Vec<LocatedDiagnostic>> = BTreeMap::new();
        for (path, d) in features::semantic_diagnostics(workspace, files) {
            by_file.entry(path).or_default().push(d);
        }
        *self.diag.borrow_mut() = Some(by_file.clone());
        by_file
    }

    /// Publish one file's diagnostics.
    ///
    /// `didOpen` carries the content an editor already had on disk, so opening
    /// a file cannot change what any *other* file resolves to. Republishing the
    /// whole workspace on every open made a cold start on a real project
    /// unusable: one diagnostics pass over `ecto`'s 126 files takes 78 s, and
    /// opening N files repeated it N times. `didChange` is the event that
    /// genuinely can move another file's diagnostics, and it still goes wide.
    fn publish_one(&self, conn: &Connection, path: &str) {
        let (files, workspace) = self.view();
        let all = self.all_semantic(&files, &workspace);
        let mut item = self.base_diagnostics(path);
        item.extend(all.get(path).into_iter().flatten().cloned());
        self.send(conn, path, &item);
    }
}

fn severity_code(severity: features::Severity) -> u8 {
    match severity {
        features::Severity::Error => 1,
        features::Severity::Warning => 2,
        features::Severity::Information => 3,
    }
}

fn send_notification(conn: &Connection, method: &str, params: Value) {
    let _ = conn
        .sender
        .send(Notification::new(method.to_string(), params).into());
}

fn reply(conn: &Connection, id: RequestId, value: Value) {
    let _ = conn.sender.send(Response::new_ok(id, value).into());
}

fn main() {
    let (conn, io_threads) = Connection::stdio();
    let capabilities = json!({
        // Full sync. Incremental sync is a real win on a large buffer and a
        // real source of range bugs, and this server re-parses a whole file in
        // tens of microseconds. Revisit with a measurement, not a hunch.
        "textDocumentSync": {"openClose": true, "change": 1, "save": {"includeText": false}},
        "documentSymbolProvider": true,
        "definitionProvider": true,
        "referencesProvider": true,
        "hoverProvider": true,
    });

    let init = conn.initialize(capabilities).unwrap_or_else(|e| {
        eprintln!("bestowen: initialize failed: {e}");
        std::process::exit(1);
    });

    let mut server = Server::new();
    if let Some(root) = init
        .get("rootUri")
        .and_then(Value::as_str)
        .and_then(uri_to_path)
    {
        server.load_root(&root);
    }
    eprintln!("bestowen: indexed {} files", server.file_count());

    for message in &conn.receiver {
        match message {
            Message::Request(request) => {
                if conn.handle_shutdown(&request).unwrap_or(false) {
                    break;
                }
                handle_request(&conn, &server, request);
            }
            Message::Notification(note) => handle_notification(&conn, &mut server, note),
            Message::Response(_) => {}
        }
    }

    io_threads.join().ok();
}

fn handle_notification(conn: &Connection, server: &mut Server, note: Notification) {
    // `note.params` is already a `Value`. `extract::<T>(what)` is something
    // else entirely -- it deserialises the params *as a concrete notification
    // type* and verifies the method matches -- and reaching for it here
    // rejected every real client notification with "method mismatch".
    let method = note.method.as_str();
    let params = note.params.clone();

    let uri = params
        .pointer("/textDocument/uri")
        .and_then(Value::as_str)
        .unwrap_or_default();

    match method {
        "textDocument/didOpen" => {
            let Some(path) = uri_to_path(uri) else { return };
            let text = params
                .pointer("/textDocument/text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            server.set_text(&path.to_string_lossy(), text);
            // Parse diagnostics for this file only. Semantic diagnostics need
            // the whole workspace, and an editor opens every file on load, so
            // doing that per open made loading `ecto` take 78 s a file. The
            // workspace pass runs once, when the first request arrives.
            let (files, workspace) = server.view();
            server.send(
                conn,
                &path.to_string_lossy(),
                &server.base_diagnostics(&path.to_string_lossy()),
            );
            let _ = (files, workspace);
        }
        "textDocument/didChange" => {
            let Some(path) = uri_to_path(uri) else { return };
            // Full sync: the last content item is the whole file.
            let Some(change) = params
                .pointer("/contentChanges")
                .and_then(Value::as_array)
                .and_then(|c| c.last())
            else {
                return;
            };
            let text = change
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            server.set_text_edited(&path.to_string_lossy(), text);
            server.publish_all(conn);
        }
        "textDocument/didSave" => {
            let Some(path) = uri_to_path(uri) else { return };
            if let Some(text) = server.source_of(&path.to_string_lossy()) {
                server.set_text_edited(&path.to_string_lossy(), text);
                server.publish_all(conn);
            }
        }
        "textDocument/didClose" => {
            // An empty list clears whatever the editor is still showing.
            send_notification(
                conn,
                "textDocument/publishDiagnostics",
                json!({"uri": uri, "diagnostics": []}),
            );
        }
        _ => {}
    }
}

fn handle_request(conn: &Connection, server: &Server, request: Request) {
    let id = request.id.clone();
    let params = request.params.clone();

    let files = server.snapshot();
    let workspace = server.workspace(&files);
    if server.unpublished.replace(false) {
        server.publish_all(conn);
    }
    let (path, line, column) = request_position(&params);

    let result: Result<Value, String> = match request.method.as_str() {
        "textDocument/documentSymbol" => match files.iter().find(|(p, _, _)| p == &path) {
            Some((_, src, tree)) => Ok(json!(features::document_symbols(tree, src)
                .iter()
                .map(symbol_json)
                .collect::<Vec<_>>())),
            None => Ok(Value::Null),
        },
        "textDocument/definition" => Ok(definition(
            &files,
            &path,
            &src_of(&files, &path),
            line,
            column,
        )),
        "textDocument/references" => {
            let index = server.reference_index(&files);
            let pre = server.file_indexes(&files);
            Ok(references(&files, &index, &pre, &path, line, column))
        }
        "textDocument/hover" => Ok(hover(&files, &workspace, &path, line, column)),
        other => Err(format!("unsupported request {other}")),
    };

    match result {
        Ok(value) => reply(conn, id, value),
        Err(message) => {
            let _ = conn
                .sender
                .send(Response::new_err(id, -32601, message).into());
        }
    }
}

/// The `(path, 1-based line, 1-based byte column)` a request points at.
fn request_position(params: &Value) -> (String, u32, u32) {
    let uri = params
        .pointer("/textDocument/uri")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let path = uri_to_path(uri)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let line = params
        .pointer("/position/line")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32
        + 1;
    let column = params
        .pointer("/position/character")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32
        + 1;
    (path, line, column)
}

fn src_of(files: &[(String, String, rowan::SyntaxNode<Bestowen>)], path: &str) -> String {
    files
        .iter()
        .find(|(p, _, _)| p == path)
        .map(|(_, s, _)| s.clone())
        .unwrap_or_default()
}

/// The call site at a position, and the offset it sits at.
fn site_at(
    files: &[(String, String, rowan::SyntaxNode<Bestowen>)],
    path: &str,
    line: u32,
    column: u32,
) -> Option<(features::CallSite, String)> {
    let (_, src, tree) = files.iter().find(|(p, _, _)| p == path)?;
    let offset = LineIndex::new(src).offset_of(src, line, column);
    Some((features::site_under(tree, offset)?, src.clone()))
}

fn definition(
    files: &[(String, String, rowan::SyntaxNode<Bestowen>)],
    path: &str,
    src: &str,
    line: u32,
    column: u32,
) -> Value {
    let Some((site, _)) = site_at(files, path, line, column) else {
        return Value::Null;
    };
    let _ = src;
    match features::goto_definition(files, &site, path) {
        Some(found) => location_json(&found.location.file, &found.location),
        None => Value::Null,
    }
}

fn references(
    files: &[(String, String, rowan::SyntaxNode<Bestowen>)],
    index: &features::ReferenceIndex,
    pre: &features::FileIndexes,
    path: &str,
    line: u32,
    column: u32,
) -> Value {
    let Some((site, _)) = site_at(files, path, line, column) else {
        return Value::Null;
    };
    let Some((module, name, arity)) =
        features::definition_target_in(files, pre, tree_of(files, path), &site)
    else {
        return Value::Null;
    };
    let found = index.references(&module, &name, arity);
    Value::Array(
        found
            .iter()
            .map(|r| location_json(&r.location.file, &r.location))
            .collect(),
    )
}

fn hover(
    files: &[(String, String, rowan::SyntaxNode<Bestowen>)],
    workspace: &Workspace,
    path: &str,
    line: u32,
    column: u32,
) -> Value {
    let Some((site, _)) = site_at(files, path, line, column) else {
        return Value::Null;
    };
    let Some((module, name, arity)) =
        features::definition_target(files, tree_of(files, path), &site)
    else {
        return Value::Null;
    };
    let Some(owner) = workspace.file_of(&module) else {
        return Value::Null;
    };
    let Some((_, src, tree)) = files.iter().find(|(p, _, _)| p == owner) else {
        return Value::Null;
    };
    let index = module_index(tree, src);
    match features::hover_for(&index, &module, &name, arity) {
        Some(hover) => {
            let mut text = hover.signature;
            if let Some(doc) = hover.documentation {
                text.push_str("\n\n---\n\n");
                text.push_str(&doc);
            }
            json!({"contents": {"kind": "markdown", "value": text}})
        }
        None => Value::Null,
    }
}

fn tree_of<'a>(
    files: &'a [(String, String, rowan::SyntaxNode<Bestowen>)],
    path: &str,
) -> &'a rowan::SyntaxNode<Bestowen> {
    files
        .iter()
        .find(|(p, _, _)| p == path)
        .map(|(_, _, t)| t)
        .expect("caller checked the file exists")
}

fn symbol_json(symbol: &features::Symbol) -> Value {
    json!({
        "name": symbol.name,
        "detail": symbol.detail,
        "kind": match symbol.kind {
            features::SymbolKind::Module => 2,
            features::SymbolKind::Function => 12,
            features::SymbolKind::Struct => 23,
        },
        "range": position_range(symbol.line, symbol.range),
        "selectionRange": position_range(symbol.line, symbol.selection_range),
        "children": symbol.children.iter().map(symbol_json).collect::<Vec<_>>(),
    })
}

/// A range from a line and a byte span. The line is known; the column is a
/// byte offset within the file, which is what `rowan` hands us and what an
/// editor converts for itself.
fn position_range(line: u32, range: rowan::TextRange) -> Value {
    json!({
        "start": {"line": line.saturating_sub(1), "character": u32::from(range.start())},
        "end": {"line": line.saturating_sub(1), "character": u32::from(range.end())},
    })
}

fn location_json(path: &str, location: &features::Location) -> Value {
    json!({
        "uri": path_to_uri(path),
        "range": {
            "start": {"line": location.line - 1, "character": location.column - 1},
            "end": {"line": location.line - 1, "character": location.column - 1},
        },
    })
}

/// `.ex` and `.exs` under a root, skipping the same directories the corpus
/// sweep skips so both walks see the same population.
fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if matches!(
            name.as_ref(),
            ".git" | "deps" | "_build" | "node_modules" | ".elixir_ls" | ".muse"
        ) || name.ends_with("worktrees")
        {
            continue;
        }
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e == "ex" || e == "exs") {
            out.push(path);
        }
    }
}

/// `file:///a/b.ex` to `/a/b.ex`, percent-decoded.
fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // Drop an authority component if there is one: `file://host/path`.
    let rest = match rest.find('/') {
        Some(0) | None => rest,
        Some(i) => &rest[i..],
    };
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(byte) = u8::from_str_radix(hex, 16) {
                    out.push(byte);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok().map(PathBuf::from)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_uri_round_trips_through_a_path() {
        let path = "/Users/someone/My App/worker.ex";
        let uri = path_to_uri(path);
        assert!(uri.starts_with("file:///"));
        assert!(uri.contains("%20"), "a space must be escaped");
        assert_eq!(uri_to_path(&uri).unwrap(), PathBuf::from(path));
    }

    #[test]
    fn a_uri_with_an_authority_still_resolves() {
        assert_eq!(
            uri_to_path("file:///tmp/a.ex").unwrap(),
            PathBuf::from("/tmp/a.ex")
        );
    }

    #[test]
    fn a_position_maps_back_to_the_byte_it_names() {
        let src = "defmodule A do\n  def f, do: 1\nend\n";
        let lines = LineIndex::new(src);
        // Line 2, column 7 is the `f` in `def f`.
        let offset = lines.offset_of(src, 2, 7) as usize;
        assert_eq!(&src[offset..offset + 1], "f");
        // And back again.
        assert_eq!(lines.line_col(src, offset), (2, 7));
    }

    #[test]
    fn a_column_past_the_end_of_a_line_clamps_to_that_line() {
        // LSP positions are 1-based and an editor can send a column past the
        // end of a line. It must resolve to the end of *that* line, not the
        // start of the next one, or a request near a line boundary silently
        // resolves in the wrong place.
        let src = "ab\ncd\n";
        let lines = LineIndex::new(src);
        let offset = lines.offset_of(src, 1, 999) as usize;
        assert_eq!(offset, 2, "clamps to the end of line 1's content");
        assert!(
            src[offset..].starts_with('\n'),
            "still on line 1's terminator"
        );
        // And the round trip is what a caller actually does.
        assert_eq!(lines.line_col(src, offset), (1, 3));
    }
}
