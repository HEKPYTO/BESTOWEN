use std::collections::BTreeMap;

use rowan::TextRange;

use crate::semantics::{module_index, ModuleIndex, Workspace};
use crate::syntax::token::{Diagnostic, LineIndex};
use crate::syntax::SyntaxKind;

#[cfg(test)]
thread_local! {
    static IMPORT_GRAPHS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LINE_INDEXES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn import_graph(index: &ModuleIndex) -> crate::semantics::ImportGraph {
    #[cfg(test)]
    IMPORT_GRAPHS.with(|count| count.set(count.get() + 1));
    crate::semantics::ImportGraph::from_index(index)
}

fn line_index(src: &str) -> LineIndex {
    #[cfg(test)]
    LINE_INDEXES.with(|count| count.set(count.get() + 1));
    LineIndex::new(src)
}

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

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Symbol {
    pub name: String,
    pub detail: Option<String>,
    pub kind: SymbolKind,
    pub line: u32,
    pub range: TextRange,
    pub selection_range: TextRange,
    pub children: Vec<Symbol>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SymbolKind {
    Module,
    Function,
    Struct,
}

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

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Reference {
    pub location: Location,
    pub written: String,
    pub kind: ReferenceKind,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReferenceKind {
    Call,
}

pub struct ReferenceIndex {
    by_target: std::collections::HashMap<(String, String, u32), Vec<Indexed>>,
    by_file: std::collections::HashMap<String, Vec<(String, String, u32)>>,
}

struct Indexed {
    location: Location,
    written: String,
}

impl ReferenceIndex {
    pub fn build(
        files: &[(
            String,
            String,
            rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        )],
    ) -> Self {
        Self::build_with(files, &FileIndexes::build(files))
    }

    pub fn build_with(
        files: &[(
            String,
            String,
            rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        )],
        pre: &FileIndexes,
    ) -> Self {
        let written = pre.written_map();
        let hits: Vec<Vec<(String, String, u32, Indexed)>> =
            per_file(files, |i, path, src, tree| {
                let mut out = Vec::new();
                for call in call_sites(tree, None, None) {
                    let target = match call.qualifier.as_deref() {
                        Some(q) => Some(qualifier_module(q, &call, &pre.indexes[i])),
                        None => bare_owner(&pre.indexes[i], &call, pre, Some(&pre.imports[i])),
                    };
                    let Some(target) = target else { continue };
                    let arity = written
                        .get(&(target.clone(), call.name.clone(), call.arity))
                        .copied()
                        .unwrap_or(call.arity);
                    let start = u32::from(call.range.start());
                    let end = start + u32::try_from(call.name.len()).unwrap_or(0);
                    out.push((
                        target,
                        call.name.clone(),
                        arity,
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

    pub fn add_file(
        &mut self,
        path: &str,
        src: &str,
        tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        index: &crate::semantics::ModuleIndex,
        defines: &FileIndexes,
    ) {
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
                Some(q) => Some(index.resolve_qualified_at(call.range, q)),
                None => bare_owner(index, &call, defines, imports),
            };
            let Some(target) = target else { continue };
            let arity = defines
                .written_arity(&target, &call.name, call.arity)
                .unwrap_or(call.arity);
            mine.push((target.clone(), call.name.clone(), arity));
            let start = u32::from(call.range.start());
            let end = start + u32::try_from(call.name.len()).unwrap_or(0);
            self.by_target
                .entry((target, call.name.clone(), arity))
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

fn bare_owner(
    caller: &crate::semantics::ModuleIndex,
    call: &CallSite,
    defines: &FileIndexes,
    imports: Option<&crate::semantics::ImportGraph>,
) -> Option<String> {
    let (name, arity) = (call.name.as_str(), call.arity);
    let here = crate::semantics::nearest_module_of(call.range, caller)?;
    if defines.defines(&here, name, arity) {
        return Some(here);
    }
    let imports = imports?;
    imports
        .imports_of(&here)
        .iter()
        .rev()
        .find(|e| {
            matches!(
                e.kind,
                crate::semantics::DirectiveKind::Import | crate::semantics::DirectiveKind::Use
            ) && e.allows(name, arity)
                && defines.defines(&e.target, name, arity)
        })
        .map(|e| e.target.clone())
}

#[derive(Clone, Debug)]
pub struct CallSite {
    pub name: String,
    pub arity: u32,
    pub qualifier: Option<String>,
    pub range: TextRange,
}

pub fn owns_module(index: &ModuleIndex, module: &str) -> bool {
    index.declares(module)
}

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

    let in_typespec_attribute = attribute_tokens(tree);

    for (i, token) in tokens.iter().enumerate() {
        if token.kind() != SyntaxKind::Identifier || name.is_some_and(|want| token.text() != want) {
            continue;
        }
        if in_typespec_attribute.contains(&u32::from(token.text_range().start())) {
            continue;
        }
        if is_definition_keyword(
            tokens
                .get(i.wrapping_sub(1))
                .map(|t| t.text())
                .unwrap_or(""),
        ) {
            continue;
        }
        if tokens
            .get(i.wrapping_sub(1))
            .is_some_and(|t| t.kind() == SyntaxKind::At)
        {
            continue;
        }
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
        let next_is_call = tokens
            .get(i + 1)
            .is_some_and(|t| t.kind() == SyntaxKind::LParen);
        let piped = piped_before(&tokens, i, qualifier.is_some())
            && !(next_is_call && call_is_chained(&tokens, i + 1));
        let found: u32 = if next_is_call {
            match call_arity(&tokens[i + 1]) {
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

fn call_is_chained(
    tokens: &[rowan::SyntaxToken<crate::syntax::kind::Bestowen>],
    open: usize,
) -> bool {
    let mut depth = 0i32;
    for (i, token) in tokens.iter().enumerate().skip(open) {
        match token.kind() {
            SyntaxKind::LParen
            | SyntaxKind::LBracket
            | SyntaxKind::LCurly
            | SyntaxKind::LBitstring => depth += 1,
            SyntaxKind::RParen
            | SyntaxKind::RBracket
            | SyntaxKind::RCurly
            | SyntaxKind::RBitstring => {
                depth -= 1;
                if depth == 0 {
                    return tokens
                        .get(i + 1)
                        .is_some_and(|t| t.kind() == SyntaxKind::Dot);
                }
            }
            _ => {}
        }
    }
    false
}

fn call_arity(open: &rowan::SyntaxToken<crate::syntax::kind::Bestowen>) -> Option<u32> {
    // Count arguments over the tokens under the node owning the call's
    // opening paren (a Call node for qualified calls). Subtrees whose
    // commas are internal -- a case or with block, a keyword pair, a
    // capture -- are pruned, so their commas never separate arguments.
    // Other child nodes are walked through: a bracket access such as
    // `opts[:x]` is a Call node here and the parser folds the following
    // arguments into it, so its top-level commas are this call's
    // separators, as are the commas after a comprehension's do block.
    // Commas inside a for/with header, before its do, are suppressed.
    // Trailing keyword pairs collapse into the single keyword-list
    // argument.
    let parent = open.parent()?;
    let mut walk = ArityWalk::default();
    walk_node(&parent, open.text_range(), &mut walk)
}

#[derive(Default)]
struct ArityWalk {
    depth: i32,
    started: bool,
    args: u32,
    segment: bool,
    segment_is_keyword: bool,
    keyword_run: bool,
    header_pending: bool,
    last_kind: Option<SyntaxKind>,
    last_text: String,
}

impl ArityWalk {
    fn mark(&mut self, keyword: bool) {
        if !self.segment {
            self.segment_is_keyword = keyword;
            self.segment = true;
        }
    }

    fn finish_segment(&mut self) {
        if self.segment && !(self.segment_is_keyword && self.keyword_run) {
            self.args += 1;
        }
        if self.segment {
            self.keyword_run = self.segment_is_keyword;
        }
        self.segment = false;
        self.segment_is_keyword = false;
        self.header_pending = false;
    }

    fn on_token(
        &mut self,
        token: &rowan::SyntaxToken<crate::syntax::kind::Bestowen>,
        open_range: rowan::TextRange,
    ) -> Option<u32> {
        if token.kind().is_trivia() {
            return None;
        }
        let kind = token.kind();
        let mut done = None;
        if !self.started {
            if kind == SyntaxKind::LParen && token.text_range() == open_range {
                self.started = true;
                self.depth = 1;
            }
        } else {
            match kind {
                SyntaxKind::LParen
                | SyntaxKind::LBracket
                | SyntaxKind::LCurly
                | SyntaxKind::LBitstring => {
                    self.mark(false);
                    self.depth += 1;
                }
                SyntaxKind::RParen
                | SyntaxKind::RBracket
                | SyntaxKind::RCurly
                | SyntaxKind::RBitstring => {
                    self.depth -= 1;
                    if self.depth == 0 {
                        self.finish_segment();
                        done = Some(self.args);
                    } else {
                        self.mark(false);
                    }
                }
                SyntaxKind::Comma if self.depth == 1 => {
                    if !self.header_pending {
                        self.finish_segment();
                    }
                }
                _ => self.mark(false),
            }
        }
        self.last_kind = Some(kind);
        self.last_text = token.text().to_string();
        done
    }
}

fn walk_node(
    node: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    open_range: rowan::TextRange,
    walk: &mut ArityWalk,
) -> Option<u32> {
    for element in node.children_with_tokens() {
        match element {
            rowan::SyntaxElement::Node(child) => {
                if walk.started {
                    if arity_pruned(&child, walk) {
                        walk.mark(child.kind() == SyntaxKind::KeywordPair);
                        if walk.header_pending && contains_do(&child) {
                            walk.header_pending = false;
                        }
                        if let Some(last) = last_token(&child) {
                            // A pruned node can absorb the comma separating
                            // this argument from the next one; that comma
                            // is this call's separator too. While a header
                            // is still waiting for its do, a trailing
                            // comma is a generator separator.
                            if walk.depth == 1
                                && !walk.header_pending
                                && last.kind() == SyntaxKind::Comma
                            {
                                walk.finish_segment();
                            }
                            walk.last_kind = Some(last.kind());
                            walk.last_text = last.text().to_string();
                        }
                    } else {
                        if child.kind() == SyntaxKind::Call
                            && walk.last_kind == Some(SyntaxKind::Identifier)
                            && matches!(walk.last_text.as_str(), "for" | "with")
                        {
                            walk.header_pending = true;
                        }
                        if let Some(args) = walk_node(&child, open_range, walk) {
                            return Some(args);
                        }
                    }
                }
            }
            rowan::SyntaxElement::Token(token) => {
                if let Some(args) = walk.on_token(&token, open_range) {
                    return Some(args);
                }
            }
        }
    }
    None
}

fn arity_pruned(node: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>, walk: &ArityWalk) -> bool {
    match node.kind() {
        SyntaxKind::Block
        | SyntaxKind::KeywordPair
        | SyntaxKind::CaptureExpr
        | SyntaxKind::Quote => true,
        SyntaxKind::Call => {
            let first = first_token(node);
            let header = walk.last_kind == Some(SyntaxKind::Identifier)
                && matches!(walk.last_text.as_str(), "for" | "with");
            // for/with header calls are walked through with their commas
            // suppressed until the do; pruning them would hide the comma
            // separating this argument from a following one.
            !header
                && (first.is_some_and(|t| matches!(t.kind(), SyntaxKind::Fn | SyntaxKind::Dot))
                    || node.children().any(|child| {
                        child.kind() == SyntaxKind::Block
                            || (child.kind() == SyntaxKind::KeywordPair
                                && first_token(&child).is_some_and(|t| t.text() == "do:"))
                    }))
        }
        _ => false,
    }
}

fn first_token(
    node: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
) -> Option<rowan::SyntaxToken<crate::syntax::kind::Bestowen>> {
    node.children_with_tokens()
        .filter_map(|e| e.into_token())
        .find(|t| !t.kind().is_trivia())
}

fn last_token(
    node: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
) -> Option<rowan::SyntaxToken<crate::syntax::kind::Bestowen>> {
    node.descendants_with_tokens()
        .filter_map(|e| e.into_token())
        .filter(|t| !t.kind().is_trivia())
        .last()
}

fn contains_do(node: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>) -> bool {
    node.descendants().any(|n| {
        n.kind() == SyntaxKind::Block
            || (n.kind() == SyntaxKind::KeywordPair
                && first_token(&n).is_some_and(|t| t.text() == "do:"))
    })
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Hover {
    pub signature: String,
    pub documentation: Option<String>,
}

pub fn hover_for(index: &ModuleIndex, module: &str, name: &str, arity: u32) -> Option<Hover> {
    let def = index.find(module, name, arity)?;
    let first_doc_line = def.doc.as_deref().and_then(first_doc_line);
    Some(Hover {
        signature: def.qualified_signature(module),
        documentation: first_doc_line,
    })
}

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
    out.sort_by_key(|d| (d.start, d.end));
    out
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LocatedDiagnostic {
    pub line: u32,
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

pub fn semantic_diagnostics(
    workspace: &Workspace,
    files: &[(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
) -> Vec<(String, LocatedDiagnostic)> {
    let indexes: Vec<crate::semantics::ModuleIndex> =
        per_file(files, |_, _, src, tree| module_index(tree, src));
    let facts = WorkspaceFacts::of(&indexes);
    semantic_diagnostics_for(workspace, files, &indexes, &facts, None)
}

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

pub struct WorkspaceFacts {
    pub defines: std::collections::HashSet<(String, String, u32)>,
    pub macro_derived: std::collections::HashSet<String>,
    pub types: std::collections::HashSet<(String, String)>,
}

pub struct Revalidation {
    pub findings: Vec<LocatedDiagnostic>,
    pub whole_workspace: bool,
}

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
                if module.has_defexception {
                    defines.insert((module.name.clone(), "exception".to_string(), 1));
                }
                if module.struct_declarations > 0 {
                    defines.insert((module.name.clone(), "__struct__".to_string(), 0));
                }
                let owns_use = index.directives.iter().any(|d| {
                    d.kind == crate::semantics::DirectiveKind::Use
                        && nearest_module(index, d.range).as_deref() == Some(module.name.as_str())
                });
                let generates = module.has_unquote_def
                    || module.has_defrecord
                    || module.has_function_from_string_or_file
                    || module.has_defprotocol
                    || module.has_defimpl;
                if owns_use || generates {
                    macro_derived.insert(module.name.clone());
                }
            }
            for attr in &index.attributes {
                if !matches!(attr.name.as_str(), "type" | "typep" | "opaque") {
                    continue;
                }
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

pub fn semantic_fingerprint(indexes: &[crate::semantics::ModuleIndex]) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    for index in indexes {
        index.modules.len().hash(&mut hasher);
        for module in &index.modules {
            module.name.hash(&mut hasher);
            module.has_defexception.hash(&mut hasher);
            module.has_unquote_def.hash(&mut hasher);
            module.has_defrecord.hash(&mut hasher);
            module.has_function_from_string_or_file.hash(&mut hasher);
            module.has_defprotocol.hash(&mut hasher);
            module.has_defimpl.hash(&mut hasher);
            module.nested.hash(&mut hasher);
            module.struct_declarations.hash(&mut hasher);
            module.defs.len().hash(&mut hasher);
            for def in &module.defs {
                def.name.hash(&mut hasher);
                def.arity.hash(&mut hasher);
                std::mem::discriminant(&def.kind).hash(&mut hasher);
            }
        }
        index.attributes.len().hash(&mut hasher);
        for attr in &index.attributes {
            attr.name.hash(&mut hasher);
            attr.value.hash(&mut hasher);
        }
        index.directives.len().hash(&mut hasher);
        for directive in &index.directives {
            std::mem::discriminant(&directive.kind).hash(&mut hasher);
            directive.target.hash(&mut hasher);
            directive.options.hash(&mut hasher);
        }
    }
    hasher.finish()
}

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

    for ((path, src, tree), index) in files.iter().zip(indexes.iter()) {
        if only.is_some_and(|paths| !paths.iter().any(|p| p == path)) {
            continue;
        }
        let lines = line_index(src);

        for module in &index.modules {
            for (i, def) in module.defs.iter().enumerate() {
                for other in &module.defs[i + 1..] {
                    if def.name == other.name
                        && def.arity == other.arity
                        && def.kind.is_exported() != other.kind.is_exported()
                    {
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

        for call in all_call_sites(tree) {
            let Some(qualifier) = call.qualifier.as_deref() else {
                continue;
            };
            let target = index.resolve_qualified_at(call.range, qualifier);
            if matches!(call.name.as_str(), "module_info" | "__info__" | "unquote")
                && matches!(call.arity, 0 | 1)
            {
                continue;
            }
            if call.arity == 0 && facts.types.contains(&(target.clone(), call.name.clone())) {
                continue;
            }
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
                        severity: Severity::Information,
                    },
                ));
            }
        }
    }

    out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.start.cmp(&b.1.start)));
    out
}

fn nearest_module(index: &ModuleIndex, offset: TextRange) -> Option<String> {
    index
        .modules
        .iter()
        .filter(|m| m.range.contains_range(offset))
        .min_by_key(|m| m.range.len())
        .map(|m| m.name.clone())
}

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
        let Some(mut arity) = call_arity(&tokens[i + 1]) else {
            continue;
        };
        if piped_before(&tokens, i, true) && !call_is_chained(&tokens, i + 1) {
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

fn piped_before(
    tokens: &[rowan::SyntaxToken<crate::syntax::kind::Bestowen>],
    i: usize,
    qualified: bool,
) -> bool {
    tokens
        .get(i.saturating_sub(if qualified { 3 } else { 1 }))
        .is_some_and(|t| t.kind() == SyntaxKind::Pipe)
}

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

pub fn site_under(
    tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    offset: u32,
) -> Option<CallSite> {
    let (token, _) = token_under(tree, offset)?;
    if token.kind() != SyntaxKind::Identifier {
        return None;
    }
    call_sites(tree, Some(token.text()), None)
        .into_iter()
        .find(|s| u32::from(s.range.start()) == u32::from(token.text_range().start()))
}

fn definition_head_under(
    pre: &FileIndexes,
    tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    offset: u32,
) -> Option<(String, String, u32)> {
    let (name_token, previous) = token_under(tree, offset)?;
    if name_token.kind() != SyntaxKind::Identifier {
        return None;
    }
    let keyword = previous?;
    if !is_definition_keyword(keyword.text()) {
        return None;
    }
    let clause = name_token
        .parent_ancestors()
        .find(|n| n.kind() == SyntaxKind::FunctionClause)?;
    let (_, written) = crate::semantics::arity_range(&clause);
    let index = pre.index_for(tree)?;
    let module = crate::semantics::nearest_module_of(name_token.text_range(), index)?;
    Some((module, name_token.text().to_string(), written))
}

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
    let at = pre.position_of(path)?;
    let (_, src, tree) = files.get(at)?;
    let lines = pre.lines.get(at)?;
    let offset = lines.offset_of(src, line, column);
    let (module, name, arity) = reference_target(files, pre, tree, offset)?;
    Some(index.references(&module, &name, arity))
}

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

pub struct Resolver<'a> {
    files: &'a [(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
    pre: &'a FileIndexes,
}

pub struct FileIndexes {
    indexes: Vec<crate::semantics::ModuleIndex>,
    imports: Vec<crate::semantics::ImportGraph>,
    lines: Vec<LineIndex>,
    by_tree: std::collections::HashMap<usize, usize>,
    by_path: std::collections::HashMap<String, usize>,
    defines: std::collections::HashMap<
        String,
        std::collections::HashMap<String, std::collections::HashMap<u32, FileSet>>,
    >,
}

type FileSet = std::collections::BTreeSet<usize>;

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
    pub fn replace(
        &mut self,
        at: usize,
        index: crate::semantics::ModuleIndex,
        tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
        src: &str,
    ) {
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

    pub fn all_indexes(&self) -> &Self {
        self
    }

    pub fn all(&self) -> &[crate::semantics::ModuleIndex] {
        &self.indexes
    }

    pub fn index_for(
        &self,
        tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    ) -> Option<&crate::semantics::ModuleIndex> {
        let at = *self.by_tree.get(&tree_key(tree))?;
        self.indexes.get(at)
    }

    pub fn position_of(&self, path: &str) -> Option<usize> {
        self.by_path.get(path).copied()
    }

    pub fn lines_of(&self, path: &str) -> Option<&LineIndex> {
        let at = self.position_of(path)?;
        self.lines.get(at)
    }

    pub fn imports_for(&self, path: &str) -> Option<&crate::semantics::ImportGraph> {
        let at = self.position_of(path)?;
        self.imports.get(at)
    }

    pub fn defines(&self, module: &str, name: &str, arity: u32) -> bool {
        self.defines
            .get(module)
            .and_then(|names| names.get(name))
            .is_some_and(|arities| arities.contains_key(&arity))
    }

    pub fn written_arity(&self, module: &str, name: &str, arity: u32) -> Option<u32> {
        let mut best: Option<u32> = None;
        for index in &self.indexes {
            if let Some(m) = index.module(module) {
                for def in m.defs.iter().filter(|d| d.name == name && d.arity == arity) {
                    let top = m
                        .defs
                        .iter()
                        .filter(|d| d.name == name && d.range == def.range)
                        .map(|d| d.arity)
                        .max();
                    best = best.max(top);
                }
            }
        }
        best
    }

    pub fn written_map(&self) -> std::collections::HashMap<(String, String, u32), u32> {
        let mut groups: std::collections::HashMap<(String, String, u32, u32), u32> =
            std::collections::HashMap::new();
        for index in &self.indexes {
            for m in &index.modules {
                for d in &m.defs {
                    let key = (
                        m.name.clone(),
                        d.name.clone(),
                        u32::from(d.range.start()),
                        u32::from(d.range.end()),
                    );
                    let seen = groups.entry(key).or_insert(0);
                    *seen = (*seen).max(d.arity);
                }
            }
        }
        let mut out = std::collections::HashMap::new();
        for index in &self.indexes {
            for m in &index.modules {
                for d in &m.defs {
                    let key = (
                        m.name.clone(),
                        d.name.clone(),
                        u32::from(d.range.start()),
                        u32::from(d.range.end()),
                    );
                    if let Some(top) = groups.get(&key) {
                        out.insert((m.name.clone(), d.name.clone(), d.arity), *top);
                    }
                }
            }
        }
        out
    }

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

    fn caller_index(&self, from_file: &str) -> Option<&crate::semantics::ModuleIndex> {
        let at = self.pre.position_of(from_file)?;
        self.pre.indexes.get(at)
    }

    pub fn goto(&self, call: &CallSite, from_file: &str) -> Option<Definition> {
        let caller = self.caller_index(from_file)?;
        let imports = self.pre.imports_for(from_file);
        for module in candidate_modules(caller, call, imports) {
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
        for module in candidate_modules(caller, site, imports) {
            if self.pre.defines(&module, &site.name, site.arity) {
                let written = self
                    .pre
                    .written_arity(&module, &site.name, site.arity)
                    .unwrap_or(site.arity);
                return Some((module, site.name.clone(), written));
            }
        }
        None
    }
}

fn tree_key(tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>) -> usize {
    std::ptr::from_ref(tree.green()) as usize
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Definition {
    pub module: String,
    pub location: Location,
}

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
    caller.resolve_qualified_at(call.range, qualifier)
}

pub fn candidate_modules(
    caller: &crate::semantics::ModuleIndex,
    call: &CallSite,
    imports: Option<&crate::semantics::ImportGraph>,
) -> Vec<String> {
    if let Some(qualifier) = call.qualifier.as_deref() {
        return vec![qualifier_module(qualifier, call, caller)];
    }

    let mut out: Vec<String> = Vec::new();
    if let Some(here) = crate::semantics::nearest_module_of(call.range, caller) {
        out.push(here.clone());
        for edge in imports.map(|g| g.imports_of(&here)).unwrap_or_default() {
            // Require alone does not bind bare calls; only Import and Use do.
            if matches!(
                edge.kind,
                crate::semantics::DirectiveKind::Import | crate::semantics::DirectiveKind::Use
            ) && edge.allows(&call.name, call.arity)
                && !out.contains(&edge.target)
            {
                out.push(edge.target.clone());
            }
        }
    }
    out
}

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

        let indexes: Vec<_> = files
            .iter()
            .map(|(_, src, tree)| module_index(tree, src))
            .collect();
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

        let alias_x = "defmodule A do\n  alias Foo.Bar, as: X\n  def f, do: :ok\nend\n";
        let alias_y = "defmodule A do\n  alias Foo.Bar, as: Y\n  def f, do: :ok\nend\n";
        assert_ne!(
            at(alias_x),
            at(alias_y),
            "an alias rename changes what the short name resolves to"
        );
    }

    #[test]
    fn defexception_and_defstruct_move_the_fingerprint_apart() {
        let at = |src: &str| {
            let tree = parse_str(src).syntax;
            semantic_fingerprint(&[crate::semantics::module_index(&tree, src)])
        };
        let exception = "defmodule A do\n  defexception message: \"boom\"\nend\n";
        let strukt = "defmodule A do\n  defstruct message: \"boom\"\nend\n";
        assert_ne!(
            at(exception),
            at(strukt),
            "defexception defines exception/1; defstruct does not"
        );
    }

    #[test]
    fn every_generation_flag_moves_the_fingerprint() {
        let at = |src: &str| {
            let tree = parse_str(src).syntax;
            semantic_fingerprint(&[crate::semantics::module_index(&tree, src)])
        };
        let base = at("defmodule A do\n  def f(x), do: x\nend\n");
        for (what, src) in [
            (
                "a skipped unquote def",
                "defmodule A do\n  for g2 in [:g] do\n    def unquote(g2)(x), do: x\n  end\n  def f(x), do: x\nend\n",
            ),
            (
                "defrecord",
                "defmodule A do\n  import Record\n  defrecord :ping, [:a]\n  def f(x), do: x\nend\n",
            ),
            (
                "function_from_string",
                "defmodule A do\n  EEx.function_from_string(:def, :g, \"x\", [])\n  def f(x), do: x\nend\n",
            ),
            (
                "function_from_file",
                "defmodule A do\n  EEx.function_from_file(:def, :g, \"x.eex\", [])\n  def f(x), do: x\nend\n",
            ),
        ] {
            assert_ne!(at(src), base, "{what} generates functions; it must move the fingerprint");
        }
        assert_ne!(
            at("defprotocol A do\n  def f(x)\nend\n"),
            at("defmodule A do\n  def f(x), do: x\nend\n"),
            "defprotocol generates impl_for/__protocol__; it must move the fingerprint"
        );
        assert_ne!(
            at("defimpl A, for: B do\n  def f(x), do: x\nend\n"),
            at("defmodule A.B do\n  def f(x), do: x\nend\n"),
            "a defimpl module must move the fingerprint"
        );
    }

    #[test]
    fn a_syntactically_nested_module_moves_the_fingerprint() {
        let src = "defmodule Outer.Inner do\n  def f(x), do: x\nend\n";
        let tree = parse_str(src).syntax;
        let base_index = crate::semantics::module_index(&tree, src);
        assert!(
            !base_index.modules[0].nested,
            "a dotted top-level module is not syntactically nested"
        );
        let mut nested_index = base_index.clone();
        nested_index.modules[0].nested = true;
        assert_ne!(
            semantic_fingerprint(&[base_index]),
            semantic_fingerprint(&[nested_index]),
            "syntactic nesting changes what a short qualifier resolves to"
        );
    }

    #[test]
    fn the_fingerprint_moves_only_when_the_workspace_moves() {
        let base = "defmodule A do\n  def f(x), do: x\n  def g(x), do: x\nend\n";
        let at = |src: &str| {
            let tree = parse_str(src).syntax;
            semantic_fingerprint(&[crate::semantics::module_index(&tree, src)])
        };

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

        let uses = "defmodule A do\n  use Repo\n  def f(x), do: x\n  def g(x), do: x\nend\n";
        assert_ne!(
            at(base),
            at(uses),
            "adding a `use` must move the fingerprint"
        );
    }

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

        let edited = "defmodule Shared do\n  def from_first(x), do: x\nend\n";
        let tree = parse_str(edited).syntax;
        let index = module_index(&tree, edited);
        pre.replace(0, index, &tree, edited);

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

    #[test]
    fn the_import_graph_is_built_once_per_file() {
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

        let before = IMPORT_GRAPHS.with(|c| c.get());
        let index = ReferenceIndex::build_with(&files, &pre);
        let rebuilt = IMPORT_GRAPHS.with(|c| c.get()) - before;
        assert_eq!(
            rebuilt, 0,
            "the import graph was rebuilt while resolving call sites"
        );

        assert_eq!(index.references("Helper", "shared", 1).len(), 4);
    }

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
        assert_eq!(sites.len(), 1, "exactly `run(1)` in the body");
    }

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
    fn a_chained_receiver_does_not_take_the_pipe_argument() {
        let src = "defmodule A do\n  def go(x), do: x |> Phoenix.json_library().decode!()\nend\n";
        let sites = call_sites(&tree_of(src), Some("json_library"), Some(0));
        assert_eq!(sites.len(), 1, "{sites:?}");
        assert_eq!(sites[0].arity, 0);
    }

    #[test]
    fn a_qualified_call_carries_its_qualifier() {
        let src = "defmodule A do\n  def go, do: Enum.map(list, & &1)\nend\n";
        let sites = call_sites(&tree_of(src), Some("map"), Some(2));
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].qualifier.as_deref(), Some("Enum"));
    }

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

    fn target_at(src: &str, at: u32) -> Option<(String, String, u32)> {
        let files = vec![("math.ex".to_string(), src.to_string(), tree_of(src))];
        let pre = FileIndexes::build(&files);
        reference_target(&files, &pre, &files[0].2, at)
    }

    fn nth(src: &str, needle: &str, n: usize) -> u32 {
        src.match_indices(needle)
            .nth(n)
            .unwrap_or_else(|| panic!("{needle:?} does not appear {n} time(s) in {src:?}"))
            .0 as u32
    }

    #[test]
    fn a_definition_name_resolves_to_its_own_definition() {
        let src = "defmodule Math do\n  def add(a, b), do: a + b\nend\n";
        assert_eq!(
            target_at(src, nth(src, "add", 0)),
            Some(("Math".to_string(), "add".to_string(), 2)),
            "the cursor is on the name of `def add(a, b)`"
        );
    }

    #[test]
    fn a_call_resolves_to_the_called_function() {
        let src = "defmodule Math do\n  def add(a, b), do: a + b\nend\n\ndefmodule Caller do\n  def add(a, b), do: a + b\n  def go, do: Math.add(1, 2)\nend\n";
        assert_eq!(
            target_at(src, nth(src, "add", 2)),
            Some(("Math".to_string(), "add".to_string(), 2)),
            "the cursor is on the call `Math.add(1, 2)`, not on `Caller.add/2`"
        );
    }

    #[test]
    fn a_second_clause_resolves_to_its_own_arity() {
        let src = "defmodule Math do\n  def add(a), do: a\n  def add(a, b), do: a + b\nend\n";
        assert_eq!(
            target_at(src, nth(src, "add", 1)),
            Some(("Math".to_string(), "add".to_string(), 2)),
            "the cursor is on the name of the second clause"
        );
    }

    #[test]
    fn a_default_argument_resolves_to_the_arity_as_written() {
        let src = "defmodule Math do\n  def sub(a, b \\\\ 1), do: a - b\nend\n";
        assert_eq!(
            target_at(src, nth(src, "sub", 0)),
            Some(("Math".to_string(), "sub".to_string(), 2)),
            "the cursor is on the name of `def sub(a, b \\\\ 1)`"
        );
    }

    #[test]
    fn a_delegate_resolves_to_the_delegating_module() {
        let src = "defmodule Math do\n  defdelegate foo(a), to: Bar\nend\n";
        assert_eq!(
            target_at(src, nth(src, "foo", 0)),
            Some(("Math".to_string(), "foo".to_string(), 1)),
            "the cursor is on the name of `defdelegate foo(a), to: Bar`"
        );
    }

    #[test]
    fn an_ordinary_identifier_resolves_to_nothing() {
        let src = "defmodule Math do\n  def add(a, b), do: a + b\nend\n";
        assert_eq!(
            target_at(src, nth(src, "a, b", 0)),
            None,
            "the cursor is on the parameter `a`"
        );
    }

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
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].location.file, "lib.ex");
    }

    #[test]
    fn a_bare_call_inside_a_defimpl_resolves_to_that_impl() {
        let src = "defimpl Inspect, for: First do\n  def inspect(v), do: v\nend\n\ndefimpl Inspect, for: Second do\n  defp helper(v), do: v\n  def run(v), do: helper(v)\nend\n";
        let files = vec![("inspect.ex".to_string(), src.to_string(), tree_of(src))];
        let tree = &files[0].2;
        let offset = src.rfind("helper(v)").unwrap() as u32;
        let site = site_under(tree, offset).expect("a call site");
        let pre = FileIndexes::build(&files);
        assert_eq!(
            Resolver::with_indexes(&files, &pre).target(tree, &site),
            Some(("Inspect.Second".to_string(), "helper".to_string(), 1)),
            "a bare call resolves to the defimpl it sits in, not the first impl of the protocol"
        );
        assert!(
            Resolver::with_indexes(&files, &pre)
                .goto(&site, "inspect.ex")
                .is_some(),
            "goto-definition finds helper/1 in the second impl"
        );
        let refs = ReferenceIndex::build(&files).references("Inspect.Second", "helper", 1);
        assert_eq!(refs.len(), 1, "the bare call is indexed under its own impl");
    }

    #[test]
    fn a_lexically_nested_short_name_resolves_to_the_nested_module() {
        let src = "defmodule Inner do\n  def f(x), do: x\nend\n\ndefmodule Outer do\n  defmodule Inner do\n    def f, do: 1\n  end\n  def g, do: Inner.f()\nend\n";
        let at = src.find("Inner.f()").unwrap() as u32 + 6;
        assert_eq!(
            target_at(src, at),
            Some(("Outer.Inner".to_string(), "f".to_string(), 0)),
            "Inner.f() inside Outer means Outer.Inner.f/0"
        );
        let files = vec![("outer.ex".to_string(), src.to_string(), tree_of(src))];
        let refs = ReferenceIndex::build(&files).references("Outer.Inner", "f", 0);
        assert_eq!(
            refs.len(),
            1,
            "the qualified call is indexed under Outer.Inner"
        );
    }

    #[test]
    fn a_short_name_matching_the_enclosing_tail_is_not_the_enclosing_module() {
        let logger = "defmodule Logger do\n  def log(a, b), do: a\nend\n";
        let caller = "defmodule Absinthe.Logger do\n  def go, do: Logger.log(1, 2)\nend\n";
        let files = vec![
            ("logger.ex".to_string(), logger.to_string(), tree_of(logger)),
            ("caller.ex".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let index = ReferenceIndex::build(&files);
        assert_eq!(
            index.references("Logger", "log", 2).len(),
            1,
            "top-level Logger.log/2 keeps its caller inside Absinthe.Logger"
        );
        assert!(
            index.references("Absinthe.Logger", "log", 2).is_empty(),
            "the enclosing module is not its own nested Logger"
        );
        let nested =
            "defmodule Outer do\n  defmodule Inner do\n    def f, do: 1\n  end\n  def g, do: Inner.f()\nend\n";
        let files = vec![("outer.ex".to_string(), nested.to_string(), tree_of(nested))];
        assert_eq!(
            ReferenceIndex::build(&files)
                .references("Outer.Inner", "f", 0)
                .len(),
            1,
            "a genuine nested Inner.f() still resolves to Outer.Inner"
        );
    }

    #[test]
    fn a_router_defined_inside_a_test_resolves_its_self_and_descendant_calls() {
        let src = "defmodule PipelineTest do\n  test \"pipe_through\" do\n    defmodule PassThroughRouter do\n      def push_stack(conn, value), do: conn\n      def function_plug(conn, opts), do: PassThroughRouter.push_stack(conn, opts)\n      defmodule ModulePlug do\n        def call(conn, opts), do: PassThroughRouter.push_stack(conn, opts)\n      end\n    end\n  end\nend\n";
        let files = vec![(
            "pipeline_test.exs".to_string(),
            src.to_string(),
            tree_of(src),
        )];
        let index = ReferenceIndex::build(&files);
        assert_eq!(
            index
                .references("PipelineTest.PassThroughRouter", "push_stack", 2)
                .len(),
            2,
            "the self call and the ModulePlug call both land on the nested router"
        );
        assert!(
            index
                .references("PassThroughRouter", "push_stack", 2)
                .is_empty(),
            "no top-level PassThroughRouter takes these calls"
        );
    }

    #[test]
    fn stream_resource_inside_a_nested_defimpl_resolves_to_top_level_stream() {
        let stream = "defmodule Stream do\n  def resource(a, b, c), do: {a, b, c}\nend\n";
        let caller = "defmodule File.Stream do\n  defimpl Enumerable do\n    def reduce(s, acc, fun), do: Stream.resource(s, acc, fun)\n  end\nend\n";
        let files = vec![
            ("stream.ex".to_string(), stream.to_string(), tree_of(stream)),
            (
                "file_stream.ex".to_string(),
                caller.to_string(),
                tree_of(caller),
            ),
        ];
        let index = ReferenceIndex::build(&files);
        assert_eq!(
            index.references("Stream", "resource", 3).len(),
            1,
            "Stream.resource/3 inside File.Stream.Enumerable is top-level Stream"
        );
        assert!(
            index.references("File.Stream", "resource", 3).is_empty(),
            "the ancestor File.Stream is not the target of Stream.resource/3"
        );
    }

    #[test]
    fn a_short_name_matching_an_ancestor_module_is_not_that_ancestor() {
        let nested = "defmodule Stream do\n  def resource(a, b, c), do: {a, b, c}\nend\n\ndefmodule File.Stream do\n  def resource(a, b, c), do: {a, b, c}\n  defmodule Enumerable do\n    def reduce(s, acc, fun), do: Stream.resource(s, acc, fun)\n  end\nend\n";
        let files = vec![(
            "file_stream.ex".to_string(),
            nested.to_string(),
            tree_of(nested),
        )];
        let index = ReferenceIndex::build(&files);
        assert_eq!(
            index.references("Stream", "resource", 3).len(),
            1,
            "Stream.resource/3 inside File.Stream.Enumerable is top-level Stream, not the ancestor"
        );
        assert!(
            index.references("File.Stream", "resource", 3).is_empty(),
            "a short name matching an ancestor does not resolve to that ancestor"
        );
    }

    #[test]
    fn a_fully_qualified_descendant_call_inside_its_outer_still_resolves() {
        let nested = "defmodule Outer do\n  defmodule Inner do\n    def f, do: 1\n  end\n  def g, do: Outer.Inner.f()\nend\n";
        let files = vec![("outer.ex".to_string(), nested.to_string(), tree_of(nested))];
        assert_eq!(
            ReferenceIndex::build(&files)
                .references("Outer.Inner", "f", 0)
                .len(),
            1,
            "Outer.Inner.f/0 inside Outer still resolves to Outer.Inner"
        );
    }

    #[test]
    fn a_call_below_a_defaulted_arity_resolves_to_the_written_arity() {
        let src = "defmodule A do\n  def f(x, y \\\\ 0), do: x\n  def g, do: A.f(1)\nend\n";
        assert_eq!(
            target_at(src, nth(src, "f(1)", 0)),
            Some(("A".to_string(), "f".to_string(), 2)),
            "A.f/1 is the defaulted f/2 as written"
        );
        let files = vec![("a.ex".to_string(), src.to_string(), tree_of(src))];
        let refs = ReferenceIndex::build(&files).references("A", "f", 2);
        assert_eq!(
            refs.len(),
            1,
            "references from the f/2 head include the f/1 call"
        );
    }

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

        let pre = FileIndexes::build(&files);
        assert_eq!(
            Resolver::with_indexes(&files, &pre).target(tree, &site),
            None,
            "`Second` never imported Helper, so `shared/1` has no target"
        );

        let index = crate::semantics::module_index(tree, &files[1].1);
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
    fn a_bare_call_falls_through_to_a_use_imported_macro() {
        let helper = "defmodule Helper do\n  defmacro shared(x), do: x\nend\n";
        let caller = "defmodule Caller do\n  use Helper\n  def go(x), do: shared(x)\nend\n";
        let files = vec![
            ("helper.ex".to_string(), helper.to_string(), tree_of(helper)),
            ("caller.ex".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let tree = &files[1].2;
        let offset = caller.find("shared").unwrap() as u32;
        let site = site_under(tree, offset).expect("a call site");
        let pre = FileIndexes::build(&files);
        assert_eq!(
            Resolver::with_indexes(&files, &pre).target(tree, &site),
            Some(("Helper".to_string(), "shared".to_string(), 1)),
            "a bare macro call resolves through use"
        );
        let refs = ReferenceIndex::build(&files).references("Helper", "shared", 1);
        assert_eq!(refs.len(), 1);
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
    fn a_bare_call_through_require_does_not_resolve_but_the_qualified_call_does() {
        let lib = "defmodule Target do\n  def field(q, x), do: {q, x}\nend\n";
        let caller = "defmodule Caller do\n  require Target\n  def go(q, x), do: field(q, x)\n  def qualified(q, x), do: Target.field(q, x)\nend\n";
        let files = vec![
            ("lib.ex".to_string(), lib.to_string(), tree_of(lib)),
            ("caller.ex".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let bare = call_sites(&tree_of(caller), Some("field"), Some(2))
            .into_iter()
            .find(|s| s.qualifier.is_none())
            .expect("a bare field call site");
        let qualified = call_sites(&tree_of(caller), Some("field"), Some(2))
            .into_iter()
            .find(|s| s.qualifier.as_deref() == Some("Target"))
            .expect("a qualified field call site");
        assert_eq!(
            goto_definition(&files, &bare, "caller.ex"),
            None,
            "require alone does not bind bare calls"
        );
        let found = goto_definition(&files, &qualified, "caller.ex").expect("no definition");
        assert_eq!(found.module, "Target");
        let refs = ReferenceIndex::build(&files).references("Target", "field", 2);
        assert_eq!(
            refs.len(),
            1,
            "definition and references agree: only the qualified site is a reference"
        );
        assert_eq!(refs[0].location.file, "caller.ex");
    }

    #[test]
    fn import_and_use_still_bind_bare_calls() {
        let lib = "defmodule Target do\n  def field(q, x), do: {q, x}\nend\n";
        for directive in ["import Target", "use Target"] {
            let caller = format!(
                "defmodule Caller do\n  {directive}\n  def go(q, x), do: field(q, x)\nend\n"
            );
            let files = vec![
                ("lib.ex".to_string(), lib.to_string(), tree_of(lib)),
                ("caller.ex".to_string(), caller.clone(), tree_of(&caller)),
            ];
            let site = call_sites(&tree_of(&caller), Some("field"), Some(2)).remove(0);
            let found = goto_definition(&files, &site, "caller.ex")
                .unwrap_or_else(|| panic!("{directive} must bind the bare call"));
            assert_eq!(found.module, "Target", "{directive}");
            let refs = ReferenceIndex::build(&files).references("Target", "field", 2);
            assert_eq!(refs.len(), 1, "{directive}: one reference");
            assert_eq!(refs[0].location.file, "caller.ex");
        }
    }

    #[test]
    fn a_require_as_call_agrees_between_definition_and_references() {
        let lib = "defmodule Lib.Utils do\n  def validate_in(a, b, c, d), do: :ok\nend\n";
        let caller = "defmodule Caller do\n  require Lib.Utils, as: Utils\n  def go(a, b, c, d), do: Utils.validate_in(a, b, c, d)\nend\n";
        let files = vec![
            ("utils.ex".to_string(), lib.to_string(), tree_of(lib)),
            ("caller.ex".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let site = call_sites(&tree_of(caller), Some("validate_in"), Some(4)).remove(0);
        assert_eq!(site.qualifier.as_deref(), Some("Utils"));
        let found = goto_definition(&files, &site, "caller.ex").expect("no definition");
        assert_eq!(found.module, "Lib.Utils");
        assert_eq!(found.location.file, "utils.ex");
        let refs = ReferenceIndex::build(&files).references("Lib.Utils", "validate_in", 4);
        assert_eq!(refs.len(), 1, "the require-as call site is a reference");
        assert_eq!(refs[0].location.file, "caller.ex");
        let pre = FileIndexes::build(&files);
        let target = Resolver::with_indexes(&files, &pre).target(&files[1].2, &site);
        assert_eq!(
            target,
            Some(("Lib.Utils".to_string(), "validate_in".to_string(), 4))
        );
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
    fn a_def_and_defdelegate_are_clauses_not_duplicates() {
        let (ws, files) = workspace_of(&[(
            "a.ex",
            "defmodule A do\n  def run(x), do: x\n  defdelegate run(x), to: Other\nend\n",
        )]);
        assert!(
            semantic_diagnostics(&ws, &files).is_empty(),
            "def and defdelegate clauses of one function are not duplicates"
        );
    }

    #[test]
    fn a_definition_inside_quote_is_not_a_module_definition() {
        let (ws, files) = workspace_of(&[(
            "a.ex",
            "defmodule A do\n  quote do\n    def run(x), do: x\n  end\n  def run(x), do: x\nend\n",
        )]);
        assert!(
            semantic_diagnostics(&ws, &files).is_empty(),
            "a def inside quote generates code and is not a module definition"
        );
    }

    #[test]
    fn a_for_generated_unquote_definition_is_not_a_module_definition() {
        let (ws, files) = workspace_of(&[(
            "a.ex",
            "defmodule A do\n  for verb <- [:get] do\n    defmacro unquote(verb)(path), do: path\n  end\n  def run(x), do: x\nend\n",
        )]);
        assert!(
            semantic_diagnostics(&ws, &files).is_empty(),
            "a def generated by for and unquote is not a module definition"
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

    #[test]
    fn a_defexception_callback_is_not_reported_as_missing() {
        let (ws, files) = workspace_of(&[
            (
                "err.ex",
                "defmodule Mod.Error do\n  defexception message: \"boom\"\nend\n",
            ),
            (
                "caller.ex",
                "defmodule Caller do\n  def go, do: Mod.Error.exception(\"boom\")\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert!(
            found.is_empty(),
            "defexception defines exception/1: {found:?}"
        );
        let (ws, files) = workspace_of(&[
            (
                "err.ex",
                "defmodule Mod.Error do\n  defexception message: \"boom\"\nend\n",
            ),
            (
                "caller.ex",
                "defmodule Caller do\n  def go, do: Mod.Error.missing(1)\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert_eq!(
            found.len(),
            1,
            "other missing functions still report: {found:?}"
        );
        assert!(found[0].1.message.contains("does not define missing/1"));
    }

    #[test]
    fn a_defstruct_callback_is_not_reported_as_missing() {
        let (ws, files) = workspace_of(&[
            ("cfg.ex", "defmodule Cfg do\n  defstruct [:a]\nend\n"),
            (
                "caller.ex",
                "defmodule Caller do\n  def go, do: Cfg.__struct__()\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert!(
            found.is_empty(),
            "defstruct defines __struct__/0: {found:?}"
        );
        let (ws, files) = workspace_of(&[
            ("cfg.ex", "defmodule Cfg do\n  defstruct [:a]\nend\n"),
            (
                "caller.ex",
                "defmodule Caller do\n  def go, do: Cfg.missing(1)\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert_eq!(
            found.len(),
            1,
            "other missing functions still report: {found:?}"
        );
    }

    #[test]
    fn a_function_generated_by_a_dynamic_unquote_def_is_not_reported() {
        let (ws, files) = workspace_of(&[
            (
                "repo.ex",
                "defmodule My.Repo do\n  for fun in [:get] do\n    def unquote(fun)(x) do\n      x\n    end\n  end\nend\n",
            ),
            (
                "caller.ex",
                "defmodule Caller do\n  def go, do: My.Repo.get(1)\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert!(found.is_empty(), "Oban.Repo shape: {found:?}");
        let (ws, files) = workspace_of(&[
            (
                "ansi.ex",
                "defmodule Colour do\n  make = fn name, code do\n    def unquote(name)(), do: code\n  end\n  make.(:red, 31)\nend\n",
            ),
            (
                "caller.ex",
                "defmodule Caller do\n  def go, do: Colour.red()\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert!(found.is_empty(), "IO.ANSI shape: {found:?}");
    }

    #[test]
    fn a_function_generated_by_defrecord_is_not_reported() {
        let (ws, files) = workspace_of(&[
            (
                "frame.ex",
                "defmodule Mint.HTTP2.Frame do\n  import Record\n  defrecord :ping, [:stream_id]\nend\n",
            ),
            (
                "caller.ex",
                "defmodule Caller do\n  def go(f), do: Mint.HTTP2.Frame.ping(f)\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert!(found.is_empty(), "Mint.HTTP2.Frame.ping: {found:?}");
    }

    #[test]
    fn a_protocol_generated_function_is_not_reported() {
        let (ws, files) = workspace_of(&[
            (
                "protocol.ex",
                "defprotocol Sample do\n  def render(term)\nend\n",
            ),
            (
                "caller.ex",
                "defmodule Caller do\n  def go(x), do: Sample.impl_for(x)\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert!(
            found.is_empty(),
            "defprotocol generates impl_for/1: {found:?}"
        );
    }

    #[test]
    fn a_call_resolving_to_a_defimpl_module_is_not_reported() {
        let (ws, files) = workspace_of(&[(
            "param.ex",
            "defprotocol Phoenix.Param do\n  def to_param(term)\nend\n\ndefimpl Phoenix.Param, for: Integer do\n  def to_param(int), do: int\nend\n\ndefimpl Phoenix.Param, for: Any do\n  def to_param(x), do: Integer.to_string(x)\nend\n",
        )]);
        let found = semantic_diagnostics(&ws, &files);
        assert!(
            found.is_empty(),
            "Phoenix.Param shape; Integer resolves to the impl: {found:?}"
        );
    }

    #[test]
    fn a_function_generated_from_a_string_or_file_is_not_reported() {
        let (ws, files) = workspace_of(&[
            (
                "compiled.ex",
                "defmodule Compiled do\n  EEx.function_from_string(:def, :sample, \"x\", [:a])\n  EEx.function_from_file(:def, :from_file, \"x.eex\", [:a])\nend\n",
            ),
            (
                "caller.ex",
                "defmodule Caller do\n  def go(a), do: Compiled.sample(a) + Compiled.from_file(a)\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert!(found.is_empty(), "function_from_*: {found:?}");
    }

    #[test]
    fn a_qualified_unquote_call_is_not_reported() {
        let (ws, files) = workspace_of(&[
            (
                "query.ex",
                "defmodule Ecto.Query do\n  def run(x), do: x\nend\n",
            ),
            (
                "caller.ex",
                "defmodule Caller do\n  def go(type), do: Ecto.Query.unquote(type)\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert!(found.is_empty(), "Ecto.Query.unquote/1: {found:?}");
    }

    #[test]
    fn a_missing_function_on_an_ordinary_module_still_reports() {
        let (ws, files) = workspace_of(&[
            (
                "helper.ex",
                "defmodule Helper do\n  def run(x), do: x\nend\n",
            ),
            (
                "caller.ex",
                "defmodule Caller do\n  def go, do: Helper.absent(1)\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].1.message.contains("does not define absent/1"));
    }
    #[test]
    fn block_and_comprehension_arguments_count_as_one_argument() {
        for (label, src, name, arity) in [
            (
                "qualified for with do:",
                "defmodule A do\n  def go(xs), do: Enum.sort(for x <- xs, do: x)\nend\n",
                "sort",
                1,
            ),
            (
                "bare for with do:",
                "defmodule A do\n  def go(xs), do: foo(for x <- xs, do: x)\nend\n",
                "foo",
                1,
            ),
            (
                "for with do/end",
                "defmodule A do\n  def go(xs), do: Enum.sort(for x <- xs do x end)\nend\n",
                "sort",
                1,
            ),
            (
                "multi-line for with do/end",
                "defmodule A do\n  def go(xs) do\n    Enum.sort(for x <- xs do\n      x\n    end)\n  end\nend\n",
                "sort",
                1,
            ),
            (
                "multi-line comprehension",
                "defmodule A do\n  def go(xs) do\n    Enum.sort(for x <- xs,\n      do: x)\n  end\nend\n",
                "sort",
                1,
            ),
            (
                "multi-line for with a filter",
                "defmodule A do\n  def go(entries) do\n    Enum.sort(\n      for entry <- entries,\n          String.ends_with?(entry),\n          do: entry\n    )\n  end\nend\n",
                "sort",
                1,
            ),
            (
                "case as one argument",
                "defmodule A do\n  def go(x), do: foo(case x do :ok -> 1 end)\nend\n",
                "foo",
                1,
            ),
            (
                "with as one argument",
                "defmodule A do\n  def go(x), do: foo(with {:ok, v} <- x, do: v)\nend\n",
                "foo",
                1,
            ),
            (
                "for as second argument",
                "defmodule A do\n  def go(xs), do: foo(1, for x <- xs, do: x)\nend\n",
                "foo",
                2,
            ),
            (
                "for with a filter call",
                "defmodule A do\n  def go(entries), do: Enum.sort(for entry <- entries, String.ends_with?(entry, \".ex\"), do: entry)\nend\n",
                "sort",
                1,
            ),
            (
                "two comma args",
                "defmodule A do\n  def go, do: foo(1, 2)\nend\n",
                "foo",
                2,
            ),
            (
                "keyword-pair args",
                "defmodule A do\n  def go, do: foo(1, a: 2, b: 3)\nend\n",
                "foo",
                2,
            ),
            (
                "keyword list only",
                "defmodule A do\n  def go, do: foo(a: 2, b: 3)\nend\n",
                "foo",
                1,
            ),
            (
                "empty args",
                "defmodule A do\n  def go, do: foo()\nend\n",
                "foo",
                0,
            ),
            (
                "trailing comma",
                "defmodule A do\n  def go, do: foo(1, 2,)\nend\n",
                "foo",
                2,
            ),
            (
                "nested bare calls",
                "defmodule A do\n  def go, do: foo(bar(1, 2), baz(3))\nend\n",
                "foo",
                2,
            ),
            (
                "nested qualified calls",
                "defmodule A do\n  def go(xs), do: Enum.sort(Enum.map(xs, fn x -> x end))\nend\n",
                "sort",
                1,
            ),
            (
                "inner nested call",
                "defmodule A do\n  def go(xs), do: Enum.sort(Enum.map(xs, fn x -> x end))\nend\n",
                "map",
                2,
            ),
            (
                "piped with for",
                "defmodule A do\n  def go(xs), do: xs |> Enum.sort(for x <- xs, do: x)\nend\n",
                "sort",
                2,
            ),
            (
                "piped simple",
                "defmodule A do\n  def go(xs), do: xs |> foo(1)\nend\n",
                "foo",
                2,
            ),
        ] {
            let tree = tree_of(src);
            let sites = call_sites(&tree, Some(name), None);
            assert_eq!(
                sites.len(),
                1,
                "{label}: expected one {name} call site, got {sites:?}"
            );
            assert_eq!(sites[0].arity, arity, "{label}: {name} arity");
            assert_eq!(
                call_sites(&tree, Some(name), Some(arity)).len(),
                1,
                "{label}: site filtered by arity"
            );
        }
    }

    #[test]
    fn a_comprehension_argument_does_not_report_a_wrong_arity() {
        let (ws, files) = workspace_of(&[
            (
                "enum.ex",
                "defmodule Enum do\n  def sort(list), do: list\nend\n",
            ),
            (
                "caller.ex",
                "defmodule Caller do\n  def go(entries), do: Enum.sort(for entry <- entries, String.ends_with?(entry, \".ex\"), do: entry)\nend\n",
            ),
        ]);
        let found = semantic_diagnostics(&ws, &files);
        assert!(found.is_empty(), "{found:?}");
    }
    #[test]
    fn a_bracket_access_argument_does_not_absorb_the_following_arguments() {
        for (label, src, name, arity) in [
            (
                "access then plain argument",
                "defmodule A do\n  def go(opts), do: Enum.each(opts[:formatters], fun)\nend\n",
                "each",
                2,
            ),
            (
                "access then access",
                "defmodule A do\n  def go(opts), do: ExUnit.Filters.normalize(opts[:include], opts[:exclude])\nend\n",
                "normalize",
                2,
            ),
            (
                "access in the middle",
                "defmodule A do\n  def go(opts), do: Mix.Project.in_project(app, opts[:dest], config, fun)\nend\n",
                "in_project",
                4,
            ),
            (
                "multi-generator for with do/end",
                "defmodule A do\n  def go(xs, ys), do: Enum.sort(for x <- xs, y <- ys do {x, y} end)\nend\n",
                "sort",
                1,
            ),
            (
                "for do/end then plain argument",
                "defmodule A do\n  def go do\n    Enum.reduce(\n      for e1 <- 1..5, e2 <- 1..5 do\n        tuple([e1])\n      end,\n      fun\n    )\n  end\nend\n",
                "reduce",
                2,
            ),
            (
                "for do/end then capture",
                "defmodule A do\n  def go do\n    opt_union(atom([:x]), Enum.reduce(\n      for e1 <- 1..5, e2 <- 1..5 do\n        tuple([atom([e1]), atom([e2])])\n      end,\n      &opt_union/2\n    ))\n  end\nend\n",
                "reduce",
                2,
            ),
        ] {
            let sites = call_sites(&tree_of(src), Some(name), None);
            assert_eq!(sites.len(), 1, "{label}: {sites:?}");
            assert_eq!(sites[0].arity, arity, "{label}: {name} arity");
        }
    }
}

#[cfg(test)]
mod invariants {

    use crate::features::structural_problems;
    use crate::syntax::parse_str;
    use crate::syntax::SyntaxKind;

    fn assert_sound(src: &str) {
        let problems = structural_problems(&parse_str(src).syntax);
        assert!(problems.is_empty(), "{problems:?}");
    }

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
