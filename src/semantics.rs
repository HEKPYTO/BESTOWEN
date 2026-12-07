use rowan::{SyntaxNode, TextRange};

use crate::syntax::attrs::{self, Attribute};
use crate::syntax::kind::Bestowen;
use crate::syntax::token::LineIndex;
use crate::syntax::SyntaxKind;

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

    pub fn is_exported(self) -> bool {
        matches!(
            self,
            DefKind::Def
                | DefKind::Defmacro
                | DefKind::Defguard
                | DefKind::Defdelegate
                | DefKind::Defexception
        )
    }
}

#[derive(Clone, Debug)]
pub struct DefEntry {
    pub name: String,
    pub arity: u32,
    pub clauses: u32,
    pub kind: DefKind,
    pub line: u32,
    pub range: TextRange,
    pub doc: Option<String>,
    pub clause_lines: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct ModuleDef {
    pub name: String,
    pub line: u32,
    pub range: TextRange,
    pub defs: Vec<DefEntry>,
    pub structs: Vec<String>,
    pub struct_declarations: usize,
    pub struct_lines: Vec<u32>,
    pub has_defexception: bool,
    pub has_unquote_def: bool,
    pub has_defrecord: bool,
    pub has_function_from_string_or_file: bool,
    pub has_defprotocol: bool,
    pub has_defimpl: bool,
    pub nested: bool,
}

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
    pub target: String,
    pub options: String,
    pub line: u32,
    pub range: TextRange,
}

#[derive(Clone, Debug, Default)]
pub struct ModuleIndex {
    pub modules: Vec<ModuleDef>,
    pub directives: Vec<Directive>,
    pub attributes: Vec<Attribute>,
}

impl ModuleIndex {
    pub fn defs(&self) -> impl Iterator<Item = &DefEntry> {
        self.modules.iter().flat_map(|m| m.defs.iter())
    }

    pub fn module(&self, name: &str) -> Option<&ModuleDef> {
        self.modules.iter().find(|m| m.name == name)
    }

    pub fn exported(&self) -> impl Iterator<Item = (&ModuleDef, &DefEntry)> {
        self.modules
            .iter()
            .flat_map(|m| m.defs.iter().map(move |d| (m, d)))
            .filter(|(_, d)| d.kind.is_exported())
    }
}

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

    read_directives(tree, &mut index.directives, &lines, src);
    for block in tree.descendants().filter(|n| n.kind() == SyntaxKind::Block) {
        read_directives(&block, &mut index.directives, &lines, src);
    }

    group_clauses(&mut index);
    index
}

fn qualified_name(module: &SyntaxNode<Bestowen>, tree: &SyntaxNode<Bestowen>) -> String {
    let own = module
        .children_with_tokens()
        .filter_map(|c| c.into_token())
        .find(|t| t.kind() == SyntaxKind::Alias)
        .map(|t| t.text().to_string())
        .unwrap_or_default();
    let own = defimpl_name(module, own);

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

fn defimpl_name(module: &SyntaxNode<Bestowen>, own: String) -> String {
    // defimpl Inspect, for: X defines Inspect.X, one module per for-type.
    let first = module
        .children_with_tokens()
        .filter_map(|c| c.into_token())
        .find(|t| !t.kind().is_trivia());
    if own.is_empty() || !first.is_some_and(|t| t.text() == "defimpl") {
        return own;
    }
    let mut after_for = false;
    for token in module
        .descendants_with_tokens()
        .filter_map(|c| c.into_token())
        .filter(|t| !t.kind().is_trivia())
    {
        if token.kind() == SyntaxKind::Do {
            break;
        }
        if after_for && token.kind() == SyntaxKind::Alias {
            return format!("{own}.{}", token.text());
        }
        after_for = token.text() == "for:";
    }
    own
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
    let nested = module
        .ancestors()
        .skip(1)
        .any(|a| a.kind() == SyntaxKind::Module && a != *tree);

    let body = module
        .descendants()
        .filter(|n| n.kind() == SyntaxKind::Def)
        .filter(|d| nearest_module(d) == *module)
        .filter(|d| !d.ancestors().any(|a| a.kind() == SyntaxKind::Quote));

    let mut defs = Vec::new();
    let mut structs = Vec::new();
    let mut struct_declarations = 0usize;
    let mut struct_lines = Vec::new();
    let mut has_defexception = false;
    let mut has_unquote_def = false;
    let first = module
        .children_with_tokens()
        .filter_map(|c| c.into_token())
        .find(|t| !t.kind().is_trivia());
    let has_defprotocol = first.as_ref().is_some_and(|t| t.text() == "defprotocol");
    let has_defimpl = first.is_some_and(|t| t.text() == "defimpl");
    // Whether this module itself calls a generator outside a quote. A def
    // naming one defines the generator, not a generated function.
    let calls_own = |names: &[&str]| {
        module
            .descendants_with_tokens()
            .filter_map(|c| c.into_token())
            .filter(|t| t.kind() == SyntaxKind::Identifier && names.contains(&t.text()))
            .any(|t| {
                let Some(parent) = t.parent() else {
                    return false;
                };
                if parent.ancestors().any(|a| a.kind() == SyntaxKind::Quote) {
                    return false;
                }
                let owned = parent
                    .ancestors()
                    .find(|a| a.kind() == SyntaxKind::Module)
                    .is_some_and(|m| m == *module);
                if !owned {
                    return false;
                }
                if parent.kind() == SyntaxKind::FunctionClause {
                    let first = parent
                        .children_with_tokens()
                        .filter_map(|c| c.into_token())
                        .find(|t| !t.kind().is_trivia());
                    if first.is_some_and(|f| f.text_range() == t.text_range()) {
                        return false;
                    }
                }
                true
            })
    };
    let has_defrecord = calls_own(&["defrecord"]);
    let has_function_from_string_or_file =
        calls_own(&["function_from_string", "function_from_file"]);
    for def in body {
        for entry in read_def(&def, lines, src) {
            if entry.name == "unquote" {
                has_unquote_def = true;
                continue;
            }
            if matches!(entry.kind, DefKind::Struct | DefKind::Defexception) {
                if entry.kind == DefKind::Struct {
                    struct_declarations += 1;
                    structs.extend(struct_fields(&def));
                } else {
                    has_defexception = true;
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
        has_defexception,
        has_unquote_def,
        has_defrecord,
        has_function_from_string_or_file,
        has_defprotocol,
        has_defimpl,
        nested,
    }
}

fn nearest_module(node: &SyntaxNode<Bestowen>) -> SyntaxNode<Bestowen> {
    node.ancestors()
        .find(|a| a.kind() == SyntaxKind::Module)
        .unwrap_or_else(|| node.clone())
}

fn struct_fields(def: &SyntaxNode<Bestowen>) -> Vec<String> {
    let mut fields = Vec::new();
    let mut depth = 0usize;
    for token in def.descendants_with_tokens().filter_map(|c| c.into_token()) {
        match token.kind() {
            SyntaxKind::LBracket => depth += 1,
            SyntaxKind::RBracket => depth = depth.saturating_sub(1),
            SyntaxKind::Identifier if depth <= 1 => {
                if let Some(name) = token.text().strip_suffix(':') {
                    fields.push(name.to_string());
                }
            }
            SyntaxKind::Atom if depth == 1 => {
                fields.push(token.text().trim_start_matches(':').to_string())
            }
            _ => {}
        }
    }
    fields
}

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

    let doc = doc_above(def, src);
    (min_arity..=max_arity)
        .map(|arity| DefEntry {
            name: name.clone(),
            arity,
            clauses: 1,
            kind,
            line,
            range,
            doc: doc.clone(),
            clause_lines: vec![line],
        })
        .collect()
}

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
    let mut nested = 0i32;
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
            SyntaxKind::Fn | SyntaxKind::Do => nested += 1,
            SyntaxKind::End if nested > 0 => nested -= 1,
            SyntaxKind::Comma if depth == 0 && nested == 0 => commas += 1,
            SyntaxKind::InMatch if depth == 0 && nested == 0 => defaults += 1,
            _ if depth == 0 && nested == 0 => saw_parameter = true,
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
    let mut nested = 0i32;

    for element in clause.descendants_with_tokens() {
        if depth == 0 && matches!(element.kind(), SyntaxKind::Block | SyntaxKind::KeywordPair) {
            break;
        }
        let element_kind = element.kind();
        let Some(token) = element.into_token() else {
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
            SyntaxKind::Fn | SyntaxKind::Do if depth >= 1 => nested += 1,
            SyntaxKind::End if nested > 0 => nested -= 1,
            SyntaxKind::InMatch if depth == 1 && nested == 0 => defaults += 1,
            SyntaxKind::Comma if depth == 1 && !in_keywords && nested == 0 => commas += 1,
            SyntaxKind::LParen
            | SyntaxKind::LBracket
            | SyntaxKind::LCurly
            | SyntaxKind::LBitstring => {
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
    let written = commas + 1;
    let required = written.saturating_sub(defaults);
    (required, written)
}

fn doc_above(def: &SyntaxNode<Bestowen>, src: &str) -> Option<String> {
    use rowan::NodeOrToken;

    let mut prev = def.prev_sibling_or_token()?;
    loop {
        match prev {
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
    (!members.is_empty()).then_some((prefix, members))
}

fn options_text(node: &SyntaxNode<Bestowen>, target: &str) -> String {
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

#[derive(Clone, Debug)]
pub struct AliasEntry {
    pub target: String,
    pub short: String,
    pub line: u32,
}

#[derive(Clone, Debug, Default)]
pub struct AliasTable {
    pub entries: Vec<AliasEntry>,
}

const MAX_ALIAS_EXPANSION: usize = 16;

impl AliasTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_index(index: &ModuleIndex) -> Self {
        let entries = index
            .directives
            .iter()
            .filter_map(|d| {
                if !matches!(d.kind, DirectiveKind::Alias | DirectiveKind::Require) {
                    return None;
                }
                let target = match d.target.strip_prefix("__MODULE__.") {
                    Some(rest) => match nearest_module_of(d.range, index) {
                        Some(module) => format!("{module}.{rest}"),
                        None => d.target.clone(),
                    },
                    None => d.target.clone(),
                };
                let short = match d.kind {
                    DirectiveKind::Alias => alias_short_name(d).unwrap_or_else(|| {
                        target.rsplit('.').next().unwrap_or_default().to_string()
                    }),
                    // Require binds a short name only with an explicit as:.
                    DirectiveKind::Require => alias_short_name(d)?,
                    _ => return None,
                };
                Some(AliasEntry {
                    target,
                    short,
                    line: d.line,
                })
            })
            .collect();
        Self { entries }
    }

    pub fn binding(&self, short: &str) -> Option<&AliasEntry> {
        self.entries.iter().rev().find(|e| e.short == short)
    }

    pub fn resolve_qualified(&self, qualified: &str) -> std::string::String {
        let Some((head, tail)) = qualified.split_once('.') else {
            return match self.resolve(qualified) {
                Resolution::Resolved(name) => name,
                Resolution::TooDeep { .. } => qualified.to_string(),
            };
        };
        match self.resolve(head) {
            Resolution::Resolved(resolved) if resolved == head => qualified.to_string(),
            Resolution::Resolved(resolved) => format!("{resolved}.{tail}"),
            Resolution::TooDeep { .. } => qualified.to_string(),
        }
    }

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

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Resolution {
    Resolved(std::string::String),
    TooDeep { name: std::string::String },
}

fn alias_short_name(directive: &Directive) -> Option<std::string::String> {
    let rest = directive.options.trim().trim_start_matches(',').trim();
    if !rest.starts_with("as:") {
        return None;
    }
    let name = rest.trim_start_matches("as:").trim();
    let name = name.split(',').next().unwrap_or(name).trim();
    if name.is_empty() || name.contains(char::is_whitespace) {
        return None;
    }
    Some(name.to_string())
}

impl ModuleIndex {
    pub fn module_names(&self) -> impl Iterator<Item = &str> {
        self.modules.iter().map(|m| m.name.as_str())
    }

    pub fn find(&self, module: &str, name: &str, arity: u32) -> Option<&DefEntry> {
        self.module(module)?
            .defs
            .iter()
            .find(|d| d.name == name && d.arity == arity)
    }

    pub fn find_all_arities(&self, module: &str, name: &str) -> Vec<&DefEntry> {
        match self.module(module) {
            Some(m) => m.defs.iter().filter(|d| d.name == name).collect(),
            None => Vec::new(),
        }
    }

    pub fn declares(&self, module: &str) -> bool {
        self.module(module).is_some()
    }

    pub fn resolve_qualified_at(&self, offset: TextRange, qualified: &str) -> String {
        let resolved = AliasTable::from_index(self).resolve_qualified(qualified);
        if resolved != qualified {
            return resolved;
        }
        let Some(enclosing) = nearest_module_of(offset, self) else {
            return resolved;
        };
        // A syntactically nested module is in scope by its last segment
        // inside itself and its descendants; a dotted top-level name is not.
        let mut best_name = String::new();
        let mut best_width = u32::MAX;
        for module in &self.modules {
            if !module.nested || !module.range.contains_range(offset) {
                continue;
            }
            if module.name.rsplit('.').next() != Some(qualified) {
                continue;
            }
            let width = u32::from(module.range.end() - module.range.start());
            if best_width > width {
                best_width = width;
                best_name = module.name.clone();
            }
        }
        if !best_name.is_empty() {
            return best_name;
        }
        let segments: Vec<&str> = enclosing.split('.').collect();
        for take in (1..=segments.len()).rev() {
            let candidate = format!("{}.{}", segments[..take].join("."), qualified);
            if candidate == enclosing || enclosing.starts_with(&format!("{candidate}.")) {
                continue;
            }
            // Only a syntactically nested descendant is in scope by its
            // short name here; a dotted top-level name must not capture it.
            if self.modules.iter().any(|m| m.name == candidate && m.nested) {
                return candidate;
            }
        }
        resolved
    }
}

impl DefEntry {
    pub fn signature(&self) -> String {
        format!("{}/{}", self.name, self.arity)
    }

    pub fn qualified_signature(&self, module: &str) -> String {
        format!("{}.{}", module, self.signature())
    }
}

#[derive(Clone, Debug, Default)]
pub struct StructIndex {
    pub structs: Vec<StructDef>,
}

#[derive(Clone, Debug)]
pub struct StructDef {
    pub module: String,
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

    pub fn has_field(&self, module: &str, field: &str) -> bool {
        self.fields_of(module)
            .is_some_and(|f| f.iter().any(|x| x == field))
    }
}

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

    pub fn importers_of(&self, module: &str) -> Vec<&ImportEdge> {
        self.edges.iter().filter(|e| e.target == module).collect()
    }

    pub fn imports_of(&self, module: &str) -> Vec<&ImportEdge> {
        self.edges.iter().filter(|e| e.from == module).collect()
    }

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

fn dedup_preserving_order(items: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        if !out.iter().any(|x| x == item) {
            out.push(item.clone());
        }
    }
    out
}

#[derive(Clone, Debug)]
pub struct FileFacts {
    pub index: Option<ModuleIndex>,
    pub aliases: AliasTable,
    pub structs: StructIndex,
    pub imports: ImportGraph,
}

#[derive(Clone, Debug, Default)]
pub struct Workspace {
    pub modules: Vec<(String, String)>,
    pub structs: Vec<StructDef>,
    pub imports: ImportGraph,
    pub def_counts: usize,
}

impl Workspace {
    pub fn from_files(files: &[(String, FileFacts)]) -> Self {
        let mut modules = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut structs = Vec::new();
        let mut edges = Vec::new();
        let mut def_counts = 0usize;

        for (path, facts) in files {
            for module in facts.index.iter().flat_map(|i| i.modules.iter()) {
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
        assert_eq!(
            arities_of("defmodule A do\n  def f(a, b \\\\ 1), do: :ok\nend\n", "f"),
            [1, 2],
            "two parameters with one default define f/1 and f/2"
        );
    }

    #[test]
    fn arity_ignores_commas_inside_a_default_value() {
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
        let src = "defmodule A do\n  def f(a, b \\\\ 1) do\n    M.add(1, 2)\n  end\nend\n";
        assert_eq!(
            arities_of(src, "f"),
            [1, 2],
            "the head still defines f/1 and f/2"
        );

        let src = "defmodule A do\n  def f(a, b \\\\ g(1, 2)) do\n    M.add(1, 2)\n  end\nend\n";
        assert_eq!(
            arities_of(src, "f"),
            [1, 2],
            "a call default is still one parameter"
        );
    }

    #[test]
    fn a_map_pattern_in_a_head_is_not_the_body() {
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
        assert!(index.module("Outer").unwrap().defs.is_empty());
        assert_eq!(index.module("Outer.Inner").unwrap().defs.len(), 1);
        assert!(!index.module("Outer").unwrap().nested);
        assert!(
            index.module("Outer.Inner").unwrap().nested,
            "a defmodule inside another defmodule is syntactically nested"
        );
    }

    #[test]
    fn a_syntactically_nested_module_resolves_its_last_segment_to_itself() {
        let src = "defmodule Outer do\n  defmodule PassThroughRouter do\n    def push_stack(conn, value), do: conn\n    def plug(conn, opts), do: PassThroughRouter.push_stack(conn, opts)\n  end\nend\n";
        let index = index_of(src);
        let at = src.find("PassThroughRouter.push_stack").unwrap() as u32;
        assert_eq!(
            index.resolve_qualified_at(TextRange::empty(at.into()), "PassThroughRouter"),
            "Outer.PassThroughRouter",
            "a nested PassThroughRouter calling itself by its short name means the nested module"
        );
    }

    #[test]
    fn a_dotted_top_level_module_does_not_resolve_its_last_segment_to_itself() {
        let src = "defmodule Absinthe.Logger do\n  def go, do: Logger.log(1, 2)\nend\n";
        let index = index_of(src);
        let at = src.find("Logger.log").unwrap() as u32;
        assert_eq!(
            index.resolve_qualified_at(TextRange::empty(at.into()), "Logger"),
            "Logger",
            "Absinthe.Logger was written dotted at top level, so Logger stays top-level"
        );
    }

    #[test]
    fn a_nested_descendant_resolves_its_nested_ancestor_by_last_segment() {
        let src = "defmodule Outer do\n  defmodule PassThroughRouter do\n    def push_stack(conn, value), do: conn\n    defmodule ModulePlug do\n      def call(conn, opts), do: PassThroughRouter.push_stack(conn, opts)\n    end\n  end\nend\n";
        let index = index_of(src);
        let at = src.find("PassThroughRouter.push_stack").unwrap() as u32;
        assert_eq!(
            index.resolve_qualified_at(TextRange::empty(at.into()), "PassThroughRouter"),
            "Outer.PassThroughRouter",
            "ModulePlug sits inside the nested PassThroughRouter, so its short name is in scope there"
        );
    }

    #[test]
    fn a_dotted_descendant_does_not_capture_a_top_level_name() {
        let src = "defmodule Zoo do\n  def go, do: Application.stop(:zoo)\nend\n\ndefmodule Zoo.Application do\n  def start(_type, _args), do: :ok\nend\n";
        let index = index_of(src);
        let at = src.find("Application.stop").unwrap() as u32;
        assert_eq!(
            index.resolve_qualified_at(TextRange::empty(at.into()), "Application"),
            "Application",
            "Zoo.Application was written dotted at top level, so Application stays top-level"
        );
    }

    #[test]
    fn a_syntactically_nested_descendant_is_still_captured_from_its_parent() {
        let src = "defmodule Outer do\n  def go, do: Inner.run(1)\n  defmodule Inner do\n    def run(x), do: x\n  end\nend\n";
        let index = index_of(src);
        let at = src.find("Inner.run").unwrap() as u32;
        assert_eq!(
            index.resolve_qualified_at(TextRange::empty(at.into()), "Inner"),
            "Outer.Inner",
            "Inner is a defmodule inside Outer, so its short name is in scope in Outer"
        );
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
        let src = "defmodule A do\n  def good, do: :ok\n  def broken(\n";
        let index = index_of(src);
        assert_eq!(index.modules.len(), 1);
        assert!(
            index.modules[0].defs.iter().any(|d| d.name == "good"),
            "a definition before the error must survive: {:?}",
            index.modules[0].defs
        );
    }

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
        assert_eq!(table.resolve("Bar"), Resolution::Resolved("Bar".into()));
    }

    #[test]
    fn require_with_as_binds_the_short_name() {
        let src = "defmodule Caller do\n  require Lib.Utils, as: Utils\n  def go(a, b, c, d), do: Utils.validate_in(a, b, c, d)\nend\n";
        let table = aliases(src);
        assert_eq!(
            table.binding("Utils").map(|e| e.target.as_str()),
            Some("Lib.Utils"),
            "require with as: is an alias for qualified calls"
        );
        assert_eq!(
            table.resolve_qualified("Utils.validate_in"),
            "Lib.Utils.validate_in"
        );
        let index = index_of(src);
        let at = src.find("Utils.validate_in").unwrap() as u32;
        assert_eq!(
            index.resolve_qualified_at(TextRange::empty(at.into()), "Utils"),
            "Lib.Utils"
        );
    }

    #[test]
    fn require_without_as_creates_no_short_alias() {
        let table = aliases("defmodule A do\n  require Lib.Utils\nend\n");
        assert!(
            table.binding("Utils").is_none(),
            "require without as: creates no short alias"
        );
        assert_eq!(
            table.resolve_qualified("Utils.validate_in"),
            "Utils.validate_in"
        );
        assert_eq!(
            table.resolve_qualified("Lib.Utils.validate_in"),
            "Lib.Utils.validate_in"
        );
    }

    #[test]
    fn a_later_alias_shadows_an_earlier_one() {
        let table = aliases("defmodule A do\n  alias Foo.Bar\n  alias Other.Bar\nend\n");
        assert_eq!(
            table.resolve("Bar"),
            Resolution::Resolved("Other.Bar".into())
        );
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
        let table = aliases("defmodule A do\n  alias Foo.Bar\nend\n");
        assert_eq!(table.resolve("Enum"), Resolution::Resolved("Enum".into()));
    }

    #[test]
    fn a_qualified_name_is_rewritten_by_its_head_alias() {
        let aliased = aliases("defmodule A do\n  alias My.Enum\nend\n");
        assert_eq!(aliased.resolve_qualified("Enum.map"), "My.Enum.map");

        let identity = aliases("defmodule A do\n  alias Enum\nend\n");
        assert_eq!(identity.resolve_qualified("Enum.map"), "Enum.map");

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

    #[test]
    fn struct_fields_are_keyed_by_module_not_by_struct_name() {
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
        assert_eq!(structs.structs.len(), 1);
    }

    #[test]
    fn import_edges_point_from_the_module_that_wrote_them() {
        let src = "defmodule A do\n  import Enum, only: [map: 1]\n  require Logger\n  use GenServer\n  alias Foo.Bar\nend\n";
        let graph = ImportGraph::from_index(&index_of(src));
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
        let ws = workspace_of(&[
            ("first.ex", "defmodule Dup do\n  def run, do: 1\nend\n"),
            ("second.ex", "defmodule Dup do\n  def run, do: 2\nend\n"),
        ]);
        assert_eq!(ws.module_count(), 1);
        assert_eq!(ws.file_of("Dup"), Some("first.ex"));
    }

    #[test]
    fn mutually_recursive_modules_produce_an_answer_and_terminate() {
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
        assert_eq!(ws.module_count(), 2);
        assert!(ws.declares("Left"));
        assert!(ws.declares("Right"));
        assert_eq!(ws.file_of("Right"), Some("right.ex"));
        assert!(ws.bound_by("Left").len() <= 2);
    }

    #[test]
    fn an_import_cycle_does_not_make_bound_by_recurse() {
        let ws = workspace_of(&[
            ("a.ex", "defmodule A do\n  use B\nend\n"),
            ("b.ex", "defmodule B do\n  use A\nend\n"),
        ]);
        assert_eq!(ws.bound_by("A").len(), 1);
        assert_eq!(ws.bound_by("B").len(), 1);
    }

    #[test]
    fn a_default_argument_defines_every_arity_above_the_required_one() {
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
    fn a_default_anonymous_function_does_not_inflate_arity() {
        let index = index_of(
            "defmodule G do\n  def new(map, mapper \\\\ fn _cid, content -> content end), do: map\nend\n",
        );
        assert!(
            index.find("G", "new", 1).is_some(),
            "the required arity exists"
        );
        assert!(
            index.find("G", "new", 2).is_some(),
            "the written arity exists"
        );
        assert!(
            index.find("G", "new", 3).is_none(),
            "the comma inside the default fn is not a parameter"
        );
    }

    #[test]
    fn a_top_level_alias_is_recorded() {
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
