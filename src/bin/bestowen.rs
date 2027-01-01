use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use salsa::Setter;
use serde_json::{json, Value};

use bestowen::db::{parse, SourceFile};
use bestowen::features::{self, LocatedDiagnostic};
use bestowen::semantics::{file_facts, Workspace};
use bestowen::syntax::kind::Bestowen;
use bestowen::syntax::LineIndex;

const USAGE: &str = "\
bestowen -- language server for BEAM source

USAGE:
    bestowen [--stdio]
    bestowen --help
    bestowen --version

OPTIONS:
    --stdio         Communicate over standard input and output.
    --help, -h      Print this help.
    --version, -V   Print the version.
";

struct DiagCache {
    by_file: BTreeMap<String, Vec<LocatedDiagnostic>>,
    fingerprint: u64,
    facts: features::WorkspaceFacts,
}

struct View {
    files: Vec<(String, String, rowan::SyntaxNode<Bestowen>)>,
    facts: Vec<(String, bestowen::semantics::FileFacts)>,
    workspace: Workspace,
    indexes: features::FileIndexes,
    references: features::ReferenceIndex,
}

impl View {
    fn source_of(&self, path: &str) -> Option<&str> {
        let at = self.indexes.position_of(path)?;
        Some(self.files.get(at)?.1.as_str())
    }
}

struct RegisteredRoot {
    caller: PathBuf,
    canonical: PathBuf,
}

struct Server {
    db: salsa::DatabaseImpl,
    files: BTreeMap<String, SourceFile>,
    view: std::cell::RefCell<Option<View>>,
    diag: std::cell::RefCell<Option<DiagCache>>,
    open_docs: BTreeSet<String>,
    pending_edit: std::cell::RefCell<BTreeSet<String>>,
    dependencies: BTreeSet<String>,
    roots: Vec<RegisteredRoot>,
    dynamic_watched: bool,
    watched_registered: bool,
}

impl Server {
    fn new(dynamic_watched: bool) -> Self {
        Server {
            db: salsa::DatabaseImpl::new(),
            files: BTreeMap::new(),
            view: std::cell::RefCell::new(None),
            diag: std::cell::RefCell::new(None),
            open_docs: BTreeSet::new(),
            pending_edit: std::cell::RefCell::new(BTreeSet::new()),
            dependencies: BTreeSet::new(),
            roots: Vec::new(),
            dynamic_watched,
            watched_registered: false,
        }
    }

    fn file_count(&self) -> usize {
        self.files.len()
    }

    fn load_root(&mut self, root: &Path) {
        if let Ok(canonical) = root.canonicalize() {
            if !self
                .roots
                .iter()
                .any(|registered| registered.caller == root)
            {
                self.roots.push(RegisteredRoot {
                    caller: root.to_path_buf(),
                    canonical,
                });
            }
        }
        let collected = bestowen::collector::collect(root);
        for refused in &collected.refused {
            eprintln!("bestowen: refused to follow {refused}");
        }
        let mut found = collected.files;
        found.sort();
        for path in found {
            if let Ok(text) = bestowen::collector::read_capped(&path) {
                self.set_text(&path.to_string_lossy(), text);
            }
        }
        let dependencies = bestowen::collector::collect_dependencies(root);
        for refused in &dependencies.refused {
            eprintln!("bestowen: refused to follow {refused}");
        }
        let mut found = dependencies.files;
        found.sort();
        for path in found {
            if let Ok(text) = bestowen::collector::read_capped(&path) {
                let path = path.to_string_lossy().into_owned();
                self.set_text(&path, text);
                self.dependencies.insert(path);
            }
        }
    }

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
        features::per_file(files, |_, path, src, tree| {
            (path.to_string(), file_facts(tree, src))
        })
    }

    fn parse_diagnostics(&self, path: &str, source: &str) -> Vec<LocatedDiagnostic> {
        let Some(input) = self.files.get(path).copied() else {
            return Vec::new();
        };
        let parsed = parse(&self.db, input);
        features::diagnostics(source, &parsed.diagnostics)
    }

    fn publish_path(&self, conn: &Connection, view: &View, path: &str) {
        if self.dependencies.contains(path) {
            return;
        }
        let Some(source) = view.source_of(path) else {
            return;
        };
        let Some(lines) = view.indexes.lines_of(path) else {
            return;
        };
        let mut items = self.parse_diagnostics(path, source);
        if let Some(cache) = self.diag.borrow().as_ref() {
            if let Some(semantic) = cache.by_file.get(path) {
                items.extend(semantic.iter().cloned());
            }
        }
        self.send_source(conn, path, source, &items, Some(lines));
    }

    fn publish_paths(&self, conn: &Connection, view: &View, paths: &[String]) {
        for path in paths {
            self.publish_path(conn, view, path);
        }
    }

    fn send_source(
        &self,
        conn: &Connection,
        path: &str,
        source: &str,
        items: &[LocatedDiagnostic],
        lines: Option<&LineIndex>,
    ) {
        if self.dependencies.contains(path) {
            return;
        }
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

    fn set_opened(&mut self, path: &str, text: String) {
        let unchanged = self
            .files
            .get(path)
            .is_some_and(|input| input.text(&self.db).as_ref() == text);
        if !unchanged {
            self.set_text(path, text);
            *self.view.borrow_mut() = None;
            self.pending_edit.borrow_mut().clear();
        }
        self.open_docs.insert(path.to_string());
    }

    fn set_text_edited(&mut self, path: &str, text: String) {
        self.set_text(path, text);
        self.pending_edit.borrow_mut().insert(path.to_string());
    }

    fn watched_target(&self, path: &Path) -> Option<(String, bool)> {
        let canonical = canonical_path(path)?;
        let mut matched: Option<(&RegisteredRoot, PathBuf)> = None;
        for root in &self.roots {
            let Ok(relative) = canonical.strip_prefix(&root.canonical) else {
                continue;
            };
            let longer = matched.as_ref().is_none_or(|(best, _)| {
                root.canonical.as_os_str().len() > best.canonical.as_os_str().len()
            });
            if longer {
                matched = Some((root, relative.to_path_buf()));
            }
        }
        let (root, relative) = matched?;
        let dependency = watched_kind(&relative)?;
        let reported = root.caller.join(relative);
        Some((reported.to_string_lossy().into_owned(), dependency))
    }

    fn apply_watched_changes(&mut self, changes: &[Value]) -> (Vec<String>, Vec<String>) {
        let mut touched = Vec::new();
        let mut deleted = Vec::new();
        for change in changes {
            let Some(uri) = change.get("uri").and_then(Value::as_str) else {
                continue;
            };
            let Some(path) = uri_to_path(uri) else {
                continue;
            };
            let Some((path, dependency)) = self.watched_target(&path) else {
                continue;
            };
            if self.open_docs.contains(&path) {
                continue;
            }
            let kind = change.get("type").and_then(Value::as_u64).unwrap_or(0);
            match kind {
                3 => {
                    if self.files.remove(&path).is_some() {
                        touched.retain(|other| other != &path);
                        if !deleted.contains(&path) {
                            deleted.push(path);
                        }
                    }
                }
                1 | 2 => match bestowen::collector::read_capped(Path::new(&path)) {
                    Ok(text) => {
                        if dependency {
                            self.dependencies.insert(path.clone());
                        }
                        let unchanged = self
                            .files
                            .get(&path)
                            .is_some_and(|input| input.text(&self.db).as_ref() == text);
                        if unchanged {
                            continue;
                        }
                        self.set_text(&path, text);
                        deleted.retain(|other| other != &path);
                        if !touched.contains(&path) {
                            touched.push(path);
                        }
                    }
                    Err(_) => {
                        if self.files.remove(&path).is_some() {
                            touched.retain(|other| other != &path);
                            if !deleted.contains(&path) {
                                deleted.push(path);
                            }
                        }
                    }
                },
                _ => {}
            }
        }
        if !touched.is_empty() || !deleted.is_empty() {
            *self.view.borrow_mut() = None;
            self.pending_edit.borrow_mut().clear();
        }
        (touched, deleted)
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

    fn build_view(&self) -> View {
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

    fn fold_edit(&self, path: &str) -> bool {
        let Some(input) = self.files.get(path).copied() else {
            return false;
        };
        let new_src = input.text(&self.db).to_string();
        let new_tree = parse(&self.db, input).syntax();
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
        let facts = std::mem::take(&mut slot.facts);
        slot.workspace = Workspace::from_files(&facts);
        slot.facts = facts;
        *self.view.borrow_mut() = Some(slot);
        true
    }

    fn refresh_semantic(
        &self,
        path: &str,
        files: &[(String, String, rowan::SyntaxNode<Bestowen>)],
        workspace: &Workspace,
        indexes: &[bestowen::semantics::ModuleIndex],
    ) -> Vec<String> {
        let fingerprint = features::semantic_fingerprint(indexes);
        let unchanged = self
            .diag
            .borrow()
            .as_ref()
            .is_some_and(|cached| cached.fingerprint == fingerprint);
        if unchanged {
            let mine: Vec<LocatedDiagnostic> = {
                let cache = self.diag.borrow();
                let facts = &cache.as_ref().expect("checked above").facts;
                let only = vec![path.to_string()];
                features::semantic_diagnostics_for(workspace, files, indexes, facts, Some(&only))
                    .into_iter()
                    .filter(|(p, _)| p == path)
                    .map(|(_, d)| d)
                    .collect()
            };
            let mut slot = self.diag.borrow_mut();
            let cache = slot.as_mut().expect("checked above");
            if mine.is_empty() {
                cache.by_file.remove(path);
            } else {
                cache.by_file.insert(path.to_string(), mine);
            }
            return vec![path.to_string()];
        }
        let facts = features::WorkspaceFacts::of(indexes);
        let mut by_file: BTreeMap<String, Vec<LocatedDiagnostic>> = BTreeMap::new();
        for (p, d) in features::semantic_diagnostics_for(workspace, files, indexes, &facts, None) {
            by_file.entry(p).or_default().push(d);
        }
        let mut targets: BTreeSet<String> = BTreeSet::new();
        if let Some(cached) = self.diag.borrow().as_ref() {
            let paths: BTreeSet<&String> = cached.by_file.keys().chain(by_file.keys()).collect();
            for p in paths {
                if cached.by_file.get(p) != by_file.get(p) {
                    targets.insert(p.clone());
                }
            }
        }
        targets.extend(self.open_docs.iter().cloned());
        targets.insert(path.to_string());
        *self.diag.borrow_mut() = Some(DiagCache {
            by_file,
            fingerprint,
            facts,
        });
        targets.into_iter().collect()
    }
}

fn canonical_path(path: &Path) -> Option<PathBuf> {
    if let Ok(canonical) = path.canonicalize() {
        return Some(canonical);
    }
    let mut suffix = Vec::new();
    let mut current = path;
    loop {
        let name = current.file_name()?.to_os_string();
        suffix.push(name);
        current = current.parent()?;
        if let Ok(mut canonical) = current.canonicalize() {
            for part in suffix.iter().rev() {
                canonical.push(part);
            }
            return Some(canonical);
        }
    }
}

fn skipped_segment(segment: &std::ffi::OsStr) -> bool {
    let text = segment.to_string_lossy();
    text.starts_with('.') || matches!(text.as_ref(), "deps" | "_build" | "node_modules")
}

fn watched_kind(relative: &Path) -> Option<bool> {
    if !relative
        .extension()
        .is_some_and(|extension| extension == "ex" || extension == "exs")
    {
        return None;
    }
    let names: Vec<&std::ffi::OsStr> = relative
        .components()
        .map(|component| match component {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let dependency = names
        .first()
        .is_some_and(|name| name.to_string_lossy() == "deps");
    if dependency {
        if names.len() < 4 || names[2].to_string_lossy() != "lib" {
            return None;
        }
        if skipped_segment(names[1]) {
            return None;
        }
        if names[3..].iter().any(|name| skipped_segment(name)) {
            return None;
        }
        Some(true)
    } else {
        if names.iter().any(|name| skipped_segment(name)) {
            return None;
        }
        Some(false)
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

fn send_request(conn: &Connection, id: RequestId, method: &str, params: Value) {
    let request = Request::new(id, method.to_string(), params);
    let _ = conn.sender.send(request.into());
}

fn reply(conn: &Connection, id: RequestId, value: Value) {
    let _ = conn.sender.send(Response::new_ok(id, value).into());
}

const INVALID_REQUEST: i32 = -32600;

const METHOD_NOT_FOUND: i32 = -32601;
const INTERNAL_ERROR: i32 = -32603;

struct Refusal {
    code: i32,
    message: String,
}

impl Refusal {
    fn invalid(message: impl Into<String>) -> Self {
        Refusal {
            code: INVALID_REQUEST,
            message: message.into(),
        }
    }
}

fn main() {
    if std::env::args().any(|arg| arg == "--help" || arg == "-h") {
        print!("{USAGE}");
        return;
    }
    if std::env::args().any(|arg| arg == "--version" || arg == "-V") {
        println!("bestowen {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let (conn, io_threads) = Connection::stdio();
    let capabilities = json!({
        "textDocumentSync": {"openClose": true, "change": 1, "save": {"includeText": false}},
        "documentSymbolProvider": true,
        "definitionProvider": true,
        "referencesProvider": true,
        "hoverProvider": true,
    });

    let (id, params) = conn.initialize_start().unwrap_or_else(|e| {
        eprintln!("bestowen: initialize failed: {e}");
        std::process::exit(1);
    });
    let dynamic_watched = params
        .pointer("/capabilities/workspace/didChangeWatchedFiles/dynamicRegistration")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if params.is_object() {
        let initialize_data = json!({"capabilities": capabilities});
        if conn
            .sender
            .send(Response::new_ok(id, initialize_data).into())
            .is_err()
        {
            eprintln!("bestowen: initialize failed: connection closed");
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
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
        loop {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            match conn.receiver.recv_timeout(deadline - now) {
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        std::process::exit(1);
    }

    let mut server = Server::new(dynamic_watched);
    for root in workspace_roots(&params) {
        server.load_root(&root);
    }
    eprintln!("bestowen: indexed {} files", server.file_count());

    let timing = std::env::var_os("BESTOWEN_TIMING").is_some();
    let mut spent: std::collections::BTreeMap<String, (usize, f64)> =
        std::collections::BTreeMap::new();
    let mut shutdown_received = false;
    let mut initialized = false;
    for message in &conn.receiver {
        if !initialized {
            match &message {
                Message::Notification(note) if note.method == "initialized" => {
                    initialized = true;
                }
                _ => {
                    eprintln!("bestowen: initialize failed: expected initialized notification");
                    std::process::exit(1);
                }
            }
        }
        match message {
            Message::Request(request) => {
                if conn.handle_shutdown(&request).unwrap_or(false) {
                    shutdown_received = true;
                    break;
                }
                if request.method == "initialize" {
                    let _ = conn.sender.send(
                        Response::new_err(
                            request.id.clone(),
                            INVALID_REQUEST,
                            "initialize must be sent only once".to_string(),
                        )
                        .into(),
                    );
                    continue;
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

    drop(conn);
    io_threads.join().ok();
    if !shutdown_received {
        std::process::exit(1);
    }
}

fn handle_notification(conn: &Connection, server: &mut Server, note: Notification) {
    let method = note.method.as_str();
    let params = note.params.clone();

    let uri = params
        .pointer("/textDocument/uri")
        .and_then(Value::as_str)
        .unwrap_or_default();

    match method {
        "initialized" => {
            if server.dynamic_watched && !server.watched_registered {
                server.watched_registered = true;
                send_request(
                    conn,
                    RequestId::from("bestowen-watched-files".to_string()),
                    "client/registerCapability",
                    json!({
                        "registrations": [{
                            "id": "bestowen-watched-files",
                            "method": "workspace/didChangeWatchedFiles",
                            "registerOptions": {
                                "watchers": [
                                    {"globPattern": "**/*.ex", "kind": 7},
                                    {"globPattern": "**/*.exs", "kind": 7}
                                ]
                            }
                        }]
                    }),
                );
            }
        }
        "textDocument/didOpen" => {
            let Some(path) = uri_to_path(uri) else { return };
            let text = params
                .pointer("/textDocument/text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let opened = path.to_string_lossy().to_string();
            server.set_opened(&opened, text);
            let view = server.view_of();
            let targets =
                server.refresh_semantic(&opened, &view.files, &view.workspace, view.indexes.all());
            server.publish_paths(conn, &view, &targets);
        }
        "textDocument/didChange" => {
            let Some(path) = uri_to_path(uri) else { return };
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
            let view = server.view_of();
            let targets =
                server.refresh_semantic(&path, &view.files, &view.workspace, view.indexes.all());
            server.publish_paths(conn, &view, &targets);
        }
        "textDocument/didSave" => {
            let Some(path) = uri_to_path(uri) else { return };
            if let Some(text) = server.source_of(&path.to_string_lossy()) {
                let path = path.to_string_lossy().to_string();
                server.set_text_edited(&path, text);
                let view = server.view_of();
                let targets = server.refresh_semantic(
                    &path,
                    &view.files,
                    &view.workspace,
                    view.indexes.all(),
                );
                server.publish_paths(conn, &view, &targets);
            }
        }
        "textDocument/didClose" => {
            if let Some(path) = uri_to_path(uri) {
                server.open_docs.remove(&path.to_string_lossy().to_string());
            }
            send_notification(
                conn,
                "textDocument/publishDiagnostics",
                json!({"uri": uri, "diagnostics": []}),
            );
        }
        "workspace/didChangeWatchedFiles" => {
            let Some(changes) = params.get("changes").and_then(Value::as_array) else {
                return;
            };
            let (touched, deleted) = server.apply_watched_changes(changes);
            if touched.is_empty() && deleted.is_empty() {
                return;
            }
            let view = server.view_of();
            let mut targets: BTreeSet<String> = BTreeSet::new();
            for path in touched.iter().chain(deleted.iter()) {
                targets.extend(server.refresh_semantic(
                    path,
                    &view.files,
                    &view.workspace,
                    view.indexes.all(),
                ));
            }
            for path in &targets {
                if !deleted.contains(path) {
                    server.publish_path(conn, &view, path);
                }
            }
            for path in &deleted {
                if !server.dependencies.contains(path) {
                    send_notification(
                        conn,
                        "textDocument/publishDiagnostics",
                        json!({"uri": path_to_uri(path), "diagnostics": []}),
                    );
                }
            }
        }
        _ => {}
    }
}

fn handle_request(conn: &Connection, server: &Server, request: Request) {
    let id = request.id.clone();
    let method = request.method.as_str();
    let params = request.params.clone();

    let view = server.view_of();

    match answer(method, &params, &view) {
        Ok(value) => reply(conn, id, value),
        Err(refusal) => {
            let _ = conn
                .sender
                .send(Response::new_err(id, refusal.code, refusal.message).into());
        }
    }
}

fn answer(method: &str, params: &Value, view: &View) -> Result<Value, Refusal> {
    let files = &view.files;
    match method {
        "textDocument/documentSymbol" => {
            let (path, _, _) = request_target(method, params, files)?;
            Ok(match view.indexes.position_of(&path) {
                Some(at) => {
                    let (_, src, tree) = &view.files[at];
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
    if let Some((_, src, _)) = files.iter().find(|(p, _, _)| p == &path) {
        if line as usize >= LineIndex::new(src).line_count() {
            return Err(Refusal::invalid(format!(
                "invalid request: line {line} is past the end of the file"
            )));
        }
    }
    let line = u32::try_from(line)
        .ok()
        .and_then(|line| line.checked_add(1))
        .ok_or_else(|| Refusal::invalid(format!("invalid request: line {line} is too large")))?;
    let character = u32::try_from(character)
        .ok()
        .and_then(|character| character.checked_add(1))
        .ok_or_else(|| {
            Refusal::invalid(format!(
                "invalid request: character {character} is too large"
            ))
        })?;
    Ok((path, line, character))
}

fn file_at<'a>(
    view: &'a View,
    path: &str,
    line: u32,
    column: u32,
) -> Option<(&'a rowan::SyntaxNode<Bestowen>, u32)> {
    let at = view.indexes.position_of(path)?;
    let (_, src, tree) = view.files.get(at)?;
    let lines = view.indexes.lines_of(path)?;
    let offset = lines.offset_of(src, line, column);
    Some((tree, offset))
}

fn site_at(view: &View, path: &str, line: u32, column: u32) -> Option<features::CallSite> {
    let (tree, offset) = file_at(view, path, line, column)?;
    features::site_under(tree, offset)
}

fn definition(view: &View, path: &str, line: u32, column: u32) -> Value {
    let Some(site) = site_at(view, path, line, column) else {
        return Value::Null;
    };
    match features::goto_definition_in(&view.files, &view.indexes, &site, path) {
        Some(found) => location_json(view, &found.location),
        None => Value::Null,
    }
}

fn references(view: &View, path: &str, line: u32, column: u32) -> Value {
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

fn workspace_roots(params: &Value) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(folders) = params.get("workspaceFolders").and_then(Value::as_array) {
        for folder in folders {
            if let Some(path) = folder
                .get("uri")
                .and_then(Value::as_str)
                .and_then(uri_to_path)
            {
                if !roots.contains(&path) {
                    roots.push(path);
                }
            }
        }
    }
    if roots.is_empty() {
        if let Some(path) = params
            .get("rootUri")
            .and_then(Value::as_str)
            .and_then(uri_to_path)
        {
            roots.push(path);
        }
    }
    if roots.is_empty() {
        if let Some(path) = params.get("rootPath").and_then(Value::as_str) {
            let path = PathBuf::from(path);
            if !path.as_os_str().is_empty() {
                roots.push(path);
            }
        }
    }
    roots
}

fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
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
        let offset = lines.offset_of(src, 2, 7) as usize;
        assert_eq!(&src[offset..offset + 1], "f");
        assert_eq!(lines.line_col(src, offset), (2, 7));
    }

    #[test]
    fn a_column_past_the_end_of_a_line_clamps_to_that_line() {
        let src = "ab\ncd\n";
        let lines = LineIndex::new(src);
        let offset = lines.offset_of(src, 1, 999) as usize;
        assert_eq!(offset, 2, "clamps to the end of line 1's content");
        assert!(
            src[offset..].starts_with('\n'),
            "still on line 1's terminator"
        );
        assert_eq!(lines.line_col(src, offset), (1, 3));
    }
    #[test]
    fn two_pending_edits_survive_until_the_next_view() {
        let mut server = Server::new(false);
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
    #[test]
    fn a_fold_invalidates_cached_semantic_diagnostics() {
        let mut server = Server::new(false);
        server.set_opened(
            "helper.ex",
            "defmodule Helper do\n  def walk(x), do: x\nend\n".to_string(),
        );
        server.set_opened(
            "caller.ex",
            "defmodule Caller do\n  alias Helper\n  def go(v), do: Helper.missing(v)\nend\n"
                .to_string(),
        );
        {
            let view = server.view_of();
            let targets = server.refresh_semantic(
                "caller.ex",
                &view.files,
                &view.workspace,
                view.indexes.all(),
            );
            assert!(
                targets.iter().any(|p| p == "caller.ex"),
                "the opened file must be republished: {targets:?}"
            );
        }
        let before = server
            .diag
            .borrow()
            .as_ref()
            .and_then(|cache| cache.by_file.get("caller.ex").cloned())
            .unwrap_or_default();
        assert!(
            before.iter().any(|d| d.message.contains("missing/1")),
            "pre-fold diagnostics should report the undefined call: {before:?}"
        );
        server.set_text_edited(
            "caller.ex",
            "defmodule Caller do\n  alias Helper\n  def go(v), do: Helper.walk(v)\nend\n"
                .to_string(),
        );
        {
            let view = server.view_of();
            let targets = server.refresh_semantic(
                "caller.ex",
                &view.files,
                &view.workspace,
                view.indexes.all(),
            );
            assert_eq!(targets, vec!["caller.ex".to_string()]);
        }
        let after = server
            .diag
            .borrow()
            .as_ref()
            .and_then(|cache| cache.by_file.get("caller.ex").cloned())
            .unwrap_or_default();
        assert!(
            !after.iter().any(|d| d.message.contains("missing/1")),
            "a publish after a fold must not reuse pre-fold diagnostics: {after:?}"
        );
    }

    #[test]
    fn reopening_unchanged_text_keeps_the_cached_view() {
        let mut server = Server::new(false);
        let source = "defmodule A do\n  def f, do: 1\nend\n";
        server.set_opened("a.ex", source.to_string());
        let _ = server.view_of();
        assert!(server.view.borrow().is_some());
        server.set_opened("a.ex", source.to_string());
        assert!(
            server.view.borrow().is_some(),
            "reopening unchanged text must not invalidate the cached view"
        );
        server.set_opened("a.ex", "defmodule A do\n  def f, do: 2\nend\n".to_string());
        assert!(
            server.view.borrow().is_none(),
            "reopening changed text must invalidate the cached view"
        );
    }
}
