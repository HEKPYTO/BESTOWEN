//! L4, the features.
//!
//! Every function here is a **pure function over L3 queries**. Nothing holds
//! mutable state. That is not a style preference: the feature bar requires driving
//! these headless against a real `expert` subprocess with an identical
//! request sequence, and a stateful feature cannot be driven twice the same
//! way.
//!
//! The functions answer from what is *declared*. Elixir's macros mean the
//! truth is sometimes assembled at compile time, and that is the documented
//! accuracy ceiling rather than something to paper over with a guess.

use std::collections::BTreeMap;

use rowan::TextRange;

use crate::semantics::{module_index, AliasTable, ModuleIndex, Workspace};
use crate::syntax::token::{Diagnostic, LineIndex};
use crate::syntax::SyntaxKind;

#[cfg(test)]
thread_local! {
    /// How many import graphs this thread built.
    ///
    /// The count is what proves the graph is built once per file and not once
    /// per call site. It is per thread, because a global count would be
    /// perturbed by the tests running beside it, and a one-file build runs
    /// inline on the thread that asked for it.
    static IMPORT_GRAPHS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many line indexes this thread built.
    ///
    /// The same, for the line index: it is a property of the file, and it used
    /// to be built for every reference hit and every location reported.
    static LINE_INDEXES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The import graph of one file.
///
/// Every import graph in this module is built here, so the count above is the
/// module's count and a graph built anywhere else would go unseen.
fn import_graph(index: &ModuleIndex) -> crate::semantics::ImportGraph {
    #[cfg(test)]
    IMPORT_GRAPHS.with(|count| count.set(count.get() + 1));
    crate::semantics::ImportGraph::from_index(index)
}

/// The line index of one file.
///
/// Every line index in this module is built here, for the same reason.
fn line_index(src: &str) -> LineIndex {
    #[cfg(test)]
    LINE_INDEXES.with(|count| count.set(count.get() + 1));
    LineIndex::new(src)
}

/// Apply `f` to every file at once, across the machine's cores.
///
/// The per-file work -- `file_facts`, `module_index`, the call-site scan --
/// is independent per file, and building the derived view over a 120-file
/// project took 43 ms of which almost all was three such passes run one after
/// another on one core. Eight cores were idle.
///
/// `rowan::SyntaxNode` cannot cross a thread: it holds a `NonNull`, so it is
/// `!Send` by construction. The green tree it points into can -- it is
/// Arc-backed and immutable -- so each file's tree is taken once here and
/// rebuilt per thread. The rebuild is exact: same nodes, same tokens, same
/// text.
///
/// Results come back in file order, because every caller indexes by position.
///
/// One file, or a small corpus, runs inline rather than paying for threads.
pub fn per_file<R, F>(
    files: &[(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
    f: F,
) -> Vec<R>
where
    R: Send,
    F: Fn(usize, &str, &str, &rowan::SyntaxNode<crate::syntax::kind::Bestowen>) -> R + Sync,
{
    per_file_with_cores(
        files,
        std::thread::available_parallelism().map_or(1, |n| n.get()),
        f,
    )
}

/// `per_file` with the core count given.
///
/// Separate so a test can *require* the threaded path. `per_file` falls back to
/// running inline on a machine reporting one core, so a test that only called
/// it would pass there having exercised no threads at all -- green for a path
/// it never took.
pub fn per_file_with_cores<R, F>(
    files: &[(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
    cores: usize,
    f: F,
) -> Vec<R>
where
    R: Send,
    F: Fn(usize, &str, &str, &rowan::SyntaxNode<crate::syntax::kind::Bestowen>) -> R + Sync,
{
    if files.len() < 2 || cores < 2 {
        return files
            .iter()
            .enumerate()
            .map(|(i, (p, s, t))| f(i, p, s, t))
            .collect();
    }

    let greens: Vec<(usize, &str, &str, rowan::GreenNode)> = files
        .iter()
        .enumerate()
        .map(|(i, (p, s, t))| (i, p.as_str(), s.as_str(), t.green().to_owned()))
        .collect();
    let chunk = greens.len().div_ceil(cores).max(1);

    let parts: Vec<Vec<R>> = std::thread::scope(|scope| {
        let handles: Vec<_> = greens
            .chunks(chunk)
            .map(|part| {
                let f = &f;
                scope.spawn(move || {
                    part.iter()
                        .map(|(i, path, src, green)| {
                            let tree: rowan::SyntaxNode<crate::syntax::kind::Bestowen> =
                                rowan::api::SyntaxNode::new_root(green.clone());
                            f(*i, path, src, &tree)
                        })
                        .collect::<Vec<R>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
            })
            .collect()
    });

    parts.into_iter().flatten().collect()
}

/// Where something is, in the terms a client speaks.
///
/// The byte span is what the engine resolves in; the line and the column are
/// what a client reads, and the column counts characters (UTF-16 code units).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Location {
    pub file: String,
    pub start: u32,
    pub end: u32,
    pub line: u32,
    pub column: u32,
}

impl Location {
    pub fn new(file: &str, src: &str, lines: &LineIndex, range: TextRange) -> Self {
        let (line, column) = lines.line_col(src, u32::from(range.start()) as usize);
        Location {
            file: file.to_string(),
            start: u32::from(range.start()),
            end: u32::from(range.end()),
            line,
            column,
        }
    }
}

/// Structural problems with a tree, as human-readable paths.
///
/// The corpus round-trip cannot find these: `to_string` concatenates tokens
/// and never consults node boundaries, so a tree with misplaced ranges still
/// round-trips perfectly. Ranges are exactly what hover, goto-definition and
/// SARIF report, so a wrong one stays invisible until a user sees an
/// underline in the wrong place.
///
/// Returns one message per violation, empty when the tree is sound.
pub fn structural_problems(root: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>) -> Vec<String> {
    let mut problems = Vec::new();
    walk(
        root,
        &mut std::string::String::from("SourceFile"),
        &mut problems,
    );
    problems
}

fn walk(
    node: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    path: &mut std::string::String,
    out: &mut Vec<String>,
) {
    let range = node.text_range();
    let children: Vec<_> = node.children_with_tokens().collect();

    if let (Some(first), Some(last)) = (children.first(), children.last()) {
        let expected = TextRange::new(first.text_range().start(), last.text_range().end());
        if range != expected {
            out.push(format!(
                "{path}: node range disagrees with its children's span"
            ));
        }
        if first.text_range().start() != range.start() {
            out.push(format!("{path}: parent starts before its first child"));
        }
        for pair in children.windows(2) {
            if pair[0].text_range().end() != pair[1].text_range().start() {
                out.push(format!("{path}: siblings leave a gap or overlap"));
                break;
            }
        }
    }

    for child in children.iter().filter_map(|c| c.as_node()) {
        let previous = path.len();
        path.push_str(&format!("/{:?}", child.kind()));
        if !range.contains_range(child.text_range()) {
            out.push(format!("{path}: child escapes its parent's range"));
        }
        walk(child, path, out);
        path.truncate(previous);
    }
}

// ---------------------------------------------------------------------------
// documentSymbol
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Symbol {
    pub name: String,
    pub detail: Option<String>,
    pub kind: SymbolKind,
    pub line: u32,
    pub range: TextRange,
    pub selection_range: TextRange,
    /// Children, one level deep: a module's definitions. Deeper nesting is
    /// not useful in an outline and costs a walk per symbol.
    pub children: Vec<Symbol>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SymbolKind {
    Module,
    Function,
    Struct,
}

/// The module and definition outline of one file.
pub fn document_symbols(
    tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    src: &str,
) -> Vec<Symbol> {
    let index = module_index(tree, src);
    let lines = line_index(src);

    index
        .modules
        .iter()
        .map(|module| {
            let children = module
                .defs
                .iter()
                .map(|def| Symbol {
                    name: def.name.clone(),
                    detail: Some(format!("{}/{}", def.name, def.arity)),
                    kind: SymbolKind::Function,
                    line: def.line,
                    range: def.range,
                    selection_range: def.range,
                    children: Vec::new(),
                })
                .chain(module.structs.iter().map(|field| Symbol {
                    name: field.clone(),
                    detail: Some("field".to_string()),
                    kind: SymbolKind::Struct,
                    line: module.line,
                    range: module.range,
                    selection_range: module.range,
                    children: Vec::new(),
                }))
                .collect();

            Symbol {
                name: module.name.clone(),
                detail: Some(
                    lines
                        .line_col(src, u32::from(module.range.start()) as usize)
                        .0
                        .to_string(),
                ),
                kind: SymbolKind::Module,
                line: module.line,
                range: module.range,
                selection_range: module.range,
                children,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// references
// ---------------------------------------------------------------------------

/// One call site that resolves to a definition.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Reference {
    pub location: Location,
    /// The name as written, which may be an alias or a short form.
    pub written: String,
    pub kind: ReferenceKind,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReferenceKind {
    /// `Foo.run(x)`, or bare `run(x)` inside `Foo`.
    Call,
}

/// Find every reference to `module`'s `name/arity` across the workspace.
///
/// Resolution is **symbolic** -- name and arity, as the architecture bar
/// requires. There is no points-to analysis and no types, because the
/// alternatives were evaluated and rejected on the record.
/// Every call site in the workspace, resolved to the definition it names.
///
/// The free scan answered one question by walking every file and every token
/// in it, so a lookup cost a full-workspace scan: 98-185 ms on a real project,
/// against a 50 ms bar, and the cost tracked how much resolution a tree needed
/// rather than how many files it held. The architecture bar asks for the
/// opposite -- a fact derived once and re-derived only when an input changes --
/// so resolution happens here, once, and a query is a hash lookup.
pub struct ReferenceIndex {
    by_target: std::collections::HashMap<(String, String, u32), Vec<Indexed>>,
    /// Every target a given file contributes to, so one file can be withdrawn.
    by_file: std::collections::HashMap<String, Vec<(String, String, u32)>>,
}

/// One call site, already placed.
///
/// The position is resolved when the index is built, not when it is queried.
/// The query used to build a line index for the file and read the file's text
/// for every hit it returned, so the cost of a `references` answer grew with
/// the number of hits -- and the answer is exactly the set of hits. One line
/// index per file, and the position, is all it takes.
struct Indexed {
    location: Location,
    written: String,
}

impl ReferenceIndex {
    /// Resolve every call site in the workspace, once.
    pub fn build(
        files: &[(
            String,
            String,
            rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        )],
    ) -> Self {
        Self::build_with(files, &FileIndexes::build(files))
    }

    /// As `build`, reusing a `FileIndexes` the caller already has.
    ///
    /// `module_index` is the expensive per-file pass, and this ran it **four
    /// times per file** on a cold build: once for the caller's `FileIndexes`,
    /// once more for the local one, and once in each of the two passes below.
    /// The trees are immutable, so those are the same value computed four
    /// times, and building the view is the one number a user waits on.
    ///
    /// `pre` must be built from the same `files`, in the same order.
    pub fn build_with(
        files: &[(
            String,
            String,
            rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        )],
        pre: &FileIndexes,
    ) -> Self {
        // Bind each call site to the definition it names, per file and in
        // parallel: a worker reads `pre` and writes only its own list, so the
        // lists are merged here rather than under a lock. This was the last
        // serial pass over the whole corpus on the cold path.
        //
        // There is no first pass any more. It used to build, per file, the list
        // of modules it declared and the list it imported, for `bare_owner` to
        // search -- which is how a call in one module came to be answered from a
        // private definition in another. Both lists are now derived per call from
        // the module that encloses it, so nothing needs to be accumulated.
        //
        // The file's import graph and its line index come from `pre`, built
        // once per file. The graph used to be rebuilt for every call site
        // that needed it, which made the cost of this pass grow with the
        // number of call sites rather than with the number of files.
        let hits: Vec<Vec<(String, String, u32, Indexed)>> =
            per_file(files, |i, path, src, tree| {
                let mut out = Vec::new();
                for call in call_sites(tree, None, None) {
                    let target = match call.qualifier.as_deref() {
                        Some(q) => Some(qualifier_module(q, &call, &pre.indexes[i])),
                        None => bare_owner(&pre.indexes[i], &call, pre, Some(&pre.imports[i])),
                    };
                    let Some(target) = target else { continue };
                    let start = u32::from(call.range.start());
                    let end = start + u32::try_from(call.name.len()).unwrap_or(0);
                    out.push((
                        target,
                        call.name.clone(),
                        call.arity,
                        Indexed {
                            location: Location::new(
                                path,
                                src,
                                &pre.lines[i],
                                rowan::TextRange::new(start.into(), end.into()),
                            ),
                            written: call.name.clone(),
                        },
                    ));
                }
                out
            });

        let mut by_target: std::collections::HashMap<(String, String, u32), Vec<Indexed>> =
            std::collections::HashMap::new();
        for file_hits in hits {
            for (target, name, arity, hit) in file_hits {
                by_target
                    .entry((target, name, arity))
                    .or_default()
                    .push(hit);
            }
        }

        let mut by_file: std::collections::HashMap<String, Vec<(String, String, u32)>> =
            std::collections::HashMap::new();
        for (target, hits) in &by_target {
            for hit in hits {
                by_file
                    .entry(hit.location.file.clone())
                    .or_default()
                    .push(target.clone());
            }
        }
        ReferenceIndex { by_target, by_file }
    }

    /// Withdraw one file's contribution, so a newer set can replace it.
    pub fn remove_file(&mut self, path: &str) {
        let Some(targets) = self.by_file.remove(path) else {
            return;
        };
        for target in targets {
            if let Some(hits) = self.by_target.get_mut(&target) {
                hits.retain(|h| h.location.file != path);
                if hits.is_empty() {
                    self.by_target.remove(&target);
                }
            }
        }
    }

    /// Add one file's contribution, given the same resolution the full build
    /// applies. The caller passes this file's index and the indexes of the
    /// workspace, so the two paths cannot drift apart.
    pub fn add_file(
        &mut self,
        path: &str,
        src: &str,
        tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        index: &crate::semantics::ModuleIndex,
        defines: &FileIndexes,
    ) {
        let aliases = AliasTable::from_index(index);
        // The file's line index, built once with it. The caller folds the file
        // into the indexes before it adds it here, so the index is already
        // there; a file that is not in the set yet gets its own.
        let owned;
        let lines = match defines.lines_of(path) {
            Some(lines) => lines,
            None => {
                owned = line_index(src);
                &owned
            }
        };
        let imports = defines.imports_for(path);
        let mut mine: Vec<(String, String, u32)> = Vec::new();
        for call in call_sites(tree, None, None) {
            let target = match call.qualifier.as_deref() {
                Some(q) => Some(aliases.resolve_qualified(q)),
                None => bare_owner(index, &call, defines, imports),
            };
            let Some(target) = target else { continue };
            mine.push((target.clone(), call.name.clone(), call.arity));
            let start = u32::from(call.range.start());
            let end = start + u32::try_from(call.name.len()).unwrap_or(0);
            self.by_target
                .entry((target, call.name.clone(), call.arity))
                .or_default()
                .push(Indexed {
                    location: Location::new(
                        path,
                        src,
                        lines,
                        rowan::TextRange::new(start.into(), end.into()),
                    ),
                    written: call.name.clone(),
                });
        }
        self.by_file.insert(path.to_string(), mine);
    }

    /// Every call site naming `module.name/arity`.
    ///
    /// The positions are already resolved, so this is a lookup and a copy. It
    /// used to build a line index for the file of every hit and read that
    /// file's text to place it, so the answer cost grew with the number of
    /// hits in it -- and the answer *is* the set of hits.
    pub fn references(&self, module: &str, name: &str, arity: u32) -> Vec<Reference> {
        let Some(hits) = self
            .by_target
            .get(&(module.to_string(), name.to_string(), arity))
        else {
            return Vec::new();
        };
        let mut out: Vec<Reference> = hits
            .iter()
            .map(|hit| Reference {
                location: hit.location.clone(),
                written: hit.written.clone(),
                kind: ReferenceKind::Call,
            })
            .collect();
        out.sort_by(|a, b| {
            a.location
                .file
                .cmp(&b.location.file)
                .then(a.location.start.cmp(&b.location.start))
        });
        out.dedup();
        out
    }
}

/// Which module a bare `run(x)` names.
///
/// A bare call is the enclosing module's own function when it defines one, and
/// otherwise comes from an import. Elixir resolves that by which import supplies
/// the name, with the later `import` shadowing the earlier, so that is the rule
/// applied here: the last import that defines the name and arity wins. An
/// ambiguous bare call -- no local definition and no import supplying it -- is
/// left unbound rather than guessed at.
fn bare_owner(
    caller: &crate::semantics::ModuleIndex,
    call: &CallSite,
    defines: &FileIndexes,
    imports: Option<&crate::semantics::ImportGraph>,
) -> Option<String> {
    let (name, arity) = (call.name.as_str(), call.arity);
    // Only the module the call was written in. This used to search every module
    // the file declared, against every module it imported, which let a call in
    // one module be answered from a *private* definition in another -- something
    // Elixir does not allow. On the corpus `M3.TcpSeed` was resolving
    // `M3.UtpSeed`'s `accept_loop/2` that way.
    let here = crate::semantics::nearest_module_of(call.range, caller)?;
    if defines.defines(&here, name, arity) {
        return Some(here);
    }
    // The file's import graph, built once with the file. It used to be built
    // here, for every call site that needed it: the graph is a property of the
    // file, and rebuilding it made the cost of resolving a file grow with the
    // number of call sites in it.
    let imports = imports?;
    imports
        .imports_of(&here)
        .iter()
        .rev()
        .find(|e| {
            matches!(e.kind, crate::semantics::DirectiveKind::Import)
                && e.allows(name, arity)
                && defines.defines(&e.target, name, arity)
        })
        .map(|e| e.target.clone())
}

/// A call site found by name and arity, before it is resolved to a module.
#[derive(Clone, Debug)]
pub struct CallSite {
    /// The function name as written.
    pub name: String,
    pub arity: u32,
    /// `Some("Foo")` for `Foo.run(x)`, `None` for a bare `run(x)`.
    pub qualifier: Option<String>,
    pub range: TextRange,
}

/// Does this file declare `module`?
pub fn owns_module(index: &ModuleIndex, module: &str) -> bool {
    index.declares(module)
}

/// The offset of every token that sits inside a typespec attribute.
///
/// A typespec body is type syntax, not a call: `@spec open_v2(V2.t())` was
/// reported as a call to `t/0`, so the index held callers that do not exist
/// and `references` reported a spec mention as a use of the function.
/// Other attribute values run at compile time, so a qualified call in one
/// is a real call site.
///
/// Both scans that read call sites use this one filter, so they cannot
/// disagree about the same attribute.
fn attribute_tokens(
    tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
) -> std::collections::HashSet<u32> {
    tree.descendants()
        .filter(|n| n.kind() == SyntaxKind::Attribute)
        .filter(|n| {
            let mut tokens = n
                .children_with_tokens()
                .filter_map(|c| c.into_token())
                .filter(|t| !t.kind().is_trivia());
            let at_is_at = tokens.next().is_some_and(|t| t.kind() == SyntaxKind::At);
            at_is_at
                && tokens.next().is_some_and(|t| {
                    matches!(
                        t.text(),
                        "spec" | "type" | "typep" | "opaque" | "callback" | "macrocallback"
                    )
                })
        })
        .flat_map(|n| n.descendants_with_tokens())
        .filter_map(|c| c.into_token())
        .map(|t| u32::from(t.text_range().start()))
        .collect()
}

/// Find every call site in one file that names `name`.
///
/// `arity` of `None` matches any arity, which is what "what is under this
/// cursor" needs: the cursor has not told us how many arguments there are.
///
/// The name and arity are matched **textually against the tree**, never
/// against a resolved symbol, because that is the whole design: no types, no
/// inference, no fixpoint.
pub fn call_sites(
    tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    name: Option<&str>,
    arity: Option<u32>,
) -> Vec<CallSite> {
    let mut out = Vec::new();
    let tokens: Vec<_> = tree
        .descendants_with_tokens()
        .filter_map(|c| c.into_token())
        .filter(|t| !t.kind().is_trivia())
        .collect();

    // A type reference in a spec is not a call. `@spec open_v2(V2.t(),
    // String.t())` names two modules and no function, and the flat scan read
    // each as a bare call -- so the index held callers that do not exist and
    // `references` would report a spec mention as a use of the function. 362 of
    // the 11,136 call sites on this corpus sat inside an attribute, nearly all
    // of them spec types.
    let in_typespec_attribute = attribute_tokens(tree);

    for (i, token) in tokens.iter().enumerate() {
        if token.kind() != SyntaxKind::Identifier || name.is_some_and(|want| token.text() != want) {
            continue;
        }
        if in_typespec_attribute.contains(&u32::from(token.text_range().start())) {
            continue;
        }
        // A definition is not a reference to itself.
        if is_definition_keyword(
            tokens
                .get(i.wrapping_sub(1))
                .map(|t| t.text())
                .unwrap_or(""),
        ) {
            continue;
        }
        // A module attribute is not a call. `@castling_masks (for sq <- 0..63 do
        // ... end)` was reported as a bare call to `castling_masks/1`, because
        // the comprehension's own parentheses read as an argument list -- so a
        // definition could be invented that no caller ever made.
        if tokens
            .get(i.wrapping_sub(1))
            .is_some_and(|t| t.kind() == SyntaxKind::At)
        {
            continue;
        }
        // `Foo.name(args)` puts a Dot and a qualifier before the name. An
        // Erlang module is an atom -- `:code.purge(m)` -- and reading it as a
        // bare call made `references` report `:code.purge/1` as a caller of a
        // local `purge/1` defined in the same file, inventing two references
        // that do not exist.
        //
        // Two tokens back is the whole qualifier: a nested module lexes as one
        // token, so `Deep.Nested.Thing` is a single `Alias`, not three.
        let qualifier = if i >= 2 && tokens[i - 1].kind() == SyntaxKind::Dot {
            match tokens[i - 2].kind() {
                SyntaxKind::Alias | SyntaxKind::Atom | SyntaxKind::Identifier => {
                    Some(tokens[i - 2].text().to_string())
                }
                _ => None,
            }
        } else {
            None
        };
        let piped = piped_before(&tokens, i, qualifier.is_some());
        let next_is_call = tokens
            .get(i + 1)
            .is_some_and(|t| t.kind() == SyntaxKind::LParen);
        let found: u32 = if next_is_call {
            match arity_at(&tokens, i + 1) {
                Some(a) => {
                    if piped {
                        a + 1
                    } else {
                        a
                    }
                }
                None => continue,
            }
        } else if piped {
            // `x |> f` has no parens at all and still takes the piped value.
            1
        } else {
            continue;
        };
        if arity.is_some_and(|want| want != found) {
            continue;
        }
        out.push(CallSite {
            name: token.text().to_string(),
            arity: found,
            qualifier,
            range: token.text_range(),
        });
    }
    out
}

fn is_definition_keyword(previous: &str) -> bool {
    matches!(
        previous,
        "def" | "defp" | "defmacro" | "defmacrop" | "defdelegate" | "defguard" | "defguardp"
    )
}

/// Count the arguments in a parenthesised list starting at `open`.
fn arity_at(
    tokens: &[rowan::SyntaxToken<crate::syntax::kind::Bestowen>],
    open: usize,
) -> Option<u32> {
    let mut depth = 0i32;
    let mut blocks = 0i32;
    let mut commas = 0u32;
    let mut any = false;
    // Seeded so `f(k: 1, j: 2)` -- a call with no positional argument at all --
    // opens its keyword run at the first argument rather than counting its
    // commas as separators.
    let mut in_pair_run = open.saturating_add(1) < tokens.len() && starts_a_pair(tokens, open);

    for (i, token) in tokens.iter().enumerate().skip(open) {
        match token.kind() {
            // A `fn -> ... end` body is one argument, however many commas its
            // own arguments contain. Without this, `in_tmp_project(cfg, fn ->
            // assert_raise Error, msg, fn -> ... end end)` counted three commas
            // inside the body as separators and reported arity 4 for a call
            // with two arguments, so those sites vanished from `references`.
            //
            // `do:` is a keyword key, not a block opener.
            SyntaxKind::Fn => blocks += 1,
            SyntaxKind::Do if tokens.get(i + 1).is_none_or(|t| t.text() != ":") => blocks += 1,
            SyntaxKind::End if blocks > 0 => blocks -= 1,
            SyntaxKind::LParen
            | SyntaxKind::LBracket
            | SyntaxKind::LCurly
            | SyntaxKind::LBitstring => {
                // An argument is allowed to be a list, tuple, bitstring or
                // nested call, so the token opening one already means the list
                // is not empty. Counting only tokens at depth exactly 1 made
                // `f(["a"])`, `f({1, 2})` and `f(<<x>>)` report arity 0.
                //
                // That is not a cosmetic error. Resolution is on (name, arity),
                // so a call read as arity 0 resolves against `f/0`, finds
                // nothing, and is reported as undefined -- a false positive on
                // correct code, one per call site.
                if depth >= 1 {
                    any = true;
                }
                depth += 1;
            }
            SyntaxKind::RParen
            | SyntaxKind::RBracket
            | SyntaxKind::RCurly
            | SyntaxKind::RBitstring => {
                depth -= 1;
                if depth == 0 {
                    return Some(u32::from(any) + commas);
                }
            }
            SyntaxKind::Comma if depth == 1 && blocks == 0 => {
                // `f(a, k: 1, j: 2)` is `f(a, [k: 1, j: 2])` -- two arguments,
                // not three. But the comma that separates `a` from the keyword
                // list *is* a separator: skipping every comma before a `key:`
                // read that as arity 1 and invented a different miss. So the
                // first one counts and opens the run; the rest do not.
                match (in_pair_run, starts_a_pair(tokens, i)) {
                    // Inside the keyword list: one argument, not several.
                    (true, _) => {}
                    // The comma that *opens* it still separates the last
                    // positional argument from the list, so it counts -- and so
                    // does one that separates plain arguments.
                    (false, _) => {
                        commas += 1;
                        in_pair_run = starts_a_pair(tokens, i);
                    }
                }
            }
            _ if depth >= 1 => any = true,
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// hover
// ---------------------------------------------------------------------------

/// What hover shows for a symbol.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Hover {
    /// The signature line, e.g. `MyApp.Worker.run(state, opts) :: :ok`.
    pub signature: String,
    /// The first line of the `@doc`, if there is one.
    pub documentation: Option<String>,
}

/// Hover text for a definition, from what the file declared.
pub fn hover_for(index: &ModuleIndex, module: &str, name: &str, arity: u32) -> Option<Hover> {
    let def = index.find(module, name, arity)?;
    let first_doc_line = def.doc.as_deref().and_then(first_doc_line);
    Some(Hover {
        signature: def.qualified_signature(module),
        documentation: first_doc_line,
    })
}

/// The first line of prose in a documentation string.
///
/// A `@doc` heredoc carries its own fences, and `@moduledoc "text"` carries a
/// keyword. Both would otherwise be exactly what hover shows, which is the
/// least useful line in the file.
fn first_doc_line(doc: &str) -> Option<String> {
    let is_fence = |line: &str| {
        line == "\"\"\"" || line.chars().count() == 3 && line.chars().all(|c| c == '\'')
    };
    for raw in doc.lines() {
        let line = raw.trim();
        if line.is_empty() || is_fence(line) {
            continue;
        }
        if let Some(rest) = line
            .strip_prefix("@moduledoc ")
            .or_else(|| line.strip_prefix("@doc "))
        {
            return Some(rest.trim_matches('"').trim().to_string());
        }
        return Some(line.to_string());
    }
    None
}

// ---------------------------------------------------------------------------
// diagnostics
// ---------------------------------------------------------------------------

/// Everything wrong with one file, in the order a client should show it.
pub fn diagnostics(_src: &str, parse: &[Diagnostic]) -> Vec<LocatedDiagnostic> {
    let mut out: Vec<LocatedDiagnostic> = parse
        .iter()
        .map(|d| LocatedDiagnostic {
            line: d.line,
            column: d.column,
            start: u32::from(d.range.start()),
            end: u32::from(d.range.end()),
            message: d.message.clone(),
            severity: Severity::Error,
        })
        .collect();
    // Diagnostics arrive in the order the parser found them. Sorting by
    // position makes the output stable regardless of recovery order, which
    // is what a client diffing two runs actually needs.
    out.sort_by_key(|d| (d.start, d.end));
    out
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LocatedDiagnostic {
    pub line: u32,
    /// 1-based, counted in characters (UTF-16 code units).
    pub column: u32,
    pub start: u32,
    pub end: u32,
    pub message: String,
    pub severity: Severity,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Severity {
    Error,
    Warning,
    Information,
}

impl Severity {
    pub fn severity_label(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Information => "info",
        }
    }
}

/// Diagnostics that need more than one file, or more than one fact in a file.
///
/// Deliberately conservative. An unresolved `import` is **not** reported:
/// dependencies are not in the workspace, so every third-party import would
/// come back as an error, and a linter that cries wolf gets turned off.
///
/// Two checks survive that rule because both name something the workspace
/// genuinely knows about:
///
/// * a call to a function that a module we have indexed does not declare
/// * a name defined twice in one module under different visibility
pub fn semantic_diagnostics(
    workspace: &Workspace,
    files: &[(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
) -> Vec<(String, LocatedDiagnostic)> {
    // Across the cores, like the view build. This is the path `bestowen-cli
    // check` takes, and it was the last serial pass over the whole corpus.
    let indexes: Vec<crate::semantics::ModuleIndex> =
        per_file(files, |_, _, src, tree| module_index(tree, src));
    let facts = WorkspaceFacts::of(&indexes);
    semantic_diagnostics_for(workspace, files, &indexes, &facts, None)
}

/// Whether the comma at `at` is followed by a `key:` pair.
///
/// `f(path, a: 1, b: 2)` is `f(path, [a: 1, b: 2])` -- two arguments, not
/// four. Elixir gathers a trailing keyword list into one argument, so counting
/// its commas as separators reads every call that passes options one arity too
/// high. On the owner's corpus that was the largest remaining class of false
/// "does not define": `Example.download(path, download_dir: ..., streaming:
/// ...)` against a `download/2`.
///
/// The lexer keeps the colon *in* the identifier -- `download_dir:` is one
/// `Identifier` token, as `do:` is -- so the test is the text, not a separate
/// `Colon` kind.
fn starts_a_pair(tokens: &[rowan::SyntaxToken<crate::syntax::kind::Bestowen>], at: usize) -> bool {
    let next = tokens[at + 1..]
        .iter()
        .find(|t| !t.kind().is_trivia())
        .map(|t| (t.kind(), t.text()));
    matches!(next, Some((SyntaxKind::Identifier, text)) if text.ends_with(':'))
}

/// Whether a module name belongs to the language rather than to the workspace.
///
/// The list is the Elixir standard library's own modules, not a deny-list of
/// anything an application may define: a project that wants `String` to mean its
/// own struct has to accept that every call to the real `String` becomes
/// unanswerable, and the honest answer there is silence rather than a finding
/// that blames the caller.
fn is_language_module(name: &str) -> bool {
    matches!(
        name,
        "Access"
            | "Atom"
            | "Base"
            | "Date"
            | "DateTime"
            | "Dict"
            | "Exception"
            | "File"
            | "Float"
            | "Function"
            | "Integer"
            | "Inspect"
            | "IO"
            | "Kernel"
            | "List"
            | "Macro"
            | "Map"
            | "MapSet"
            | "NaiveDateTime"
            | "Node"
            | "Path"
            | "Port"
            | "Process"
            | "Protocol"
            | "Regex"
            | "Set"
            | "Stream"
            | "String"
            | "Struct"
            | "Time"
            | "Tuple"
            | "URI"
            | "Version"
    )
}

/// The two workspace-wide sets every file's semantic findings are judged
/// against: everything defined anywhere, and the modules a `use` may generate.
///
/// Derived once per workspace state and reused across edits. Rebuilding them
/// allocated a `String` per definition on every keystroke and was the largest
/// remaining cost in an edit.
pub struct WorkspaceFacts {
    pub defines: std::collections::HashSet<(String, String, u32)>,
    pub macro_derived: std::collections::HashSet<String>,
    /// `(module, name)` for every `@type`, `@typep` and `@opaque` declared
    /// anywhere in the workspace.
    ///
    /// A type is referenced by calling it: `Areas.t()`. That is a zero-arity
    /// call with no `def` behind it, and whether it is a type or a genuine
    /// mistake depends on what the module *declares*, not on where the call
    /// sits lexically. GenDAP builds its event types with a `field/2` macro and
    /// writes type references as arguments to it, so there is no `@spec` or
    /// `@type` ancestor above them for the attribute filter to find -- 186
    /// files on `elixir-ls` before this.
    pub types: std::collections::HashSet<(String, String)>,
}

/// What the editor revalidates after an edit, and what it had to recompute.
pub struct Revalidation {
    pub findings: Vec<LocatedDiagnostic>,
    /// False when only the edited file was re-checked, true when the whole
    /// workspace had to be.
    pub whole_workspace: bool,
}

/// Re-check `path` after an edit, reusing `cached` when the workspace it is
/// judged against has not moved.
///
/// The decision lives here rather than in the server so it can be tested
/// without a process. A fingerprint that missed a rename would leave a caller
/// silently reporting a definition that no longer exists, and nothing else
/// would notice.
pub fn revalidate(
    workspace: &Workspace,
    files: &[(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
    indexes: &[crate::semantics::ModuleIndex],
    path: &str,
    cached: Option<(u64, &WorkspaceFacts)>,
) -> Revalidation {
    let fingerprint = semantic_fingerprint(indexes);
    match cached {
        Some((seen, facts)) if seen == fingerprint => {
            let only = vec![path.to_string()];
            Revalidation {
                findings: semantic_diagnostics_for(workspace, files, indexes, facts, Some(&only))
                    .into_iter()
                    .filter(|(p, _)| p == path)
                    .map(|(_, d)| d)
                    .collect(),
                whole_workspace: false,
            }
        }
        _ => {
            let fresh = WorkspaceFacts::of(indexes);
            Revalidation {
                findings: semantic_diagnostics_for(workspace, files, indexes, &fresh, None)
                    .into_iter()
                    .filter(|(p, _)| p == path)
                    .map(|(_, d)| d)
                    .collect(),
                whole_workspace: true,
            }
        }
    }
}

impl WorkspaceFacts {
    pub fn of(indexes: &[crate::semantics::ModuleIndex]) -> Self {
        let mut defines = std::collections::HashSet::new();
        let mut macro_derived = std::collections::HashSet::new();
        let mut types = std::collections::HashSet::new();
        for index in indexes {
            for module in &index.modules {
                for def in &module.defs {
                    defines.insert((module.name.clone(), def.name.clone(), def.arity));
                }
                let owns_use = index.directives.iter().any(|d| {
                    d.kind == crate::semantics::DirectiveKind::Use
                        && nearest_module(index, d.range).as_deref() == Some(module.name.as_str())
                });
                if owns_use {
                    macro_derived.insert(module.name.clone());
                }
            }
            // `@type t :: ...` -- the declared name is what precedes the `::`.
            // Attributes hang off the index rather than off a module, so each is
            // attributed with the same `nearest_module` the `use` check uses.
            for attr in &index.attributes {
                if !matches!(attr.name.as_str(), "type" | "typep" | "opaque") {
                    continue;
                }
                // `@type t :: ...` and `@type t() :: ...` are the same declaration,
                // and the parenthesised form is the one Elixir writes for a
                // zero-arity type -- GenDAP's `typedstruct` emits it for every struct
                // it builds. Without stripping the `()` the head still contains `(`
                // and is thrown away below, and every `Areas.t()` referring to one of
                // them reported again.
                let head = attr
                    .value
                    .split("::")
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches("()")
                    .trim();
                if head.is_empty() || head.contains([' ', '(', '{', '[']) {
                    continue;
                }
                if let Some(module) = nearest_module(index, attr.range) {
                    types.insert((module, head.to_string()));
                }
            }
        }
        WorkspaceFacts {
            defines,
            macro_derived,
            types,
        }
    }
}

/// What every file's semantic findings depend on besides the file itself: the
/// set of definitions anywhere in the workspace, and the set of modules whose
/// contents a `use` may generate.
///
/// Two edits with the same fingerprint cannot change each other's findings, so
/// the editor can revalidate one file instead of the project. It walks the
/// indexes, which are already built, and parses nothing.
///
/// ## What may not change
///
/// `DefaultHasher` is unspecified **across processes**, and that is fine here
/// only because this value is never persisted: it is computed and compared
/// inside one server process (`db.rs` does not store it), where the hasher is
/// deterministic for a fixed input. Persisting it -- a cache file, a
/// cross-process handshake -- would make it meaningless.
///
/// Every container walked below is a `Vec` or a slice, so traversal order is
/// fixed by insertion order and cannot vary the way a `HashMap` walk would. A
/// map in this function would break the comparison silently.
pub fn semantic_fingerprint(indexes: &[crate::semantics::ModuleIndex]) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    // Hashed in traversal order, which is already deterministic for a given
    // file list, and without copying any name. Sorting per file and cloning
    // every name made this the largest cost in an edit -- more than the
    // findings it guards.
    for index in indexes {
        index.modules.len().hash(&mut hasher);
        for module in &index.modules {
            module.name.hash(&mut hasher);
            module.defs.len().hash(&mut hasher);
            for def in &module.defs {
                def.name.hash(&mut hasher);
                def.arity.hash(&mut hasher);
                std::mem::discriminant(&def.kind).hash(&mut hasher);
            }
        }
        // `@type t :: ...` declares a name that findings now depend on: a
        // zero-arity call `M.t()` is silent when `M` declares `t` and reports
        // when it does not. Adding or renaming a type therefore changes another
        // file's findings, and without this the fast path keeps the stale answer
        // -- the same failure the `only:`/`as:` comment below describes.
        index.attributes.len().hash(&mut hasher);
        for attr in &index.attributes {
            attr.name.hash(&mut hasher);
            attr.value.hash(&mut hasher);
        }
        index.directives.len().hash(&mut hasher);
        for directive in &index.directives {
            std::mem::discriminant(&directive.kind).hash(&mut hasher);
            directive.target.hash(&mut hasher);
            // The options carry `only:` and `as:`, which change what the
            // directive *means*: `only: [x]` and `only: [x, y]` declare the same
            // module and the same target and report different files. Without
            // this the promise on this function -- two edits with the same
            // fingerprint cannot change each other's findings -- did not hold, and
            // the fast path went stale on exactly the edits it exists to catch.
            directive.options.hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// `only` restricts the *reporting* to those paths while still computing the
/// workspace-wide sets every file's findings depend on.
///
/// A one-character edit revalidates one file; that is only sound when the
/// sets it is judged against have not moved, which is what
/// [`semantic_fingerprint`] is for.
pub fn semantic_diagnostics_for(
    workspace: &Workspace,
    files: &[(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
    indexes: &[crate::semantics::ModuleIndex],
    facts: &WorkspaceFacts,
    only: Option<&[String]>,
) -> Vec<(String, LocatedDiagnostic)> {
    let mut out: Vec<(String, LocatedDiagnostic)> = Vec::new();

    // Modules whose contents may be macro-generated. `use Ecto.Repo` defines
    // `get/2`, `insert/1`, `transaction/1` and a hundred more with no `def`
    // anywhere in the file; reporting those as undefined was 300 of the 331
    // findings on the corpus and every one was wrong. Macro expansion is the
    // documented accuracy ceiling, and `use` is how it shows up in source.
    //
    // Built workspace-wide because the `use` sits in the file that *declares*
    // the module while the call is in another one.
    for ((path, src, tree), index) in files.iter().zip(indexes.iter()) {
        if only.is_some_and(|paths| !paths.iter().any(|p| p == path)) {
            continue;
        }
        let lines = line_index(src);

        // A name defined twice under different visibility is always a bug:
        // the second is unreachable, or the first is.
        for module in &index.modules {
            for (i, def) in module.defs.iter().enumerate() {
                for other in &module.defs[i + 1..] {
                    if def.name == other.name && def.arity == other.arity {
                        let later = if def.line <= other.line { other } else { def };
                        out.push((
                            path.clone(),
                            LocatedDiagnostic {
                                line: later.line,
                                column: 1,
                                start: u32::from(later.range.start()),
                                end: u32::from(later.range.start()),
                                message: format!(
                                    "`{}` is defined more than once in {} (as `{}` and `{}`); \
                                 one of them is unreachable",
                                    later.signature(),
                                    module.name,
                                    def.kind.kind_name(),
                                    other.kind.kind_name()
                                ),
                                severity: Severity::Error,
                            },
                        ));
                    }
                }
            }
        }

        // A call into a module we have indexed, naming a function it does not
        // declare. Restricted to known modules precisely so this cannot fire
        // on a dependency we have not read.
        let aliases = AliasTable::from_index(index);

        for call in all_call_sites(tree) {
            let Some(qualifier) = call.qualifier.as_deref() else {
                continue;
            };
            let target = aliases.resolve_qualified(qualifier);
            // A type is referenced by calling it: `Areas.t()`. Deciding by
            // declaration rather than by lexical context is what makes this
            // work -- a type reference under a `@spec` or `@type` is not a call
            // site at all, and GenDAP writes type references as arguments to a
            // `field/2` macro, where there is no such ancestor.
            // `Module.module_info/0,1` and `Module.__info__/1` are generated by
            // the compiler on
            // every module in the system, whether or not the source names them.
            // They appear in generated code and in introspection helpers, and
            // reporting them is wrong everywhere rather than in one project.
            if matches!(call.name.as_str(), "module_info" | "__info__") && call.arity <= 1 {
                continue;
            }
            if call.arity == 0 && facts.types.contains(&(target.clone(), call.name.clone())) {
                continue;
            }
            // "Does this workspace define X?" has no meaning when X is part of
            // the language. It acquires one only when a test fixture declares a
            // module with a stdlib name -- `defmodule String do end` is how a
            // project fakes a struct for its own tests -- and the workspace
            // index then holds an empty `String`, so every call to the *real*
            // `String.starts_with?/2` in the project resolves to it and reports
            // undefined. On `elixir-ls` that is 525 files. Elixir warns on
            // redefining the module and carries on; a source-level index cannot
            // tell the shadow from the thing it shadows.
            if is_language_module(&target) {
                continue;
            }
            if !workspace.declares(&target) {
                continue;
            }
            if facts.macro_derived.contains(&target) {
                continue;
            }
            if !facts
                .defines
                .contains(&(target.clone(), call.name.clone(), call.arity))
            {
                let (line, column) = lines.line_col(src, u32::from(call.range.start()) as usize);
                out.push((
                    path.clone(),
                    LocatedDiagnostic {
                        line,
                        column,
                        start: u32::from(call.range.start()),
                        end: u32::from(call.range.end()),
                        message: format!(
                            "{} does not define {}/{} in this workspace. It may be \
                             generated by a macro or come from a module that is not \
                             indexed here.",
                            target, call.name, call.arity
                        ),
                        // Not an error. Elixir assembles much of a module at
                        // compile time -- protocols, `defdelegate`, Ecto repos,
                        // `use` macros -- and no source-level index can see
                        // the result. Saying "error" here would be a claim the
                        // tool cannot support, and a user would be right to
                        // stop believing it. This is the accuracy ceiling
                        // the architecture bar accepts rather than hides.
                        severity: Severity::Information,
                    },
                ));
            }
        }
    }

    // Sorted per file, then by position within it, so a client sees them in
    // reading order rather than in whatever order the walk found them.
    out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.start.cmp(&b.1.start)));
    out
}

/// Which module in `index` a byte range sits inside, innermost first.
fn nearest_module(index: &ModuleIndex, offset: TextRange) -> Option<String> {
    index
        .modules
        .iter()
        .filter(|m| m.range.contains_range(offset))
        .min_by_key(|m| m.range.len())
        .map(|m| m.name.clone())
}

/// Whether any indexed file declares `module`'s `name/arity`.
/// Every call site in a file, whatever the name.
/// Call sites for **diagnostics**, which is a narrower question than
/// `call_sites` answers for navigation.
///
/// It is a second scan rather than a flag on the first, and the two must not be
/// merged by someone assuming they are the same. This one reaches only
/// *qualified* calls: a bare call to a function nothing declares may be an
/// import, a macro-generated definition, or `Kernel`, and reporting it would
/// manufacture exactly the false positives the diagnostics gate exists to keep
/// at zero. It also requires parentheses, so a parenless `x |> f` is invisible
/// here by design. `call_sites` follows none of those rules, because navigation
/// *should* answer for a bare call -- its job is to get the reader to the
/// definition.
///
/// Changing one and not the other is how the CLI and the server came to answer
/// differently; keep the rules here stated rather than inferred.
///
/// The one rule they share is `attribute_tokens`: a token inside a typespec
/// attribute is not a call site for either scan.
fn all_call_sites(tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>) -> Vec<CallSite> {
    let mut out = Vec::new();
    let tokens: Vec<_> = tree
        .descendants_with_tokens()
        .filter_map(|c| c.into_token())
        .filter(|t| !t.kind().is_trivia())
        .collect();
    let in_typespec_attribute = attribute_tokens(tree);

    for (i, token) in tokens.iter().enumerate() {
        if token.kind() != SyntaxKind::Identifier {
            continue;
        }
        if in_typespec_attribute.contains(&u32::from(token.text_range().start())) {
            continue;
        }
        let qualifier = if i >= 2
            && tokens[i - 1].kind() == SyntaxKind::Dot
            && tokens[i - 2].kind() == SyntaxKind::Alias
        {
            Some(tokens[i - 2].text().to_string())
        } else {
            None
        };
        if qualifier.is_none() {
            continue;
        }
        if !tokens
            .get(i + 1)
            .is_some_and(|t| t.kind() == SyntaxKind::LParen)
        {
            continue;
        }
        let Some(mut arity) = arity_at(&tokens, i + 1) else {
            continue;
        };
        // The pipe supplies an argument the parens do not: `x |> Mod.f(a)` is
        // `Mod.f(x, a)`. This scan had no pipe handling at all, so every piped
        // call reported one arity too low and came back as a false "does not
        // define" finding. The rule and the offset both come from the shared
        // helper: these two copies of this scan had already drifted once, and
        // that drift is how the bug reached one and not the other.
        if piped_before(&tokens, i, true) {
            arity += 1;
        }
        out.push(CallSite {
            name: token.text().to_string(),
            arity,
            qualifier,
            range: token.text_range(),
        });
    }
    out
}

/// Whether the call at `i` is the right-hand side of a pipe.
///
/// `x |> f()` is `f(x)`: the pipe supplies the argument the parens do not, so
/// a call with empty parens after one is arity 1, not 0. Piping is idiomatic
/// Elixir, so without this every piped call was invisible to `references` and
/// came back from the diagnostics as a false "does not define".
///
/// `qualified` is the flag the caller already computed for the qualifier, so
/// this is not a second scan: the pipe sits one token back from a bare name
/// and three from a qualified one, because `Mod.f` writes `.`, `Mod`, `|>`
/// ahead of it. A nested module is a single token, so three is right for
/// `A.B.C.f` too.
///
/// Both scans that resolve a call site call this. They are two copies of one
/// scan and had already drifted -- one knew about pipes, the other did not --
/// so the rule lives here once.
fn piped_before(
    tokens: &[rowan::SyntaxToken<crate::syntax::kind::Bestowen>],
    i: usize,
    qualified: bool,
) -> bool {
    tokens
        .get(i.saturating_sub(if qualified { 3 } else { 1 }))
        .is_some_and(|t| t.kind() == SyntaxKind::Pipe)
}

/// The token at `offset`, and the last non-trivia token before it.
///
/// The tree keeps trivia, so the token before `add` in `def add(a, b)` is the
/// whitespace after the keyword. A scan that looks backwards has to drop
/// trivia first, or it never sees the keyword -- and a definition head is
/// exactly where that matters.
///
/// The token at `offset` may itself be trivia: a position on whitespace or on
/// a comment names that trivia, and neither the call path nor the definition
/// path accepts trivia, so such a position resolves to nothing.
///
/// One helper for both the call path and the definition path, so the two
/// cannot drift about which token a position names.
fn token_under(
    tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    offset: u32,
) -> Option<(
    rowan::SyntaxToken<crate::syntax::kind::Bestowen>,
    Option<rowan::SyntaxToken<crate::syntax::kind::Bestowen>>,
)> {
    let mut found: Option<rowan::SyntaxToken<crate::syntax::kind::Bestowen>> = None;
    let mut previous: Option<rowan::SyntaxToken<crate::syntax::kind::Bestowen>> = None;
    for token in tree
        .descendants_with_tokens()
        .filter_map(|c| c.into_token())
    {
        // The last token that *starts* at or before the offset. An
        // end-inclusive `find` would match the preceding token's end boundary
        // first -- at the `Helper.run` call the `.` ends exactly where `run`
        // starts, and taking it made every dot-call unresolvable.
        if u32::from(token.text_range().start()) > offset {
            break;
        }
        if let Some(earlier) = found.replace(token) {
            if !earlier.kind().is_trivia() {
                previous = Some(earlier);
            }
        }
    }
    Some((found?, previous))
}

/// The call site whose name token covers `offset`, if there is one.
///
/// The entry point an editor needs: it has a position and wants to know what
/// the token under it names.
pub fn site_under(
    tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    offset: u32,
) -> Option<CallSite> {
    let (token, _) = token_under(tree, offset)?;
    if token.kind() != SyntaxKind::Identifier {
        return None;
    }
    // Reuse the flat scan `call_sites` already does, then keep the one that
    // covers this offset, so the two paths cannot disagree about what a call
    // site is.
    call_sites(tree, Some(token.text()), None)
        .into_iter()
        .find(|s| u32::from(s.range.start()) == u32::from(token.text_range().start()))
}

/// The `(module, name, arity)` a definition head declares at `offset`.
///
/// `site_under` reads the cursor as a *call*, which is right for a call and
/// wrong for the request an editor sends most often: "where is this function
/// used" starts by clicking the function's **name**, not a call to it.
///
/// The name is the identifier written right after a definition keyword, and
/// the arity is the one **as written**: a `\\` default makes the function
/// exist at every arity from the required count up, and the written one is
/// the largest. `defdelegate` answers with the delegating module's own
/// function, which is how the index records it -- the delegate target is a
/// different function in a different module.
fn definition_head_under(
    pre: &FileIndexes,
    tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    offset: u32,
) -> Option<(String, String, u32)> {
    // Pin it to the *name*, not the body: an identifier written right after a
    // definition keyword is a declaration, and the module below says who
    // declares it.
    let (name_token, previous) = token_under(tree, offset)?;
    if name_token.kind() != SyntaxKind::Identifier {
        return None;
    }
    let keyword = previous?;
    if !is_definition_keyword(keyword.text()) {
        return None;
    }
    // The clause that spells it out: the one the name token sits in. A `Def`
    // wraps a loop of clauses, so the first clause of the definition is not
    // necessarily the one under the cursor.
    let clause = name_token
        .parent_ancestors()
        .find(|n| n.kind() == SyntaxKind::FunctionClause)?;
    // The arity as written, read from the clause under the cursor. The index
    // reads the same clause, so the answer names a function the index knows,
    // and each clause answers with its own arity.
    let (_, written) = crate::semantics::arity_range(&clause);
    let index = pre.index_for(tree)?;
    // The module that declares it: the innermost one holding the name.
    let module = crate::semantics::nearest_module_of(name_token.text_range(), index)?;
    Some((module, name_token.text().to_string(), written))
}

/// The `(module, name, arity)` a position resolves to.
///
/// A call site under the cursor is the call site, as it always was. When the
/// cursor is on a definition's own **name**, the answer is that definition:
/// "where is this used" begins by clicking the function, and this path used
/// to return nothing there. `expert` answered 33 of 33 such requests and this
/// engine answered 0.
///
/// The definition head is a fallback, never a replacement: a definition's
/// range also covers its body, so a call inside a body stays a call.
pub fn reference_target(
    files: &[(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
    pre: &FileIndexes,
    tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    offset: u32,
) -> Option<(String, String, u32)> {
    if let Some(site) = site_under(tree, offset) {
        if let Some(target) = definition_target_in(files, pre, tree, &site) {
            return Some(target);
        }
    }
    definition_head_under(pre, tree, offset)
}

/// The references at one position, the way the server answers them.
///
/// Position to call site, call site to target, target to result set: the one
/// chain `bestowen --stdio` runs. The server and the differential harness
/// answer through this, so the parity figure is measured on the path a
/// client runs rather than on a scan the product does not ship.
///
/// `line` and `column` are 1-based, the convention the protocol adapter
/// hands over.
pub fn references_at(
    files: &[(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
    index: &ReferenceIndex,
    pre: &FileIndexes,
    path: &str,
    line: u32,
    column: u32,
) -> Option<Vec<Reference>> {
    // The file, by its place in the set rather than by a scan of the list.
    let at = pre.position_of(path)?;
    let (_, src, tree) = files.get(at)?;
    // The line index is the file's, built once with it.
    let lines = pre.lines.get(at)?;
    let offset = lines.offset_of(src, line, column);
    let (module, name, arity) = reference_target(files, pre, tree, offset)?;
    Some(index.references(&module, &name, arity))
}

/// What a call site resolves to: the module, name and arity it names.
pub fn definition_target(
    files: &[(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
    from: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    site: &CallSite,
) -> Option<(String, String, u32)> {
    let pre = FileIndexes::build(files);
    Resolver::with_indexes(files, &pre).target(from, site)
}

/// `definition_target` over indexes the caller already holds.
fn definition_target_in(
    files: &[(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
    pre: &FileIndexes,
    from: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    site: &CallSite,
) -> Option<(String, String, u32)> {
    Resolver::with_indexes(files, pre).target(from, site)
}

/// Module indexes built once and reused across many lookups.
///
/// `definition_target` used to rebuild every file's `ModuleIndex` for every
/// candidate module of every call site, and `src_of` was an O(files)
/// tree-equality scan on top. Over 2680 files each probe cost thousands of
/// index builds, so a corpus probe set did not finish in 25 minutes. The
/// editor pays this once per request, which is why the 100 µs warm path never
/// showed it.
pub struct Resolver<'a> {
    files: &'a [(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
    pre: &'a FileIndexes,
}

/// One index per file, in file order, plus tree-to-position.
///
/// Split out of `Resolver` because building it was the whole cost: every
/// `definition_target` call rebuilt every file's index, so one editor request
/// paid a full workspace parse-and-index to resolve a single position.
pub struct FileIndexes {
    indexes: Vec<crate::semantics::ModuleIndex>,
    /// The import graph of each file, built once with its index.
    ///
    /// The graph is a property of the file. It used to be rebuilt for every
    /// call site that had to search it, and every rebuild allocates an edge
    /// per directive -- so the cost of resolving a file grew with the number
    /// of call sites in it rather than with the number of files.
    imports: Vec<crate::semantics::ImportGraph>,
    /// The line index of each file, built once with it.
    ///
    /// A line index is a pass over the whole file. It used to be built for
    /// every reference hit and every location reported, so the cost of an
    /// answer grew with the size of the answer.
    lines: Vec<LineIndex>,
    by_tree: std::collections::HashMap<usize, usize>,
    /// Where each file is, by path.
    by_path: std::collections::HashMap<String, usize>,
    /// Every `(module, name, arity)` and the files that declare it.
    ///
    /// A module's entry is the union of what every file that declares it
    /// defines, so the entry is the set of files. Keeping the files also
    /// answers "which file declares this", which a goto needs: it used to
    /// scan every file's index in turn, once per candidate module.
    ///
    /// Resolving a position used to answer "does M define name/arity" by
    /// walking every file's index, once per candidate module. That is the same
    /// shape `semantic_diagnostics` had, and it cost `definition` and `hover`
    /// 17-20 ms against 0.7 ms for `references` on the same corpus.
    defines: std::collections::HashMap<
        String,
        std::collections::HashMap<String, std::collections::HashMap<u32, FileSet>>,
    >,
}

/// The files that declare one `(module, name, arity)`.
///
/// A set rather than a count, because the first file in it is the one a goto
/// answers with: the order the files are held in is the order a scan found
/// them in, so the answer does not change.
type FileSet = std::collections::BTreeSet<usize>;

/// Every `(module, name, arity)` one file declares.
pub fn definitions_of(index: &crate::semantics::ModuleIndex) -> Vec<(String, String, u32)> {
    let mut out = Vec::new();
    for module in &index.modules {
        for def in &module.defs {
            out.push((module.name.clone(), def.name.clone(), def.arity));
        }
    }
    out
}

impl FileIndexes {
    /// Replace one file's index, leaving the rest alone.
    ///
    /// A one-character edit re-derives the file that changed, not the project.
    /// Rebuilding the whole set on every keystroke is what made a warm edit on
    /// `phoenix` cost 246 ms against a 50 ms bar.
    ///
    /// A module's entry is the union of what every file that declares it
    /// defines, and two files can declare the same module. So the modules
    /// this file touches are rebuilt from all of them. Rebuilding them from
    /// this file alone dropped what the other files declared, and a bare call
    /// to one of those definitions stopped resolving after an edit to an
    /// unrelated file.
    pub fn replace(
        &mut self,
        at: usize,
        index: crate::semantics::ModuleIndex,
        tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        src: &str,
    ) {
        // The file's old definitions leave the entry and its new ones join it.
        // A module's entry is the union of what every file that declares it
        // defines, so withdrawing this file's contribution is what keeps the
        // union true -- and withdrawing it one name at a time is safe here
        // because the entry holds the files, not a count.
        if let Some(old) = self.indexes.get(at) {
            let old = definitions_of(old);
            for key in old {
                self.withdraw(at, &key);
            }
        }
        for key in definitions_of(&index) {
            self.declare(at, &key);
        }
        if at >= self.indexes.len() {
            self.indexes
                .resize(at + 1, crate::semantics::ModuleIndex::default());
            self.imports
                .resize(at + 1, crate::semantics::ImportGraph::default());
            self.lines.resize(at + 1, line_index(""));
        }
        self.imports[at] = import_graph(&index);
        self.lines[at] = line_index(src);
        self.indexes[at] = index;
        // The tree node moved, so the old pointer must stop resolving to it.
        let stale: Vec<usize> = self
            .by_tree
            .iter()
            .filter(|(_, &i)| i == at)
            .map(|(k, _)| *k)
            .collect();
        for key in stale {
            self.by_tree.remove(&key);
        }
        self.by_tree.insert(tree_key(tree), at);
    }

    /// One file joins a definition's entry.
    fn declare(&mut self, at: usize, key: &(String, String, u32)) {
        self.defines
            .entry(key.0.clone())
            .or_default()
            .entry(key.1.clone())
            .or_default()
            .entry(key.2)
            .or_default()
            .insert(at);
    }

    /// One file leaves a definition's entry, and an entry nobody holds goes.
    fn withdraw(&mut self, at: usize, key: &(String, String, u32)) {
        let mut module_empty = false;
        if let Some(names) = self.defines.get_mut(&key.0) {
            let mut name_empty = false;
            if let Some(arities) = names.get_mut(&key.1) {
                let empty = match arities.get_mut(&key.2) {
                    Some(files) => {
                        files.remove(&at);
                        files.is_empty()
                    }
                    None => false,
                };
                if empty {
                    arities.remove(&key.2);
                }
                name_empty = arities.is_empty();
            }
            if name_empty {
                names.remove(&key.1);
            }
            module_empty = names.is_empty();
        }
        if module_empty {
            self.defines.remove(&key.0);
        }
    }

    /// The whole set, for callers that already hold it.
    pub fn all_indexes(&self) -> &Self {
        self
    }

    /// The per-file indexes, for callers that already hold this set.
    pub fn all(&self) -> &[crate::semantics::ModuleIndex] {
        &self.indexes
    }

    /// The index built for `tree`, if that tree has one.
    ///
    /// `all()` spans every file, so a byte offset means nothing without the
    /// file it came from -- two files routinely put a `def` at the same
    /// offset. `by_tree` is what ties an offset back to its own file.
    pub fn index_for(
        &self,
        tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    ) -> Option<&crate::semantics::ModuleIndex> {
        let at = *self.by_tree.get(&tree_key(tree))?;
        self.indexes.get(at)
    }

    /// Where a file sits, by path.
    pub fn position_of(&self, path: &str) -> Option<usize> {
        self.by_path.get(path).copied()
    }

    /// The line index of a file, built once with it.
    pub fn lines_of(&self, path: &str) -> Option<&LineIndex> {
        let at = self.position_of(path)?;
        self.lines.get(at)
    }

    /// The import graph of a file, built once with it.
    pub fn imports_for(&self, path: &str) -> Option<&crate::semantics::ImportGraph> {
        let at = self.position_of(path)?;
        self.imports.get(at)
    }

    /// Whether `module` defines `name/arity` anywhere in the workspace.
    pub fn defines(&self, module: &str, name: &str, arity: u32) -> bool {
        self.defines
            .get(module)
            .and_then(|names| names.get(name))
            .is_some_and(|arities| arities.contains_key(&arity))
    }

    /// The file that declares `module`'s `name/arity`, the first one that does.
    ///
    /// A goto used to scan every file's index in turn, once per candidate
    /// module, so its cost grew with the size of the project. The entry holds
    /// the files, and the first of them is the one a scan found.
    pub fn file_of(&self, module: &str, name: &str, arity: u32) -> Option<usize> {
        self.defines
            .get(module)
            .and_then(|names| names.get(name))
            .and_then(|arities| arities.get(&arity))
            .and_then(|files| files.iter().next())
            .copied()
    }

    pub fn build(
        files: &[(
            String,
            String,
            rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        )],
    ) -> Self {
        // `module_index` is per-file and independent, so it goes across the
        // cores. The import graph and the line index are properties of the
        // same file, so they are built there too -- once each, per file.
        let parts: Vec<(
            crate::semantics::ModuleIndex,
            crate::semantics::ImportGraph,
            LineIndex,
        )> = per_file(files, |_, _, src, tree| {
            let index = module_index(tree, src);
            let imports = import_graph(&index);
            (index, imports, line_index(src))
        });
        let mut indexes = Vec::with_capacity(parts.len());
        let mut imports = Vec::with_capacity(parts.len());
        let mut lines = Vec::with_capacity(parts.len());
        for (index, graph, line) in parts {
            indexes.push(index);
            imports.push(graph);
            lines.push(line);
        }
        Self::from_parts(indexes, imports, lines, files)
    }

    /// The same set, over file facts whose module indexes are already built.
    ///
    /// The server needs the index twice: once for this set and once for the
    /// workspace, which is built from the file facts. Computing it twice per
    /// file was one of the four costs this removes.
    pub fn from_facts(
        facts: &[(String, crate::semantics::FileFacts)],
        files: &[(
            String,
            String,
            rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        )],
    ) -> Self {
        let indexes: Vec<crate::semantics::ModuleIndex> = per_file(files, |i, _, _, _| {
            facts[i].1.index.clone().unwrap_or_default()
        });
        let imports: Vec<crate::semantics::ImportGraph> =
            facts.iter().map(|(_, f)| f.imports.clone()).collect();
        let lines = per_file(files, |_, _, src, _| line_index(src));
        Self::from_parts(indexes, imports, lines, files)
    }

    /// The one place the set is put together.
    ///
    /// `by_tree` and `by_path` are filled serially: `by_tree` is keyed by node
    /// address, which needs the tree this function is holding.
    fn from_parts(
        indexes: Vec<crate::semantics::ModuleIndex>,
        imports: Vec<crate::semantics::ImportGraph>,
        lines: Vec<LineIndex>,
        files: &[(
            String,
            String,
            rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        )],
    ) -> Self {
        let mut by_tree = std::collections::HashMap::with_capacity(files.len());
        let mut by_path = std::collections::HashMap::with_capacity(files.len());
        for (i, (path, _, tree)) in files.iter().enumerate() {
            by_tree.insert(tree_key(tree), i);
            by_path.insert(path.clone(), i);
        }
        let mut file = FileIndexes {
            indexes,
            imports,
            lines,
            by_tree,
            by_path,
            defines: std::collections::HashMap::new(),
        };
        let keys: Vec<(usize, (String, String, u32))> = file
            .indexes
            .iter()
            .enumerate()
            .flat_map(|(at, index)| definitions_of(index).into_iter().map(move |key| (at, key)))
            .collect();
        for (at, key) in keys {
            file.declare(at, &key);
        }
        file
    }
}

impl<'a> Resolver<'a> {
    /// Reuse indexes already built for this workspace.
    pub fn with_indexes(
        files: &'a [(
            String,
            String,
            rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        )],
        pre: &'a FileIndexes,
    ) -> Self {
        Resolver { files, pre }
    }

    /// Resolves a call to its definition, addressed by the file it was written
    /// in, which is how the LSP server asks.
    ///
    /// This used to rebuild every file's `ModuleIndex` inside the candidate
    /// loop, so a single goto-definition request cost one index build per file
    /// per candidate module. The 100 µs warm-path figure never showed it
    /// because it is measured on a two-module fixture; on a real workspace
    /// the same request was quadratic in the size of the project.
    /// What kind of definition a name resolves to, so a caller can tell a
    /// function from a macro.
    ///
    /// The differential picker needs this: a macro call site produces no
    /// runtime reference, so `expert` answers `[]` for one. Probing those
    /// measures macro expansion, which the testing bar excludes from the
    /// headline on purpose.
    pub fn def_kind(
        &self,
        module: &str,
        name: &str,
        arity: u32,
    ) -> Option<crate::semantics::DefKind> {
        self.pre
            .indexes
            .iter()
            .find_map(|i| i.find(module, name, arity))
            .map(|d| d.kind)
    }

    /// The caller's own index, already built.
    ///
    /// Rebuilding it here is what cost `definition` and `hover` 13 ms against
    /// `references`' 0.7 ms on the same corpus: the scan short-circuits on the
    /// first match, so re-deriving the caller's module index was the whole
    /// difference.
    fn caller_index(&self, from_file: &str) -> Option<&crate::semantics::ModuleIndex> {
        let at = self.pre.position_of(from_file)?;
        self.pre.indexes.get(at)
    }

    pub fn goto(&self, call: &CallSite, from_file: &str) -> Option<Definition> {
        let caller = self.caller_index(from_file)?;
        let imports = self.pre.imports_for(from_file);
        for module in candidate_modules(caller, call, imports) {
            // The file that declares it, from the entry that holds the files.
            // This used to scan every file's index in turn, so the cost of a
            // goto grew with the size of the project.
            let Some(at) = self.pre.file_of(&module, &call.name, call.arity) else {
                continue;
            };
            let Some(index) = self.pre.indexes.get(at) else {
                continue;
            };
            let Some(def) = index.find(&module, &call.name, call.arity) else {
                continue;
            };
            let (path, src, _) = &self.files[at];
            let lines = self.pre.lines.get(at).expect("a file has a line index");
            return Some(Definition {
                module,
                location: Location::new(path, src, lines, def.range),
            });
        }
        None
    }

    pub fn target(
        &self,
        from: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        site: &CallSite,
    ) -> Option<(String, String, u32)> {
        let &i = self.pre.by_tree.get(&tree_key(from))?;
        let caller = self.pre.indexes.get(i)?;
        let imports = self.pre.imports.get(i);
        // **Open question, deliberately not decided here.** A qualified call from
        // outside the module is resolved even when the target is a `defp`, so
        // `Helper.secret(1)` written from `Caller` -- which does not compile --
        // navigates to `Helper.secret/1`. That source is invalid precisely
        // because the function is private, so landing on it is the answer a
        // reader debugging it wants, and most language servers do the same.
        //
        // A visibility gate was tried and reverted: it made that call return no
        // target at all, on a judgement call with no oracle behind it. `expert`
        // is the tool this project is measured against and it is not on this
        // machine, so there is nothing here to settle it against. It needs the
        // oracle, or a decision from the owner -- not a guess made while fixing
        // something else.
        for module in candidate_modules(caller, site, imports) {
            if self.pre.defines(&module, &site.name, site.arity) {
                return Some((module, site.name.clone(), site.arity));
            }
        }
        None
    }
}

/// A tree's identity, stable across every handle to it.
///
/// `green()` is the immutable root shared by every `SyntaxNode` built from one
/// tree, so its address identifies the file. Keying on anything derived from
/// the node's own range would collide across files and, for a subtree, differ
/// between the handle held in `files` and the one passed in by the caller.
fn tree_key(tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>) -> usize {
    std::ptr::from_ref(tree.green()) as usize
}

// ---------------------------------------------------------------------------
// goto-definition
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Definition {
    pub module: String,
    pub location: Location,
}

/// Resolve a call site to the definition it names.
///
/// Cross-file by way of the `ImportGraph` and the `AliasTable`. Those two
/// stores exist for exactly this question, and skipping them would mean
/// scanning every module in the workspace for a name that happens to match.
pub fn goto_definition(
    files: &[(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
    call: &CallSite,
    from_file: &str,
) -> Option<Definition> {
    let pre = FileIndexes::build(files);
    goto_definition_in(files, &pre, call, from_file)
}

/// `goto_definition` over indexes the caller already holds.
///
/// Building them per request cost 15-16 ms of the ~16 ms this took, against
/// 0.65 ms for `references` -- which resolves the same position through the same
/// `Resolver::target` and only differs in taking the cached set. The server
/// keeps one set per workspace; this is how both features reach it.
pub fn goto_definition_in(
    files: &[(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
    pre: &FileIndexes,
    call: &CallSite,
    from_file: &str,
) -> Option<Definition> {
    Resolver::with_indexes(files, pre).goto(call, from_file)
}

fn qualifier_module(
    qualifier: &str,
    call: &CallSite,
    caller: &crate::semantics::ModuleIndex,
) -> String {
    if qualifier == "__MODULE__" {
        if let Some(here) = crate::semantics::nearest_module_of(call.range, caller) {
            return here;
        }
    }
    AliasTable::from_index(caller).resolve_qualified(qualifier)
}

/// The modules a call site could mean, most likely first.
///
/// A qualified call names exactly one module. A bare call inside a module
/// means that module first, and only then a module that module imported --
/// which is the case `ImportGraph` exists to answer, and the one a plain
/// workspace scan gets wrong by matching an unrelated same-named function.
///
/// `imports` is the file's import graph, built once with the file. It used to
/// be built here, for every call site the resolver looked at.
pub fn candidate_modules(
    caller: &crate::semantics::ModuleIndex,
    call: &CallSite,
    imports: Option<&crate::semantics::ImportGraph>,
) -> Vec<String> {
    if let Some(qualifier) = call.qualifier.as_deref() {
        return vec![qualifier_module(qualifier, call, caller)];
    }

    let mut out: Vec<String> = Vec::new();
    // Only the module the call was *written in*, and only that module's imports.
    // Every module the file declared used to be offered, and the import graph was
    // read for `modules.first()`. In a file with several modules the first one's
    // imports then answered a call in another -- on the corpus, `M3.TcpSeed`
    // calling `M3.UtpSeed`'s private `accept_loop/2`, which Elixir forbids.
    if let Some(here) = crate::semantics::nearest_module_of(call.range, caller) {
        out.push(here.clone());
        for edge in imports.map(|g| g.imports_of(&here)).unwrap_or_default() {
            if edge.is_binding()
                && edge.allows(&call.name, call.arity)
                && !out.contains(&edge.target)
            {
                out.push(edge.target.clone());
            }
        }
    }
    out
}

/// Group references by the file they were found in.
pub fn references_by_file(references: &[Reference]) -> BTreeMap<String, Vec<&Reference>> {
    let mut out: BTreeMap<String, Vec<&Reference>> = BTreeMap::new();
    for reference in references {
        out.entry(reference.location.file.clone())
            .or_default()
            .push(reference);
    }
    out
}

#[cfg(test)]
mod tests {
    /// Every worker must get the *file's own* index, and the threaded path must
    /// actually run.
    ///
    /// `rowan::SyntaxNode` cannot cross a thread, so `per_file` rebuilds each
    /// tree from its green node inside a worker. Two things can then go wrong
    /// without any small fixture noticing: the rebuild can be lossy, or a
    /// worker can be handed its position *within its chunk* rather than the
    /// file's position in the workspace, and look every file up in the wrong
    /// `ModuleIndex`.
    ///
    /// The second is invisible to an answer that is the same everywhere -- a
    /// module count is 1 for every file here -- so the answer names the file it
    /// resolved to. And `per_file` runs inline on a one-core machine, which
    /// would let this pass having exercised no threads at all, so the core
    /// count is given and the threads that ran are counted.
    #[test]
    fn per_file_gives_every_file_its_own_index() {
        let sources: Vec<String> = (0..24)
            .map(|i| {
                format!(
                    "defmodule M{i} do\n                       def f([a | _rest]), do: a\n                       def g(%{{k: k}}), do: k\n                       def h(a, b \\ 1), do: {{a, b}}\n                       def i, do: f([1]) + g(%{{k: 2}})\n                       def j(x), do: j(x) |> then(fn y -> y end)\n\
                     end\n"
                )
            })
            .collect();
        let files: Vec<_> = sources
            .iter()
            .enumerate()
            .map(|(i, src)| {
                (
                    format!("/p/m{i}.ex"),
                    src.clone(),
                    crate::syntax::parse_str(src).syntax,
                )
            })
            .collect();

        // Answer from the *index* the caller passes in, not from the tree in
        // hand. A worker handed its position within its own chunk, rather than
        // the file's position in the workspace, would look every file up in the
        // wrong `ModuleIndex` -- and an answer that is the same everywhere,
        // such as a module count, would not notice.
        let indexes: Vec<_> = files
            .iter()
            .map(|(_, src, tree)| module_index(tree, src))
            .collect();
        // `per_file_with_cores`, not `per_file`: on a machine reporting one core
        // `per_file` runs everything inline, and this test would pass having
        // exercised no threads at all. The count is given, so the threaded path
        // is the only one that can run.
        //
        // The thread each file ran on comes back in the answer rather than
        // through a shared counter: the closure is `Fn`, not `FnMut`, so it
        // cannot append, and a lock over one test would mean a dependency.
        let seen: Vec<_> = per_file_with_cores(&files, 4, |i, _, src, tree| {
            (
                indexes[i].modules.first().map(|m| m.name.clone()),
                module_index(tree, src)
                    .modules
                    .first()
                    .map(|m| m.name.clone()),
                std::thread::current().id(),
            )
        });
        let workers: std::collections::HashSet<_> = seen.iter().map(|(_, _, id)| *id).collect();
        assert!(
            workers.len() > 1,
            "every file ran on one thread; the threaded path was not exercised"
        );

        for (i, (from_index, from_tree, _thread)) in seen.iter().enumerate() {
            assert_eq!(
                from_index, from_tree,
                "file {i} was handed another file's index"
            );
            assert_eq!(
                from_index.as_deref(),
                Some(format!("M{i}").as_str()),
                "file {i} resolved to {from_index:?}"
            );
        }
    }

    use super::*;
    use crate::semantics::Workspace;
    use crate::syntax::parse_str;

    fn tree_of(src: &str) -> rowan::SyntaxNode<crate::syntax::kind::Bestowen> {
        parse_str(src).syntax
    }

    #[test]
    fn document_symbols_nest_definitions_under_their_module() {
        let src =
            "defmodule MyApp.Worker do\n  def start(a), do: :ok\n  defp stop(b), do: :ok\nend\n";
        let symbols = document_symbols(&tree_of(src), src);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "MyApp.Worker");
        assert_eq!(symbols[0].kind, SymbolKind::Module);
        assert_eq!(symbols[0].children.len(), 2);
        assert_eq!(symbols[0].children[0].name, "start");
        assert_eq!(symbols[0].children[1].name, "stop");
    }

    #[test]
    fn struct_fields_appear_as_symbols() {
        let src = "defmodule A do\n  defstruct [:name, :age]\nend\n";
        let symbols = document_symbols(&tree_of(src), src);
        let fields: Vec<&str> = symbols[0]
            .children
            .iter()
            .filter(|c| c.kind == SymbolKind::Struct)
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(fields, ["name", "age"]);
    }

    /// An edit that changes definitions must reach the file that calls them.
    ///
    /// This is the whole risk of the fast path. Reusing a cached pass is only
    /// legal when the workspace has not moved; when it has, the caller must
    /// start reporting a definition that no longer exists. A fingerprint that
    /// missed a rename would leave it silently, permanently wrong.
    #[test]
    fn a_renamed_definition_reaches_the_caller_that_uses_it() {
        let helper_before = "defmodule Helper do\n  def run(x), do: x\nend\n";
        let caller = "defmodule Caller do\n  alias Helper\n  def go(v), do: Helper.run(v)\nend\n";

        let build = |helper: &str| {
            let files: Vec<(String, String, _)> = vec![
                (
                    "/p/helper.ex".to_string(),
                    helper.to_string(),
                    parse_str(helper).syntax,
                ),
                (
                    "/p/caller.ex".to_string(),
                    caller.to_string(),
                    parse_str(caller).syntax,
                ),
            ];
            let indexes: Vec<crate::semantics::ModuleIndex> = files
                .iter()
                .map(|(_, src, tree)| crate::semantics::module_index(tree, src))
                .collect();
            let facts = WorkspaceFacts::of(&indexes);
            let fingerprint = semantic_fingerprint(&indexes);
            let per_file: Vec<_> = files
                .iter()
                .map(|(p, src, t)| (p.clone(), crate::semantics::file_facts(t, src)))
                .collect();
            let ws = crate::semantics::Workspace::from_files(&per_file);
            (files, indexes, facts, fingerprint, ws)
        };

        let (files, indexes, facts, fingerprint, ws) = build(helper_before);

        let cold = revalidate(&ws, &files, &indexes, "/p/caller.ex", None);
        assert!(
            cold.whole_workspace,
            "with nothing cached the whole pass must run"
        );
        assert!(
            cold.findings.is_empty(),
            "the caller resolves before the rename: {:?}",
            cold.findings
        );

        // The rename moves the fingerprint, so the fast path must be refused
        // and the caller must start reporting `run/1`.
        let helper_after = "defmodule Helper do\n  def renamed(x), do: x\nend\n";
        let (files2, indexes2, _, _, ws2) = build(helper_after);
        let stale = revalidate(
            &ws2,
            &files2,
            &indexes2,
            "/p/caller.ex",
            Some((fingerprint, &facts)),
        );
        assert!(
            stale.whole_workspace,
            "a rename must refuse the cached pass"
        );
        assert!(
            stale.findings.iter().any(|d| d.message.contains("run/1")),
            "the caller must report the renamed definition: {:?}",
            stale.findings
        );

        // A body-only edit keeps the fingerprint, so the fast path is legal --
        // and must still agree with the whole pass.
        let helper_touched = "defmodule Helper do\n  def run(x), do: x * 2\nend\n";
        let (files3, indexes3, _, fingerprint3, ws3) = build(helper_touched);
        assert_eq!(
            fingerprint, fingerprint3,
            "a body edit must not move the fingerprint"
        );
        let fast = revalidate(
            &ws3,
            &files3,
            &indexes3,
            "/p/caller.ex",
            Some((fingerprint, &facts)),
        );
        assert!(!fast.whole_workspace, "a body edit may reuse the cache");
        assert!(
            fast.findings.is_empty(),
            "the caller still resolves after a body edit: {:?}",
            fast.findings
        );
    }

    /// The fingerprint must move exactly when another file's findings could.
    ///
    /// It is what lets the editor revalidate one file instead of the project,
    /// and the failure it hides is not slow -- it is *stale diagnostics*, which
    /// nothing else would report. So it is tested in both directions: a body
    /// edit must not move it, and anything that changes what the workspace
    /// defines must.
    /// A directive's options change what it *means*, so the fingerprint has to
    /// see them.
    ///
    /// The docstring on `semantic_fingerprint` promises that two edits with the
    /// same fingerprint "cannot change each other's findings". `import Foo.Bar,
    /// only: [x]` and `only: [x, y]` name the same module, the same kind and the
    /// same target, and they import different things -- so with the options left
    /// out of the hash the fast path went stale on exactly the edits it exists to
    /// catch, keeping findings for a name the edit had just excluded.
    #[test]
    fn a_directive_option_change_moves_the_fingerprint() {
        let at = |src: &str| {
            let tree = parse_str(src).syntax;
            semantic_fingerprint(&[crate::semantics::module_index(&tree, src)])
        };

        let only_x = "defmodule A do\n  import Foo.Bar, only: [x]\n  def f, do: :ok\nend\n";
        let only_xy = "defmodule A do\n  import Foo.Bar, only: [x, y]\n  def f, do: :ok\nend\n";
        assert_ne!(
            at(only_x),
            at(only_xy),
            "`only: [x]` and `only: [x, y]` import different names"
        );

        let no_only = "defmodule A do\n  import Foo.Bar\n  def f, do: :ok\nend\n";
        assert_ne!(
            at(no_only),
            at(only_x),
            "a bare import and a restricted one differ"
        );

        // Same shape on the alias side: the short name is in the options, not the
        // target, so an `as:` rename left the fingerprint still.
        let alias_x = "defmodule A do\n  alias Foo.Bar, as: X\n  def f, do: :ok\nend\n";
        let alias_y = "defmodule A do\n  alias Foo.Bar, as: Y\n  def f, do: :ok\nend\n";
        assert_ne!(
            at(alias_x),
            at(alias_y),
            "an alias rename changes what the short name resolves to"
        );
    }

    #[test]
    fn the_fingerprint_moves_only_when_the_workspace_moves() {
        let base = "defmodule A do\n  def f(x), do: x\n  def g(x), do: x\nend\n";
        let at = |src: &str| {
            let tree = parse_str(src).syntax;
            semantic_fingerprint(&[crate::semantics::module_index(&tree, src)])
        };

        // A body edit changes no definition, so another file's findings
        // cannot have moved.
        for (what, body) in [
            (
                "an expression in a body",
                "defmodule A do\n  def f(x), do: x * 2\n  def g(x), do: x\nend\n",
            ),
            (
                "a `do` block written out longhand",
                "defmodule A do\n  def f(x) do\n    x * 2\n  end\n  def g(x), do: x\nend\n",
            ),
            (
                "a comment",
                "defmodule A do\n  # a note\n  def f(x), do: x\n  def g(x), do: x\nend\n",
            ),
        ] {
            assert_eq!(at(base), at(body), "{what} must not move the fingerprint");
        }

        // Each of these changes what the workspace defines, or what it may
        // generate, and each must move it.
        for (what, src) in [
            (
                "a new definition",
                "defmodule A do\n  def f(x), do: x\n  def g(x), do: x\n  def h, do: 0\nend\n",
            ),
            (
                "a changed arity",
                "defmodule A do\n  def f(x, y), do: x\n  def g(x), do: x\nend\n",
            ),
            (
                "a renamed definition",
                "defmodule A do\n  def renamed(x), do: x\n  def g(x), do: x\nend\n",
            ),
            (
                "a definition added inside a block body",
                "defmodule A do\n  def f(x) do\n    y = helper(x)\n    y\n  end\n  def g(x), do: x\n  defp helper(y), do: y\nend\n",
            ),
        ] {
            assert_ne!(at(base), at(src), "{what} must move the fingerprint");
        }

        // `use` decides what a module may contain without a `def`, so it is
        // the one directive that can create findings in another file.
        let uses = "defmodule A do\n  use Repo\n  def f(x), do: x\n  def g(x), do: x\nend\n";
        assert_ne!(
            at(base),
            at(uses),
            "adding a `use` must move the fingerprint"
        );
    }

    /// A file asked for alone must get exactly what the full pass would say.
    ///
    /// The editor revalidates one file per keystroke instead of the project,
    /// and that is only sound if restricting the report to one path changes
    /// nothing about it. Compared per file, not in total: the totals would
    /// agree while every individual file disagreed.
    #[test]
    fn a_restricted_pass_agrees_with_the_whole_workspace() {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/differential/fixture");
        let mut files = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|e| e == "ex" || e == "exs") {
                    let src = std::fs::read_to_string(&p).unwrap();
                    files.push((
                        p.to_string_lossy().to_string(),
                        src.clone(),
                        parse_str(&src).syntax,
                    ));
                }
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        let indexes: Vec<crate::semantics::ModuleIndex> = files
            .iter()
            .map(|(_, src, tree)| crate::semantics::module_index(tree, src))
            .collect();
        let facts = WorkspaceFacts::of(&indexes);
        let per_file: Vec<_> = files
            .iter()
            .map(|(p, s, t)| (p.clone(), crate::semantics::file_facts(t, s)))
            .collect();
        let ws = crate::semantics::Workspace::from_files(&per_file);

        let whole = semantic_diagnostics_for(&ws, &files, &indexes, &facts, None);
        for (path, _, _) in &files {
            let only = vec![path.clone()];
            let one = semantic_diagnostics_for(&ws, &files, &indexes, &facts, Some(&only));
            let key = |v: Vec<(String, crate::features::LocatedDiagnostic)>| -> Vec<(String, u32, String)> {
                v.into_iter().map(|(p, d)| (p, d.start, d.message)).collect()
            };
            let expected: Vec<_> = key(whole.clone())
                .into_iter()
                .filter(|(p, _, _)| p == path)
                .collect();
            assert_eq!(key(one), expected, "{path}: restricted pass disagrees");
        }
    }

    /// The two call site scans must agree about what sits inside an attribute.
    ///
    /// A qualified call in a non-typespec attribute is a real call site for
    /// both scans. Reading every attribute as not a call dropped it from
    /// both.
    #[test]
    fn the_two_scans_agree_about_a_call_inside_an_attribute() {
        let src = "defmodule A do\n  @masks Helper.build()\n  def go, do: Helper.build()\nend\n";
        let tree = tree_of(src);
        assert_eq!(
            call_sites(&tree, Some("build"), None).len(),
            2,
            "the call inside the attribute is a call site"
        );
        assert_eq!(
            all_call_sites(&tree).len(),
            2,
            "the diagnostics scan sees the same call sites the navigation scan does"
        );
    }

    #[test]
    fn a_call_inside_a_non_typespec_attribute_is_indexed() {
        let lib = "defmodule NimbleOptions do\n  def new!(opts), do: opts\nend\n";
        let caller = "defmodule A do\n  @compile_time_wrapper NimbleOptions.new!(an_option: [])\n  def go, do: :ok\nend\n";
        let files = vec![
            ("lib.ex".to_string(), lib.to_string(), tree_of(lib)),
            ("test.exs".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let tree = &files[1].2;
        let sites = call_sites(tree, Some("new!"), None);
        assert_eq!(sites.len(), 1, "the attribute call is a call site");
        assert_eq!(sites[0].qualifier.as_deref(), Some("NimbleOptions"));
        assert_eq!(sites[0].arity, 1);
        let refs = ReferenceIndex::build(&files).references("NimbleOptions", "new!", 1);
        assert_eq!(
            refs.len(),
            1,
            "the attribute call is indexed as a reference"
        );
        assert_eq!(refs[0].location.file, "test.exs");
    }

    /// The same agreement, for a type reference inside a spec.
    ///
    /// `@spec open_v2(V2.t(), String.t())` names two modules and no function.
    /// The diagnostics scan had its own rule for it, and the navigation scan
    /// had another; one filter decides it for both now.
    #[test]
    fn the_two_scans_agree_about_a_type_inside_a_spec() {
        let src = "defmodule A do\n  @spec open_v2(V2.t(), String.t()) :: {:ok, term}\n  def open_v2(a, b), do: :ok\nend\n";
        let tree = tree_of(src);
        assert!(
            call_sites(&tree, Some("t"), None).is_empty(),
            "a spec type is not a call"
        );
        assert!(
            all_call_sites(&tree).is_empty(),
            "the diagnostics scan reads the spec the same way"
        );
    }

    /// Reindexing one file must not drop what another file declared.
    ///
    /// Two files can declare the same module. The module's entry is the union
    /// of what every file that declares it defines, so replacing one file's
    /// index has to rebuild that union from all of them.
    ///
    /// It did not: the replacement wrote the edited file's own definitions
    /// over the module's whole entry, so the other file's definitions
    /// vanished. A bare call to one of them stopped resolving after an edit
    /// to an unrelated file, and nothing said so.
    #[test]
    fn reindexing_one_file_keeps_the_other_files_definitions() {
        let first = "defmodule Shared do\n  def from_first, do: :first\nend\n";
        let second = "defmodule Shared do\n  def from_second, do: :second\nend\n";
        let files = vec![
            (
                "first.ex".to_string(),
                first.to_string(),
                parse_str(first).syntax,
            ),
            (
                "second.ex".to_string(),
                second.to_string(),
                parse_str(second).syntax,
            ),
        ];
        let mut pre = FileIndexes::build(&files);
        assert!(
            pre.defines("Shared", "from_first", 0) && pre.defines("Shared", "from_second", 0),
            "both files contribute to the module they share"
        );

        // The first file is edited. Its module keeps its name, so the module's
        // entry is rebuilt, and the second file's definition is still in it.
        let edited = "defmodule Shared do\n  def from_first, do: :edited\nend\n";
        let tree = parse_str(edited).syntax;
        let index = module_index(&tree, edited);
        pre.replace(0, index, &tree, edited);

        assert!(
            pre.defines("Shared", "from_second", 0),
            "the other file's definition survived the reindex"
        );
        assert!(
            pre.defines("Shared", "from_first", 0),
            "the edited file's own definition is in the entry"
        );
    }

    /// The whole build and the single-module rebuild apply one rule.
    ///
    /// A module's entry is the union of what every file that declares it
    /// defines. The build and the rebuild an edit triggers each applied that
    /// rule on their own, and two copies of one rule drift -- the drift is
    /// invisible until a definition stops resolving. The test drives both
    /// over the same files and asks for the same answer.
    #[test]
    fn the_build_and_the_rebuild_apply_the_same_union() {
        let first = "defmodule Shared do\n  def from_first, do: :first\nend\n";
        let second = "defmodule Shared do\n  def from_second, do: :second\nend\n";
        let files = vec![
            (
                "first.ex".to_string(),
                first.to_string(),
                parse_str(first).syntax,
            ),
            (
                "second.ex".to_string(),
                second.to_string(),
                parse_str(second).syntax,
            ),
        ];
        let mut pre = FileIndexes::build(&files);

        // The first file is edited. Its module keeps its name, so the entry is
        // rebuilt, and one definition changes its arity.
        let edited = "defmodule Shared do\n  def from_first(x), do: x\nend\n";
        let tree = parse_str(edited).syntax;
        let index = module_index(&tree, edited);
        pre.replace(0, index, &tree, edited);

        // The same files, built from scratch.
        let whole = FileIndexes::build(&[
            (
                "first.ex".to_string(),
                edited.to_string(),
                parse_str(edited).syntax,
            ),
            (
                "second.ex".to_string(),
                second.to_string(),
                parse_str(second).syntax,
            ),
        ]);

        for (name, arity) in [
            ("from_first", 0),
            ("from_first", 1),
            ("from_second", 0),
            ("from_second", 1),
        ] {
            assert_eq!(
                pre.defines("Shared", name, arity),
                whole.defines("Shared", name, arity),
                "{name}/{arity} must resolve the same way after one rebuild and after a full build"
            );
        }
        assert!(
            pre.defines("Shared", "from_first", 1) && pre.defines("Shared", "from_second", 0),
            "the entry is the union of what both files declare"
        );
        assert!(
            !pre.defines("Shared", "from_first", 0),
            "the arity the edit replaced is not in the entry"
        );
    }

    /// The import graph is the file's, not the call site's.
    ///
    /// The graph is a property of the file: it is built once, with the file's
    /// index, and every call site in the file reads it. It used to be rebuilt
    /// for every call site that had to search it, so the cost of resolving a
    /// file grew with the number of call sites in it rather than with the
    /// number of files.
    #[test]
    fn the_import_graph_is_built_once_per_file() {
        // One file, two modules, several call sites. One file keeps the
        // per-file work on the thread that asked for it, so the counts below
        // are the counts for this file.
        let src = "defmodule Helper do\n  def shared(x), do: x\nend\n\
                   defmodule Caller do\n  import Helper\n  def go(x) do\n    shared(x)\n    shared(x)\n    shared(x)\n    shared(x)\n  end\nend\n";
        let files = vec![(
            "caller.ex".to_string(),
            src.to_string(),
            parse_str(src).syntax,
        )];
        assert_eq!(
            call_sites(&files[0].2, Some("shared"), Some(1)).len(),
            4,
            "the file needs several call sites for the count to say anything"
        );

        let before = IMPORT_GRAPHS.with(|c| c.get());
        let pre = FileIndexes::build(&files);
        let built = IMPORT_GRAPHS.with(|c| c.get()) - before;
        assert_eq!(
            built, 1,
            "the file's import graph was not built exactly once"
        );

        // The reference pass is the one that used to rebuild it, once for
        // every call site it had to resolve.
        let before = IMPORT_GRAPHS.with(|c| c.get());
        let index = ReferenceIndex::build_with(&files, &pre);
        let rebuilt = IMPORT_GRAPHS.with(|c| c.get()) - before;
        assert_eq!(
            rebuilt, 0,
            "the import graph was rebuilt while resolving call sites"
        );

        // The call sites really were resolved, so the count above is not zero
        // because there was nothing to resolve.
        assert_eq!(index.references("Helper", "shared", 1).len(), 4);
    }

    /// Two requests over the same file read one snapshot.
    ///
    /// The snapshot is taken once and every request over it reads what it
    /// holds. It used to build a line index for the file of every reference
    /// hit and read that file's text to place it, so the second request paid
    /// for the answer again -- and the cost of an answer grew with the number
    /// of hits in it, which is the answer itself.
    #[test]
    fn two_requests_on_the_same_file_reuse_one_snapshot() {
        let src = "defmodule Helper do\n  def shared(x), do: x\nend\n\
                   defmodule Caller do\n  import Helper\n  def go(x) do\n    shared(x)\n    shared(x)\n  end\nend\n";
        let files = vec![(
            "caller.ex".to_string(),
            src.to_string(),
            parse_str(src).syntax,
        )];
        let pre = FileIndexes::build(&files);
        let index = ReferenceIndex::build_with(&files, &pre);

        // The position of the first `shared` call, in the protocol's units.
        let site = call_sites(&files[0].2, Some("shared"), Some(1))
            .into_iter()
            .next()
            .expect("a call site");
        let lines = pre
            .lines_of("caller.ex")
            .expect("the file has a line index");
        let (line, column) = lines.line_col(src, u32::from(site.range.start()) as usize);

        let lines_before = LINE_INDEXES.with(|c| c.get());
        let graphs_before = IMPORT_GRAPHS.with(|c| c.get());
        let first = references_at(&files, &index, &pre, "caller.ex", line, column);
        let second = references_at(&files, &index, &pre, "caller.ex", line, column);
        assert_eq!(
            LINE_INDEXES.with(|c| c.get()) - lines_before,
            0,
            "a request rebuilt the file's line index"
        );
        assert_eq!(
            IMPORT_GRAPHS.with(|c| c.get()) - graphs_before,
            0,
            "a request rebuilt the file's import graph"
        );
        assert_eq!(
            first, second,
            "the same position answered differently twice"
        );
        assert_eq!(
            first.expect("an answer").len(),
            2,
            "both call sites are in the answer"
        );
    }

    /// A `fn` body is one argument, however many commas it contains.
    ///
    /// The shape is not synthetic: `phoenix/test/mix/tasks/
    /// phx.gen.context_test.exs` calls `in_tmp_project(config.test, fn ->
    /// assert_raise Mix.Error, ~r/.../, fn -> ... end end)`, and counting the
    /// body's commas reported arity 4, so three ordinary two-argument calls in
    /// that file resolved to nothing and vanished from `references`.
    #[test]
    fn a_fn_body_counts_as_one_argument() {
        let src = "defmodule A do\n  def run(cfg, f), do: :ok\n  def go do\n    run(cfg, fn ->\n      assert_raise E, msg, fn -> 1 end\n    end)\n    run(cfg, fn -> 1 end)\n    run(cfg, [a: 1, b: 2])\n    run(cfg, %{do: 1, end: 2})\n  end\nend\n";
        let tree = parse_str(src).syntax;
        let sites = call_sites(&tree, Some("run"), Some(2));
        assert_eq!(
            sites.len(),
            4,
            "four two-argument calls, none of them split by an inner comma"
        );
    }

    /// A bracketed argument is still an argument.
    ///
    /// The counter only marked a parameter list non-empty on a token at bracket
    /// depth exactly 1, so a call whose *only* argument was a list, tuple or
    /// bitstring read as arity 0. Resolution is on (name, arity), so those
    /// sites resolved against `f/0`, found nothing, and were reported as
    /// undefined. On the owner's corpus this was 56 false positives on correct
    /// code, one per call site.
    #[test]
    fn a_bracketed_argument_still_counts_as_one_argument() {
        let src = "defmodule T do\n  def with_list(a), do: a\n  def with_tuple(a), do: a\n  def bits(a), do: a\n  def pair(a, b), do: {a, b}\nend\n\
                   defmodule C do\n  def go do\n    {T.with_list([1]), T.with_tuple({1, 2}), T.bits(<<1>>), T.pair([1], 2)}\n  end\nend\n";
        let tree = parse_str(src).syntax;
        for (name, arity) in [
            ("with_list", 1),
            ("with_tuple", 1),
            ("bits", 1),
            ("pair", 2),
        ] {
            assert_eq!(
                call_sites(&tree, Some(name), Some(arity)).len(),
                1,
                "{name} is called once at arity {arity}"
            );
        }
    }

    /// `x |> Mod.f(a)` is `Mod.f(x, a)`.
    ///
    /// The pipe is three tokens back on a qualified call and one back on a bare
    /// one, and the scan behind `references` only ever looked one back, so every
    /// piped *qualified* call lost the piped argument. The diagnostic scan had
    /// no pipe handling at all.
    #[test]
    fn a_piped_qualified_call_counts_the_piped_value() {
        let src = "defmodule T do\n  def take(a, b), do: {a, b}\n  def one(a), do: a\nend\n\
                   defmodule C do\n  def go do\n    state() |> T.take([3])\n    T.take(state(), [3])\n    state() |> T.one()\n  end\nend\n";
        let tree = parse_str(src).syntax;
        assert_eq!(
            call_sites(&tree, Some("take"), Some(2)).len(),
            2,
            "the piped call and the explicit two-argument call are both arity 2"
        );
        assert_eq!(
            call_sites(&tree, Some("one"), Some(1)).len(),
            1,
            "the pipe supplies the argument the empty parens do not"
        );
    }
    #[test]

    fn call_sites_match_on_name_and_arity() {
        let src = "defmodule A do\n  def run(a), do: :ok\n  def run(a, b), do: :ok\n  def go, do: run(1) + run(1, 2) + run(1, 2, 3)\nend\n";
        let sites = call_sites(&tree_of(src), Some("run"), Some(1));
        // Only the one real call. `def run(a)` is a definition rather than a
        // reference to itself, and the 2- and 3-argument calls are a
        // different function that merely shares a name.
        assert_eq!(sites.len(), 1, "exactly `run(1)` in the body");
    }

    /// A recursive call inside a list cons is a call to its own arity.
    ///
    /// `[n | f(n - 1)]` lexed its `|` as `SyntaxKind::Pipe`, the same kind as
    /// the pipe operator, so `piped_before` read it as a piped call and added the
    /// piped value to the arity. The function was then indexed as `f/2` against a
    /// definition of `f/1`, and `definition_target` resolves on name and arity --
    /// so the call could not resolve to the function it is written inside. The
    /// corpus hit it in `Example.Storage.v2_blocks/1`, which recurses through
    /// exactly this shape.
    #[test]
    fn a_recursive_call_in_a_list_cons_keeps_its_own_arity() {
        let src = "defmodule A do\n  defp blocks(bin) do\n    [binary_part(bin, 0, 8) | blocks(binary_part(bin, 8, 2))]\n  end\nend\n";
        let sites = call_sites(&tree_of(src), Some("blocks"), Some(1));
        assert_eq!(
            sites.len(),
            1,
            "the cons tail call is `blocks/1`, not `blocks/2`"
        );
    }

    /// The pipe operator still adds the piped value.
    ///
    /// The cons token split must not have cost the genuine `|>` its arity.
    /// A module attribute is not a call site.
    ///
    /// `@castling_masks (for sq <- 0..63 do ... end)` was indexed as a bare
    /// call to `castling_masks/1`: the `@` was not consulted, and the
    /// comprehension's own parentheses read as an argument list. Nothing calls
    /// it, so the index held a caller that did not exist.
    #[test]
    fn a_module_attribute_is_not_a_call_site() {
        let src = "defmodule A do\n  @masks (for sq <- 0..63 do\n    sq\n  end)\n  @doc \"x\"\n  def go, do: :ok\nend\n";
        assert!(
            call_sites(&tree_of(src), None, None).is_empty(),
            "an attribute and its comprehension are not calls"
        );
        let with_call = "defmodule A do\n  def go, do: :ok\n  def other, do: go()\nend\n";
        assert_eq!(
            call_sites(&tree_of(with_call), Some("go"), None).len(),
            1,
            "a real call is still found"
        );
    }

    /// A type reference in a spec is not a call to the type's function.
    ///
    /// `@spec open_v2(V2.t(), String.t())` names two modules and no function.
    /// The flat scan read each as a bare call, so the index held callers that do
    /// not exist and `references` would report a spec mention as a use of
    /// whatever the name resolves to. 362 of 11,136 call sites on the corpus sat
    /// inside an attribute.
    #[test]
    fn a_type_in_an_attribute_is_not_a_call_site() {
        let src = "defmodule A do\n  @spec open_v2(V2.t(), String.t()) :: {:ok, term} | {:error, term}\n  def open_v2(a, b), do: :ok\nend\n";
        assert!(
            call_sites(&tree_of(src), Some("t"), None).is_empty(),
            "a spec type is not a call"
        );
        let with_call = "defmodule A do\n  @spec f(t) :: :ok\n  def f(x), do: helper(x)\n  def helper(x), do: x\nend\n";
        assert_eq!(
            call_sites(&tree_of(with_call), Some("helper"), None).len(),
            1,
            "a real call beside a spec is still found"
        );
    }

    #[test]
    fn a_piped_bare_call_still_counts_the_piped_value() {
        let src = "defmodule A do\n  def go, do: [1] |> Enum.map(& &1)\nend\n";
        let sites = call_sites(&tree_of(src), Some("map"), Some(2));
        assert_eq!(sites.len(), 1, "`|> Enum.map(f)` calls `map/2`");
    }

    #[test]
    fn a_qualified_call_carries_its_qualifier() {
        let src = "defmodule A do\n  def go, do: Enum.map(list, & &1)\nend\n";
        let sites = call_sites(&tree_of(src), Some("map"), Some(2));
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].qualifier.as_deref(), Some("Enum"));
    }

    /// A call inside a string interpolation is a call site.
    ///
    /// This was the largest known gap: on `ecto/lib/ecto`, `expert` reported 192
    /// references inside `#{}` holes and this engine found **none**, which was
    /// 82% of every disagreement on that corpus. Local recall was 360 of 400
    /// and cross-module was 24 of 24, so resolution was never the problem --
    /// the lexer walked the hole with `bump()` on raw bytes and emitted no
    /// tokens for the code inside.
    ///
    /// The lexer now scans a hole as code, so this runs in the ordinary suite
    /// rather than behind `--ignored`. It is the visible signal that the fix
    /// landed and has not regressed.
    #[test]
    fn a_call_inside_an_interpolation_is_a_call_site() {
        let target = "defmodule Target do\n  def helper(x), do: x\nend\n";
        let caller = "defmodule Caller do\n  def go(x) do\n    msg = \"value: #{Target.helper(x)}\"\n    msg\n  end\nend\n";
        let files = [
            (
                "target.ex".to_string(),
                target.to_string(),
                parse_str(target).syntax,
            ),
            (
                "caller.ex".to_string(),
                caller.to_string(),
                parse_str(caller).syntax,
            ),
        ];
        let tree = &files[1].2;
        let offset = caller.find("helper(x)").unwrap() as u32;
        // The offset names a real call in the source, and there is no Call
        // node for it: the hole is string content.
        assert!(
            site_under(tree, offset).is_some(),
            "a call inside a string hole is a call site like any other"
        );
    }

    #[test]
    fn references_resolve_a_qualified_call_across_files() {
        let lib = "defmodule MyApp.Worker do\n  def run(x), do: x\nend\n";
        let caller = "defmodule MyApp.Caller do\n  def go, do: MyApp.Worker.run(1)\nend\n";
        let files = vec![
            ("lib.ex".to_string(), lib.to_string(), tree_of(lib)),
            ("caller.ex".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let per_file: Vec<_> = files
            .iter()
            .map(|(p, s, _)| {
                (
                    p.clone(),
                    crate::semantics::file_facts(&crate::syntax::parse_str(s).syntax, s),
                )
            })
            .collect();
        let workspace = Workspace::from_files(&per_file);
        assert!(workspace.declares("MyApp.Worker"));

        let index = ReferenceIndex::build(&files);
        let found = index.references("MyApp.Worker", "run", 1);
        assert_eq!(found.len(), 1, "one call site in caller.ex");
        assert_eq!(found[0].location.file, "caller.ex");
        assert_eq!(found[0].written, "run");
    }

    // ---- what a position resolves to ------------------------------------

    /// The answer at a position, the way an editor asks for it.
    fn target_at(src: &str, at: u32) -> Option<(String, String, u32)> {
        let files = vec![("math.ex".to_string(), src.to_string(), tree_of(src))];
        let pre = FileIndexes::build(&files);
        reference_target(&files, &pre, &files[0].2, at)
    }

    /// The byte offset of the `n`th occurrence of `needle`.
    fn nth(src: &str, needle: &str, n: usize) -> u32 {
        src.match_indices(needle)
            .nth(n)
            .unwrap_or_else(|| panic!("{needle:?} does not appear {n} time(s) in {src:?}"))
            .0 as u32
    }

    /// A cursor on a definition's own name resolves to that definition.
    ///
    /// "Where is this used" starts by clicking the function, not by clicking
    /// a call to it, and this used to answer nothing there: the differential
    /// harness measured the expert tool answering 33 of 33 such requests and
    /// this engine answering 0.
    #[test]
    fn a_definition_name_resolves_to_its_own_definition() {
        let src = "defmodule Math do\n  def add(a, b), do: a + b\nend\n";
        assert_eq!(
            target_at(src, nth(src, "add", 0)),
            Some(("Math".to_string(), "add".to_string(), 2)),
            "the cursor is on the name of `def add(a, b)`"
        );
    }

    /// A cursor on a call resolves to the called function, not to a definition
    /// that happens to share its name.
    ///
    /// The call path comes first and stays first: the definition head is only
    /// a fallback for a position that names no call.
    #[test]
    fn a_call_resolves_to_the_called_function() {
        let src = "defmodule Math do\n  def add(a, b), do: a + b\nend\n\ndefmodule Caller do\n  def add(a, b), do: a + b\n  def go, do: Math.add(1, 2)\nend\n";
        assert_eq!(
            target_at(src, nth(src, "add", 2)),
            Some(("Math".to_string(), "add".to_string(), 2)),
            "the cursor is on the call `Math.add(1, 2)`, not on `Caller.add/2`"
        );
    }

    /// A cursor on the name of a second clause resolves to that clause's own
    /// arity.
    ///
    /// The definition index groups a function's clauses into one entry, and
    /// that entry covers the first clause's name only. The second clause's
    /// name still has to resolve.
    #[test]
    fn a_second_clause_resolves_to_its_own_arity() {
        let src = "defmodule Math do\n  def add(a), do: a\n  def add(a, b), do: a + b\nend\n";
        assert_eq!(
            target_at(src, nth(src, "add", 1)),
            Some(("Math".to_string(), "add".to_string(), 2)),
            "the cursor is on the name of the second clause"
        );
    }

    /// A default argument does not lower the arity a definition answers with.
    ///
    /// `def sub(a, b \\ 1)` defines `sub/1` and `sub/2`. The arity as written
    /// is 2, and that is the one the cursor resolves to.
    #[test]
    fn a_default_argument_resolves_to_the_arity_as_written() {
        let src = "defmodule Math do\n  def sub(a, b \\\\ 1), do: a - b\nend\n";
        assert_eq!(
            target_at(src, nth(src, "sub", 0)),
            Some(("Math".to_string(), "sub".to_string(), 2)),
            "the cursor is on the name of `def sub(a, b \\\\ 1)`"
        );
    }

    /// A delegate resolves to the delegating module's own function.
    ///
    /// `defdelegate foo(a), to: Bar` declares `foo/1` in the module that
    /// writes it, which is how the index records it. The delegate target is a
    /// different function in a different module, and the cursor does not name
    /// it.
    #[test]
    fn a_delegate_resolves_to_the_delegating_module() {
        let src = "defmodule Math do\n  defdelegate foo(a), to: Bar\nend\n";
        assert_eq!(
            target_at(src, nth(src, "foo", 0)),
            Some(("Math".to_string(), "foo".to_string(), 1)),
            "the cursor is on the name of `defdelegate foo(a), to: Bar`"
        );
    }

    /// An identifier that names neither a call nor a definition head resolves
    /// to nothing.
    ///
    /// The fallback is for a definition's own name, not for every identifier
    /// in the file.
    #[test]
    fn an_ordinary_identifier_resolves_to_nothing() {
        let src = "defmodule Math do\n  def add(a, b), do: a + b\nend\n";
        assert_eq!(
            target_at(src, nth(src, "a, b", 0)),
            None,
            "the cursor is on the parameter `a`"
        );
    }

    /// A position on whitespace resolves to nothing.
    ///
    /// The scan keeps trivia, so a position between two tokens names the
    /// whitespace, and neither the call path nor the definition path accepts
    /// trivia. Pinned here so the rule is a decision and not an accident.
    #[test]
    fn a_position_on_whitespace_resolves_to_nothing() {
        let src = "defmodule Math do\n  def add(a, b), do: a + b\nend\n";
        assert_eq!(
            target_at(src, nth(src, "add", 0) - 1),
            None,
            "the cursor is on the space between `def` and `add`"
        );
    }

    #[test]
    fn a_bare_call_only_counts_inside_the_defining_module() {
        let lib = "defmodule W do\n  def run(x), do: x\n  def go, do: run(1)\nend\n";
        let other = "defmodule Other do\n  def run(x), do: x\n  def go, do: run(1)\nend\n";
        let files = vec![
            ("lib.ex".to_string(), lib.to_string(), tree_of(lib)),
            ("other.ex".to_string(), other.to_string(), tree_of(other)),
        ];
        let found = ReferenceIndex::build(&files).references("W", "run", 1);
        // Only the bare call inside `W`; the one in `Other` is a different
        // function that happens to share a name.
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].location.file, "lib.ex");
    }

    /// What a bare call inside a module names, when the enclosing module does
    /// not define it.
    ///
    /// This is the one place the two engines disagree, found on
    /// `Example/apps/engine/lib/example/bencode.ex`, whose `case parse(bin) do`
    /// calls a `parse/1` that module never defines. `candidate_modules` puts
    /// the enclosing module first and then everything it imported, so we resolve
    /// it to an imported `parse/1`. `expert` stops at the enclosing module and
    /// reports no target at all.
    ///
    /// The behaviour below is ours and is deliberate -- a call that only an
    /// import can satisfy is far more often a real call than a mistake. But it
    /// is a **policy choice, not a fact**. It was suspected of being a major
    /// contributor to the parity gap and that is **refuted**: disabling the
    /// import fallthrough in `candidate_modules` and re-scoring two corpora
    /// where `expert` does answer changes nothing - `ecto/lib/ecto` stays at
    /// 46.2% (18 of 39) and `ecto/repo` stays at 71.4% (40 of 56). The
    /// divergence from `expert` is real and the behaviour stays, but it costs
    /// no parity this corpus can see.
    /// A bare call is resolved in the module that encloses it, in both
    /// `definition` and `references`.
    ///
    /// Both used to search every module the file declared, against every module
    /// it imported, and `references` read the import graph for `modules.first()`.
    /// A file with several modules therefore let one module's imports answer a
    /// call written in another -- on the corpus `M3.TcpSeed` resolving
    /// `M3.UtpSeed`'s **private** `accept_loop/2`, which Elixir does not allow.
    /// Narrowing only `references` made the two features disagree, so the rule has
    /// to land in both or neither.
    #[test]
    fn a_bare_call_is_resolved_in_its_own_module_not_the_first_in_the_file() {
        let helper = "defmodule Helper do\n  def shared(x), do: x\nend\n";
        let caller = "defmodule First do\n  import Helper\nend\n\ndefmodule Second do\n  def go(x), do: shared(x)\nend\n";
        let files = vec![
            (
                "helper.ex".to_string(),
                helper.to_string(),
                parse_str(helper).syntax,
            ),
            (
                "caller.ex".to_string(),
                caller.to_string(),
                parse_str(caller).syntax,
            ),
        ];
        let tree = &files[1].2;
        let offset = caller.rfind("shared").unwrap() as u32;
        let site = site_under(tree, offset).expect("a call site");

        // `First` imports Helper; `Second` does not, so the call has no target.
        let pre = FileIndexes::build(&files);
        assert_eq!(
            Resolver::with_indexes(&files, &pre).target(tree, &site),
            None,
            "`Second` never imported Helper, so `shared/1` has no target"
        );

        let index = crate::semantics::module_index(tree, &files[1].1);
        // The file's import graph, built once with the file.
        let imports = pre
            .imports_for("caller.ex")
            .expect("the file's graph")
            .clone();
        let candidates = candidate_modules(&index, &site, Some(&imports));
        assert_eq!(candidates.first().map(String::as_str), Some("Second"));
        assert!(
            !candidates.iter().any(|m| m == "Helper"),
            "Second imports nothing, so Helper is not a candidate: {candidates:?}"
        );

        // The pre-computed index is the other path, through `bare_owner`, and it
        // used the same file-wide search. Asserting only the resolver left that
        // one untested: reverting it alone kept this test green.
        let indexed = ReferenceIndex::build(&files);
        let bound = indexed
            .by_file
            .get("caller.ex")
            .cloned()
            .unwrap_or_default();
        assert!(
            !bound.iter().any(|t| t.0 == "Helper"),
            "the index bound the call to Helper.shared/1 through First's import: \
             {bound:?}"
        );
    }

    #[test]
    fn a_bare_call_falls_through_to_an_imported_definition() {
        let helper = "defmodule Helper do\n  def shared(x), do: x\nend\n";
        let caller = "defmodule Caller do\n  import Helper\n  def go(x), do: shared(x)\nend\n";
        let files = vec![
            (
                "helper.ex".to_string(),
                helper.to_string(),
                parse_str(helper).syntax,
            ),
            (
                "caller.ex".to_string(),
                caller.to_string(),
                parse_str(caller).syntax,
            ),
        ];
        let tree = &files[1].2;
        let offset = caller.find("shared").unwrap() as u32;
        let site = site_under(tree, offset).expect("a call site");

        // `Caller` does not define `shared/1`, so this can only resolve
        // through the import.
        assert_eq!(
            {
                let pre = FileIndexes::build(&files);
                Resolver::with_indexes(&files, &pre).target(tree, &site)
            },
            Some(("Helper".to_string(), "shared".to_string(), 1)),
            "a bare call with no local definition resolves through the import"
        );
    }
    #[test]
    fn a_variable_dot_call_is_not_a_bare_call_to_a_local_function() {
        let src =
            "defmodule Caller do\n  def all(x), do: x\n  def go(repo), do: repo.all(1)\nend\n";
        let files = vec![("caller.ex".to_string(), src.to_string(), tree_of(src))];
        let tree = &files[0].2;
        let offset = src.find("all(1)").unwrap() as u32;
        let site = site_under(tree, offset).expect("a call site");
        let pre = FileIndexes::build(&files);
        assert_eq!(
            Resolver::with_indexes(&files, &pre).target(tree, &site),
            None,
            "repo.all is a call on a value, not Caller.all/1"
        );
        let refs = ReferenceIndex::build(&files).references("Caller", "all", 1);
        assert!(
            refs.is_empty(),
            "the variable call must not be indexed as a local reference"
        );
    }
    #[test]
    fn a_module_macro_qualifier_resolves_to_the_enclosing_module() {
        let helper = "defmodule Helper do\n  def foo(x), do: x\nend\n";
        let caller = "defmodule Caller do\n  import Helper\n  def foo(x), do: x\n  def go(x), do: __MODULE__.foo(x)\nend\n";
        let files = vec![
            ("helper.ex".to_string(), helper.to_string(), tree_of(helper)),
            ("caller.ex".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let tree = &files[1].2;
        let offset = caller.rfind("foo(x)").unwrap() as u32;
        let site = site_under(tree, offset).expect("a call site");
        let pre = FileIndexes::build(&files);
        assert_eq!(
            Resolver::with_indexes(&files, &pre).target(tree, &site),
            Some(("Caller".to_string(), "foo".to_string(), 1)),
            "__MODULE__.foo is the local foo, not the imported Helper.foo"
        );
        let refs = ReferenceIndex::build(&files).references("Caller", "foo", 1);
        assert_eq!(
            refs.len(),
            1,
            "__MODULE__.foo must be indexed as a reference to the local foo"
        );
        assert_eq!(refs[0].location.file, "caller.ex");
    }

    #[test]
    fn import_only_and_except_filter_bare_calls() {
        let helper = "defmodule Helper do\n  def run(x), do: x\n  def hidden(x), do: x\n  def only(x), do: x\nend\n";
        let only = "defmodule OnlyCaller do\n  import Helper, only: [run: 1]\n  def go, do: hidden(1)\nend\n";
        let except = "defmodule ExceptCaller do\n  import Helper, except: [only: 1]\n  def go, do: only(1)\n  def use_run, do: run(1)\nend\n";
        let files = vec![
            ("helper.ex".to_string(), helper.to_string(), tree_of(helper)),
            ("only.ex".to_string(), only.to_string(), tree_of(only)),
            ("except.ex".to_string(), except.to_string(), tree_of(except)),
        ];
        let target = |at: usize, needle: &str| {
            let offset = files[at].1.find(needle).unwrap() as u32;
            let tree = &files[at].2;
            let site = site_under(tree, offset).expect("a call site");
            let pre = FileIndexes::build(&files);
            Resolver::with_indexes(&files, &pre).target(tree, &site)
        };
        assert_eq!(
            target(1, "hidden(1)"),
            None,
            "only: [run: 1] does not import hidden/1"
        );
        assert_eq!(
            target(2, "only(1)"),
            None,
            "except: [only: 1] does not import only/1"
        );
        assert_eq!(
            target(2, "run(1)"),
            Some(("Helper".to_string(), "run".to_string(), 1)),
            "except: [only: 1] still imports run/1"
        );
        let refs = ReferenceIndex::build(&files).references("Helper", "only", 1);
        assert!(
            refs.is_empty(),
            "an excluded name must not be indexed as an imported call"
        );
    }

    #[test]
    fn an_alias_chain_resolves_a_call_to_the_last_module() {
        let target_src = "defmodule A.B.C.D do\n  def run(x), do: x\nend\n";
        let caller = "defmodule Caller do\n  alias A.B\n  alias B.C\n  alias C.D\n  def go, do: D.run(1)\nend\n";
        let files = vec![
            (
                "target.ex".to_string(),
                target_src.to_string(),
                tree_of(target_src),
            ),
            ("caller.ex".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let tree = &files[1].2;
        let offset = caller.find("run(1)").unwrap() as u32;
        let site = site_under(tree, offset).expect("a call site");
        let pre = FileIndexes::build(&files);
        assert_eq!(
            Resolver::with_indexes(&files, &pre).target(tree, &site),
            Some(("A.B.C.D".to_string(), "run".to_string(), 1)),
            "three alias hops must reach the declaring module"
        );
    }

    /// A piped call is a call.
    ///
    /// `x |> f()` is `f(x)`: the pipe supplies the argument the parens do not,
    /// so counting the parens alone gives arity 0 and the reference is never
    /// found. Piping is idiomatic Elixir, so this hid a large share of
    /// references on real code -- it was the largest single class of miss on
    /// `ecto/lib/ecto`.
    #[test]
    fn a_piped_call_is_a_reference() {
        for (label, body, expected) in [
            ("with parens", "y |> f()", 1),
            ("without parens", "y |> f", 1),
            ("direct", "f(y)", 1),
            ("piped twice", "y |> f() |> f()", 2),
        ] {
            let src = format!("defmodule P do\n  def f(x), do: x\n  def g(y), do: {body}\nend\n");
            let files = vec![("p.ex".to_string(), src.clone(), parse_str(&src).syntax)];
            let index = ReferenceIndex::build(&files);
            assert_eq!(
                index.references("P", "f", 1).len(),
                expected,
                "{label}: {body}"
            );
        }
    }

    /// The uncontested half of the precedence: a definition in the enclosing
    /// module beats an identically named import.
    ///
    /// Paired with `a_bare_call_falls_through_to_an_imported_definition`. The
    /// two together are the whole policy, and whoever changes it can see
    /// exactly which assertion moves.
    #[test]
    fn a_local_definition_beats_an_imported_one_of_the_same_name() {
        let helper = "defmodule Helper do\n  def shared(x), do: {:helper, x}\nend\n";
        let caller = "defmodule Caller do\n  import Helper\n  def shared(x), do: {:local, x}\n  def go(x), do: shared(x)\nend\n";
        let files = vec![
            (
                "helper.ex".to_string(),
                helper.to_string(),
                parse_str(helper).syntax,
            ),
            (
                "caller.ex".to_string(),
                caller.to_string(),
                parse_str(caller).syntax,
            ),
        ];
        let tree = &files[1].2;
        // The call site inside `go`, not the definition.
        let offset = caller.rfind("shared").unwrap() as u32;
        let site = site_under(tree, offset).expect("a call site");
        assert_eq!(
            {
                let pre = FileIndexes::build(&files);
                Resolver::with_indexes(&files, &pre).target(tree, &site)
            },
            Some(("Caller".to_string(), "shared".to_string(), 1)),
            "the enclosing module wins over the import"
        );
    }

    #[test]
    fn goto_definition_finds_the_defining_module() {
        let lib = "defmodule W do\n  def run(x), do: x\nend\n";
        let caller = "defmodule C do\n  def go, do: W.run(1)\nend\n";
        let files = vec![
            ("lib.ex".to_string(), lib.to_string(), tree_of(lib)),
            ("caller.ex".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let site = call_sites(&tree_of(caller), Some("run"), Some(1)).remove(0);
        let found = goto_definition(&files, &site, "caller.ex").expect("no definition");
        assert_eq!(found.module, "W");
        assert_eq!(found.location.file, "lib.ex");
    }

    #[test]
    fn goto_definition_returns_nothing_for_an_unknown_name() {
        let src = "defmodule A do\n  def go, do: Nothing.here(1)\nend\n";
        let files = vec![("a.ex".to_string(), src.to_string(), tree_of(src))];
        let site = call_sites(&tree_of(src), Some("here"), Some(1)).remove(0);
        assert_eq!(goto_definition(&files, &site, "a.ex"), None);
    }

    #[test]
    fn hover_shows_the_signature_and_the_first_doc_line() {
        let src = "defmodule W do\n  @doc \"\"\"\n  Runs the thing.\n  More detail.\n  \"\"\"\n  def run(x), do: x\nend\n";
        let index = module_index(&tree_of(src), src);
        let hover = hover_for(&index, "W", "run", 1).expect("no hover");
        assert_eq!(hover.signature, "W.run/1");
        assert!(hover.documentation.is_some());
        assert!(hover.documentation.unwrap().contains("Runs the thing"));
    }

    #[test]
    fn hover_is_absent_for_something_not_declared() {
        let src = "defmodule W do\n  def run(x), do: x\nend\n";
        let index = module_index(&tree_of(src), src);
        assert_eq!(hover_for(&index, "W", "absent", 0), None);
    }

    #[test]
    fn diagnostics_are_sorted_by_position() {
        let found = crate::syntax::parse_str("defmodule A do\n  def f(\n").diagnostics;
        let located = diagnostics("defmodule A do\n  def f(\n", &found);
        let mut sorted = located.clone();
        sorted.sort_by_key(|d| (d.start, d.end));
        assert_eq!(located, sorted);
        assert!(!located.is_empty());
        assert_eq!(located[0].severity, Severity::Error);
    }

    #[test]
    fn a_bare_call_resolves_through_an_import() {
        // The case ImportGraph exists for. `run(1)` names no module, so the
        // only way to know it means `Helper.run/1` is that `Caller` imported
        // `Helper`. A workspace scan would match any same-named function.
        let lib = "defmodule Helper do\n  def run(x), do: x\nend\n";
        let caller = "defmodule Caller do\n  import Helper\n  def go, do: run(1)\nend\n";
        let files = vec![
            ("lib.ex".to_string(), lib.to_string(), tree_of(lib)),
            ("caller.ex".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let site = call_sites(&tree_of(caller), Some("run"), Some(1)).remove(0);
        assert!(site.qualifier.is_none(), "the call is unqualified");
        let found = goto_definition(&files, &site, "caller.ex").expect("no definition");
        assert_eq!(found.module, "Helper");
        assert_eq!(found.location.file, "lib.ex");
    }

    #[test]
    fn a_bare_call_does_not_reach_a_module_that_was_never_imported() {
        let lib = "defmodule Stranger do\n  def run(x), do: x\nend\n";
        let caller = "defmodule Caller do\n  def go, do: run(1)\nend\n";
        let files = vec![
            ("lib.ex".to_string(), lib.to_string(), tree_of(lib)),
            ("caller.ex".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let site = call_sites(&tree_of(caller), Some("run"), Some(1)).remove(0);
        assert_eq!(
            goto_definition(&files, &site, "caller.ex"),
            None,
            "an unimported module must not be reachable by name alone"
        );
    }

    #[test]
    fn a_local_definition_wins_over_an_imported_one() {
        let lib = "defmodule Helper do\n  def run(x), do: :imported\nend\n";
        let caller = "defmodule Caller do\n  import Helper\n  def run(x), do: :local\n  def go, do: run(1)\nend\n";
        let files = vec![
            ("lib.ex".to_string(), lib.to_string(), tree_of(lib)),
            ("caller.ex".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let site = call_sites(&tree_of(caller), Some("run"), Some(1)).remove(0);
        let found = goto_definition(&files, &site, "caller.ex").expect("no definition");
        assert_eq!(
            found.module, "Caller",
            "a local definition shadows an imported one of the same name"
        );
    }

    #[test]
    fn an_alias_makes_a_short_qualifier_reach_the_real_module() {
        let lib = "defmodule Deep.Nested.Helper do\n  def run(x), do: x\nend\n";
        let caller =
            "defmodule Caller do\n  alias Deep.Nested.Helper, as: H\n  def go, do: H.run(1)\nend\n";
        let files = vec![
            ("lib.ex".to_string(), lib.to_string(), tree_of(lib)),
            ("caller.ex".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let site = call_sites(&tree_of(caller), Some("run"), Some(1)).remove(0);
        let found = goto_definition(&files, &site, "caller.ex").expect("no definition");
        assert_eq!(found.module, "Deep.Nested.Helper");
    }

    // ---- semantic diagnostics -----------------------------------------

    fn workspace_of(
        sources: &[(&str, &str)],
    ) -> (
        Workspace,
        Vec<(
            String,
            String,
            rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        )>,
    ) {
        let files: Vec<(
            String,
            String,
            rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        )> = sources
            .iter()
            .map(|(p, src)| (p.to_string(), src.to_string(), tree_of(src)))
            .collect();
        let per_file: Vec<_> = files
            .iter()
            .map(|(p, s, _)| (p.clone(), crate::semantics::file_facts(&tree_of(s), s)))
            .collect();
        let workspace = Workspace::from_files(&per_file);
        (workspace, files)
    }

    #[test]
    fn a_name_defined_under_two_visibilities_is_reported() {
        let (ws, files) = workspace_of(&[(
            "a.ex",
            "defmodule A do\n  def run(x), do: 1\n  defp run(x), do: 2\nend\n",
        )]);
        let found = semantic_diagnostics(&ws, &files);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].1.message.contains("run/1"));
        assert!(found[0].1.message.contains("def"));
        assert!(found[0].1.message.contains("defp"));
    }

    #[test]
    fn clauses_of_one_function_are_not_a_duplicate() {
        let (ws, files) = workspace_of(&[(
            "a.ex",
            "defmodule A do\n  def run(1), do: :a\n  def run(x), do: x\nend\n",
        )]);
        assert!(
            semantic_diagnostics(&ws, &files).is_empty(),
            "two clauses are one function, not a duplicate"
        );
    }

    #[test]
    fn a_call_to_a_function_the_module_lacks_is_reported() {
        let (ws, files) = workspace_of(&[
            ("lib.ex", "defmodule Helper do\n  def run(x), do: x\nend\n"),
            (
                "caller.ex",
                "defmodule Caller do\n  def go, do: Helper.missing(1)\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].1.message.contains("does not define missing/1"));
        assert!(found[0].1.message.contains("Helper"));
        assert_eq!(
            found[0].1.severity,
            Severity::Information,
            "an unknown function is a hint, not an error: macros may have defined it"
        );
    }

    /// The pipe, through the diagnostic path rather than `call_sites`.
    ///
    /// The two other tests in this area drive `call_sites`, and the pipe bug
    /// lived only in the separate scan behind `semantic_diagnostics` -- so both
    /// of them stayed green straight through it. This drives the diagnostic
    /// path, which is what the corpus measures, and removing the pipe bonus
    /// from that scan makes it fail.
    ///
    /// A trailing keyword list is one argument, and the comma before it counts.
    ///
    /// `f(a, k: 1, j: 2)` is `f(a, [k: 1, j: 2])`: two arguments. Reading the
    /// commas inside the list as separators gave three, so every call that
    /// passed options was reported against the wrong arity -- the largest
    /// remaining class of false "does not define" on the owner's corpus.
    ///
    /// The other half is easy to get backwards: the comma that *opens* the list
    /// separates the last positional argument from it, so skipping that one too
    /// reads `f(a, k: 1)` as arity 1 and invents a different miss.
    #[test]
    fn a_trailing_keyword_list_is_one_argument() {
        let (ws, files) = workspace_of(&[
            (
                "lib.ex",
                "defmodule T do\n                   def connect(host, port, opts), do: {host, port, opts}\n                   def download(path, opts \\\\ []), do: {path, opts}\n                   def only_opts(opts), do: opts\n                 end\n",
            ),
            (
                "call.ex",
                "defmodule C do\n  def go(host, port, path, info) do\n                     [T.connect(host, port, info_hash: info),\n                       T.download(path, dir: :tmp, streaming: false),\n                       T.only_opts(a: 1, b: 2)]\n  end\nend\n",
            ),
        ]);
        assert!(
            semantic_diagnostics(&ws, &files).is_empty(),
            "keyword options must not change a call's arity: {:?}",
            semantic_diagnostics(&ws, &files)
        );
    }

    /// A typespec names types, not functions.
    ///
    /// `@type king_pos :: {Board.square() | nil, Board.square() | nil}` reads
    /// as two calls to `Board.square/0`, which the module does not define
    /// because it is a type and not a function. On a seven-project workspace
    /// that was 25 findings, and they only became visible once a *different*
    /// bug stopped hiding them.
    #[test]
    fn a_type_reference_is_not_a_missing_function() {
        let (ws, files) = workspace_of(&[
            (
                "lib.ex",
                "defmodule Fixture.Board do\n  def square(%__MODULE__{}), do: :ok\nend\n",
            ),
            (
                "type.ex",
                "defmodule Fixture.Game do\n  alias Fixture.{Board}\n                   @type king_pos :: {Board.square() | nil}\n                   @spec start() :: {:ok, Board.square()}\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert!(found.is_empty(), "typespecs name types; {found:?}");
    }

    #[test]
    fn a_type_in_a_nested_module_belongs_to_the_innermost_module() {
        let (ws, files) = workspace_of(&[
            (
                "lib.ex",
                "defmodule Outer do\n  defmodule Inner do\n    @type t :: String.t()\n  end\nend\n",
            ),
            (
                "caller.ex",
                "defmodule Caller do\n  def go, do: Outer.Inner.t()\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert!(
            found.is_empty(),
            "a nested module's type is not a missing function; {found:?}"
        );
    }

    /// A nested module is one token, not three: `Deep.Nested.Thing` lexes as a
    /// single `Alias`, so the qualifier is read two tokens back.
    #[test]
    fn a_piped_qualified_call_reports_no_diagnostic() {
        let (ws, files) = workspace_of(&[
            (
                "deep.ex",
                "defmodule Deep.Nested.Thing do\n  def take(a, b), do: {a, b}\n  \
                 def chunk(bin), do: bin\nend\n",
            ),
            (
                "user.ex",
                "defmodule User do\n  def go(bytes) do\n    \
                   [bytes |> Deep.Nested.Thing.take([1]),\n     \
                    Deep.Nested.Thing.take(bytes, [1]),\n     \
                    bytes |> Deep.Nested.Thing.chunk()]\n  end\nend\n",
            ),
        ]);
        assert!(
            semantic_diagnostics(&ws, &files).is_empty(),
            "three qualified calls that all resolve, piped or not: {:?}",
            semantic_diagnostics(&ws, &files)
        );
    }

    #[test]
    fn a_call_into_an_unknown_module_is_silent() {
        // Dependencies are not in the workspace. Reporting here would flag
        // every third-party call in the corpus.
        let (ws, files) = workspace_of(&[(
            "a.ex",
            "defmodule Caller do\n  def go, do: SomeDep.Whatever(1)\nend\n",
        )]);
        assert!(
            semantic_diagnostics(&ws, &files).is_empty(),
            "an unindexed module must not produce a diagnostic"
        );
    }

    #[test]
    fn a_correct_call_produces_nothing() {
        let (ws, files) = workspace_of(&[
            ("lib.ex", "defmodule Helper do\n  def run(x), do: x\nend\n"),
            (
                "caller.ex",
                "defmodule Caller do\n  def go, do: Helper.run(1)\nend\n",
            ),
        ]);
        assert!(semantic_diagnostics(&ws, &files).is_empty());
    }

    #[test]
    fn a_macro_derived_function_is_not_reported_as_missing() {
        // `use Ecto.Repo` defines `get/2` with no `def` in the file. This was
        // 300 of the 331 findings on the corpus and every one was wrong.
        let (ws, files) = workspace_of(&[
            (
                "repo.ex",
                "defmodule My.Repo do\n  use Ecto.Repo, otp_app: :my\nend\n",
            ),
            (
                "caller.ex",
                "defmodule Caller do\n  def go, do: My.Repo.get(User, 1)\nend\n",
            ),
        ]);
        assert!(
            semantic_diagnostics(&ws, &files).is_empty(),
            "a function a macro defined is not a missing function"
        );
    }
}

#[cfg(test)]
mod invariants {
    //! Structural invariants on the tree itself.
    //!
    //! The corpus round-trip cannot catch a wrong node *range*: `to_string`
    //! concatenates tokens and never consults node boundaries, so a tree with
    //! misplaced ranges still round-trips perfectly. Ranges are what hover,
    //! goto-definition and SARIF report, so a wrong one is invisible until a
    //! user sees an underline in the wrong place.
    //!
    //! The walk itself is `structural_problems`, shared with the corpus test
    //! so both check the same thing rather than two similar things.

    use crate::features::structural_problems;
    use crate::syntax::parse_str;
    use crate::syntax::SyntaxKind;

    fn assert_sound(src: &str) {
        let problems = structural_problems(&parse_str(src).syntax);
        assert!(problems.is_empty(), "{problems:?}");
    }

    /// The shape that matters most: a node must not swallow the whitespace of
    /// the line above it. That was a real bug, and it is invisible to the
    /// round-trip test.
    #[test]
    fn a_node_never_owns_the_newline_above_it() {
        let src = "defmodule A do\n  @moduledoc \"docs\"\n  def f, do: :ok\nend\n";
        let parse = parse_str(src);
        for node in parse
            .syntax
            .descendants()
            .filter(|n| n.kind() == SyntaxKind::Attribute)
        {
            let range = node.text_range();
            let text = &src[u32::from(range.start()) as usize..u32::from(range.end()) as usize];
            assert_eq!(
                text, "@moduledoc \"docs\"",
                "an attribute owns trivia before it"
            );
            assert_eq!(
                u32::from(range.start()),
                src.find("@moduledoc").unwrap() as u32,
                "an attribute starts before its own `@`"
            );
        }
    }

    #[test]
    fn the_tree_is_structurally_sound_on_real_shapes() {
        assert_sound(concat!(
            "defmodule Outer.Inner do\n",
            "  @moduledoc \"\"\"\n  Multi-line.\n  \"\"\"\n",
            "  @behaviour GenServer\n",
            "  alias Foo.Bar, as: Baz\n",
            "  import Enum, only: [map: 1]\n",
            "  defstruct [:a, :b]\n",
            "  def run(x) when is_atom(x), do: {:ok, x}\n",
            "  def run(x), do: :error\n",
            "  defp helper(a \\\\ 1, b), do: Enum.map([a, b], &(&1 * 2))\n",
            "  defmacro __using__(_opts) do\n",
            "    quote do\n",
            "      def inside_quote, do: :hidden\n",
            "    end\n",
            "  end\n",
            "  def bits, do: <<chunk::binary-size(4) |>> rest::binary>>\n",
            "  def strings, do: [\"a #{\"b #{c}\"} d\", ~r/x/, ~S/raw/, 'charlist']\n",
            "end\n\n",
            "defmodule Second do\n",
            "  @moduledoc \"second\"\n",
            "  def f, do: Outer.Inner.run(1)\n",
            "end\n",
        ));
    }

    #[test]
    fn the_tree_is_structurally_sound_while_broken() {
        // Recovery must not produce a tree that violates the invariants,
        // because a client navigates it exactly like a whole one.
        for src in [
            "defmodule A do\n  def f do\n    case x do\n",
            "def f(\n",
            "x = \"unterminated\n",
            "[1, 2\n",
            "def f, do: %{\n",
            "case x do\n  a ->\n",
            "@doc\n",
            "fn ->\n",
        ] {
            assert_sound(src);
        }
    }
}
