use crate::text::*;
use crate::{collect_elixir_files, make_tempdir, read_lossy};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const TEST_SEGMENTS: [&str; 3] = ["test", "tests", "test_fixtures"];

pub fn is_test_path(path: &Path, root: Option<&Path>) -> bool {
    let rel: &Path = match root {
        Some(r) => path.strip_prefix(r).unwrap_or(path),
        None => path,
    };
    rel.components().any(|c| {
        let s = c.as_os_str().to_string_lossy();
        TEST_SEGMENTS.contains(&s.as_ref())
    })
}

pub fn is_test_path_str(path: &str) -> bool {
    path.split(['/', '\\']).any(|p| TEST_SEGMENTS.contains(&p))
}

pub fn library_only_from_args(argv: &[String]) -> (bool, Vec<String>) {
    let enabled = argv.iter().any(|a| a == "--library-only")
        || std::env::var("BESTOWEN_LIBRARY_ONLY")
            .map(|v| v == "1")
            .unwrap_or(false);
    let rest = argv
        .iter()
        .filter(|a| *a != "--library-only")
        .cloned()
        .collect();
    (enabled, rest)
}

pub type AritySet = Option<HashSet<i64>>;

#[derive(Default)]
pub struct Facts {
    pub defs: HashMap<String, AritySet>,
    pub quote_defs: HashMap<String, AritySet>,
    pub types: HashSet<String>,
    pub imports: HashSet<String>,
    pub uses: HashSet<String>,
    pub defrecords: HashSet<String>,
    pub function_from: HashSet<String>,
    pub has_defexception: bool,
    pub dynamic_def: bool,
    pub protocol: bool,
    pub nested: bool,
}

#[derive(Default)]
pub struct Scope {
    pub blocks: HashMap<String, Facts>,
    pub modules: HashMap<String, String>,
    pub enclosing: HashMap<(PathBuf, usize), Option<String>>,
    pub lexical: HashMap<(PathBuf, usize), Vec<String>>,
    pub in_quote: HashMap<(PathBuf, usize), bool>,
}

impl Scope {
    pub fn facts(&self, key: &Option<String>) -> Option<&Facts> {
        key.as_ref().and_then(|k| self.blocks.get(k))
    }
}

fn balance(text: &str) -> i64 {
    let mut depth: i64 = 0;
    for ch in text.chars() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
    }
    depth
}

fn top_commas(text: &str) -> Option<i64> {
    let mut depth: i64 = 0;
    let mut commas: i64 = 0;
    for ch in text.chars() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            ',' if depth == 0 => commas += 1,
            _ => {}
        }
    }
    Some(commas)
}

fn count_substr(text: &str, pat: &str) -> i64 {
    if pat.is_empty() {
        return 0;
    }
    let mut count: i64 = 0;
    let mut i = 0usize;
    while let Some(rel) = text[i..].find(pat) {
        count += 1;
        i += rel + pat.len();
    }
    count
}

fn find_word_split(text: &str) -> Option<usize> {
    let b = text.as_bytes();
    let mut best: Option<usize> = None;
    for word in ["do", "when"] {
        let mut i = 0usize;
        while i + word.len() <= b.len() {
            if &b[i..i + word.len()] == word.as_bytes() {
                let before_ok = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
                let after = i + word.len();
                let after_ok =
                    after >= b.len() || !(b[after].is_ascii_alphanumeric() || b[after] == b'_');
                if before_ok && after_ok {
                    if best.map(|x| i < x).unwrap_or(true) {
                        best = Some(i);
                    }
                    break;
                }
            }
            i += 1;
        }
    }
    best
}

fn arities(head: &str, following: &[String]) -> AritySet {
    let mut text = head.to_string();
    if text.contains('(') {
        let mut idx = 0usize;
        while balance(&text) > 0 {
            if idx >= following.len() {
                return None;
            }
            text.push('\n');
            text.push_str(&following[idx]);
            idx += 1;
        }
        return paren_arities(&text);
    }
    let split_at = find_word_split(&text);
    let args_raw = match split_at {
        Some(p) => &text[..p],
        None => &text[..],
    };
    let args = args_raw.trim().trim_end_matches(',');
    if args.is_empty() {
        return if contains_do_word(&text) {
            Some(HashSet::from([0]))
        } else {
            None
        };
    }
    if args.contains('\n') {
        return None;
    }
    let commas = top_commas(args)?;
    let defaults = count_substr(args, "\\\\") - count_substr(args, "\\\\\\\\");
    let start = commas + 1 - defaults;
    let mut set = HashSet::new();
    let mut v = start;
    while v < commas + 2 {
        set.insert(v);
        v += 1;
    }
    Some(set)
}

fn paren_arities(text: &str) -> AritySet {
    let chars: Vec<_> = text.chars().collect();
    let start = chars.iter().position(|c| *c == '(')?;
    let mut depth: i64 = 0;
    let mut commas: i64 = 0;
    let mut seen = false;
    let mut body: Vec<_> = Vec::new();
    let mut i = start;
    while i != chars.len() {
        let ch = chars[i];
        if matches!(ch, '(' | '[' | '{') {
            depth += 1;
            if depth > 1 {
                body.push(ch);
            }
        } else if matches!(ch, ')' | ']' | '}') {
            depth -= 1;
            if depth == 0 {
                break;
            }
            body.push(ch);
        } else if depth == 1 && ch == ',' {
            commas += 1;
            seen = true;
            body.push(ch);
        } else {
            if depth == 1 && ch != ' ' {
                seen = true;
            }
            body.push(ch);
        }
        i += 1;
    }
    let joined: String = body.into_iter().collect();
    let defaults = count_substr(&joined, "\\\\") - count_substr(&joined, "\\\\\\\\");
    let params: i64 = if seen { commas + 1 } else { 0 };
    if defaults > params {
        return None;
    }
    let mut set = HashSet::new();
    let mut v = params - defaults;
    while v < params + 1 {
        set.insert(v);
        v += 1;
    }
    Some(set)
}

enum BlockMatch {
    Module { kind: String, name: String },
    Impl { proto: String, target: String },
}

fn parse_block(line: &str) -> Option<BlockMatch> {
    let b = line.as_bytes();
    let i = skip_ws_bytes(b, 0);
    for kind in ["defmodule", "defprotocol"] {
        if b[i..].starts_with(kind.as_bytes()) {
            let after = i + kind.len();
            if after < b.len() && (b[after] == b' ' || b[after] == b'\t') {
                let j = skip_ws_bytes(b, after);
                let (name, _e) = parse_module_name(b, j)?;
                return Some(BlockMatch::Module {
                    kind: kind.to_string(),
                    name,
                });
            }
        }
    }
    if b[i..].starts_with(b"defimpl") {
        let after = i + 7;
        if after < b.len() && (b[after] == b' ' || b[after] == b'\t') {
            let j = skip_ws_bytes(b, after);
            let (proto, e1) = parse_word_dots(b, j)?;
            let mut k = skip_ws_bytes(b, e1);
            if k < b.len() && b[k] == b',' {
                k = skip_ws_bytes(b, k + 1);
                if b[k..].starts_with(b"for:") {
                    k = skip_ws_bytes(b, k + 4);
                    let (target, _e2) = parse_word_dots(b, k)?;
                    return Some(BlockMatch::Impl { proto, target });
                }
            }
        }
    }
    None
}

fn is_quote_line(line: &str) -> bool {
    line_starts_word(line, "quote") && ends_with_do_word(line)
}

fn arity_matches(table: &HashMap<String, AritySet>, name: &str, arity: i64) -> bool {
    match table.get(name) {
        None => false,
        Some(None) => true,
        Some(Some(set)) => set.contains(&arity),
    }
}

fn merge_arities(old: &AritySet, new: &AritySet) -> AritySet {
    match (old, new) {
        (Some(a), Some(b)) => {
            let mut out = a.clone();
            out.extend(b.iter().copied());
            Some(out)
        }
        _ => None,
    }
}

pub fn scan(root: &Path, library_only: bool) -> Scope {
    let mut scope = Scope::default();
    for path in collect_elixir_files(root) {
        if library_only && is_test_path(&path, Some(root)) {
            continue;
        }
        let Ok(text) = read_lossy(&path) else {
            continue;
        };
        scan_file(&mut scope, &path, &text);
    }
    scope
}

fn record_line(
    scope: &mut Scope,
    path: &Path,
    ln: usize,
    stack: &[(usize, String, Option<String>)],
) {
    let mut key: Option<String> = None;
    let mut quoted = false;
    for (_indent, kind, k) in stack.iter().rev() {
        if kind == "quote" {
            quoted = true;
        } else if key.is_none() {
            key = k.clone();
        }
    }
    scope.enclosing.insert((path.to_path_buf(), ln), key);
    scope.in_quote.insert((path.to_path_buf(), ln), quoted);
    let lexical: Vec<String> = stack
        .iter()
        .filter(|(_i, kind, k)| {
            kind == "module" && k.as_ref().map(|x| !x.starts_with("impl:")).unwrap_or(false)
        })
        .filter_map(|(_i, _k, k)| k.clone())
        .collect();
    scope.lexical.insert((path.to_path_buf(), ln), lexical);
}

fn open_block(
    scope: &mut Scope,
    m: BlockMatch,
    stack: &[(usize, String, Option<String>)],
) -> String {
    match m {
        BlockMatch::Impl { proto, target } => {
            let name = format!("impl:{proto}:{target}");
            scope.blocks.entry(name.clone()).or_default();
            name
        }
        BlockMatch::Module { kind, name } => {
            let mut mod_name = name;
            let mut parent = String::new();
            for (_indent, k2, k) in stack.iter().rev() {
                if k2 == "module" {
                    if let Some(kk) = k {
                        if !kk.starts_with("impl:") {
                            parent = kk.clone();
                            break;
                        }
                    }
                }
            }
            if !mod_name.contains('.') && !parent.is_empty() {
                mod_name = format!("{parent}.{mod_name}");
            }
            let has_parent = !parent.is_empty();
            let entry = scope.blocks.entry(mod_name.clone()).or_default();
            if has_parent {
                entry.nested = true;
            }
            if kind == "defprotocol" {
                entry.protocol = true;
            }
            scope.modules.insert(mod_name.clone(), mod_name.clone());
            mod_name
        }
    }
}

fn scan_file(scope: &mut Scope, path: &Path, text: &str) {
    let clean = code_only(text);
    let lines: Vec<String> = clean.split('\n').map(|s| s.to_string()).collect();
    let mut stack: Vec<(usize, String, Option<String>)> = Vec::new();
    let mut file_imports: HashSet<String> = HashSet::new();
    let mut file_blocks: Vec<String> = Vec::new();
    for (ln, line) in lines.iter().enumerate() {
        let indent = indent_chars(line);
        let lead = trimmed_start(line);
        if lead.starts_with("end")
            && lead[3..]
                .chars()
                .next()
                .map(|c| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(true)
        {
            while stack
                .last()
                .map(|(ind, _k, _v)| *ind >= indent)
                .unwrap_or(false)
            {
                stack.pop();
            }
            record_line(scope, path, ln, &stack);
            continue;
        }
        if is_quote_line(line) {
            record_line(scope, path, ln, &stack);
            stack.push((indent, "quote".to_string(), None));
            continue;
        }
        if let Some(block) = parse_block(line) {
            let key = open_block(scope, block, &stack);
            file_blocks.push(key.clone());
            record_line(scope, path, ln, &stack);
            let parent_key = stack.last().and_then(|entry| entry.2.clone());
            let enclosing_after = parent_key;
            stack.push((indent, "module".to_string(), Some(key)));
            scope
                .enclosing
                .insert((path.to_path_buf(), ln), enclosing_after);
            continue;
        }
        record_line(scope, path, ln, &stack);
        facts_line(scope, &stack, &mut file_imports, &lines, ln, line);
    }
    for key in file_blocks {
        if let Some(f) = scope.blocks.get_mut(&key) {
            f.imports.extend(file_imports.iter().cloned());
        }
    }
}

fn facts_line(
    scope: &mut Scope,
    stack: &[(usize, String, Option<String>)],
    file_imports: &mut HashSet<String>,
    lines: &[String],
    ln: usize,
    line: &str,
) {
    let mut key: Option<String> = None;
    let mut quoted = false;
    for (_indent, kind, k) in stack.iter().rev() {
        if kind == "quote" {
            quoted = true;
        } else if key.is_none() {
            key = k.clone();
        }
    }
    let b = line.as_bytes();
    let i = skip_ws_bytes(b, 0);
    if b[i..].starts_with(b"import") {
        let after = i + 6;
        if after < b.len() && (b[after] == b' ' || b[after] == b'\t') {
            let j = skip_ws_bytes(b, after);
            if let Some((name, _e)) = parse_module_name(b, j) {
                match key.as_ref().and_then(|k| scope.blocks.get_mut(k)) {
                    Some(f) => {
                        f.imports.insert(name);
                    }
                    None => {
                        file_imports.insert(name);
                    }
                }
                return;
            }
        }
    }
    let Some(kkey) = key else { return };
    let Some(f) = scope.blocks.get_mut(&kkey) else {
        return;
    };
    let t = trimmed_start(line);
    if line_starts_word(line, "use") {
        let rest = trimmed_start(line)[3..].trim_start();
        if rest.starts_with(|c: char| c.is_ascii_uppercase()) {
            if let Some((name, _e)) = parse_module_name(rest.as_bytes(), 0) {
                f.uses.insert(name);
                return;
            }
        }
    }
    if let Some(after) = t.strip_prefix("defexception") {
        if after
            .chars()
            .next()
            .map(|c| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(true)
        {
            f.has_defexception = true;
        }
    }
    if line_starts_word(line, "defrecord") {
        let rest = trimmed_start(line)["defrecord".len()..].trim_start();
        if let Some(stripped) = rest.strip_prefix(':') {
            if let Some((name, _e)) = parse_fn_name(stripped.as_bytes(), 0, true) {
                f.defrecords.insert(name);
            }
        }
    }
    if let Some(at_rest) = t.strip_prefix('@') {
        for kw in ["typep", "type", "opaque", "callback"] {
            if let Some(after) = at_rest.strip_prefix(kw) {
                if after
                    .chars()
                    .next()
                    .map(|c| c == ' ' || c == '\t')
                    .unwrap_or(false)
                {
                    let rest = after.trim_start();
                    if let Some((name, _e)) = parse_fn_name(rest.as_bytes(), 0, true) {
                        f.types.insert(name);
                    }
                }
                break;
            }
        }
    }
    for marker in ["function_from_string", "function_from_file"] {
        let mut from = 0usize;
        while let Some(rel) = t[from..].find(marker) {
            let pos = from + rel + marker.len();
            let tail = &t[pos..];
            let tb = tail.as_bytes();
            let mut j = skip_ws_bytes(tb, 0);
            if j < tb.len() && tb[j] == b'(' {
                j += 1;
                if let Some(comma_rel) = tail[j..].find(',') {
                    let after_comma = &tail[j + comma_rel + 1..];
                    let ac = after_comma.trim_start();
                    if let Some(stripped) = ac.strip_prefix(':') {
                        if let Some((name, _e)) = parse_fn_name(stripped.as_bytes(), 0, true) {
                            f.function_from.insert(name);
                        }
                    }
                }
            }
            from = pos;
        }
    }
    let Some(name_end) = def_name_end(line) else {
        return;
    };
    let (name, end) = name_end;
    if name == "unquote" {
        f.dynamic_def = true;
        return;
    }
    let head = &line[end..];
    let following: &[String] = if ln < lines.len() {
        &lines[(ln + 1).min(lines.len())..(ln + 9).min(lines.len())]
    } else {
        &[]
    };
    let ar = arities(head, following);
    let table = if quoted {
        &mut f.quote_defs
    } else {
        &mut f.defs
    };
    match table.get(&name) {
        Some(old) => {
            let merged = merge_arities(old, &ar);
            table.insert(name, merged);
        }
        None => {
            table.insert(name, ar);
        }
    }
}

fn def_name_end(line: &str) -> Option<(String, usize)> {
    let b = line.as_bytes();
    let i = skip_ws_bytes(b, 0);
    for kw in [
        "defmacrop",
        "defmacro",
        "defguardp",
        "defguard",
        "defdelegate",
        "defp",
        "def",
    ] {
        if b[i..].starts_with(kw.as_bytes()) {
            let after = i + kw.len();
            if after < b.len() && (b[after] == b' ' || b[after] == b'\t') {
                let j = skip_ws_bytes(b, after);
                let (name, end) = parse_fn_name(b, j, true)?;
                return Some((name, end));
            }
            if kw == "def" {
                return None;
            }
        }
    }
    None
}

pub fn classify_bare(
    scope: &Scope,
    path: &Path,
    line: usize,
    name: &str,
    arity: i64,
) -> &'static str {
    if scope
        .in_quote
        .get(&(path.to_path_buf(), line))
        .copied()
        .unwrap_or(false)
    {
        return "macro";
    }
    let key = scope.enclosing.get(&(path.to_path_buf(), line));
    let f = scope.facts(key.unwrap_or(&None));
    if let Some(facts) = f {
        if arity_matches(&facts.defs, name, arity) {
            return "real";
        }
    }
    if let Some(facts) = f {
        for used in &facts.uses {
            match scope.modules.get(used) {
                Some(block_key) => {
                    if let Some(uf) = scope.blocks.get(block_key) {
                        if arity_matches(&uf.quote_defs, name, arity) {
                            return "macro";
                        }
                    }
                }
                None => return "macro",
            }
        }
        for imp in &facts.imports {
            match scope.modules.get(imp) {
                None => return "external",
                Some(block_key) => {
                    if let Some(mf) = scope.blocks.get(block_key) {
                        if arity_matches(&mf.defs, name, arity)
                            || arity_matches(&mf.quote_defs, name, arity)
                        {
                            return "external";
                        }
                    }
                }
            }
        }
    }
    "absent"
}

pub fn resolve_qualifier(
    scope: &Scope,
    path: &Path,
    line: usize,
    qualifier: &str,
    aliases: &HashMap<String, String>,
    name: Option<&str>,
    arity: Option<i64>,
) -> String {
    if let Some(full) = aliases.get(qualifier) {
        return full.clone();
    }
    if qualifier.contains('.') {
        return qualifier.to_string();
    }
    if let (Some(nm), Some(ar)) = (name, arity) {
        let lexical = scope
            .lexical
            .get(&(path.to_path_buf(), line))
            .cloned()
            .unwrap_or_default();
        for prefix in lexical.iter().rev() {
            let candidate = format!("{prefix}.{qualifier}");
            if let Some(block_key) = scope.modules.get(&candidate) {
                if let Some(f) = scope.blocks.get(block_key) {
                    if f.nested
                        && (arity_matches(&f.defs, nm, ar) || arity_matches(&f.quote_defs, nm, ar))
                    {
                        return candidate;
                    }
                }
            }
        }
    }
    qualifier.to_string()
}

const COMPILER_GENERATED: [&str; 3] = ["__info__", "module_info", "__struct__"];
const PROTOCOL_GENERATED: [&str; 2] = ["impl_for", "impls"];

#[allow(clippy::too_many_arguments)]
pub fn classify_qualified(
    scope: &Scope,
    path: &Path,
    line: usize,
    name: &str,
    qualifier: &str,
    arity: i64,
    aliases: &HashMap<String, String>,
    injected_modules: &HashSet<String>,
) -> &'static str {
    if scope
        .in_quote
        .get(&(path.to_path_buf(), line))
        .copied()
        .unwrap_or(false)
        || name == "unquote"
    {
        return "macro";
    }
    let target = resolve_qualifier(
        scope,
        path,
        line,
        qualifier,
        aliases,
        Some(name),
        Some(arity),
    );
    if target == qualifier && !qualifier.contains('.') && !aliases.contains_key(qualifier) {
        let f0 = scope
            .modules
            .get(qualifier)
            .and_then(|k| scope.blocks.get(k));
        let Some(f0) = f0 else { return "external" };
        let evidence = COMPILER_GENERATED.contains(&name)
            || (f0.protocol && PROTOCOL_GENERATED.contains(&name))
            || (f0.has_defexception && name == "exception")
            || f0.defrecords.contains(name)
            || f0.function_from.contains(name)
            || f0.types.contains(name)
            || f0.dynamic_def
            || injected_modules.contains(qualifier);
        if !evidence {
            return "external";
        }
    }
    let Some(block_key) = scope.modules.get(&target) else {
        return "external";
    };
    let Some(f) = scope.blocks.get(block_key) else {
        return "external";
    };
    if arity_matches(&f.defs, name, arity) {
        return "real";
    }
    if COMPILER_GENERATED.contains(&name) {
        return "compiler";
    }
    if f.protocol && PROTOCOL_GENERATED.contains(&name) {
        return "compiler";
    }
    if f.has_defexception && name == "exception" {
        return "macro";
    }
    if f.defrecords.contains(name) || f.function_from.contains(name) {
        return "macro";
    }
    if f.types.contains(name) {
        return "type";
    }
    if injected_modules.contains(&target) || f.dynamic_def {
        return "macro";
    }
    "real"
}

fn fixture_files() -> Vec<(&'static str, String)> {
    vec![
        ("lib/macro.ex", "defmodule FixtureMacro do\n  defmacro __using__(_opts) do\n    quote do\n      def injected(x), do: x\n    end\n  end\nend\n".to_string()),
        ("lib/user.ex", "defmodule FixtureUser do\n  use FixtureMacro\n  import FixtureExternal\n  def injected_use(x), do: injected(x)\n  def ext(x), do: ext_fn(x)\nend\n".to_string()),
        ("lib/real.ex", "defmodule FixtureReal do\n  defp helper(x), do: x\n  def pub(x), do: x\n  def run(x), do: helper(x)\n  def quoted(x) do\n    quote do\n      helper(x)\n    end\n  end\nend\n".to_string()),
        ("lib/errors.ex", "defmodule FixtureError do\n  defexception [:message]\nend\n".to_string()),
        ("lib/dyn.ex", "defmodule FixtureDyn do\n  defrecord :thingy\n  for name <- [:made] do\n    def unquote(name)(x), do: x\n  end\nend\n".to_string()),
        ("lib/caller.ex", "defmodule FixtureCaller do\n  def make(x), do: FixtureError.exception(x)\n  def info(x), do: FixtureReal.__info__(:functions)\n  def gone(x), do: FixtureReal.gone(x)\n  def present(x), do: FixtureReal.pub(x)\n  def dyn(x), do: FixtureDyn.made(x)\n  def rec(x), do: FixtureDyn.thingy(x)\n  def ext(x), do: FixtureExternal.foo(x)\n  def unq(x), do: FixtureReal.unquote(x)\nend\n".to_string()),
        ("test/helper.ex", "defmodule FixtureTestHelper do\n  defp helper(x), do: x\n  def run(x), do: helper(x)\nend\n".to_string()),
        ("test/caller.ex", "defmodule FixtureTestCaller do\n  def gone(x), do: FixtureReal.gone(x)\nend\n".to_string()),
    ]
}

fn fixture_scope() -> (PathBuf, Scope) {
    let root = make_tempdir("probe-scope-");
    for (rel, text) in fixture_files() {
        let p = root.join(rel);
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&p, text);
    }
    let scope = scan(&root, false);
    (root, scope)
}

fn line_of(root: &Path, rel: &str, needle: &str) -> usize {
    let text = std::fs::read_to_string(root.join(rel)).unwrap_or_default();
    let mut found: Option<usize> = None;
    for (i, l) in text.split('\n').enumerate() {
        if l.contains(needle) {
            found = Some(i);
        }
    }
    found.unwrap_or(0)
}

pub fn bare_selftest() -> i32 {
    let (root, scope) = fixture_scope();
    let cases = [
        ("lib/user.ex", "injected(x)", "injected", 1i64, "macro"),
        ("lib/user.ex", "ext_fn(x)", "ext_fn", 1, "external"),
        (
            "lib/real.ex",
            "def run(x), do: helper(x)",
            "helper",
            1,
            "real",
        ),
        ("lib/real.ex", "helper(x)", "helper", 1, "macro"),
    ];
    for (rel, needle, name, arity, want) in cases {
        let got = classify_bare(
            &scope,
            &root.join(rel),
            line_of(&root, rel, needle),
            name,
            arity,
        );
        if got != want {
            println!("bare selftest FAIL {rel} {name}: got {got}, want {want}");
            let _ = std::fs::remove_dir_all(&root);
            return 1;
        }
    }
    let test_rel = "test/helper.ex";
    let rel_path = root.join(test_rel);
    let run_line = line_of(&root, test_rel, "helper(x)");
    let got = classify_bare(&scope, &rel_path, run_line, "helper", 1);
    if got != "real" {
        println!("bare selftest FAIL {test_rel} helper: got {got}, want real (a test/ miss must be active by default)");
        let _ = std::fs::remove_dir_all(&root);
        return 1;
    }
    let lib_scope = scan(&root, true);
    if lib_scope.enclosing.keys().any(|(p, _ln)| *p == rel_path) {
        println!("bare selftest FAIL {test_rel}: scanned under library-only");
        let _ = std::fs::remove_dir_all(&root);
        return 1;
    }
    let got = classify_bare(&lib_scope, &rel_path, run_line, "helper", 1);
    if got == "real" {
        println!(
            "bare selftest FAIL {test_rel} helper under library-only: still real, want ignored"
        );
        let _ = std::fs::remove_dir_all(&root);
        return 1;
    }
    let (only, rest) = library_only_from_args(&["--library-only".to_string(), "root".to_string()]);
    if !only || rest != ["root"] {
        println!("bare selftest FAIL --library-only flag not parsed");
        let _ = std::fs::remove_dir_all(&root);
        return 1;
    }
    std::env::set_var("BESTOWEN_LIBRARY_ONLY", "1");
    let (only2, rest2) = library_only_from_args(&["root".to_string()]);
    std::env::remove_var("BESTOWEN_LIBRARY_ONLY");
    if !only2 || rest2 != ["root"] {
        println!("bare selftest FAIL BESTOWEN_LIBRARY_ONLY=1 not honoured");
        let _ = std::fs::remove_dir_all(&root);
        return 1;
    }
    let exc_line = line_of(&root, "lib/real.ex", "def run(x), do: helper(x)") + 1;
    let entry = serde_json::json!({
        "kind": "bare_probe", "corpus": crate::corpus_label(&root), "file": "lib/real.ex",
        "line": exc_line, "column": 7, "symbol": "helper", "arity": 1,
        "category": "selftest", "reason": "selftest entry"
    });
    let entries = vec![entry.clone()];
    let hit = crate::exception_match(
        &entries,
        "bare_probe",
        &root,
        &root.join("lib/real.ex"),
        exc_line,
        Some(7),
        Some("helper"),
        Some(1),
        None,
    );
    if hit.is_none() {
        println!("bare selftest FAIL: an exact manifest entry did not classify a candidate site");
        let _ = std::fs::remove_dir_all(&root);
        return 1;
    }
    {
        let mut bad = entry.clone();
        bad["line"] = Value::from(exc_line + 1);
        if crate::exception_match(
            &[bad],
            "bare_probe",
            &root,
            &root.join("lib/real.ex"),
            exc_line,
            Some(7),
            Some("helper"),
            Some(1),
            None,
        )
        .is_some()
        {
            println!("bare selftest FAIL: non-exact entry classified a candidate site");
            let _ = std::fs::remove_dir_all(&root);
            return 1;
        }
    }
    for (col, sym, kind) in [
        (8i64, "helper", "bare_probe"),
        (7, "other", "bare_probe"),
        (7, "helper", "qualified_probe"),
    ] {
        let mut bad = entry.clone();
        bad["column"] = Value::from(col);
        bad["symbol"] = Value::from(sym);
        bad["kind"] = Value::from(kind);
        if crate::exception_match(
            &[bad],
            "bare_probe",
            &root,
            &root.join("lib/real.ex"),
            exc_line,
            Some(7),
            Some("helper"),
            Some(1),
            None,
        )
        .is_some()
        {
            println!("bare selftest FAIL: non-exact entry classified a candidate site");
            let _ = std::fs::remove_dir_all(&root);
            return 1;
        }
    }
    println!("bare selftest ok: external import, use-injected and quoted calls are not misses; a same-module definition still is; a test/ miss is active by default and ignored under --library-only; an exact manifest entry classifies a candidate and a non-exact one does not");
    let _ = std::fs::remove_dir_all(&root);
    0
}

pub fn qualified_selftest() -> i32 {
    let (root, scope) = fixture_scope();
    let cases = vec![
        (
            "lib/caller.ex",
            "FixtureError.exception(x)",
            "exception",
            "FixtureError",
            1,
            "macro",
            HashMap::new(),
        ),
        (
            "lib/caller.ex",
            "FixtureReal.__info__",
            "__info__",
            "FixtureReal",
            1,
            "compiler",
            HashMap::new(),
        ),
        (
            "lib/caller.ex",
            "FixtureReal.gone(x)",
            "gone",
            "FixtureReal",
            1,
            "real",
            HashMap::from([("FixtureReal".to_string(), "FixtureReal".to_string())]),
        ),
        (
            "lib/caller.ex",
            "FixtureReal.pub(x)",
            "pub",
            "FixtureReal",
            1,
            "real",
            HashMap::from([("FixtureReal".to_string(), "FixtureReal".to_string())]),
        ),
        (
            "lib/caller.ex",
            "FixtureDyn.made(x)",
            "made",
            "FixtureDyn",
            1,
            "macro",
            HashMap::new(),
        ),
        (
            "lib/caller.ex",
            "FixtureDyn.thingy(x)",
            "thingy",
            "FixtureDyn",
            1,
            "macro",
            HashMap::new(),
        ),
        (
            "lib/caller.ex",
            "FixtureExternal.foo(x)",
            "foo",
            "FixtureExternal",
            1,
            "external",
            HashMap::new(),
        ),
        (
            "lib/caller.ex",
            "FixtureReal.unquote(x)",
            "unquote",
            "FixtureReal",
            1,
            "macro",
            HashMap::new(),
        ),
    ];
    for (rel, needle, name, qualifier, arity, want, aliases) in &cases {
        let got = classify_qualified(
            &scope,
            &root.join(rel),
            line_of(&root, rel, needle),
            name,
            qualifier,
            *arity,
            aliases,
            &HashSet::new(),
        );
        if got != *want {
            println!("qualified selftest FAIL {rel} {qualifier}.{name}: got {got}, want {want}");
            let _ = std::fs::remove_dir_all(&root);
            return 1;
        }
    }
    let test_rel = "test/caller.ex";
    let alias_real: HashMap<String, String> =
        HashMap::from([("FixtureReal".to_string(), "FixtureReal".to_string())]);
    let got = classify_qualified(
        &scope,
        &root.join(test_rel),
        line_of(&root, test_rel, "FixtureReal.gone(x)"),
        "gone",
        "FixtureReal",
        1,
        &alias_real,
        &HashSet::new(),
    );
    if got != "real" {
        println!("qualified selftest FAIL {test_rel} FixtureReal.gone: got {got}, want real (a test/ miss must be active by default)");
        let _ = std::fs::remove_dir_all(&root);
        return 1;
    }
    let lib_scope = scan(&root, true);
    if lib_scope
        .enclosing
        .keys()
        .any(|(p, _ln)| is_test_path(p, Some(&root)))
    {
        println!("qualified selftest FAIL: a test/ file was scanned under library-only");
        let _ = std::fs::remove_dir_all(&root);
        return 1;
    }
    let got = classify_qualified(
        &lib_scope,
        &root.join("lib/caller.ex"),
        line_of(&root, "lib/caller.ex", "FixtureReal.gone(x)"),
        "gone",
        "FixtureReal",
        1,
        &alias_real,
        &HashSet::new(),
    );
    if got != "real" {
        println!("qualified selftest FAIL lib/caller.ex FixtureReal.gone under library-only: got {got}, want real");
        let _ = std::fs::remove_dir_all(&root);
        return 1;
    }
    let exc_line = line_of(&root, "lib/caller.ex", "FixtureReal.gone(x)") + 1;
    let entry = serde_json::json!({
        "kind": "qualified_probe", "corpus": crate::corpus_label(&root), "file": "lib/caller.ex",
        "line": exc_line, "column": 3, "symbol": "FixtureReal.gone", "arity": 1,
        "category": "selftest", "reason": "selftest entry"
    });
    let entries = vec![entry.clone()];
    let hit = crate::exception_match(
        &entries,
        "qualified_probe",
        &root,
        &root.join("lib/caller.ex"),
        exc_line,
        Some(3),
        Some("FixtureReal.gone"),
        Some(1),
        None,
    );
    if hit.is_none() {
        println!(
            "qualified selftest FAIL: an exact manifest entry did not classify a candidate site"
        );
        let _ = std::fs::remove_dir_all(&root);
        return 1;
    }
    for (col, sym, kind) in [
        (4i64, "FixtureReal.gone", "qualified_probe"),
        (3, "FixtureReal.other", "qualified_probe"),
        (3, "FixtureReal.gone", "bare_probe"),
    ] {
        let mut bad = entry.clone();
        bad["column"] = Value::from(col);
        bad["symbol"] = Value::from(sym);
        bad["kind"] = Value::from(kind);
        if crate::exception_match(
            &[bad],
            "qualified_probe",
            &root,
            &root.join("lib/caller.ex"),
            exc_line,
            Some(3),
            Some("FixtureReal.gone"),
            Some(1),
            None,
        )
        .is_some()
        {
            println!("qualified selftest FAIL: non-exact entry classified a candidate site");
            let _ = std::fs::remove_dir_all(&root);
            return 1;
        }
    }
    let mut bad = entry.clone();
    bad["line"] = Value::from(exc_line + 1);
    if crate::exception_match(
        &[bad],
        "qualified_probe",
        &root,
        &root.join("lib/caller.ex"),
        exc_line,
        Some(3),
        Some("FixtureReal.gone"),
        Some(1),
        None,
    )
    .is_some()
    {
        println!("qualified selftest FAIL: non-exact entry classified a candidate site");
        let _ = std::fs::remove_dir_all(&root);
        return 1;
    }
    println!("qualified selftest ok: defexception, defrecord, dynamic def, __info__ and unquote are not misses; a defined module's missing function still is; a test/ miss is active by default and its file is unscanned under --library-only; an exact manifest entry classifies a candidate and a non-exact one does not");
    let _ = std::fs::remove_dir_all(&root);
    0
}
