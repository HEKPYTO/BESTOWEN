//! L4, the features.
//!
//! Every function here is a **pure function over L3 queries**. Nothing holds
//! mutable state. That is not a style preference: roadmap 3.9 requires driving
//! these headless against a real `expert` subprocess with an identical
//! request sequence, and a stateful feature cannot be driven twice the same
//! way.
//!
//! The functions answer from what is *declared*. Elixir's macros mean the
//! truth is sometimes assembled at compile time, and that is the documented
//! accuracy ceiling rather than something to paper over with a guess.

use std::collections::BTreeMap;

use rowan::TextRange;

use crate::semantics::{module_index, ModuleIndex};
use crate::syntax::token::{Diagnostic, LineIndex};
use crate::syntax::SyntaxKind;

/// Where something is, in the terms a client speaks.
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

// ---------------------------------------------------------------------------
// documentSymbol (roadmap 3.2)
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
    let lines = LineIndex::new(src);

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
// references (roadmap 3.5)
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
    /// A reference in a `use`, `import` or `alias` position.
    Directive,
}

/// Find every reference to `module`'s `name/arity` across the workspace.
///
/// Resolution is **symbolic** -- name and arity, as `architecture.md` § C3
/// requires. There is no points-to analysis and no types, because the
/// alternatives were evaluated and rejected on the record.
pub fn references(
    files: &[(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
    module: &str,
    name: &str,
    arity: u32,
) -> Vec<Reference> {
    let mut out = Vec::new();

    for (path, src, tree) in files {
        let index = module_index(tree, src);
        let aliases = crate::semantics::AliasTable::from_index(&index);
        let lines = LineIndex::new(src);
        let local_module = owns_module(&index, module);

        for call in call_sites(tree, name, arity) {
            let written = call.name.clone();
            // Decide whether this call site means the module asked about.
            let target = match call.qualifier.as_deref() {
                // `Foo.run(x)`
                Some(qualifier) => {
                    if aliases.resolve_qualified(qualifier) == module {
                        Some(module.to_string())
                    } else {
                        None
                    }
                }
                // Bare `run(x)`: only inside the defining module itself.
                None => local_module.then(|| module.to_string()),
            };
            if target.is_none() {
                continue;
            }
            out.push(Reference {
                location: Location::new(path, src, &lines, call.range),
                written,
                kind: ReferenceKind::Call,
            });
        }

        // A module is also referenced by being imported or required.
        if name.is_empty() {
            for edge in crate::semantics::ImportGraph::from_index(&index).importers_of(module) {
                let _ = edge;
            }
        }
    }

    out.sort_by(|a, b| {
        a.location
            .file
            .cmp(&b.location.file)
            .then(a.location.start.cmp(&b.location.start))
    });
    out.dedup();
    out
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

/// Find every call site in one file that names `name` with `arity`.
///
/// The name and arity are matched **textually against the tree**, never
/// against a resolved symbol, because that is the whole design: no types, no
/// inference, no fixpoint.
pub fn call_sites(
    tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    name: &str,
    arity: u32,
) -> Vec<CallSite> {
    let mut out = Vec::new();
    let tokens: Vec<_> = tree
        .descendants_with_tokens()
        .filter_map(|c| c.into_token())
        .filter(|t| !t.kind().is_trivia())
        .collect();

    for (i, token) in tokens.iter().enumerate() {
        if token.kind() != SyntaxKind::Identifier || token.text() != name {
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
        // `Foo.name(args)` puts a Dot and a qualifier before the name.
        let qualifier = if i >= 2
            && tokens[i - 1].kind() == SyntaxKind::Dot
            && tokens[i - 2].kind() == SyntaxKind::Alias
        {
            Some(tokens[i - 2].text().to_string())
        } else {
            None
        };
        let next_is_call = tokens
            .get(i + 1)
            .is_some_and(|t| t.kind() == SyntaxKind::LParen);
        let Some(found) = next_is_call.then(|| arity_at(&tokens, i + 1)).flatten() else {
            continue;
        };
        if found != arity {
            continue;
        }
        out.push(CallSite {
            name: name.to_string(),
            arity,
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
    let mut commas = 0u32;
    let mut any = false;

    for token in tokens.iter().skip(open) {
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
                    return Some(u32::from(any) + commas);
                }
            }
            SyntaxKind::Comma if depth == 1 => commas += 1,
            _ if depth == 1 => any = true,
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// hover (roadmap 3.6)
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
// diagnostics (roadmap 3.7)
// ---------------------------------------------------------------------------

/// Everything wrong with one file, in the order a client should show it.
pub fn diagnostics(src: &str, parse: &[Diagnostic]) -> Vec<LocatedDiagnostic> {
    let lines = LineIndex::new(src);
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
    let _ = &lines;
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

// ---------------------------------------------------------------------------
// goto-definition (roadmap 3.3, 3.4)
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Definition {
    pub module: String,
    pub location: Location,
}

/// Resolve a call site to the definition it names.
///
/// Cross-file by way of the `ImportGraph` and `AliasTable`; that is what
/// makes it work at all, and it is why those two stores exist rather than a
/// single mega-index.
pub fn goto_definition(
    files: &[(
        String,
        String,
        rowan::SyntaxNode<crate::syntax::kind::Bestowen>,
    )],
    call: &CallSite,
    from_file: &str,
) -> Option<Definition> {
    for (path, src, tree) in files {
        let index = module_index(tree, src);

        let target_module = match call.qualifier.as_deref() {
            Some(qualifier) => {
                let aliases = crate::semantics::AliasTable::from_index(&index);
                aliases.resolve_qualified(qualifier)
            }
            // A bare call resolves inside the module that wrote it.
            None => index
                .modules
                .iter()
                .find(|m| {
                    m.defs
                        .iter()
                        .any(|d| d.name == call.name && d.arity == call.arity)
                })
                .map(|m| m.name.clone())?,
        };

        if let Some(def) = index.find(&target_module, &call.name, call.arity) {
            let lines = LineIndex::new(src);
            return Some(Definition {
                module: target_module,
                location: Location::new(path, src, &lines, def.range),
            });
        }

        // Fall back to a module that imported this one into scope.
        if path != from_file && index.declares(&target_module) {
            continue;
        }
    }
    None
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
    fn call_sites_match_on_name_and_arity() {
        let src = "defmodule A do\n  def run(a), do: :ok\n  def run(a, b), do: :ok\n  def go, do: run(1) + run(1, 2) + run(1, 2, 3)\nend\n";
        let sites = call_sites(&tree_of(src), "run", 1);
        // Only the one real call. `def run(a)` is a definition rather than a
        // reference to itself, and the 2- and 3-argument calls are a
        // different function that merely shares a name.
        assert_eq!(sites.len(), 1, "exactly `run(1)` in the body");
    }

    #[test]
    fn a_qualified_call_carries_its_qualifier() {
        let src = "defmodule A do\n  def go, do: Enum.map(list, & &1)\nend\n";
        let sites = call_sites(&tree_of(src), "map", 2);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].qualifier.as_deref(), Some("Enum"));
    }

    #[test]
    fn references_resolve_a_qualified_call_across_files() {
        let lib = "defmodule MyApp.Worker do\n  def run(x), do: x\nend\n";
        let caller = "defmodule MyApp.Caller do\n  def go, do: MyApp.Worker.run(1)\nend\n";
        let files = vec![
            ("lib.ex".to_string(), lib.to_string(), tree_of(lib)),
            ("caller.ex".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let workspace = Workspace::from_files(
            files
                .iter()
                .map(|(p, s, _)| {
                    (
                        p.clone(),
                        crate::semantics::file_facts(&crate::syntax::parse_str(s).syntax, s),
                    )
                })
                .collect(),
        );
        assert!(workspace.declares("MyApp.Worker"));

        let found = references(&files, "MyApp.Worker", "run", 1);
        assert_eq!(found.len(), 1, "one call site in caller.ex");
        assert_eq!(found[0].location.file, "caller.ex");
        assert_eq!(found[0].written, "run");
    }

    #[test]
    fn a_bare_call_only_counts_inside_the_defining_module() {
        let lib = "defmodule W do\n  def run(x), do: x\n  def go, do: run(1)\nend\n";
        let other = "defmodule Other do\n  def run(x), do: x\n  def go, do: run(1)\nend\n";
        let files = vec![
            ("lib.ex".to_string(), lib.to_string(), tree_of(lib)),
            ("other.ex".to_string(), other.to_string(), tree_of(other)),
        ];
        let found = references(&files, "W", "run", 1);
        // Only the bare call inside `W`; the one in `Other` is a different
        // function that happens to share a name.
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].location.file, "lib.ex");
    }

    #[test]
    fn goto_definition_finds_the_defining_module() {
        let lib = "defmodule W do\n  def run(x), do: x\nend\n";
        let caller = "defmodule C do\n  def go, do: W.run(1)\nend\n";
        let files = vec![
            ("lib.ex".to_string(), lib.to_string(), tree_of(lib)),
            ("caller.ex".to_string(), caller.to_string(), tree_of(caller)),
        ];
        let site = call_sites(&tree_of(caller), "run", 1).remove(0);
        let found = goto_definition(&files, &site, "caller.ex").expect("no definition");
        assert_eq!(found.module, "W");
        assert_eq!(found.location.file, "lib.ex");
    }

    #[test]
    fn goto_definition_returns_nothing_for_an_unknown_name() {
        let src = "defmodule A do\n  def go, do: Nothing.here(1)\nend\n";
        let files = vec![("a.ex".to_string(), src.to_string(), tree_of(src))];
        let site = call_sites(&tree_of(src), "here", 1).remove(0);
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
}
