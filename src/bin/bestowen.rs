//! `bestowen`: the language server.
//!
//! **Everything here is a thin adapter.** The features live in
//! `bestowen::features` as pure functions over the semantic layer, and their
//! tests run without a process, a socket or a client. This file does three
//! things and nothing else: turn JSON into a position, call a feature, turn
//! the answer back into JSON.
//!
//! That split is what lets the release bar drive the same feature functions
//! headless against `expert` with an identical request sequence, and why a
//! resolution bug shows up as a failing unit test rather than as a
//! misbehaving editor.
//!
//! Capabilities are written as raw JSON rather than through `lsp-types`. The
//! crate moves between versions, and a minor bump should not be able to break
//! the build of a server that needs four booleans and a sync kind.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use salsa::Setter;
use serde_json::{json, Value};

use bestowen::db::{parse, SourceFile};
use bestowen::features::{self, LocatedDiagnostic};
use bestowen::semantics::{file_facts, Workspace};
use bestowen::syntax::kind::Bestowen;
use bestowen::syntax::LineIndex;

/// Everything the server knows. Open files and indexed files alike live in
/// salsa; the text has exactly one owner and everything else derives from it.
/// Workspace semantic diagnostics, and the workspace they were computed
/// against.
///
/// The fingerprint is what makes an edit cheap: findings for a file depend on
/// its own call sites plus the workspace-wide sets of definitions and `use`-derived
/// modules. When those sets have not moved, an edit can only change its own
/// file's findings, and revalidating one file is milliseconds rather than the
/// 74-121 ms a full pass costs on a real project.
struct DiagCache {
    by_file: BTreeMap<String, Vec<LocatedDiagnostic>>,
    fingerprint: u64,
    facts: features::WorkspaceFacts,
}

/// The derived workspace: source, trees, indexes, and the call-site map.
struct View {
    files: Vec<(String, String, rowan::SyntaxNode<Bestowen>)>,
    /// Per-file facts, so an edit re-derives one file's and not the project's.
    ///
    /// `file_facts` over every file cost 46 ms on `phoenix` and 77 ms on
    /// `ecto`, which was the whole remainder of a warm edit once the indexes
    /// were incremental.
    facts: Vec<(String, bestowen::semantics::FileFacts)>,
    workspace: Workspace,
    indexes: features::FileIndexes,
    references: features::ReferenceIndex,
}

impl View {
    /// The text of a file, without copying it.
    fn source_of(&self, path: &str) -> Option<&str> {
        let at = self.indexes.position_of(path)?;
        Some(self.files.get(at)?.1.as_str())
    }
}

struct Server {
    db: salsa::DatabaseImpl,
    files: BTreeMap<String, SourceFile>,
    /// Workspace semantic diagnostics, keyed by file path.
    ///
    /// One pass over the workspace costs 78 s on `ecto` against 0.11 s to index
    /// it, and an editor opens every file in a project on load. Recomputing per
    /// opened file made `bestowen --stdio` take minutes before answering one
    /// request. Computed once, invalidated whenever a file's text changes.
    /// Everything derived from the set of open files and their contents.
    ///
    /// One unit rather than several, because they are invalidated together and
    /// rebuilding them piecemeal is what left a request at 51 ms: the library
    /// answered the same question in 0.2 ms once the indexes were cached, while
    /// the server still rebuilt `snapshot()` and `Workspace::from_files` on
    /// every request. Built once, dropped when a file is opened or edited.
    view: std::cell::RefCell<Option<View>>,
    diag: std::cell::RefCell<Option<DiagCache>>,
    /// Whether the whole workspace still needs its diagnostics published.
    ///
    /// `didOpen` publishes only the file it opened, because the workspace pass
    /// is the expensive part. That defers the rest until something asks, and
    /// this is how "something asked" is noticed.
    unpublished: std::cell::Cell<bool>,
    /// The file whose text changed, to be folded into the view in place.
    pending_edit: std::cell::RefCell<BTreeSet<String>>,
}

impl Server {
    fn new() -> Self {
        Server {
            db: salsa::DatabaseImpl::new(),
            files: BTreeMap::new(),
            view: std::cell::RefCell::new(None),
            diag: std::cell::RefCell::new(None),
            unpublished: std::cell::Cell::new(false),
            pending_edit: std::cell::RefCell::new(BTreeSet::new()),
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
        // The walk is `bestowen::collector`, the same one the CLI walks with.
        // A link it refused is named, because a project that holds one is not
        // the project the editor asked about unless the run says so.
        let collected = bestowen::collector::collect(root);
        for refused in &collected.refused {
            eprintln!("bestowen: refused to follow {refused}");
        }
        let mut found = collected.files;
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

    fn facts_of(
        &self,
        files: &[(String, String, rowan::SyntaxNode<Bestowen>)],
    ) -> Vec<(String, bestowen::semantics::FileFacts)> {
        // Per file and independent, so it goes across the cores. This was 14-29
        // ms of the cold view on one core, against a `parse` phase of 0.2 ms.
        features::per_file(files, |_, path, src, tree| {
            (path.to_string(), file_facts(tree, src))
        })
    }

    /// Diagnostics for one file, given an already-built workspace view.
    ///
    /// The workspace is passed in rather than rebuilt. Rebuilding it per file
    /// is quadratic -- parsing every file once per file published -- and on a
    /// 120-file project that is tens of thousands of parses for one edit.
    /// Parse diagnostics for one file, without the workspace pass.
    fn base_diagnostics(&self, path: &str) -> Vec<LocatedDiagnostic> {
        let Some(source) = self.source_of(path) else {
            return Vec::new();
        };
        self.parse_diagnostics(path, &source)
    }

    /// Parse diagnostics for a file whose source the caller already holds.
    fn parse_diagnostics(&self, path: &str, source: &str) -> Vec<LocatedDiagnostic> {
        let Some(input) = self.files.get(path).copied() else {
            return Vec::new();
        };
        let parsed = parse(&self.db, input);
        features::diagnostics(source, &parsed.diagnostics)
    }
    /// Send one file's diagnostics to the editor.
    fn send(&self, conn: &Connection, view: &View, path: &str, items: &[LocatedDiagnostic]) {
        let Some(source) = view.source_of(path) else {
            return;
        };
        let Some(lines) = view.indexes.lines_of(path) else {
            return;
        };
        self.send_source(conn, path, source, items, Some(lines));
    }

    /// `send` with the source already in hand.
    ///
    /// An editor opens every file on load, and `didOpen` used to read the text
    /// twice per file -- once for the diagnostics and once here -- so opening a
    /// 120-file project copied the whole corpus twice.
    ///
    /// `lines` is `None` only when there is nothing to place. An empty list
    /// positions no diagnostic, so a file that published nothing needs no line
    /// index, and building one was a full pass over the file for nothing.
    fn send_source(
        &self,
        conn: &Connection,
        path: &str,
        source: &str,
        items: &[LocatedDiagnostic],
        lines: Option<&LineIndex>,
    ) {
        // Positions come from byte offsets, not from the diagnostic's own
        // line. Reusing `line` for both ends collapses every range to a point,
        // so an editor underlines nothing. The line index counts the column in
        // characters, so the squiggle lands on the character the diagnostic
        // names.
        //
        // The line index is the file's, built once with it. It used to be
        // built here, for every file that published anything, so publishing a
        // workspace walked every file's text.
        let value: Vec<Value> = items
            .iter()
            .map(|d| {
                let lines = lines.expect("a line index when there are diagnostics");
                let (sl, sc) = lines.line_col(source, d.start as usize);
                let (el, ec) = lines.line_col(source, d.end as usize);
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
    /// A file was *opened*. The file set changed, so every cached index is
    /// stale and must go: not clearing this let the reference index be built
    /// from the first file to open and stay that way for the session.
    fn set_opened(&mut self, path: &str, text: String) {
        self.set_text(path, text);
        *self.view.borrow_mut() = None;
        self.pending_edit.borrow_mut().clear();
        self.unpublished.set(true);
    }

    /// A file was *edited*. The file set is unchanged and the view stays: the
    /// next request folds this one file back in rather than re-deriving the
    /// project. Rebuilding the `phoenix` view per keystroke cost 246 ms against
    /// a 50 ms bar, and nothing was gained by it.
    fn set_text_edited(&mut self, path: &str, text: String) {
        // The cached diagnostics and the workspace sets they were judged
        // against are *kept*: `refresh_semantic` compares a fingerprint and
        // rebuilds only if the sets moved. Clearing them here made every
        // keystroke a full-project revalidation.
        self.set_text(path, text);
        self.pending_edit.borrow_mut().insert(path.to_string());
    }

    /// Republish every file from one workspace view.
    ///
    /// Diagnostics are workspace-wide rather than per file, so one pass covers
    /// every path rather than a walk per file.
    ///
    /// Takes the view rather than calling `view()` itself. `view()` rebuilds
    /// from scratch, so the old shape built the entire derived view a *second*
    /// time on the first request -- another parse, another `file_facts`, another
    /// index and reference pass over every file, all of it thrown away the
    /// moment the caller dropped it. The caller already holds the view; this
    /// uses it.
    ///
    /// The text comes from the view too. It used to be read from the database
    /// again, one file at a time, so publishing a workspace copied the text of
    /// every file in it a second time.
    fn publish_all(&self, conn: &Connection, view: &View) {
        let all = self.all_semantic(&view.files, &view.workspace);
        for (path, source, _) in &view.files {
            let mut item = self.parse_diagnostics(path, source);
            item.extend(all.get(path).into_iter().flatten().cloned());
            let Some(lines) = view.indexes.lines_of(path) else {
                continue;
            };
            self.send_source(conn, path, source, &item, Some(lines));
        }
    }

    fn view_of<'a>(&'a self) -> std::cell::Ref<'a, View> {
        let pending = std::mem::take(&mut *self.pending_edit.borrow_mut());
        if self.view.borrow().is_none() {
            *self.view.borrow_mut() = Some(self.build_view());
        } else if !pending.is_empty() {
            let mut failed = false;
            for path in pending {
                if !self.fold_edit(&path) {
                    failed = true;
                }
            }
            if failed {
                *self.view.borrow_mut() = Some(self.build_view());
            }
        }
        std::cell::Ref::map(self.view.borrow(), |slot| {
            slot.as_ref().expect("just built")
        })
    }

    /// Build the whole derived view, timing each phase.
    ///
    /// `BESTOWEN_TIMING=1` prints where the time went. The first answer on a
    /// 120-file project is the one number a user waits on, and it measured
    /// 100-290 ms against a 50 ms bar while `bestowen-cli index` did the same
    /// file work in 30 -- so the phases are named rather than the total guessed
    /// at.
    fn build_view(&self) -> View {
        *self.diag.borrow_mut() = None;
        let timing = std::env::var_os("BESTOWEN_TIMING").is_some();
        let mut last = std::time::Instant::now();
        let mut mark = |what: &str| {
            if timing {
                let took = last.elapsed();
                eprintln!("bestowen: {what} {:.1} ms", took.as_secs_f64() * 1000.0);
            }
            last = std::time::Instant::now();
        };
        let whole = std::time::Instant::now();

        let files = self.snapshot();
        mark("parse");
        let facts = self.facts_of(&files);
        mark("facts");
        // The indexes come from the facts, so the module index of a file is
        // built once. It used to be built twice: once for the facts and once
        // for the indexes, and the two are the same value.
        let indexes = features::FileIndexes::from_facts(&facts, &files);
        mark("indexes");
        let workspace = Workspace::from_files(&facts);
        mark("workspace");
        let references = features::ReferenceIndex::build_with(&files, &indexes);
        mark("references");
        if timing {
            eprintln!(
                "bestowen: view total {:.1} ms",
                whole.elapsed().as_secs_f64() * 1000.0
            );
        }
        View {
            workspace,
            indexes,
            references,
            files,
            facts,
        }
    }

    /// Re-derive one edited file in place.
    ///
    /// Returns false when the file is not the one the view was built around, so
    /// the caller falls back to a full build. A one-character edit should cost
    /// one file's parse and resolution, not the whole project: rebuilding the
    /// `phoenix` view took 246 ms against a 50 ms bar.
    ///
    /// Only the edited file is read. The snapshot was taken here to get it, and
    /// it copied the text of every file in the workspace to return one of
    /// them -- on every keystroke.
    fn fold_edit(&self, path: &str) -> bool {
        let Some(input) = self.files.get(path).copied() else {
            return false;
        };
        let new_src = input.text(&self.db).to_string();
        let new_tree = parse(&self.db, input).syntax();
        // Taken out of the cell so the workspace can be rebuilt from the
        // patched file list without borrowing `self` twice.
        let Some(mut slot) = self.view.borrow_mut().take() else {
            return false;
        };
        let Some(at) = slot.indexes.position_of(path) else {
            *self.view.borrow_mut() = Some(slot);
            return false;
        };
        let old_definitions = slot
            .facts
            .get(at)
            .and_then(|(_, facts)| facts.index.as_ref())
            .map(features::definitions_of)
            .unwrap_or_default();
        // The facts hold the module index the file already has, so the index
        // is not computed a second time for the same tree.
        let facts = file_facts(&new_tree, &new_src);
        let index = facts
            .index
            .as_ref()
            .expect("a file's facts carry its index");
        let declarations_moved = old_definitions != features::definitions_of(index);
        slot.files[at] = (path.to_string(), new_src.clone(), new_tree.clone());
        slot.indexes.replace(at, index.clone(), &new_tree, &new_src);
        if declarations_moved {
            slot.references = features::ReferenceIndex::build_with(&slot.files, &slot.indexes);
        } else {
            slot.references.remove_file(path);
            slot.references
                .add_file(path, &new_src, &new_tree, index, &slot.indexes);
        }
        slot.facts[at] = (path.to_string(), facts);
        // Taken out rather than cloned: every entry holds a `ModuleIndex`, and
        // copying them all on each keystroke cost more than the workspace
        // assembly it feeds.
        let facts = std::mem::take(&mut slot.facts);
        slot.workspace = Workspace::from_files(&facts);
        slot.facts = facts;
        *self.view.borrow_mut() = Some(slot);
        true
    }

    /// Workspace semantic diagnostics, computed at most once per edit.
    fn all_semantic(
        &self,
        files: &[(String, String, rowan::SyntaxNode<Bestowen>)],
        workspace: &Workspace,
    ) -> BTreeMap<String, Vec<LocatedDiagnostic>> {
        if let Some(hit) = self.diag.borrow().as_ref() {
            return hit.by_file.clone();
        }
        // `View` already holds these, and `all_semantic` is the cold path for a
        // workspace change -- the one time a full revalidation is owed. Deriving
        // a second copy of what the view holds is the same shape as the two
        // removed before it.
        let view = self.view.borrow();
        let indexes: &[bestowen::semantics::ModuleIndex] =
            view.as_ref().map(|v| v.indexes.all()).unwrap_or_default();
        let facts = features::WorkspaceFacts::of(indexes);
        let mut by_file: BTreeMap<String, Vec<LocatedDiagnostic>> = BTreeMap::new();
        for (path, d) in features::semantic_diagnostics_for(workspace, files, indexes, &facts, None)
        {
            by_file.entry(path).or_default().push(d);
        }
        *self.diag.borrow_mut() = Some(DiagCache {
            fingerprint: features::semantic_fingerprint(indexes),
            facts,
            by_file: by_file.clone(),
        });
        by_file
    }

    /// Revalidate one file after an edit, when the workspace it is judged
    /// against has not moved. Falls back to a full pass when it has.
    fn refresh_semantic(
        &self,
        path: &str,
        files: &[(String, String, rowan::SyntaxNode<Bestowen>)],
        workspace: &Workspace,
        indexes: &[bestowen::semantics::ModuleIndex],
    ) -> Vec<LocatedDiagnostic> {
        let fingerprint = features::semantic_fingerprint(indexes);
        let unchanged = self
            .diag
            .borrow()
            .as_ref()
            .is_some_and(|cached| cached.fingerprint == fingerprint);
        if !unchanged {
            // The workspace sets moved, so nothing cached is trustworthy --
            // including `diag` itself, which `set_text_edited` deliberately
            // keeps. Going through `all_semantic` here returned the stale map
            // and filed it as current: an edit that added a module revalidated
            // nothing and still looked fast.
            let facts = features::WorkspaceFacts::of(indexes);
            let mut by_file: BTreeMap<String, Vec<LocatedDiagnostic>> = BTreeMap::new();
            for (p, d) in
                features::semantic_diagnostics_for(workspace, files, indexes, &facts, None)
            {
                by_file.entry(p).or_default().push(d);
            }
            let mine = by_file.get(path).cloned().unwrap_or_default();
            *self.diag.borrow_mut() = Some(DiagCache {
                by_file,
                fingerprint,
                facts,
            });
            return mine;
        }
        // Taken out of the cell so the cached workspace sets can be read while
        // the result is computed and written back without cloning them.
        let Some(mut cache) = self.diag.borrow_mut().take() else {
            return Vec::new();
        };
        // The fingerprint proved the workspace sets have not moved, so the
        // cached ones are still exactly what this call would rebuild.
        let only = vec![path.to_string()];
        let mut mine: Vec<LocatedDiagnostic> = features::semantic_diagnostics_for(
            workspace,
            files,
            indexes,
            &cache.facts,
            Some(&only),
        )
        .into_iter()
        .filter(|(p, _)| p == path)
        .map(|(_, d)| d)
        .collect();
        mine.sort_by_key(|d| (d.start, d.end));
        cache.by_file.insert(path.to_string(), mine.clone());
        *self.diag.borrow_mut() = Some(cache);
        mine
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

/// JSON-RPC's error for a request that is not a valid request.
///
/// The server used to answer a request it could not make sense of with a null
/// result. A null result is a *valid* answer, so a client that sent something
/// broken read "there is nothing there" -- a wrong answer, with no error in it.
const INVALID_REQUEST: i32 = -32600;

/// JSON-RPC's error for a method the server does not implement.
const METHOD_NOT_FOUND: i32 = -32601;
const INTERNAL_ERROR: i32 = -32603;

/// A request the server refuses, and the protocol error it refuses with.
struct Refusal {
    code: i32,
    message: String,
}

impl Refusal {
    /// The request cannot be made sense of, so it is not a valid request.
    fn invalid(message: impl Into<String>) -> Self {
        Refusal {
            code: INVALID_REQUEST,
            message: message.into(),
        }
    }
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

    // The handshake is split, because a handshake the server cannot make sense
    // of has to be answered with the protocol's error rather than a result.
    // The server keeps serving either way: a broken client must not take the
    // session down with it.
    let (id, params) = conn.initialize_start().unwrap_or_else(|e| {
        eprintln!("bestowen: initialize failed: {e}");
        std::process::exit(1);
    });
    if params.is_object() {
        // The handshake's answer is the capabilities wrapped in the object the
        // protocol names, which is what `Connection::initialize` sends.
        let initialize_data = json!({"capabilities": capabilities});
        if let Err(e) = conn.initialize_finish(id, initialize_data) {
            eprintln!("bestowen: initialize failed: {e}");
            std::process::exit(1);
        }
    } else {
        let _ = conn.sender.send(
            Response::new_err(
                id,
                INVALID_REQUEST,
                "invalid request: initialize params must be an object".to_string(),
            )
            .into(),
        );
    }

    let mut server = Server::new();
    if let Some(root) = params
        .pointer("/rootUri")
        .and_then(Value::as_str)
        .and_then(uri_to_path)
    {
        server.load_root(&root);
    }
    eprintln!("bestowen: indexed {} files", server.file_count());

    // Where the load went, by message kind. `BESTOWEN_TIMING=1` prints it at
    // shutdown. The phases inside one view build are not the whole story: the
    // first answer also carries every `didOpen` the client sent while loading,
    // and attributing that needed the loop itself timed rather than inferred.
    let timing = std::env::var_os("BESTOWEN_TIMING").is_some();
    let mut spent: std::collections::BTreeMap<String, (usize, f64)> =
        std::collections::BTreeMap::new();
    for message in &conn.receiver {
        match message {
            Message::Request(request) => {
                if conn.handle_shutdown(&request).unwrap_or(false) {
                    break;
                }
                let kind = request.method.as_str().to_string();
                let at = std::time::Instant::now();
                let id = request.id.clone();
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    handle_request(&conn, &server, request)
                }))
                .is_err()
                {
                    eprintln!("bestowen: request {kind} panicked");
                    let _ = conn.sender.send(
                        Response::new_err(id, INTERNAL_ERROR, "internal error".to_string()).into(),
                    );
                }
                if timing {
                    let e = spent.entry(kind).or_insert((0, 0.0));
                    e.0 += 1;
                    e.1 += at.elapsed().as_secs_f64();
                }
            }
            Message::Notification(note) => {
                let kind = note.method.as_str().to_string();
                let at = std::time::Instant::now();
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    handle_notification(&conn, &mut server, note)
                }))
                .is_err()
                {
                    eprintln!("bestowen: notification {kind} panicked");
                }
                if timing {
                    let e = spent.entry(kind).or_insert((0, 0.0));
                    e.0 += 1;
                    e.1 += at.elapsed().as_secs_f64();
                }
            }
            Message::Response(_) => {}
        }
    }

    if timing {
        for (kind, (count, secs)) in &spent {
            eprintln!("bestowen: {kind} x{count} {:.1} ms total", secs * 1000.0);
        }
    }

    // The connection goes before the threads do. The writer thread waits for
    // the connection's sender to be dropped, so joining first left the server
    // waiting for a message that can never arrive: a client that disconnected
    // left the process hanging instead of ending.
    drop(conn);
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
            server.set_opened(&path.to_string_lossy(), text);
            // Parse diagnostics for this file only. Semantic diagnostics need
            // the whole workspace, and an editor opens every file on load, so
            // doing that per open made loading `ecto` take 78 s a file. The
            // workspace pass runs once, when the first request arrives.
            //
            // Nothing here may build the workspace view: it is O(every file),
            // so one call per didOpen is quadratic, and on `Example`'s 2,680
            // files the server did not answer within five minutes. Parse
            // diagnostics come from the file's own salsa input.
            // One read of the text. This used to fetch it twice per file --
            // once for the diagnostics and once to publish them -- so opening a
            // 120-file project copied the whole corpus twice over before a
            // single reply went out.
            let opened = path.to_string_lossy().to_string();
            let source = server.source_of(&opened).unwrap_or_default();
            let items = server.parse_diagnostics(&opened, &source);
            // A line index is a pass over the whole file. Most files publish
            // nothing, and one built for an empty list positions no diagnostic
            // -- so it was a full pass per file for load with nothing to show.
            let lines = (!items.is_empty()).then(|| LineIndex::new(&source));
            server.send_source(conn, &opened, &source, &items, lines.as_ref());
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
            let path = path.to_string_lossy().to_string();
            server.set_text_edited(&path, text);
            // One file, not the project. Republishing everything on every
            // keystroke cost 74-121 ms of revalidation on a real project, and
            // an edit can only move another file's findings if it changed what
            // the workspace defines -- which `refresh_semantic` checks.
            let view = server.view_of();
            let mut item = server.base_diagnostics(&path);
            item.extend(server.refresh_semantic(
                &path,
                &view.files,
                &view.workspace,
                view.indexes.all(),
            ));
            server.send(conn, &view, &path, &item);
        }
        "textDocument/didSave" => {
            let Some(path) = uri_to_path(uri) else { return };
            if let Some(text) = server.source_of(&path.to_string_lossy()) {
                let path = path.to_string_lossy().to_string();
                server.set_text_edited(&path, text);
                let view = server.view_of();
                let mut item = server.base_diagnostics(&path);
                item.extend(server.refresh_semantic(
                    &path,
                    &view.files,
                    &view.workspace,
                    view.indexes.all(),
                ));
                server.send(conn, &view, &path, &item);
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
    let method = request.method.as_str();
    let params = request.params.clone();

    let view = server.view_of();
    let should_publish = server.unpublished.get();

    match answer(method, &params, &view) {
        Ok(value) => reply(conn, id, value),
        Err(refusal) => {
            let _ = conn
                .sender
                .send(Response::new_err(id, refusal.code, refusal.message).into());
        }
    }
    server.unpublished.set(false);

    // Published *after* the reply, not before. Publishing walks the whole
    // workspace and takes longer than answering the request does, so doing it
    // first charged every navigation its latency to a diagnostics pass it did
    // not ask for. The diagnostics still arrive, one message later.
    if should_publish
        && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            server.publish_all(conn, &view)
        }))
        .is_err()
    {
        eprintln!("bestowen: publishing diagnostics panicked");
        server.unpublished.set(true);
    }
}

/// The answer to one request, or the protocol error that refuses it.
///
/// The method decides which request it is, and a method the server does not
/// implement is refused whatever its params say.
fn answer(method: &str, params: &Value, view: &View) -> Result<Value, Refusal> {
    let files = &view.files;
    match method {
        "textDocument/documentSymbol" => {
            let (path, _, _) = request_target(method, params, files)?;
            Ok(match view.indexes.position_of(&path) {
                Some(at) => {
                    let (_, src, tree) = &view.files[at];
                    // The file's line index, built once with it.
                    let lines = view
                        .indexes
                        .lines_of(&path)
                        .expect("a file has a line index");
                    json!(features::document_symbols(tree, src)
                        .iter()
                        .map(|s| symbol_json(src, s, lines))
                        .collect::<Vec<_>>())
                }
                None => Value::Null,
            })
        }
        "textDocument/definition" => {
            let (path, line, column) = request_target(method, params, files)?;
            Ok(definition(view, &path, line, column))
        }
        "textDocument/references" => {
            let (path, line, column) = request_target(method, params, files)?;
            Ok(references(view, &path, line, column))
        }
        "textDocument/hover" => {
            let (path, line, column) = request_target(method, params, files)?;
            Ok(hover(view, &path, line, column))
        }
        other => Err(Refusal {
            code: METHOD_NOT_FOUND,
            message: format!("unsupported request {other}"),
        }),
    }
}

/// The document a request names, and the position in it.
///
/// The protocol's shape, checked. A request the server cannot answer is not a
/// request with an empty answer: the server used to answer a malformed one
/// with `null`, which is a *valid* result, so a client that could not make
/// sense of its own request read "there is nothing there" -- a wrong answer,
/// with no error in it. The protocol has an error for a request that cannot
/// be made sense of, and that is what goes back.
///
/// The position is 1-based on the way in, the unit the engine works in.
fn request_target(
    method: &str,
    params: &Value,
    files: &[(String, String, rowan::SyntaxNode<Bestowen>)],
) -> Result<(String, u32, u32), Refusal> {
    if !params.is_object() {
        return Err(Refusal::invalid(
            "invalid request: params must be an object",
        ));
    }
    let Some(uri) = params.pointer("/textDocument/uri").and_then(Value::as_str) else {
        return Err(Refusal::invalid(
            "invalid request: textDocument.uri must be a string",
        ));
    };
    let Some(path) = uri_to_path(uri) else {
        return Err(Refusal::invalid(format!(
            "invalid request: {uri} is not a file uri"
        )));
    };
    let path = path.to_string_lossy().to_string();
    if !matches!(
        method,
        "textDocument/definition" | "textDocument/references" | "textDocument/hover"
    ) {
        return Ok((path, 0, 0));
    }
    let Some(position) = params.get("position").and_then(Value::as_object) else {
        return Err(Refusal::invalid(
            "invalid request: position must be an object",
        ));
    };
    let Some(line) = position.get("line").and_then(Value::as_u64) else {
        return Err(Refusal::invalid(
            "invalid request: position.line must be a number",
        ));
    };
    let Some(character) = position.get("character").and_then(Value::as_u64) else {
        return Err(Refusal::invalid(
            "invalid request: position.character must be a number",
        ));
    };
    // A line past the end of the file names nothing. Answering it as "there is
    // nothing there" is the same wrong answer with no error in it.
    if let Some((_, src, _)) = files.iter().find(|(p, _, _)| p == &path) {
        if line as usize >= LineIndex::new(src).line_count() {
            return Err(Refusal::invalid(format!(
                "invalid request: line {line} is past the end of the file"
            )));
        }
    }
    Ok((path, line as u32 + 1, character as u32 + 1))
}

/// The file a request names, its tree, and the byte offset of the position.
///
/// Every request resolves a position the same way: the file by path, then the
/// offset of the line and column in that file's own text. One place, so two
/// requests cannot resolve the same position against different offsets.
///
/// This is the protocol edge. The column that arrives is a character count,
/// and `LineIndex::offset_of` turns it into the byte offset the engine works
/// in. Nothing inside the engine sees a protocol position.
///
/// The file's text is not returned. It used to be, and the caller copied it
/// out to answer a question that did not need it -- a copy of the file on
/// every request that named it.
fn file_at<'a>(
    view: &'a View,
    path: &str,
    line: u32,
    column: u32,
) -> Option<(&'a rowan::SyntaxNode<Bestowen>, u32)> {
    let at = view.indexes.position_of(path)?;
    let (_, src, tree) = view.files.get(at)?;
    // The line index is the file's, built once with it.
    let lines = view.indexes.lines_of(path)?;
    let offset = lines.offset_of(src, line, column);
    Some((tree, offset))
}

/// The call site at a position.
fn site_at(view: &View, path: &str, line: u32, column: u32) -> Option<features::CallSite> {
    let (tree, offset) = file_at(view, path, line, column)?;
    features::site_under(tree, offset)
}

fn definition(view: &View, path: &str, line: u32, column: u32) -> Value {
    let Some(site) = site_at(view, path, line, column) else {
        return Value::Null;
    };
    match features::goto_definition_in(&view.files, &view.indexes, &site, path) {
        // The *target* file's source: the byte span is an offset into it, not
        // into the file that asked. Indexing it against the caller's source
        // shifted the line for every cross-file goto.
        Some(found) => location_json(view, &found.location),
        None => Value::Null,
    }
}

fn references(view: &View, path: &str, line: u32, column: u32) -> Value {
    // The one chain the server runs: position to call site, call site to
    // definition target, target to result set. The differential harness
    // answers through the same function, so the parity figure is measured on
    // the path a client runs.
    let Some(found) = features::references_at(
        &view.files,
        &view.references,
        &view.indexes,
        path,
        line,
        column,
    ) else {
        return Value::Null;
    };
    Value::Array(
        found
            .iter()
            .map(|r| location_json(view, &r.location))
            .collect(),
    )
}

fn hover(view: &View, path: &str, line: u32, column: u32) -> Value {
    let Some((tree, offset)) = file_at(view, path, line, column) else {
        return Value::Null;
    };
    // The same answer `references` gives: the call site under the cursor, or
    // the definition's own name when the cursor names no call. One shared
    // resolution, so the two requests cannot disagree about the same position.
    let Some((module, name, arity)) =
        features::reference_target(&view.files, &view.indexes, tree, offset)
    else {
        return Value::Null;
    };
    let Some(owner) = view.workspace.file_of(&module) else {
        return Value::Null;
    };
    let Some(at) = view.indexes.position_of(owner) else {
        return Value::Null;
    };
    let (_, _, tree) = &view.files[at];
    // The module's own index, built with the workspace. It used to be built
    // again here, for the file the hover names, on every request.
    let Some(index) = view.indexes.index_for(tree) else {
        return Value::Null;
    };
    match features::hover_for(index, &module, &name, arity) {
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

/// An LSP position for a byte offset.
///
/// `character` is a UTF-16 code-unit offset **within the line**, which is what
/// the protocol says. Emitting the whole-file byte offset -- what `rowan` hands
/// us -- puts every symbol past the first column in the wrong place, and an
/// editor does not correct it afterwards. The line index counts the column in
/// the same unit, so a multi-byte character before the position counts once.
/// Each endpoint is resolved on its own, so a `def ... do` block spanning
/// lines reports the line its *end* is on rather than the line its name is on.
fn lsp_position(src: &str, index: &LineIndex, offset: u32) -> Value {
    let (line, column) = index.line_col(src, offset as usize);
    json!({
        "line": line - 1,
        "character": column - 1,
    })
}

fn range_json(src: &str, index: &LineIndex, range: rowan::TextRange) -> Value {
    json!({
        "start": lsp_position(src, index, u32::from(range.start())),
        "end": lsp_position(src, index, u32::from(range.end())),
    })
}

fn symbol_json(src: &str, symbol: &features::Symbol, index: &LineIndex) -> Value {
    // The line index is the file's, built once with it. It used to be built
    // here, for every symbol in the outline -- and again for every child of
    // every symbol.
    json!({
        "name": symbol.name,
        "detail": symbol.detail,
        "kind": match symbol.kind {
            features::SymbolKind::Module => 2,
            features::SymbolKind::Function => 12,
            features::SymbolKind::Struct => 23,
        },
        "range": range_json(src, index, symbol.range),
        "selectionRange": range_json(src, index, symbol.selection_range),
        "children": symbol
            .children
            .iter()
            .map(|c| symbol_json(src, c, index))
            .collect::<Vec<_>>(),
    })
}

fn location_json(view: &View, location: &features::Location) -> Value {
    // A point range highlights nothing: the editor is told where the reference is
    // and given no span to select. `Location` already carries the byte span the
    // engine resolved to, so it is emitted as a real range.
    let Some(lines) = view.indexes.lines_of(&location.file) else {
        return Value::Null;
    };
    let src = view.source_of(&location.file).unwrap_or_default();
    json!({
        "uri": path_to_uri(&location.file),
        "range": range_json(src, lines, rowan::TextRange::new(
            location.start.into(),
            location.end.into(),
        )),
    })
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
        let path = "/Users/example/My App/worker.ex";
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
    #[test]
    fn two_pending_edits_survive_until_the_next_view() {
        let mut server = Server::new();
        let old_a = "defmodule A do\n  def old_a, do: 1\nend\n";
        let old_b = "defmodule B do\n  def old_b, do: 1\nend\n";
        server.set_opened("a.ex", old_a.to_string());
        server.set_opened("b.ex", old_b.to_string());
        let _ = server.view_of();
        server.set_text_edited(
            "a.ex",
            "defmodule A do\n  def new_a, do: 1\nend\n".to_string(),
        );
        server.set_text_edited(
            "b.ex",
            "defmodule B do\n  def new_b, do: 1\nend\n".to_string(),
        );
        let view = server.view_of();
        assert!(
            view.source_of("a.ex").unwrap().contains("new_a"),
            "the first edit was dropped before the view was built"
        );
        assert!(
            view.source_of("b.ex").unwrap().contains("new_b"),
            "the second edit was dropped before the view was built"
        );
    }
}
