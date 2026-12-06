//! L3, the semantic layer.
//!
//! **The boundary that matters most in this project: this layer records what
//! was *written*. It resolves nothing.**
//!
//! Collapsing recording into resolution makes invalidation wrong, and the
//! incremental story collapses with it — silently. A separate `AliasTable`
//! and `ImportGraph` can be invalidated independently; one fused pass cannot.
//! That is why they are separate stores and not one clever function.
//!
//! Everything here is derived from one file's syntax tree and nothing else, so
//! it is recomputable from scratch at any time.

use rowan::{SyntaxNode, TextRange};

use crate::syntax::attrs::{self, Attribute};
use crate::syntax::kind::Bestowen;
use crate::syntax::token::LineIndex;
use crate::syntax::SyntaxKind;

/// Which keyword introduced a definition.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DefKind {
    Def,
    Defp,
    Defmacro,
    Defmacrop,
    Defdelegate,
    Defguard,
    Defguardp,
    Defexception,
    /// `defstruct`. Not a function; recorded so L3 can hand it to the struct
    /// index rather than mistaking it for a zero-arity function.
    Struct,
}

impl DefKind {
    fn from_keyword(text: &str) -> Option<Self> {
        Some(match text {
            "def" => DefKind::Def,
            "defp" => DefKind::Defp,
            "defmacro" => DefKind::Defmacro,
            "defmacrop" => DefKind::Defmacrop,
            "defdelegate" => DefKind::Defdelegate,
            "defguard" => DefKind::Defguard,
            "defguardp" => DefKind::Defguardp,
            "defexception" => DefKind::Defexception,
            "defstruct" => DefKind::Struct,
            _ => return None,
        })
    }

    /// The keyword as written, for a diagnostic message.
    pub fn kind_name(self) -> &'static str {
        match self {
            DefKind::Def => "def",
            DefKind::Defp => "defp",
            DefKind::Defmacro => "defmacro",
            DefKind::Defmacrop => "defmacrop",
            DefKind::Defdelegate => "defdelegate",
            DefKind::Defguard => "defguard",
            DefKind::Defguardp => "defguardp",
            DefKind::Defexception => "defexception",
            DefKind::Struct => "defstruct",
        }
    }

    /// Definitions that export a callable the workspace can reference.
    pub fn is_exported(self) -> bool {
        matches!(
            self,
            DefKind::Def | DefKind::Defmacro | DefKind::Defguard | DefKind::Defexception
        )
    }
}

/// One function definition, after grouping its clauses.
#[derive(Clone, Debug)]
pub struct DefEntry {
    pub name: String,
    pub arity: u32,
    /// How many `->`-separated clauses this definition has. The parse tree
    /// emits one `Def` node per clause, so this is counted here.
    pub clauses: u32,
    pub kind: DefKind,
    pub line: u32,
    pub range: TextRange,
    /// The `@doc` immediately above the definition, if any.
    pub doc: Option<String>,
    /// Line of every `def` keyword that contributed a clause.
    ///
    /// Kept so L3 can tell a multi-clause definition from two definitions
    /// that happen to share a name: both report `clauses == 2`, and only the
    /// clause text distinguishes them.
    pub clause_lines: Vec<u32>,
}

/// A module this file declares.
#[derive(Clone, Debug)]
pub struct ModuleDef {
    /// Fully qualified: a nested `defmodule Inner` inside `Outer` is `Outer.Inner`.
    pub name: String,
    pub line: u32,
    pub range: TextRange,
    pub defs: Vec<DefEntry>,
    /// Field names across every `defstruct` in this module, merged.
    ///
    /// Field names and declaration count are different questions:
    /// `defstruct [:a, :b]` is one declaration and two fields, and only the
    /// first answers "how many `Def` nodes should L3 account for".
    pub structs: Vec<String>,
    /// How many `defstruct` declarations this module has.
    pub struct_declarations: usize,
    /// Line of each `defstruct` keyword. Recorded as lines rather than only a
    /// count so a caller can compare against the tree's `Def` nodes on the same
    /// footing; a count cannot be compared to a node list.
    pub struct_lines: Vec<u32>,
}

/// `alias`, `import`, `require` or `use`, recorded with its target and options.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DirectiveKind {
    Alias,
    Import,
    Require,
    Use,
}

#[derive(Clone, Debug)]
pub struct Directive {
    pub kind: DirectiveKind,
    /// The module named, e.g. `Foo.Bar`. Empty when the directive names none.
    pub target: String,
    /// The rest of the directive verbatim, e.g. `, only: [map: 1]`.
    pub options: String,
    pub line: u32,
    pub range: TextRange,
}

/// Everything one file declares. Resolves nothing.
#[derive(Clone, Debug, Default)]
pub struct ModuleIndex {
    pub modules: Vec<ModuleDef>,
    pub directives: Vec<Directive>,
    pub attributes: Vec<Attribute>,
}

impl ModuleIndex {
    /// Every definition in the file, across all modules.
    pub fn defs(&self) -> impl Iterator<Item = &DefEntry> {
        self.modules.iter().flat_map(|m| m.defs.iter())
    }

    pub fn module(&self, name: &str) -> Option<&ModuleDef> {
        self.modules.iter().find(|m| m.name == name)
    }

    /// Definitions visible from outside their module.
    pub fn exported(&self) -> impl Iterator<Item = (&ModuleDef, &DefEntry)> {
        self.modules
            .iter()
            .flat_map(|m| m.defs.iter().map(move |d| (m, d)))
            .filter(|(_, d)| d.kind.is_exported())
    }
}

/// Build the index for one file.
pub fn module_index(tree: &SyntaxNode<Bestowen>, src: &str) -> ModuleIndex {
    let lines = LineIndex::new(src);
    let mut index = ModuleIndex {
        attributes: attrs::for_source(tree, src),
        ..ModuleIndex::default()
    };

    for module in tree
        .descendants()
        .filter(|n| n.kind() == SyntaxKind::Module)
    {
        index.modules.push(read_module(&module, tree, &lines, src));
    }

    // A file may hold directives at the top level as well as inside a module.
    // Collecting from the whole tree keeps the caller from having to know
    // which; a duplicate is impossible because each directive node is visited
    // once.
    // Directives live either in a module body or at the top level of the
    // file. Scanning only `Block` nodes missed every top-level `alias`, which
    // is the majority of them in scripts and tests -- and an alias the index
    // does not know about turns every qualified call into a false positive.
    read_directives(tree, &mut index.directives, &lines, src);
    for block in tree.descendants().filter(|n| n.kind() == SyntaxKind::Block) {
        read_directives(&block, &mut index.directives, &lines, src);
    }

    group_clauses(&mut index);
    index
}

/// The fully qualified name, built from enclosing modules.
///
/// A nested `defmodule Inner` inside `Outer` declares `Outer.Inner`, which is
/// the name every other tool resolves it by. Recording only `Inner` would make
/// two modules with the same inner name collide.
fn qualified_name(module: &SyntaxNode<Bestowen>, tree: &SyntaxNode<Bestowen>) -> String {
    let own = module
        .children_with_tokens()
        .filter_map(|c| c.into_token())
        .find(|t| t.kind() == SyntaxKind::Alias)
        .map(|t| t.text().to_string())
        .unwrap_or_default();

    // Walk up through enclosing `Module` nodes, skipping the one we start in.
    let mut prefix = Vec::new();
    for ancestor in module.ancestors().skip(1) {
        if ancestor.kind() != SyntaxKind::Module || ancestor == *tree {
            continue;
        }
        if let Some(name) = ancestor
            .children_with_tokens()
            .filter_map(|c| c.into_token())
            .find(|t| t.kind() == SyntaxKind::Alias)
            .map(|t| t.text().to_string())
        {
            prefix.push(name);
        }
    }
    prefix.reverse();
    if prefix.is_empty() {
        own
    } else if own.is_empty() {
        prefix.join(".")
    } else {
        format!("{}.{}", prefix.join("."), own)
    }
}

fn read_module(
    module: &SyntaxNode<Bestowen>,
    tree: &SyntaxNode<Bestowen>,
    lines: &LineIndex,
    src: &str,
) -> ModuleDef {
    let range = module.text_range();
    let (line, _) = lines.line_col(src, u32::from(range.start()) as usize);
    let name = qualified_name(module, tree);

    // Only the definitions belonging to *this* module, not to a nested one.
    let body = module
        .descendants()
        .filter(|n| n.kind() == SyntaxKind::Def)
        .filter(|d| nearest_module(d) == *module);

    let mut defs = Vec::new();
    let mut structs = Vec::new();
    let mut struct_declarations = 0usize;
    let mut struct_lines = Vec::new();
    for def in body {
        for entry in read_def(&def, lines, src) {
            if matches!(entry.kind, DefKind::Struct | DefKind::Defexception) {
                // Diverted, not deleted: `defstruct` feeds the struct index and
                // `defexception` is kept only so the tree/index cross-check
                // balances. Neither is a callable name.
                if entry.kind == DefKind::Struct {
                    struct_declarations += 1;
                    structs.extend(struct_fields(&def));
                }
                struct_lines.push(entry.line);
            } else {
                defs.push(entry);
            }
        }
    }

    ModuleDef {
        name,
        line,
        range,
        defs,
        structs,
        struct_declarations,
        struct_lines,
    }
}

fn nearest_module(node: &SyntaxNode<Bestowen>) -> SyntaxNode<Bestowen> {
    node.ancestors()
        .find(|a| a.kind() == SyntaxKind::Module)
        .unwrap_or_else(|| node.clone())
}

/// `defstruct [:a, :b]` or `defstruct a: 1, b: 2` yields the field names.
///
/// Recorded as text, not resolved: `%Foo{}` in another file is matched
/// against these names, and matching on text avoids deciding here what counts
/// as the same name.
fn struct_fields(def: &SyntaxNode<Bestowen>) -> Vec<String> {
    let mut fields = Vec::new();
    let mut depth = 0usize;
    for token in def.descendants_with_tokens().filter_map(|c| c.into_token()) {
        match token.kind() {
            SyntaxKind::LBracket => depth += 1,
            SyntaxKind::RBracket => depth = depth.saturating_sub(1),
            // Both forms name a field as a keyword key, and its trailing `:` is
            // part of the token. A key beside the field list is a field; one
            // deeper inside it belongs to a default value.
            SyntaxKind::Identifier if depth <= 1 => {
                if let Some(name) = token.text().strip_suffix(':') {
                    fields.push(name.to_string());
                }
            }
            // An atom is a field only as an element of the list form. Outside
            // the brackets it is a default value (`defstruct kind: :user`).
            SyntaxKind::Atom if depth == 1 => {
                fields.push(token.text().trim_start_matches(':').to_string())
            }
            _ => {}
        }
    }
    fields
}

/// Read one `Def` node: the keyword, the name, the arity, and the doc above it.
fn read_def(def: &SyntaxNode<Bestowen>, lines: &LineIndex, src: &str) -> Vec<DefEntry> {
    let mut tokens = def
        .children_with_tokens()
        .filter_map(|c| c.into_token())
        .filter(|t| !t.kind().is_trivia());

    let Some(keyword) = tokens.next() else {
        return Vec::new();
    };
    let Some(kind) = DefKind::from_keyword(keyword.text()) else {
        return Vec::new();
    };

    // `defstruct` declares fields, not a function: no name, no arity, and in
    // keyword form the parser hangs a `KeywordPair` node off the clause
    // instead of a name token. Reading a name off one dropped a single-pair
    // declaration altogether and named a many-pair one after the comma between
    // its pairs.
    // Neither declares a named function, so neither may put one in `defs`:
    // `defexception/0` and `defstruct/0` resolve to nothing, and every
    // `references` answer naming them would be false. Both still return an
    // entry, because `parses_the_corpus_without_losing_a_byte` asserts that
    // every `Def` node in the tree is accounted for by the index, and dropping
    // it is what put definitions called `,` and `[` in `Phoenix.Router`.
    if matches!(kind, DefKind::Struct | DefKind::Defexception) {
        let range = def.text_range();
        let (line, _) = lines.line_col(src, u32::from(range.start()) as usize);
        return vec![DefEntry {
            name: kind.kind_name().to_string(),
            arity: 0,
            clause_lines: vec![line],
            clauses: 1,
            kind,
            line,
            range,
            doc: doc_above(def, src),
        }];
    }

    // Inside a `Def` the name is the first token of its single clause.
    let Some(clause) = def
        .children_with_tokens()
        .filter_map(|c| c.into_node())
        .find(|n| n.kind() == SyntaxKind::FunctionClause)
    else {
        return Vec::new();
    };

    let mut clause_tokens = clause
        .children_with_tokens()
        .filter_map(|c| c.into_token())
        .filter(|t| !t.kind().is_trivia());
    let Some(name_token) = clause_tokens.next() else {
        return Vec::new();
    };
    let name = name_token.text().to_string();
    let (min_arity, max_arity) = arity_range(&clause);

    let range = def.text_range();
    let (line, _) = lines.line_col(src, u32::from(range.start()) as usize);

    // One entry per *declared* arity. A `\\` default makes Elixir define a
    // function at every arity from the required count up to the written one,
    // and a caller may use any of them. Recording only the written arity made
    // every call to a defaulted function look undefined, which is exactly the
    // kind of false positive that gets a linter switched off.
    let doc = doc_above(def, src);
    (min_arity..=max_arity)
        .map(|arity| DefEntry {
            name: name.clone(),
            arity,
            // The parse tree emits one `Def` per clause, so grouping folds them.
            clauses: 1,
            kind,
            line,
            range,
            doc: doc.clone(),
            clause_lines: vec![line],
        })
        .collect()
}

/// The arities a clause defines: `required..=written`.
///
/// A `\\` default is not a parameter. `def f(a, b \\ 1)` has two written
/// parameters and one required, so it defines `f/1` and `f/2`.
///
/// The features layer reads the same clause to answer "what arity is this
/// definition written at", so the two cannot disagree about it.
fn parenless_arity_range(clause: &SyntaxNode<Bestowen>) -> Option<(u32, u32)> {
    let mut tokens = Vec::new();
    let mut depth = 0i32;
    for element in clause.descendants_with_tokens() {
        if depth == 0 && matches!(element.kind(), SyntaxKind::Block | SyntaxKind::KeywordPair) {
            break;
        }
        let Some(token) = element.into_token() else {
            continue;
        };
        if token.kind().is_trivia() {
            continue;
        }
        match token.kind() {
            SyntaxKind::LParen if depth == 0 => return None,
            SyntaxKind::When if depth == 0 => break,
            SyntaxKind::LParen
            | SyntaxKind::LBracket
            | SyntaxKind::LCurly
            | SyntaxKind::LBitstring => depth += 1,
            SyntaxKind::RParen
            | SyntaxKind::RBracket
            | SyntaxKind::RCurly
            | SyntaxKind::RBitstring => depth -= 1,
            _ => {}
        }
        tokens.push(token);
    }
    let head = tokens.get(2..)?;
    if head.is_empty() {
        return Some((0, 0));
    }
    let mut end = head.len();
    while end > 0 && head[end - 1].kind() == SyntaxKind::Comma {
        end -= 1;
    }
    if end == 0 {
        return Some((0, 0));
    }
    let mut depth = 0i32;
    let mut commas = 0u32;
    let mut defaults = 0u32;
    let mut saw_parameter = false;
    for token in &head[..end] {
        match token.kind() {
            SyntaxKind::LParen
            | SyntaxKind::LBracket
            | SyntaxKind::LCurly
            | SyntaxKind::LBitstring => {
                saw_parameter = true;
                depth += 1;
            }
            SyntaxKind::RParen
            | SyntaxKind::RBracket
            | SyntaxKind::RCurly
            | SyntaxKind::RBitstring => depth -= 1,
            SyntaxKind::Comma if depth == 0 => commas += 1,
            SyntaxKind::InMatch if depth == 0 => defaults += 1,
            _ if depth == 0 => saw_parameter = true,
            _ => {}
        }
    }
    if !saw_parameter {
        return Some((0, 0));
    }
    let written = commas + 1;
    Some((written.saturating_sub(defaults), written))
}

pub(crate) fn arity_range(clause: &SyntaxNode<Bestowen>) -> (u32, u32) {
    if let Some(range) = parenless_arity_range(clause) {
        return range;
    }
    let mut depth = 0i32;
    let mut commas = 0u32;
    let mut defaults = 0u32;
    let mut saw_parameter = false;
    let mut in_keywords = false;

    // Flat, not direct children: a default value is parsed as an expression,
    // so the `\\` sits inside a `BinaryOp` rather than beside the parameter.
    // Walking only direct children misses every default.
    //
    // The head ends where the body begins: a `do` block, or the `, do:` keyword
    // form. Both hang directly off the clause, so depth 0 is what tells them
    // from the `%{a: b}` and `[k: v]` patterns inside a head -- same nodes,
    // one level down. Everything past the body is code, and the first call in
    // a body is not a parameter list: reading one gave every parameterless
    // definition the arity of whatever its body happened to call first, and
    // that broke goto-definition and references for all of them.
    for element in clause.descendants_with_tokens() {
        if depth == 0 && matches!(element.kind(), SyntaxKind::Block | SyntaxKind::KeywordPair) {
            break;
        }
        // `into_token` consumes, so the kind is read first: a `KeywordPair` is a
        // node and never yields a token, which is exactly the branch below.
        let element_kind = element.kind();
        let Some(token) = element.into_token() else {
            // A `KeywordPair` sitting at the head's depth is a keyword argument,
            // and every pair after it belongs to the same trailing keyword list.
            // They are one argument between them, so the comma separating them
            // must not be counted: `defp f(s, a: x, b: y)` is arity 2, and
            // reading it as 3 left every call to such a function unresolvable.
            if depth == 1 && element_kind == SyntaxKind::KeywordPair {
                saw_parameter = true;
                in_keywords = true;
            }
            continue;
        };
        if token.kind().is_trivia() {
            continue;
        }
        match token.kind() {
            SyntaxKind::LParen if depth == 0 => depth = 1,
            SyntaxKind::InMatch if depth == 1 => defaults += 1,
            SyntaxKind::Comma if depth == 1 && !in_keywords => commas += 1,
            SyntaxKind::LParen
            | SyntaxKind::LBracket
            | SyntaxKind::LCurly
            | SyntaxKind::LBitstring => {
                // A parameter is allowed to be a destructuring pattern, so the
                // token that opens one already makes the list non-empty.
                // Counting only tokens at depth 1 meant `def f([a | rest])`,
                // `def f({a, b})` and `def f(<<x::8>>)` never saw a token at
                // depth 1 at all and read as arity 0. Since `definition_target`
                // resolves on (name, arity), that made every such definition
                // unreachable from its own call sites.
                if depth >= 1 {
                    saw_parameter = true;
                }
                depth += 1;
            }
            SyntaxKind::RParen
            | SyntaxKind::RBracket
            | SyntaxKind::RCurly
            | SyntaxKind::RBitstring => {
                depth -= 1;
                if depth == 0 {
                    if !saw_parameter {
                        return (0, 0);
                    }
                    let written = commas + 1;
                    return (written.saturating_sub(defaults), written);
                }
            }
            _ if depth >= 1 => saw_parameter = true,
            _ => {}
        }
    }
    if !saw_parameter {
        return (0, 0);
    }
    // N parameters have N-1 separating commas.
    let written = commas + 1;
    let required = written.saturating_sub(defaults);
    (required, written)
}

/// The `@doc` written immediately above a definition.
///
/// "Immediately" means the nearest preceding sibling that is an attribute,
/// skipping nothing: a `@doc` separated from its `def` by another attribute
/// documents that attribute, not the function.
fn doc_above(def: &SyntaxNode<Bestowen>, src: &str) -> Option<String> {
    use rowan::NodeOrToken;

    let mut prev = def.prev_sibling_or_token()?;
    loop {
        match prev {
            // Trivia between a doc and its definition is normal and harmless.
            // Stopping on the first non-trivia element is what makes "the
            // nearest one wins" true rather than approximately true.
            NodeOrToken::Token(t) => {
                if !t.kind().is_trivia() {
                    return None;
                }
                prev = t.prev_sibling_or_token()?;
            }
            NodeOrToken::Node(n) => {
                if n.kind() != SyntaxKind::Attribute {
                    return None;
                }
                let attr = attrs::for_source(&n, src).into_iter().next()?;
                return attr.name.eq_ignore_ascii_case("doc").then_some(attr.value);
            }
        }
    }
}

fn read_directives(
    block: &SyntaxNode<Bestowen>,
    out: &mut Vec<Directive>,
    lines: &LineIndex,
    src: &str,
) {
    // Trivia dropped up front: looking ahead by index must not land on a
    // whitespace token between the keyword and its arguments.
    let children: Vec<_> = block
        .children_with_tokens()
        .filter(|c| !c.kind().is_trivia())
        .collect();
    for (i, child) in children.iter().enumerate() {
        let Some(token) = child.as_token() else {
            continue;
        };
        if token.kind() != SyntaxKind::Identifier {
            continue;
        }
        let Some(kind) = directive_kind(token.text()) else {
            continue;
        };

        // `alias Foo.{Bar, Baz}` is two aliases. Reading one target off the
        // front put `Foo` in the table and dropped both members, so every call
        // through the group resolved against a module that does not exist --
        // and when another project in the same workspace declared a module of
        // one of those names, against the *wrong* one.
        let arg = children.get(i + 1).and_then(|c| c.as_node());
        if kind == DirectiveKind::Alias {
            if let Some((prefix, members)) = arg.and_then(brace_group) {
                let range = token.text_range();
                let (line, _) = lines.line_col(src, u32::from(range.start()) as usize);
                for member in members {
                    out.push(Directive {
                        kind,
                        target: format!("{prefix}.{member}"),
                        options: String::new(),
                        line,
                        range,
                    });
                }
                continue;
            }
        }

        // The directive's arguments are the *next* sibling, which the parser
        // makes a `Call`. There is no wrapper node of its own.
        // `alias __MODULE__.Tracker` arrives as a *single* `Identifier` token,
        // not an `Alias`, so `first_alias` skipped it and the directive was
        // recorded with an empty target. Captured here because the token does
        // not survive into `Directive`; the enclosing module is only knowable
        // later, so the prefix is kept and expanded by `AliasTable::from_index`.
        let self_module = arg
            .and_then(|n| {
                n.descendants_with_tokens()
                    .filter_map(|c| c.into_token())
                    .find_map(|t| match t.kind() {
                        SyntaxKind::Identifier if t.text().starts_with("__MODULE__") => {
                            Some(t.text().to_string())
                        }
                        SyntaxKind::Alias => Some(t.text().to_string()),
                        _ => None,
                    })
            })
            // `__MODULE__.Tracker` lexes as one `Identifier` token -- the dotted
            // alias rule needs an uppercase first character and the dot-call rule
            // needs `Alias . Identifier` -- so the parser never wraps it in the
            // `Call` node that `alias Foo.Bar` gets, and `arg` is None here. The
            // token is the sibling, so read the sibling as a token too.
            .or_else(|| {
                children
                    .get(i + 1)
                    .and_then(|c| c.as_token())
                    .filter(|t| t.text().starts_with("__MODULE__"))
                    .map(|t| t.text().to_string())
            });
        let target = self_module.unwrap_or_default();

        let options = arg.map(|n| options_text(n, &target)).unwrap_or_default();

        let range = token.text_range();
        let (line, _) = lines.line_col(src, u32::from(range.start()) as usize);
        out.push(Directive {
            kind,
            target,
            options,
            line,
            range,
        });
    }
}

fn directive_kind(text: &str) -> Option<DirectiveKind> {
    Some(match text {
        "alias" => DirectiveKind::Alias,
        "import" => DirectiveKind::Import,
        "require" => DirectiveKind::Require,
        "use" => DirectiveKind::Use,
        _ => return None,
    })
}

fn first_alias(node: &SyntaxNode<Bestowen>) -> Option<String> {
    node.descendants_with_tokens()
        .filter_map(|c| c.into_token())
        .find(|t| t.kind() == SyntaxKind::Alias)
        .map(|t| t.text().to_string())
}

/// The prefix and members of a braced alias group, if this is one.
///
/// `alias Example.Peer.{Connection, Controller}` parses as a `Call` holding
/// the prefix and a nested `Call` holding `{`, the members and `}`. Reading
/// the first `Alias` token off the front gives `Example.Peer` and loses every
/// member, which is what made the group resolve to nothing.
///
/// Flat, which is what the corpus needs: eight grouped-alias prefixes across the
/// owner's projects and their siblings, none of them nested and none with a
/// multi-segment member. `alias Foo.{Bar.Baz}` reads fine because the member is
/// one `Alias` token; `alias Foo.{{A, B}, C}` would stop at the first `}` and
/// keep `C` alone, and no code here writes one.
fn brace_group(node: &SyntaxNode<Bestowen>) -> Option<(String, Vec<String>)> {
    let tokens: Vec<_> = node
        .descendants_with_tokens()
        .filter_map(|c| c.into_token())
        .collect();
    let open = tokens.iter().position(|t| t.kind() == SyntaxKind::LCurly)?;
    let prefix = first_alias(node)?;

    let mut members = Vec::new();
    for token in &tokens[open + 1..] {
        match token.kind() {
            SyntaxKind::RCurly => break,
            SyntaxKind::Alias => members.push(token.text().to_string()),
            _ => {}
        }
    }
    // No members means this was not an alias group: `alias Foo, opt: %{...}`
    // carries a brace in its *options*, and returning `Some` with an empty list
    // would emit no directive at all and lose the plain `Foo` binding.
    (!members.is_empty()).then_some((prefix, members))
}

/// Everything in the directive after its target, verbatim.
///
/// Kept as text because the option list is where the semantics live
/// (`only:`, `warn:`) and L3 has not resolved it yet.
fn options_text(node: &SyntaxNode<Bestowen>, target: &str) -> String {
    // Skip the target *token* explicitly rather than "everything up to the
    // first alias". The two read the same on a well-formed directive and
    // differ the moment a directive's options contain another alias, which is
    // exactly what `as:` does.
    // Owned: `SyntaxToken::text` borrows the token, which is dropped each
    // iteration, so the slice cannot outlive it.
    let mut parts: Vec<String> = Vec::new();
    let mut seen_target = target.is_empty();
    for token in node
        .descendants_with_tokens()
        .filter_map(|c| c.into_token())
        .filter(|t| !t.kind().is_trivia())
    {
        if !seen_target {
            if token.kind() == SyntaxKind::Alias && token.text() == target {
                seen_target = true;
            }
            continue;
        }
        parts.push(token.text().to_string());
    }
    // The comma that separated the target from the options belongs to the
    // directive, not to the options.
    if parts.first().is_some_and(|p| p == ",") {
        parts.remove(0);
    }

    let mut out = std::string::String::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 && parts[i - 1] != "," {
            out.push(' ');
        }
        out.push_str(part);
    }
    out
}

/// Fold the per-clause entries into one per `(name, arity)`.
///
/// The parse tree gives one `Def` node per clause, so a three-clause function
/// arrives as three entries. Counting clauses here rather than in the parser
/// keeps the syntax layer free of the notion of a "function".
fn group_clauses(index: &mut ModuleIndex) {
    for module in &mut index.modules {
        let mut grouped: Vec<DefEntry> = Vec::with_capacity(module.defs.len());
        for entry in std::mem::take(&mut module.defs) {
            match grouped
                .iter_mut()
                .find(|g| g.name == entry.name && g.arity == entry.arity && g.kind == entry.kind)
            {
                Some(existing) => {
                    existing.clauses += entry.clauses;
                    existing.clause_lines.extend(entry.clause_lines);
                    // A later clause may carry the doc when the first did not.
                    if existing.doc.is_none() && entry.doc.is_some() {
                        existing.doc = entry.doc;
                    }
                }
                None => grouped.push(entry),
            }
        }
        module.defs = grouped;
    }
}

// ---------------------------------------------------------------------------
// AliasTable (roadmap 2.3, and the cycle safety 2.8 asks for)
// ---------------------------------------------------------------------------

/// One `alias` directive, in the order it was written.
#[derive(Clone, Debug)]
pub struct AliasEntry {
    /// The module named, e.g. `Foo.Bar`.
    pub target: String,
    /// The name it is known by inside this file: the `as:` value, or the
    /// last segment of the target.
    pub short: String,
    pub line: u32,
}

/// The alias environment of one file.
///
/// **Order is the whole point.** `alias Foo.Bar, as: Baz` makes `Baz` mean
/// `Foo.Bar` for everything *after* it, so the table is a sequence and
/// resolution walks it backwards. Storing this as a map would silently let a
/// later alias overwrite an earlier one and break files that rely on order.
#[derive(Clone, Debug, Default)]
pub struct AliasTable {
    pub entries: Vec<AliasEntry>,
}

/// How many steps an expansion may take before we call it a cycle.
///
/// Elixir code in the wild never chains aliases more than a couple deep. A
/// bound turns "resolve or report, never loop" into something a fuzzer can
/// actually exercise.
const MAX_ALIAS_EXPANSION: usize = 16;

impl AliasTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Build from an index's directives, preserving source order.
    pub fn from_index(index: &ModuleIndex) -> Self {
        let entries = index
            .directives
            .iter()
            .filter(|d| d.kind == DirectiveKind::Alias)
            .map(|d| {
                // The enclosing module is only knowable here: the alias table is
                // consulted from resolution code that carries no module
                // context. Unexpanded, `Tracker.start_link()` resolved to
                // nothing -- no goto-definition, no hover, no reference -- on a
                // module the index holds under its qualified name.
                let target = match d.target.strip_prefix("__MODULE__.") {
                    Some(rest) => match nearest_module_of(d.range, index) {
                        Some(module) => format!("{module}.{rest}"),
                        None => d.target.clone(),
                    },
                    None => d.target.clone(),
                };
                let short = alias_short_name(d)
                    .unwrap_or_else(|| target.rsplit('.').next().unwrap_or_default().to_string());
                AliasEntry {
                    target,
                    short,
                    line: d.line,
                }
            })
            .collect();
        Self { entries }
    }

    /// The most recent binding for `short`, if any.
    ///
    /// Walking backwards is what makes a later `alias` shadow an earlier one,
    /// which is the behaviour Elixir code depends on.
    pub fn binding(&self, short: &str) -> Option<&AliasEntry> {
        self.entries.iter().rev().find(|e| e.short == short)
    }

    /// Resolve a qualified name like `Enum.map/2` against the table.
    ///
    /// Only the head can be rewritten. `alias Enum` followed by a reference to
    /// `Enum.map/2` means whatever `Enum` was aliased to, plus `.map/2`.
    pub fn resolve_qualified(&self, qualified: &str) -> std::string::String {
        let Some((head, tail)) = qualified.split_once('.') else {
            return match self.resolve(qualified) {
                Resolution::Resolved(name) => name,
                // A name this table cannot expand is already as qualified as
                // the reader can make it; reporting an error would flag
                // ordinary code.
                Resolution::TooDeep { .. } => qualified.to_string(),
            };
        };
        match self.resolve(head) {
            Resolution::Resolved(resolved) if resolved == head => qualified.to_string(),
            Resolution::Resolved(resolved) => format!("{resolved}.{tail}"),
            Resolution::TooDeep { .. } => qualified.to_string(),
        }
    }

    /// Fully expand a short name through every alias in its head chain.
    ///
    /// The bound is load-bearing: a target ending in '.' leaves a single
    /// segment that can bind again, so the chain is not structurally acyclic.
    pub fn resolve(&self, short: &str) -> Resolution {
        self.resolve_bounded(short, short, MAX_ALIAS_EXPANSION)
    }

    fn resolve_bounded(&self, current: &str, original: &str, budget: usize) -> Resolution {
        if budget == 0 {
            return Resolution::TooDeep {
                name: original.to_string(),
            };
        }
        let Some(entry) = self.binding(current) else {
            return Resolution::Resolved(current.to_string());
        };
        let Some((head, tail)) = entry.target.split_once('.') else {
            return Resolution::Resolved(entry.target.clone());
        };
        let remaining = budget - 1;
        let resolved_head = match self.resolve_bounded(head, original, remaining) {
            Resolution::Resolved(name) if name == head => {
                return Resolution::Resolved(entry.target.clone())
            }
            Resolution::Resolved(name) => name,
            Resolution::TooDeep { .. } => {
                return Resolution::TooDeep {
                    name: original.to_string(),
                }
            }
        };
        let expanded = if tail.is_empty() {
            resolved_head
        } else {
            format!("{resolved_head}.{tail}")
        };
        if tail.is_empty() {
            self.resolve_bounded(&expanded, original, remaining)
        } else {
            Resolution::Resolved(expanded)
        }
    }
}

/// What `alias Short` turned out to mean.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Resolution {
    /// The fully qualified module name.
    Resolved(std::string::String),
    /// The chain is longer than the bound. Almost always a cycle in disguise.
    TooDeep { name: std::string::String },
}

/// The `as:` short name of a directive, when it has one.
fn alias_short_name(directive: &Directive) -> Option<std::string::String> {
    // `options` keeps the separating comma, because it is stored verbatim.
    let rest = directive.options.trim().trim_start_matches(',').trim();
    if !rest.starts_with("as:") {
        return None;
    }
    let name = rest.trim_start_matches("as:").trim();
    // `as: Baz` only; `as: "Baz"` would need unquoting, which is not a thing
    // Elixir allows here.
    let name = name.split(',').next().unwrap_or(name).trim();
    if name.is_empty() || name.contains(char::is_whitespace) {
        return None;
    }
    Some(name.to_string())
}

// ---------------------------------------------------------------------------
// DefMap (roadmap 2.5)
// ---------------------------------------------------------------------------

impl ModuleIndex {
    /// Every module name this file declares, in source order.
    pub fn module_names(&self) -> impl Iterator<Item = &str> {
        self.modules.iter().map(|m| m.name.as_str())
    }

    /// Look up one definition by module, name and arity.
    ///
    /// Roadmap 2.5 calls this the `DefMap`. It is deliberately a *view* over
    /// `ModuleIndex` rather than a second store: the index already groups by
    /// name and arity, so a parallel structure would depend on exactly the
    /// same inputs and would have to be invalidated by exactly the same
    /// edits. Two structures, one invalidation contract, nothing gained.
    pub fn find(&self, module: &str, name: &str, arity: u32) -> Option<&DefEntry> {
        self.module(module)?
            .defs
            .iter()
            .find(|d| d.name == name && d.arity == arity)
    }

    /// Every definition of a name in a module, across all arities.
    pub fn find_all_arities(&self, module: &str, name: &str) -> Vec<&DefEntry> {
        match self.module(module) {
            Some(m) => m.defs.iter().filter(|d| d.name == name).collect(),
            None => Vec::new(),
        }
    }

    /// Does this file declare a module under exactly this name?
    pub fn declares(&self, module: &str) -> bool {
        self.module(module).is_some()
    }
}

impl DefEntry {
    /// `run/2`, the form a call site and the LSP both speak.
    pub fn signature(&self) -> String {
        format!("{}/{}", self.name, self.arity)
    }

    /// The signature qualified by module, for a fully qualified reference.
    pub fn qualified_signature(&self, module: &str) -> String {
        format!("{}.{}", module, self.signature())
    }
}

// ---------------------------------------------------------------------------
// StructIndex (roadmap 2.2) and ImportGraph (roadmap 2.4)
// ---------------------------------------------------------------------------

/// Struct definitions across a workspace, keyed by module name.
///
/// The key is the module, not the struct name: `%Foo{}` is written `Foo`
/// even when the module is `MyApp.Foo`. Keeping the two apart is the whole
/// reason a struct index exists.
#[derive(Clone, Debug, Default)]
pub struct StructIndex {
    pub structs: Vec<StructDef>,
}

#[derive(Clone, Debug)]
pub struct StructDef {
    /// Fully qualified module that owns the struct.
    pub module: String,
    /// Fields, merged across every `defstruct` in the module.
    pub fields: Vec<String>,
}

impl StructIndex {
    pub fn from_index(index: &ModuleIndex) -> Self {
        let structs = index
            .modules
            .iter()
            .filter(|m| m.struct_declarations > 0)
            .map(|m| StructDef {
                module: m.name.clone(),
                fields: dedup_preserving_order(&m.structs),
            })
            .collect();
        Self { structs }
    }

    pub fn fields_of(&self, module: &str) -> Option<&[String]> {
        self.structs
            .iter()
            .find(|s| s.module == module)
            .map(|s| s.fields.as_slice())
    }

    /// Is `field` declared on `%Module{}`?
    ///
    /// `__struct__` is always present on every struct and is not something a
    /// user writes, but excluding it here would make `Map.keys(%Foo{})` look
    /// wrong to a reader of this function.
    pub fn has_field(&self, module: &str, field: &str) -> bool {
        self.fields_of(module)
            .is_some_and(|f| f.iter().any(|x| x == field))
    }
}

/// One edge of the import graph: `from` does `kind` to `target`.
///
/// `target` is the name *as written*. Resolving it through the declaring
/// file's `AliasTable` is the caller's job, because the same short name means
/// different modules in different files and only that file knows which.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportEdge {
    pub from: String,
    pub kind: DirectiveKind,
    pub target: String,
    pub line: u32,
    pub only: Option<Vec<(String, u32)>>,
    pub except: Option<Vec<(String, u32)>>,
}

impl ImportEdge {
    /// Imports and requires bring names into scope; `use` runs the module's
    /// macro-expansion code and is what creates the implicit functions a
    /// reader expects to find.
    pub fn is_binding(&self) -> bool {
        matches!(
            self.kind,
            DirectiveKind::Import | DirectiveKind::Require | DirectiveKind::Use
        )
    }

    pub fn allows(&self, name: &str, arity: u32) -> bool {
        if self
            .only
            .as_ref()
            .is_some_and(|names| !names.iter().any(|(n, a)| n == name && *a == arity))
        {
            return false;
        }
        !self
            .except
            .as_ref()
            .is_some_and(|names| names.iter().any(|(n, a)| n == name && *a == arity))
    }
}

#[derive(Clone, Debug, Default)]
pub struct ImportGraph {
    pub edges: Vec<ImportEdge>,
}

type ImportRestrictions = (Option<Vec<(String, u32)>>, Option<Vec<(String, u32)>>);

fn import_restrictions(options: &str) -> ImportRestrictions {
    fn names(options: &str, key: &str) -> Option<Vec<(String, u32)>> {
        let mut depth = 0i32;
        let mut previous = ' ';
        for (i, ch) in options.char_indices() {
            match ch {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
            if depth == 0
                && options[i..].starts_with(key)
                && (previous.is_whitespace() || previous == ',')
            {
                let rest = &options[i + key.len()..];
                let open = rest.find('[')?;
                let close = rest[open + 1..].find(']')? + open + 1;
                return Some(
                    rest[open + 1..close]
                        .split(',')
                        .filter_map(|entry| {
                            let (name, arity) = entry.trim().split_once(':')?;
                            let arity = arity.trim().parse().ok()?;
                            Some((name.trim().to_string(), arity))
                        })
                        .collect(),
                );
            }
            previous = ch;
        }
        None
    }
    (names(options, "only:"), names(options, "except:"))
}

impl ImportGraph {
    pub fn from_index(index: &ModuleIndex) -> Self {
        let mut edges = Vec::new();
        for module in &index.modules {
            // Only the directives written in this module's own body. A nested
            // module's imports belong to it, not to its parent.
            for directive in &index.directives {
                if directive.target.is_empty() || directive.kind == DirectiveKind::Alias {
                    continue;
                }
                let owned = nearest_module_of(directive.range, index);
                if owned.as_deref() != Some(module.name.as_str()) {
                    continue;
                }
                let (only, except) = if directive.kind == DirectiveKind::Import {
                    import_restrictions(&directive.options)
                } else {
                    (None, None)
                };
                edges.push(ImportEdge {
                    from: module.name.clone(),
                    kind: directive.kind,
                    target: directive.target.clone(),
                    only,
                    except,
                    line: directive.line,
                });
            }
        }
        Self { edges }
    }

    /// Every edge pointing at `module`, whatever wrote it.
    ///
    /// Returns a `Vec` rather than an iterator. These are cold lookups on a
    /// workspace index, and an iterator here would drag two lifetimes
    /// through the signature for nothing.
    pub fn importers_of(&self, module: &str) -> Vec<&ImportEdge> {
        self.edges.iter().filter(|e| e.target == module).collect()
    }

    /// Every module `module` imports, requires or uses.
    pub fn imports_of(&self, module: &str) -> Vec<&ImportEdge> {
        self.edges.iter().filter(|e| e.from == module).collect()
    }

    /// The modules that pull `module` into scope, deduplicated.
    pub fn bound_by(&self, module: &str) -> Vec<String> {
        let mut seen: Vec<String> = Vec::new();
        for edge in self.importers_of(module) {
            if edge.is_binding() && !seen.contains(&edge.from) {
                seen.push(edge.from.clone());
            }
        }
        seen
    }
}

/// Which module in `index` a byte range falls inside.
pub(crate) fn nearest_module_of(offset: rowan::TextRange, index: &ModuleIndex) -> Option<String> {
    let mut best: Option<(&ModuleDef, u32)> = None;
    for module in &index.modules {
        if module.range.contains_range(offset) {
            let width = u32::from(module.range.end() - module.range.start());
            let current = best.map(|(_, w)| w).unwrap_or(u32::MAX);
            if width < current {
                best = Some((module, width));
            }
        }
    }
    best.map(|(m, _)| m.name.clone())
}

/// Deduplicate while keeping the order fields were written in.
fn dedup_preserving_order(items: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        if !out.iter().any(|x| x == item) {
            out.push(item.clone());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Workspace (roadmap 2.6, 2.7)
// ---------------------------------------------------------------------------

/// One file's contribution to the workspace.
#[derive(Clone, Debug)]
pub struct FileFacts {
    /// `None` when the file declared no module, which is normal for a
    /// `mix.exs` config or a script.
    pub index: Option<ModuleIndex>,
    pub aliases: AliasTable,
    pub structs: StructIndex,
    pub imports: ImportGraph,
}

/// Everything a workspace declares, aggregated across files.
///
/// This is a plain value, not a query. It is derived entirely from the
/// per-file indexes, so it can be rebuilt from scratch at any time and there
/// is nothing here that could go stale in a way the per-file facts do not
/// already model.
#[derive(Clone, Debug, Default)]
pub struct Workspace {
    /// Module name to the file that declares it. Later files do not
    /// overwrite earlier ones: Elixir itself refuses to load two modules with
    /// the same name, and silently picking one would hide the conflict.
    pub modules: Vec<(String, String)>,
    pub structs: Vec<StructDef>,
    pub imports: ImportGraph,
    pub def_counts: usize,
}

impl Workspace {
    /// Build the workspace view from per-file facts.
    ///
    /// Takes a slice, not a `Vec`, because it only reads: every entry holds a
    /// `ModuleIndex`, and callers that still needed their facts afterwards
    /// were cloning the whole set on every build -- the same cost `fold_edit`
    /// had already documented and avoided with `std::mem::take`.
    pub fn from_files(files: &[(String, FileFacts)]) -> Self {
        let mut modules = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut structs = Vec::new();
        let mut edges = Vec::new();
        let mut def_counts = 0usize;

        for (path, facts) in files {
            for module in facts.index.iter().flat_map(|i| i.modules.iter()) {
                // A set rather than a scan: the scan made this quadratic in the
                // number of modules, which is the count that grows with the
                // project.
                if seen.insert(module.name.clone()) {
                    modules.push((module.name.clone(), path.clone()));
                }
                def_counts += module.defs.len();
            }
            structs.extend(facts.structs.structs.iter().cloned());
            edges.extend(facts.imports.edges.iter().cloned());
        }

        Workspace {
            modules,
            structs,
            imports: ImportGraph { edges },
            def_counts,
        }
    }

    pub fn module_count(&self) -> usize {
        self.modules.len()
    }

    pub fn declares(&self, name: &str) -> bool {
        self.modules.iter().any(|(n, _)| n == name)
    }

    pub fn file_of(&self, name: &str) -> Option<&str> {
        self.modules
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, path)| path.as_str())
    }

    pub fn struct_fields(&self, module: &str) -> Option<&[String]> {
        self.structs
            .iter()
            .find(|s| s.module == module)
            .map(|s| s.fields.as_slice())
    }

    pub fn has_struct_field(&self, module: &str, field: &str) -> bool {
        self.struct_fields(module)
            .is_some_and(|f| f.iter().any(|x| x == field))
    }

    /// Modules that pull `module` into scope.
    pub fn bound_by(&self, module: &str) -> Vec<&str> {
        let mut seen: Vec<&str> = Vec::new();
        for edge in self.imports.importers_of(module) {
            if edge.is_binding() && !seen.contains(&edge.from.as_str()) {
                if let Some((_, path)) = self.modules.iter().find(|(n, _)| n == &edge.from) {
                    seen.push(path.as_str());
                }
            }
        }
        seen
    }
}

/// The facts of one file, in one call.
pub fn file_facts(tree: &rowan::SyntaxNode<crate::syntax::kind::Bestowen>, src: &str) -> FileFacts {
    let index = module_index(tree, src);
    let aliases = AliasTable::from_index(&index);
    let structs = StructIndex::from_index(&index);
    let imports = ImportGraph::from_index(&index);
    FileFacts {
        index: Some(index),
        aliases,
        structs,
        imports,
    }
}

/// The facts of a file that declares nothing. Used for scripts and configs so
/// callers do not need an `Option` dance.
pub fn empty_facts() -> FileFacts {
    FileFacts {
        index: None,
        aliases: AliasTable::new(),
        structs: StructIndex::default(),
        imports: ImportGraph::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::parse_str;

    fn index_of(src: &str) -> ModuleIndex {
        module_index(&parse_str(src).syntax, src)
    }

    #[test]
    fn records_modules_defs_and_arities() {
        let src = "defmodule Outer.Inner do\n  def run(a, b), do: :ok\n  def zero, do: :ok\n  defp helper(x), do: x\nend\n";
        let index = index_of(src);
        assert_eq!(index.modules.len(), 1);
        let m = &index.modules[0];
        assert_eq!(m.name, "Outer.Inner");
        assert_eq!(m.line, 1);

        let run = m.defs.iter().find(|d| d.name == "run").expect("no run");
        assert_eq!(run.arity, 2);
        assert_eq!(run.kind, DefKind::Def);
        assert!(run.kind.is_exported());

        let zero = m.defs.iter().find(|d| d.name == "zero").expect("no zero");
        assert_eq!(
            zero.arity, 0,
            "a definition with no parameter list is arity 0"
        );

        let helper = m
            .defs
            .iter()
            .find(|d| d.name == "helper")
            .expect("no helper");
        assert_eq!(helper.kind, DefKind::Defp);
        assert!(!helper.kind.is_exported(), "defp is private");
    }

    fn arities_of(src: &str, name: &str) -> Vec<u32> {
        let index = index_of(src);
        let mut v: Vec<u32> = index.modules[0]
            .defs
            .iter()
            .filter(|d| d.name == name)
            .map(|d| d.arity)
            .collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn a_default_is_not_an_extra_parameter() {
        // `def f(a, b \\ 1)` takes two arguments, so the largest arity is 2
        // even though three names appear in the head.
        assert_eq!(
            arities_of("defmodule A do\n  def f(a, b \\\\ 1), do: :ok\nend\n", "f"),
            [1, 2],
            "two parameters with one default define f/1 and f/2"
        );
    }

    #[test]
    fn arity_ignores_commas_inside_a_default_value() {
        // A default that is itself a call must not add an argument.
        assert_eq!(
            arities_of(
                "defmodule A do\n  def f(a, b \\\\ g(x, y)), do: :ok\nend\n",
                "f"
            ),
            [1, 2],
            "the comma inside g(x, y) belongs to g, not to f"
        );
    }
    #[test]
    fn a_parenless_def_head_counts_its_top_level_parameters() {
        assert_eq!(
            arities_of("defmodule A do\n  def f a, b do\n    a\n  end\nend\n", "f"),
            [2]
        );
        assert_eq!(
            arities_of("defmodule A do\n  def f a, b, do: a\nend\n", "f"),
            [2]
        );
    }

    #[test]
    fn a_call_in_a_body_is_not_a_parameter_list() {
        // A head with no parentheses has no parameter list at all, so every
        // one of these defines arity 0. Reading the first parenthesised group
        // anywhere in the clause found the body's first call instead and gave
        // `no_args` the arity of `M.add/2` -- which then made goto-definition
        // and references miss every parameterless definition.
        for (src, what) in [
            (
                "defmodule A do\n  def no_args do\n    M.add(1, 2)\n  end\nend\n",
                "a `do` body calling a two-argument function",
            ),
            (
                "defmodule A do\n  def no_args do\n    M.add()\n  end\nend\n",
                "a `do` body calling a nullary function",
            ),
            (
                "defmodule A do\n  def no_args, do: M.add(1, 2)\nend\n",
                "a keyword-form body calling a two-argument function",
            ),
            (
                "defmodule A do\n  defmacro no_args do\n    :ok\n  end\nend\n",
                "a body with no call at all",
            ),
            (
                "defmodule A do\n  defmacro no_args do\n    quote do\n      M.add(1, 2)\n    end\n\
                 end\nend\n",
                "a quoted body, which is opaque to the semantic layer",
            ),
            (
                "defmodule A do\n  defmacro no_args do\n    quote do\n      M.add()\n    end\n\
                 end\nend\n",
                "a quoted body with a nullary call",
            ),
        ] {
            assert_eq!(arities_of(src, "no_args"), [0], "{what}");
        }
    }

    /// Trailing keyword arguments are one argument, not one per pair.
    ///
    /// `defp reply(state, ack: a, window: w)` takes two arguments: `state` and a
    /// keyword list. Counting the comma between the pairs made it `reply/3`, so
    /// every call `reply(state, ack: x, window: y)` -- which `call_sites` reads
    /// correctly as `reply/2` -- failed to resolve, because `definition_target`
    /// matches on name and arity. Found in
    /// `Example.Transport.UTP.ConnectionTest.reply/2`.
    #[test]
    fn trailing_keyword_arguments_collapse_to_one_argument() {
        for (src, what, want) in [
            (
                "defmodule A do\n  def f(s, a: x), do: s\nend\n",
                "one positional, one keyword",
                [2],
            ),
            (
                "defmodule A do\n  def f(s, a: x, b: y), do: s\nend\n",
                "one positional, two keywords",
                [2],
            ),
            // Keywords only is arity 1: the whole list is the single argument.
            (
                "defmodule A do\n  def f(a: x, b: y), do: x\nend\n",
                "keywords only",
                [1],
            ),
            (
                "defmodule A do\n  def f(s, x, a: k), do: s\nend\n",
                "two positional, one keyword",
                [3],
            ),
            (
                "defmodule A do\n  def f(s, a: [1, 2]), do: s\nend\n",
                "a keyword whose value is a list",
                [2],
            ),
        ] {
            assert_eq!(arities_of(src, "f"), want, "{what}");
        }
    }

    #[test]
    fn a_body_does_not_disturb_a_defaulted_parameter_list() {
        // The dangerous shape: a real head with a default *and* a body call.
        // `M.add(1, 2)` must not turn `f/1..2` into `f/2..3`.
        let src = "defmodule A do\n  def f(a, b \\\\ 1) do\n    M.add(1, 2)\n  end\nend\n";
        assert_eq!(
            arities_of(src, "f"),
            [1, 2],
            "the head still defines f/1 and f/2"
        );

        // And a default that is itself a call, with another call in the body.
        let src = "defmodule A do\n  def f(a, b \\\\ g(1, 2)) do\n    M.add(1, 2)\n  end\nend\n";
        assert_eq!(
            arities_of(src, "f"),
            [1, 2],
            "a call default is still one parameter"
        );
    }

    #[test]
    fn a_map_pattern_in_a_head_is_not_the_body() {
        // `%{a: b}` and `[k: v]` parse as KeywordPair, the same node the
        // `, do:` body form uses. Reading one of those as the body truncated
        // these to arity 0 -- a real bug on real corpus files, not a
        // hypothetical one.
        let src = "defmodule A do\n  def f(%{id: id, ip: ip}), do: {id, ip}\n  \
                   def g(%{id: id}, %{x: x}), do: {id, x}\n  \
                   def h(a, [uri: uri, diagnostics: ds], b), do: {a, b}\n  \
                   def k({:insert, %{id: id} = node}, from, state), do: {node, from, state}\n\
                   def l({event, %{name: name}}, state) when event in [:a, :b] do\n\
                     {:noreply, state}\n                   end\n\
                 end\n";
        assert_eq!(
            arities_of(src, "f"),
            [1],
            "one map pattern is one parameter"
        );
        assert_eq!(arities_of(src, "g"), [2]);
        assert_eq!(arities_of(src, "h"), [3]);
        assert_eq!(arities_of(src, "k"), [3]);
        assert_eq!(
            arities_of(src, "l"),
            [2],
            "a guard does not hide the parameter list"
        );
    }

    #[test]
    fn a_destructured_parameter_still_counts_as_one_argument() {
        // The parameters can be patterns, so when the *only* parameter is one
        // every token inside the list sits below depth 1. Counting only
        // tokens at depth 1 read these as arity 0, and since
        // `definition_target` resolves on (name, arity), that made each of
        // them unreachable from its own call sites. Found by comparing the
        // index against Elixir's own compiler on the owner's corpus; the
        // expected arities below are what the compiler records.
        let src = "defmodule A do\n  \
                   def cons([head | _tail]), do: head\n  \
                   def pair({a, b}), do: {a, b}\n  \
                   def bits(<<byte::8>>), do: byte\n  \
                   def mixed([head | _tail], other), do: {head, other}\n  \
                   def plain(a), do: a\n\
                   end\n";
        assert_eq!(arities_of(src, "cons"), [1]);
        assert_eq!(arities_of(src, "pair"), [1]);
        assert_eq!(arities_of(src, "bits"), [1]);
        assert_eq!(arities_of(src, "mixed"), [2]);
        assert_eq!(arities_of(src, "plain"), [1]);
    }

    #[test]
    fn clauses_are_grouped_and_counted() {
        // The parse tree emits one `Def` per clause. Grouping is L3's job.
        let src = "defmodule A do\n  def run(a), do: :ok\n  def run(b), do: :no\n  def run(c), do: :maybe\nend\n";
        let index = index_of(src);
        let runs: Vec<_> = index.modules[0]
            .defs
            .iter()
            .filter(|d| d.name == "run")
            .collect();
        assert_eq!(
            runs.len(),
            1,
            "three clauses of one function must group into one entry"
        );
        assert_eq!(runs[0].clauses, 3);
        assert_eq!(runs[0].arity, 1);
    }

    #[test]
    fn distinct_arities_are_distinct_definitions() {
        let index = index_of("defmodule A do\n  def f(), do: :a\n  def f(x), do: :b\nend\n");
        assert_eq!(
            index.modules[0].defs.len(),
            2,
            "arity is part of the identity"
        );
    }

    #[test]
    fn nested_modules_take_their_qualified_name() {
        let src = "defmodule Outer do\n  defmodule Inner do\n    def go, do: :ok\n  end\nend\n";
        let index = index_of(src);
        let names: Vec<&str> = index.modules.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["Outer", "Outer.Inner"]);
        // Each module owns only its own definitions.
        assert!(index.module("Outer").unwrap().defs.is_empty());
        assert_eq!(index.module("Outer.Inner").unwrap().defs.len(), 1);
    }

    #[test]
    fn doc_above_a_definition_is_attached() {
        let src = "defmodule A do\n  @doc \"adds two\"\n  def add(a, b), do: a + b\nend\n";
        let index = index_of(src);
        assert_eq!(
            index.modules[0].defs[0].doc.as_deref(),
            Some("\"adds two\"")
        );
    }

    #[test]
    fn a_doc_far_from_its_definition_is_not_attached() {
        // An intervening definition means the doc belongs to that one.
        let src = "defmodule A do\n  @doc \"about f\"\n  def g, do: :ok\n\n  def f, do: :ok\nend\n";
        let index = index_of(src);
        let f = index.modules[0]
            .defs
            .iter()
            .find(|d| d.name == "f")
            .unwrap();
        assert_eq!(
            f.doc, None,
            "a doc must attach to the definition it precedes"
        );
    }

    /// `alias __MODULE__.Tracker` means "the Tracker beside me".
    ///
    /// It arrives as a single `Identifier` token rather than a dotted `Alias`,
    /// so the parser never wraps it in the `Call` node an ordinary alias gets
    /// and `first_alias` skipped it entirely -- the directive was recorded with
    /// an empty target. An alias fix that only looked at `Directive` would have
    /// compiled, passed every test, and never fired.
    ///
    /// The enclosing module is only knowable when the table is built, so the
    /// prefix is captured here and expanded there.
    #[test]
    fn a_self_module_alias_resolves_to_the_enclosing_module() {
        let src = "defmodule Example.Peer.PEX do\n  alias __MODULE__.Tracker\n  \
                   def go, do: Tracker.start_link([])\n\n  \
                   defmodule Tracker do\n    def start_link(_), do: :ok\n  end\nend\n";
        let index = index_of(src);
        assert_eq!(
            index.directives[0].target, "__MODULE__.Tracker",
            "the prefix has to survive into the Directive for anything to expand it"
        );
        let table = AliasTable::from_index(&index);
        assert_eq!(
            table.binding("Tracker").map(|e| e.target.as_str()),
            Some("Example.Peer.PEX.Tracker"),
            "`__MODULE__` is the enclosing module, not the literal text"
        );
    }

    /// `alias A.{B, C}` is two aliases, and reading one target off the front
    /// dropped both.
    ///
    /// Grouped aliases are idiomatic: `example` uses `alias Fixture.{Board,
    /// FEN, Move, MoveGen, Piece}`, and `Example` uses `alias
    /// Example.Peer.{Connection, Controller, Metadata, Picker}`. With `B` and
    /// `C` missing from the table, every call through the group resolved against
    /// a module that does not exist -- and in a workspace that happened to hold
    /// a module of the same name, against the *wrong* one, which is how this
    /// showed up as 25 false "does not define" findings rather than as silence.
    #[test]
    fn a_grouped_alias_becomes_one_entry_per_member() {
        let src = "defmodule S do\n  alias Example.Peer.{Connection, Controller}\n  alias Solo.Helper\nend\n";
        let table = AliasTable::from_index(&index_of(src));
        assert_eq!(
            table.binding("Connection").map(|e| e.target.as_str()),
            Some("Example.Peer.Connection"),
            "the first member of the group"
        );
        assert_eq!(
            table.binding("Controller").map(|e| e.target.as_str()),
            Some("Example.Peer.Controller"),
            "the second member of the group"
        );
        assert_eq!(
            table.binding("Helper").map(|e| e.target.as_str()),
            Some("Solo.Helper"),
            "an ungrouped alias still works"
        );
        assert!(
            table.binding("Peer").is_none(),
            "`Example.Peer` was never one of the aliases"
        );
    }

    #[test]
    fn directives_are_recorded_with_target_and_options() {
        let src = "defmodule A do\n  alias Foo.Bar\n  import Enum, only: [map: 1]\n  require Logger\n  use GenServer\nend\n";
        let index = index_of(src);
        let kinds: Vec<DirectiveKind> = index.directives.iter().map(|d| d.kind).collect();
        assert!(kinds.contains(&DirectiveKind::Alias));
        assert!(kinds.contains(&DirectiveKind::Import));
        assert!(kinds.contains(&DirectiveKind::Require));
        assert!(kinds.contains(&DirectiveKind::Use));

        let import = index
            .directives
            .iter()
            .find(|d| d.kind == DirectiveKind::Import)
            .unwrap();
        assert_eq!(import.target, "Enum");
        assert!(
            import.options.contains("only:"),
            "options are kept verbatim, got {:?}",
            import.options
        );
    }

    #[test]
    fn defstruct_fields_are_recorded_separately_from_functions() {
        // `defstruct` is not a zero-arity function, and treating it as one
        // would put a struct in `references` for the name `%Foo{}`.
        let src = "defmodule A do\n  defstruct [:a, :b, c: 1]\n  def f, do: :ok\nend\n";
        let index = index_of(src);
        assert_eq!(index.modules[0].structs, ["a", "b", "c"]);
        assert_eq!(index.modules[0].defs.len(), 1);
        assert_eq!(index.modules[0].defs[0].name, "f");
    }

    #[test]
    fn a_file_with_no_modules_indexes_to_nothing_rather_than_failing() {
        let index = index_of("# just a comment\nx = 1\n");
        assert!(index.modules.is_empty());
        assert!(index.defs().next().is_none());
    }

    #[test]
    fn index_is_computable_from_a_broken_file() {
        // The whole point: a file that does not compile still yields what it
        // managed to declare before the parser gave up on it.
        let src = "defmodule A do\n  def good, do: :ok\n  def broken(\n";
        let index = index_of(src);
        assert_eq!(index.modules.len(), 1);
        assert!(
            index.modules[0].defs.iter().any(|d| d.name == "good"),
            "a definition before the error must survive: {:?}",
            index.modules[0].defs
        );
    }

    // ---- AliasTable ---------------------------------------------------

    fn aliases(src: &str) -> AliasTable {
        AliasTable::from_index(&module_index(&parse_str(src).syntax, src))
    }

    #[test]
    fn an_alias_binds_its_last_segment() {
        let table = aliases("defmodule A do\n  alias Foo.Bar\nend\n");
        assert_eq!(table.entries.len(), 1);
        assert_eq!(table.entries[0].target, "Foo.Bar");
        assert_eq!(table.entries[0].short, "Bar");
        assert_eq!(table.resolve("Bar"), Resolution::Resolved("Foo.Bar".into()),);
    }

    #[test]
    fn as_renames_the_binding() {
        let table = aliases("defmodule A do\n  alias Foo.Bar, as: Baz\nend\n");
        assert_eq!(table.entries[0].short, "Baz");
        assert_eq!(table.resolve("Baz"), Resolution::Resolved("Foo.Bar".into()));
        // The original last segment is not bound by an `as:` rename.
        assert_eq!(table.resolve("Bar"), Resolution::Resolved("Bar".into()));
    }

    #[test]
    fn a_later_alias_shadows_an_earlier_one() {
        // Order is the feature. Storing this as a map would lose it.
        let table = aliases("defmodule A do\n  alias Foo.Bar\n  alias Other.Bar\nend\n");
        assert_eq!(
            table.resolve("Bar"),
            Resolution::Resolved("Other.Bar".into())
        );
        // The earlier binding is still there, it is just not the nearest.
        assert_eq!(table.entries[0].target, "Foo.Bar");
    }

    #[test]
    fn a_chain_expands_to_the_full_name() {
        let table = aliases("defmodule A do\n  alias Foo\n  alias Foo.Bar\nend\n");
        assert_eq!(table.resolve("Bar"), Resolution::Resolved("Foo.Bar".into()),);
        assert_eq!(table.resolve("Foo"), Resolution::Resolved("Foo".into()));
    }

    #[test]
    fn a_self_referential_alias_terminates_rather_than_looping() {
        // Roadmap 2.8 asks that an alias cycle resolve or report, never loop.
        // With per-file single-segment short names a cycle cannot be
        // constructed at all; what can be checked is that the pathological
        // inputs terminate, which is the property a fuzzer depends on.
        for src in [
            "defmodule A do\n  alias B.Bar, as: B\nend\n",
            "defmodule A do\n  alias A\n  alias A.A\n  alias A.A.A\nend\n",
            "defmodule A do\n  alias A.B, as: A\n  alias B.C, as: B\nend\n",
        ] {
            let _ = aliases(src).resolve("A");
            let _ = aliases(src).resolve("B");
        }
    }

    #[test]
    fn an_unknown_name_resolves_to_itself() {
        // A name with no alias means itself. Returning nothing would make every
        // unresolved reference look like an error.
        let table = aliases("defmodule A do\n  alias Foo.Bar\nend\n");
        assert_eq!(table.resolve("Enum"), Resolution::Resolved("Enum".into()));
    }

    #[test]
    fn a_qualified_name_is_rewritten_by_its_head_alias() {
        // How L3 answers `Enum.map/2` when only `alias My.Enum` was written.
        let aliased = aliases("defmodule A do\n  alias My.Enum\nend\n");
        assert_eq!(aliased.resolve_qualified("Enum.map"), "My.Enum.map");

        // An already-qualified head must not be doubled.
        let identity = aliases("defmodule A do\n  alias Enum\nend\n");
        assert_eq!(identity.resolve_qualified("Enum.map"), "Enum.map");

        // A head with no alias at all is left alone rather than reported.
        let none = aliases("defmodule A do\n  alias Other.Thing\nend\n");
        assert_eq!(none.resolve_qualified("Enum.map"), "Enum.map");
    }

    #[test]
    fn aliases_are_read_in_source_order_with_lines() {
        let table = aliases("defmodule A do\n  alias One.Two\n  alias Three.Four, as: X\nend\n");
        assert_eq!(table.entries.len(), 2);
        assert_eq!(table.entries[0].line, 2);
        assert_eq!(table.entries[1].line, 3);
        assert_eq!(table.entries[1].short, "X");
    }

    // ---- DefMap --------------------------------------------------------

    #[test]
    fn a_definition_is_found_by_module_name_and_arity() {
        let index =
            index_of("defmodule A do\n  def run(a), do: :ok\n  def run(a, b), do: :ok\nend\n");
        assert!(index.declares("A"));
        assert!(!index.declares("B"));
        assert_eq!(index.find("A", "run", 1).unwrap().signature(), "run/1");
        assert_eq!(
            index.find("A", "run", 2).unwrap().qualified_signature("A"),
            "A.run/2"
        );
        assert!(
            index.find("A", "run", 3).is_none(),
            "arity is part of identity"
        );
        assert_eq!(index.find_all_arities("A", "run").len(), 2);
        assert_eq!(index.find_all_arities("A", "absent").len(), 0);
        assert!(
            index.find("Missing", "run", 1).is_none(),
            "an undeclared module must not resolve"
        );
    }

    // ---- StructIndex and ImportGraph ------------------------------------

    #[test]
    fn struct_fields_are_keyed_by_module_not_by_struct_name() {
        // `%Foo{}` is written `Foo` even though the module is `MyApp.Foo`.
        let index = index_of("defmodule MyApp.Foo do\n  defstruct [:id, :name]\nend\n");
        let structs = StructIndex::from_index(&index);
        assert_eq!(structs.structs.len(), 1);
        assert_eq!(structs.structs[0].module, "MyApp.Foo");
        assert!(structs.has_field("MyApp.Foo", "id"));
        assert!(!structs.has_field("MyApp.Foo", "nope"));
        assert!(
            !structs.has_field("Foo", "id"),
            "the short name is not the key"
        );
    }

    #[test]
    fn a_module_without_defstruct_declares_no_struct() {
        let index = index_of("defmodule A do\n  def f, do: :ok\nend\n");
        assert!(StructIndex::from_index(&index).structs.is_empty());
    }

    #[test]
    fn duplicate_fields_across_two_defstructs_are_merged_once() {
        let index = index_of("defmodule A do\n  defstruct [:a, :b]\n  defstruct [:b, :c]\nend\n");
        let structs = StructIndex::from_index(&index);
        assert_eq!(structs.fields_of("A").unwrap(), ["a", "b", "c"]);
        // Two declarations, one struct.
        assert_eq!(structs.structs.len(), 1);
    }

    #[test]
    fn import_edges_point_from_the_module_that_wrote_them() {
        let src = "defmodule A do\n  import Enum, only: [map: 1]\n  require Logger\n  use GenServer\n  alias Foo.Bar\nend\n";
        let graph = ImportGraph::from_index(&index_of(src));
        // `alias` is not an import edge; it is a renaming.
        assert_eq!(graph.edges.len(), 3);
        assert!(graph.edges.iter().all(|e| e.from == "A"));
        let kinds: Vec<DirectiveKind> = graph.edges.iter().map(|e| e.kind).collect();
        assert!(kinds.contains(&DirectiveKind::Import));
        assert!(kinds.contains(&DirectiveKind::Require));
        assert!(kinds.contains(&DirectiveKind::Use));
        assert_eq!(graph.imports_of("A").len(), 3);
        assert_eq!(graph.importers_of("Enum").len(), 1);
    }

    #[test]
    fn a_nested_modules_import_belongs_to_the_nested_module() {
        // Attributing an inner module's `use` to its parent is the kind of
        // wrong answer that makes `goto_definition` land in the wrong file.
        let src = "defmodule Outer do\n  use GenServer\n  defmodule Inner do\n    use Supervisor\n  end\nend\n";
        let graph = ImportGraph::from_index(&index_of(src));
        let mut froms: Vec<&str> = graph.edges.iter().map(|e| e.from.as_str()).collect();
        froms.sort_unstable();
        assert_eq!(froms, ["Outer", "Outer.Inner"]);
        assert_eq!(graph.importers_of("Supervisor")[0].from, "Outer.Inner");
    }

    #[test]
    fn importers_are_reported_once_even_with_several_imports() {
        let src = "defmodule A do\n  import Enum\n  import String\n  use GenServer\nend\n";
        let graph = ImportGraph::from_index(&index_of(src));
        let bound = graph.bound_by("GenServer");
        assert_eq!(bound, ["A"], "one module, however many ways it imports");
    }

    #[test]
    fn an_empty_graph_answers_nothing_rather_than_failing() {
        let graph = ImportGraph::from_index(&index_of("x = 1\n"));
        assert!(graph.edges.is_empty());
        assert!(graph.importers_of("Anything").is_empty());
        assert!(graph.bound_by("Anything").is_empty());
    }

    // ---- Workspace -----------------------------------------------------

    fn facts_for(src: &str) -> FileFacts {
        file_facts(&parse_str(src).syntax, src)
    }

    fn workspace_of(sources: &[(&str, &str)]) -> Workspace {
        let files: Vec<_> = sources
            .iter()
            .map(|(path, src)| (path.to_string(), facts_for(src)))
            .collect();
        Workspace::from_files(&files)
    }

    #[test]
    fn the_workspace_aggregates_across_files() {
        let ws = workspace_of(&[
            ("a.ex", "defmodule A do\n  def run, do: :a\nend\n"),
            ("b.ex", "defmodule B do\n  use A\n  defstruct [:x]\nend\n"),
        ]);
        assert_eq!(ws.module_count(), 2);
        assert!(ws.declares("A"));
        assert!(!ws.declares("C"));
        assert_eq!(ws.file_of("B"), Some("b.ex"));
        // Only `A` defines a function; `B` declares a struct, which is not
        // a definition and is counted separately.
        assert_eq!(ws.def_counts, 1);
        assert_eq!(ws.struct_fields("B").unwrap(), ["x"]);
        assert_eq!(ws.imports.imports_of("B").len(), 1);
    }

    #[test]
    fn a_file_declaring_nothing_contributes_nothing_and_does_not_fail() {
        let ws = workspace_of(&[
            ("a.ex", "defmodule A do\n  def run, do: :a\nend\n"),
            ("config.exs", "import Config\n"),
        ]);
        assert_eq!(ws.module_count(), 1);
    }

    #[test]
    fn two_files_declaring_the_same_module_keep_the_first() {
        // Elixir refuses to load both. Silently picking the second would hide
        // the conflict; picking the first at least is deterministic.
        let ws = workspace_of(&[
            ("first.ex", "defmodule Dup do\n  def run, do: 1\nend\n"),
            ("second.ex", "defmodule Dup do\n  def run, do: 2\nend\n"),
        ]);
        assert_eq!(ws.module_count(), 1);
        assert_eq!(ws.file_of("Dup"), Some("first.ex"));
    }

    #[test]
    fn mutually_recursive_modules_produce_an_answer_and_terminate() {
        // Roadmap 2.6. Elixir protocols and behaviours routinely reference
        // each other, so this is the normal case, not an edge case. What is
        // forbidden is a hang.
        let ws = workspace_of(&[
            (
                "left.ex",
                "defmodule Left do\n  @behaviour Right\n  def ping, do: Right.pong()\nend\n",
            ),
            (
                "right.ex",
                "defmodule Right do\n  @behaviour Left\n  def pong, do: Left.ping()\nend\n",
            ),
        ]);
        // Both modules are indexed, and the cycle between them is visible
        // rather than fatal.
        assert_eq!(ws.module_count(), 2);
        assert!(ws.declares("Left"));
        assert!(ws.declares("Right"));
        // Asking about a module in the cycle answers from what is known,
        // without recursing through the other side.
        assert_eq!(ws.file_of("Right"), Some("right.ex"));
        assert!(ws.bound_by("Left").len() <= 2);
    }

    #[test]
    fn an_import_cycle_does_not_make_bound_by_recurse() {
        let ws = workspace_of(&[
            ("a.ex", "defmodule A do\n  use B\nend\n"),
            ("b.ex", "defmodule B do\n  use A\nend\n"),
        ]);
        // A imports B and B imports A. The query is a filter over the edge
        // list, so there is nothing to recurse through.
        assert_eq!(ws.bound_by("A").len(), 1);
        assert_eq!(ws.bound_by("B").len(), 1);
    }

    #[test]
    fn a_default_argument_defines_every_arity_above_the_required_one() {
        // `def new(fen \\ @start)` is callable as `new()` and `new(fen)`.
        // Recording only the written arity made every call to a defaulted
        // function look undefined -- a false positive on real corpus code.
        let index = index_of(
            "defmodule G do\n  def new(fen \\\\ @start), do: fen\n  def two(a, b \\\\ 1, c \\\\ 2), do: {a, b, c}\nend\n",
        );
        let module = &index.modules[0];
        let arities = |name: &str| -> Vec<u32> {
            let mut v: Vec<u32> = module
                .defs
                .iter()
                .filter(|d| d.name == name)
                .map(|d| d.arity)
                .collect();
            v.sort_unstable();
            v
        };
        assert_eq!(arities("new"), [0, 1], "one default gives two arities");
        assert_eq!(arities("two"), [1, 2, 3], "two defaults give three arities");
        assert!(index.find("G", "new", 0).is_some());
        assert!(index.find("G", "new", 1).is_some());
        assert!(index.find("G", "new", 2).is_none());
    }

    #[test]
    fn a_top_level_alias_is_recorded() {
        // Aliases outside any module are the majority in scripts and tests.
        // Missing them turned every qualified call into a false positive.
        let index = index_of("alias FixtureEngine\ndefmodule Caller do\n  def go, do: :ok\nend\n");
        let table = AliasTable::from_index(&index);
        assert_eq!(table.entries.len(), 1);
        assert_eq!(table.entries[0].short, "FixtureEngine");
        assert_eq!(
            table.resolve_qualified("FixtureEngine.Game"),
            "FixtureEngine.Game"
        );
    }

    #[test]
    fn a_module_body_alias_is_still_recorded() {
        let index = index_of("defmodule A do\n  alias Foo.Bar\nend\n");
        assert_eq!(AliasTable::from_index(&index).entries.len(), 1);
    }

    #[test]
    fn both_defstruct_forms_declare_fields() {
        // `defstruct a: 1` hangs a `KeywordPair` node off the clause where
        // `defstruct [:a]` hangs a name token, and reading a name off that node
        // dropped the declaration: the tree had a `Def` the index did not
        // account for.
        let index = index_of(
            "defmodule A do\n  defstruct min_query_length: 2\n  defstruct [:a, :b]\nend\n",
        );
        let module = &index.modules[0];
        assert_eq!(module.struct_declarations, 2);
        assert_eq!(module.struct_lines, [2, 3]);
        assert_eq!(module.structs, ["min_query_length", "a", "b"]);
        assert!(
            module.defs.is_empty(),
            "a struct is not a zero-arity function: {:?}",
            module.defs
        );
    }

    #[test]
    fn a_keyword_form_defstruct_names_every_field() {
        let index = index_of("defmodule A do\n  defstruct a: 1, b: :two\nend\n");
        assert_eq!(
            index.modules[0].structs,
            ["a", "b"],
            "a default value is a value, not a field name"
        );
    }
}
