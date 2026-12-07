#!/usr/bin/env python3
"""Where a call *could* legitimately point, from the source text alone.

Shared by `bare_call_probe.py` and `qualified_call_probe.py`. Both probes ask
the engine "does this call resolve?", and both then decide whether *no
answer* is a defect. That used to be a flat text scan -- a name defined
anywhere in the same file, or a module in the engine index -- which produced
phantom families: a name defined in a *different* module of the same file
(Ecto's `association.ex` defines `inspect/1` in one module and calls
`Kernel.inspect/2` in another); a call inside a `quote do ... end` block,
which is AST for a macro being defined, not a call this module makes
(`Ecto.Repo.__using__` alone was most of Ecto's bare-call "misses"); and a
function a macro injects via `use`, `defexception`, `defrecord`, or a
`def unquote(name)` generated in a `for` loop.

This module segments each file into its enclosing `defmodule` / `defimpl` /
`defprotocol` blocks (plus `quote` blocks), records what each block defines,
imports, uses and generates, and classifies an unresolved site against that
evidence. A site is "real" -- a genuine engine miss -- only when the target is
textually defined where Elixir would look and no generation mechanism
explains it. Ordering is the point: an external import must not hide a
same-module definition, because a local definition shadows an import of the
same name and arity.

Text only: strings and comments are blanked first (`recall_check.code_only`),
so a `def` in a heredoc or a quoted fixture is not evidence.

With `library_only=True`, files under test paths (any `test`, `tests` or
`test_fixtures` segment) are not scanned at all: a deliberately unresolved
call in a test fixture is not evidence about production source. The probes
also drop such sites before asking the engine anything.
"""
import pathlib
import re
import os
import tempfile

from recall_check import code_only
import gate_exceptions

SKIP = {"deps", "_build", "node_modules"}
TEST_PATH_SEGMENTS = {"test", "tests", "test_fixtures"}


def is_test_path(path, root=None):
    """Whether `path` sits under a test segment, relative to `root` if given."""
    if root is not None:
        try:
            path = pathlib.Path(path).relative_to(root)
        except ValueError:
            pass
    return any(part in TEST_PATH_SEGMENTS
               for part in pathlib.PurePath(path).parts)


def library_only_from_args(argv):
    """(enabled, args without the flag) from `--library-only` or the env."""
    enabled = "--library-only" in argv or \
        os.environ.get("BESTOWEN_LIBRARY_ONLY") == "1"
    return enabled, [arg for arg in argv if arg != "--library-only"]



def exception_match(entries, kind, root, path, line, column=None,
                    symbol=None, arity=None):
    """The manifest entry exactly classifying this candidate site, or None.

    `line` is 1-based here (the probes print it that way); `column` is the
    engine's raw site column, the same value `bestowen-cli sites` reports,
    so manifest columns compare like with like.
    """
    return gate_exceptions.find(
        entries, kind, gate_exceptions.corpus_label(root),
        gate_exceptions.rel_file(root, path), line=line, column=column,
        symbol=symbol, arity=arity)

_BLOCK = re.compile(
    r"^\s*(defmodule|defprotocol)\s+([A-Z][\w.]*)"
    r"|^\s*defimpl\s+([\w.]+)\s*,\s*for:\s*([\w.]+)")
_QUOTE = re.compile(r"^\s*quote\b.*\bdo\s*$")
_DEF = re.compile(
    r"^\s*(?:def|defp|defmacro|defmacrop|defguard|defguardp|defdelegate)\s+"
    r"([a-z_]\w*[?!]?)")
_TYPE = re.compile(r"^\s*@(?:type|typep|opaque|callback)\s+([a-z_]\w*)")
_IMPORT = re.compile(r"^\s*import\s+([A-Z][\w.]*)")
_USE = re.compile(r"^\s*use\s+([A-Z][\w.]*)")
_DEFEXCEPTION = re.compile(r"^\s*defexception\b")
_DEFRECORD = re.compile(r"^\s*defrecord\s+:([a-z_]\w*)")
_FUNCTION_FROM = re.compile(
    r"function_from_(?:string|file)\s*\([^,]*,\s*:([a-z_]\w*)")

COMPILER_GENERATED = {"__info__", "module_info", "__struct__"}
DEFEXCEPTION_GENERATED = {"exception"}


PROTOCOL_GENERATED = {"impl_for", "impls"}

class Facts:
    """What one module-shaped block defines and generates."""

    def __init__(self, name):
        self.name = name
        self.defs = {}
        self.quote_defs = {}
        self.types = set()
        self.imports = set()
        self.uses = set()
        self.defrecords = set()
        self.function_from = set()
        self.has_defexception = False
        self.dynamic_def = False
        self.protocol = False
        self.nested = False


def _balance(text):
    depth = 0
    for ch in text:
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
    return depth


def _top_commas(text):
    depth = 0
    commas = 0
    for ch in text:
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
            if 0 > depth:
                return None
        elif ch == "," and depth == 0:
            commas += 1
    return commas


def _arities(head, following):
    text = head
    if "(" in text:
        rest = iter(following)
        while _balance(text) > 0:
            try:
                text += "\n" + next(rest)
            except StopIteration:
                return None
        return _paren_arities(text)
    args = re.split(r"\bdo\b|\bwhen\b", text, maxsplit=1)[0].strip().rstrip(",")
    if not args:
        return {0} if re.search(r"\bdo\b", text) else None
    if "\n" in args:
        return None
    commas = _top_commas(args)
    if commas is None:
        return None
    defaults = args.count("\\" * 2) - args.count("\\" * 4)
    return set(range(commas + 1 - defaults, commas + 2))


def _paren_arities(text):
    start = text.index("(")
    depth = 0
    commas = 0
    defaults = 0
    seen = False
    body = []
    i = start
    while i != len(text):
        ch = text[i]
        if ch in "([{":
            depth += 1
            if depth > 1:
                body.append(ch)
        elif ch in ")]}":
            depth -= 1
            if depth == 0:
                break
            body.append(ch)
        elif depth == 1 and ch == ",":
            commas += 1
            seen = True
            body.append(ch)
        else:
            if depth == 1 and ch != " ":
                seen = True
            body.append(ch)
        i += 1
    joined = "".join(body)
    defaults = joined.count("\\" * 2) - joined.count("\\" * 4)
    params = commas + 1 if seen else 0
    if defaults > params:
        return None
    return set(range(params - defaults, params + 1))


class Scope:
    def __init__(self):
        self.blocks = {}
        self.modules = {}
        self.enclosing = {}
        self.lexical = {}
        self.in_quote = {}

    def facts(self, key):
        return self.blocks.get(key) if key else None

    def enclosing_name(self, path, line):
        f = self.facts(self.enclosing.get((path, line)))
        return f.name if f else ""

    def defined(self, name):
        return name in self.modules


def _merge_arities(old, new):
    if old is None or new is None:
        return None
    return old | new


def scan(root, library_only=False):
    scope = Scope()
    files = sorted(set(root.rglob("*.ex")) | set(root.rglob("*.exs")))
    for path in files:
        if any(pp.startswith(".") or pp in SKIP for pp in path.parts):
            continue
        if library_only and is_test_path(path, root):
            continue
        try:
            text = path.read_text(errors="replace")
        except OSError:
            continue
        _scan_file(scope, path, text)
    return scope


def _scan_file(scope, path, text):
    lines = code_only(text).split("\n")
    stack = []
    file_imports = set()
    file_blocks = []
    for ln, line in enumerate(lines):
        stripped = line.strip()
        indent = len(line) - len(line.lstrip())
        if re.match(r"end\b", stripped):
            while stack and stack[-1][0] >= indent:
                stack.pop()
            _record_line(scope, path, ln, stack)
            continue
        block = _BLOCK.match(line)
        if block:
            key = _open_block(scope, block, stack, path, ln)
            file_blocks.append(key)
            _record_line(scope, path, ln, stack)
            stack.append((indent, "module", key))
            # the defmodule line itself sits in the parent block
            scope.enclosing[(path, ln)] = stack[-2][2] if len(stack) > 1 else None
            continue
        if _QUOTE.match(line):
            _record_line(scope, path, ln, stack)
            stack.append((indent, "quote", None))
            continue
        _record_line(scope, path, ln, stack)
        _facts_line(scope, stack, file_imports, lines, ln, line)
    for key in file_blocks:
        f = scope.blocks.get(key)
        if f:
            f.imports |= file_imports


def _record_line(scope, path, ln, stack):
    key = None
    quoted = False
    for _indent, kind, k in reversed(stack):
        if kind == "quote":
            quoted = True
        elif key is None:
            key = k
    scope.enclosing[(path, ln)] = key
    scope.in_quote[(path, ln)] = quoted
    scope.lexical[(path, ln)] = tuple(
        k for _i, kind, k in stack
        if kind == "module" and k and not k.startswith("impl:"))


def _open_block(scope, match, stack, path, ln):
    bkind, mod_name, proto, target = match.groups()
    if proto:
        name = f"impl:{proto}:{target}"
        f = scope.blocks.setdefault(name, Facts(name))
        return name
    parent = ""
    for _indent, kind, k in reversed(stack):
        if kind == "module" and k and not k.startswith("impl:"):
            parent = k
            break
    if "." not in mod_name and parent:
        mod_name = f"{parent}.{mod_name}"
    f = scope.blocks.setdefault(mod_name, Facts(mod_name))
    if parent:
        f.nested = True
    scope.modules[mod_name] = f
    if bkind == "defprotocol":
        f.protocol = True
    return mod_name


def _facts_line(scope, stack, file_imports, lines, ln, line):
    key = None
    quoted = False
    for _indent, kind, k in reversed(stack):
        if kind == "quote":
            quoted = True
        elif key is None:
            key = k
    f = scope.blocks.get(key) if key else None
    m = _IMPORT.match(line)
    if m:
        (f.imports if f else file_imports).add(m.group(1))
        return
    if f is None:
        return
    m = _USE.match(line)
    if m:
        f.uses.add(m.group(1))
        return
    if _DEFEXCEPTION.match(line):
        f.has_defexception = True
    m = _DEFRECORD.match(line)
    if m:
        f.defrecords.add(m.group(1))
    m = _TYPE.match(line)
    if m:
        f.types.add(m.group(1))
    for m in _FUNCTION_FROM.finditer(line):
        f.function_from.add(m.group(1))
    m = _DEF.match(line)
    if not m:
        return
    name = m.group(1)
    if name == "unquote":
        f.dynamic_def = True
        return
    arities = _arities(line[m.end():], lines[ln + 1:ln + 9])
    table = f.quote_defs if quoted else f.defs
    table[name] = _merge_arities(table.get(name, set()), arities) \
        if name in table else arities


def _arity_matches(table, name, arity):
    if name not in table:
        return False
    arities = table[name]
    return arities is None or arity in arities


def classify_bare(scope, path, line, name, arity):
    """'real', 'external', 'macro' or 'absent' for an unresolved bare call."""
    if scope.in_quote.get((path, line)):
        return "macro"
    f = scope.facts(scope.enclosing.get((path, line)))
    if f is not None and _arity_matches(f.defs, name, arity):
        return "real"
    if f is not None:
        for used in f.uses:
            uf = scope.modules.get(used)
            if uf is not None and _arity_matches(uf.quote_defs, name, arity):
                return "macro"
            if uf is None:
                return "macro"
        for imp in f.imports:
            if imp not in scope.modules:
                return "external"
            mf = scope.modules.get(imp)
            if mf is not None and (_arity_matches(mf.defs, name, arity)
                                   or _arity_matches(mf.quote_defs, name, arity)):
                return "external"
    return "absent"


def resolve_qualifier(scope, path, line, qualifier, aliases, name=None,
                      arity=None):
    """The module a written qualifier stands for, or the qualifier itself."""
    if qualifier in aliases:
        return aliases[qualifier]
    if "." in qualifier:
        return qualifier
    # Elixir expands a one-segment name by lexical nesting, but a flat
    # `defmodule A.B.C` is not a nesting level for its dotted prefixes:
    # `Enum` inside Absinthe.Blueprint.Input is stdlib Enum even though
    # Absinthe.Blueprint.Input.Enum exists (it defines no map/2). So a
    # lexical candidate only stands for the qualifier when it textually
    # defines the called name at this arity -- the nested-fixture pattern
    # (`PubSub.start_link` inside the test module that defines PubSub).
    # The candidate must also be syntactically nested: a dotted top-level
    # name (`Hex.Application`) does not capture `Application` inside `Hex`,
    # even when it defines the called name.
    for prefix in reversed(scope.lexical.get((path, line), ())):
        candidate = prefix + "." + qualifier
        f = scope.modules.get(candidate)
        if f is not None and f.nested and name is not None and (
                _arity_matches(f.defs, name, arity)
                or _arity_matches(f.quote_defs, name, arity)):
            return candidate
    return qualifier


def classify_qualified(scope, path, line, name, qualifier, arity, aliases,
                       injected_modules):
    """'real', 'external', 'macro', 'compiler' or 'type' when unresolved."""
    if scope.in_quote.get((path, line)) or name == "unquote":
        return "macro"
    target = resolve_qualifier(scope, path, line, qualifier, aliases, name,
                               arity)
    if target == qualifier and "." not in qualifier \
            and qualifier not in aliases:
        # No alias and no lexical-nested module defines this name. A
        # one-segment qualifier is ordinarily stdlib (`String`, `Enum`),
        # even when a fixture elsewhere defines a top-level module of the
        # same name (elixir-ls ships a mock stdlib String under test/).
        # Only generation evidence in a module of exactly this name --
        # `FixtureError.exception` after `defexception`, say -- makes it
        # a here-module; a merely textual def does not, which is the old
        # probe's rule and keeps fixture stubs from capturing stdlib.
        f0 = scope.modules.get(qualifier)
        if f0 is None:
            return "external"
        evidence = name in COMPILER_GENERATED \
            or (f0.protocol and name in PROTOCOL_GENERATED) \
            or (f0.has_defexception and name in DEFEXCEPTION_GENERATED) \
            or name in f0.defrecords or name in f0.function_from \
            or name in f0.types or f0.dynamic_def \
            or qualifier in injected_modules
        if not evidence:
            return "external"
    f = scope.modules.get(target)
    if f is None:
        return "external"
    if _arity_matches(f.defs, name, arity):
        return "real"
    if name in COMPILER_GENERATED:
        return "compiler"
    if f.protocol and name in PROTOCOL_GENERATED:
        return "compiler"
    if f.has_defexception and name in DEFEXCEPTION_GENERATED:
        return "macro"
    if name in f.defrecords or name in f.function_from:
        return "macro"
    if name in f.types:
        return "type"
    if target in injected_modules or f.dynamic_def:
        return "macro"
    return "real"


_FIXTURE = {
    "lib/macro.ex": (
        "defmodule FixtureMacro do\n"
        "  defmacro __using__(_opts) do\n"
        "    quote do\n"
        "      def injected(x), do: x\n"
        "    end\n"
        "  end\n"
        "end\n"),
    "lib/user.ex": (
        "defmodule FixtureUser do\n"
        "  use FixtureMacro\n"
        "  import FixtureExternal\n"
        "  def injected_use(x), do: injected(x)\n"
        "  def ext(x), do: ext_fn(x)\n"
        "end\n"),
    "lib/real.ex": (
        "defmodule FixtureReal do\n"
        "  defp helper(x), do: x\n"
        "  def pub(x), do: x\n"
        "  def run(x), do: helper(x)\n"
        "  def quoted(x) do\n"
        "    quote do\n"
        "      helper(x)\n"
        "    end\n"
        "  end\n"
        "end\n"),
    "lib/errors.ex": (
        "defmodule FixtureError do\n"
        "  defexception [:message]\n"
        "end\n"),
    "lib/dyn.ex": (
        "defmodule FixtureDyn do\n"
        "  defrecord :thingy\n"
        "  for name -\x3c- [:made] do\n"
        "    def unquote(name)(x), do: x\n"
        "  end\n"
        "end\n"),
    "lib/caller.ex": (
        "defmodule FixtureCaller do\n"
        "  def make(x), do: FixtureError.exception(x)\n"
        "  def info(x), do: FixtureReal.__info__(:functions)\n"
        "  def gone(x), do: FixtureReal.gone(x)\n"
        "  def present(x), do: FixtureReal.pub(x)\n"
        "  def dyn(x), do: FixtureDyn.made(x)\n"
        "  def rec(x), do: FixtureDyn.thingy(x)\n"
        "  def ext(x), do: FixtureExternal.foo(x)\n"
        "  def unq(x), do: FixtureReal.unquote(x)\n"
        "end\n"),
    "test/helper.ex": (
        "defmodule FixtureTestHelper do\n"
        "  defp helper(x), do: x\n"
        "  def run(x), do: helper(x)\n"
        "end\n"),
    "test/caller.ex": (
        "defmodule FixtureTestCaller do\n"
        "  def gone(x), do: FixtureReal.gone(x)\n"
        "end\n"),
}


def _fixture_scope():
    root = pathlib.Path(tempfile.mkdtemp(prefix="probe-scope-"))
    for rel, text in _FIXTURE.items():
        p = root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)
    return root, scan(root)


def _line_of(root, rel, needle):
    lines = (root / rel).read_text().split("\n")
    hits = [i for i, l in enumerate(lines) if needle in l]
    if not hits:
        raise AssertionError(f"{needle!r} not in {rel}")
    return hits[-1]


def bare_selftest() -> int:
    root, scope = _fixture_scope()
    cases = [
        ("lib/user.ex", "injected(x)", "injected", 1, "macro"),
        ("lib/user.ex", "ext_fn(x)", "ext_fn", 1, "external"),
        ("lib/real.ex", "def run(x), do: helper(x)", "helper", 1, "real"),
        ("lib/real.ex", "helper(x)", "helper", 1, "macro"),
    ]
    for rel, needle, name, arity, want in cases:
        got = classify_bare(scope, root / rel, _line_of(root, rel, needle),
                            name, arity)
        if got != want:
            print(f"bare selftest FAIL {rel} {name}: got {got}, want {want}")
            return 1

    # Library-only: a same-module miss under test/ is real by default
    # and the file is not scanned (so not a miss) with the flag; the
    # lib/ miss above is untouched either way.
    test_rel = "test/helper.ex"
    rel_path = root / test_rel
    run_line = _line_of(root, test_rel, "helper(x)")
    got = classify_bare(scope, rel_path, run_line, "helper", 1)
    if got != "real":
        print(f"bare selftest FAIL {test_rel} helper: got {got}, want real "
              f"(a test/ miss must be active by default)")
        return 1
    lib_scope = scan(root, library_only=True)
    if any(p == rel_path for p, _ln in lib_scope.enclosing):
        print(f"bare selftest FAIL {test_rel}: scanned under library-only")
        return 1
    got = classify_bare(lib_scope, rel_path, run_line, "helper", 1)
    if got == "real":
        print(f"bare selftest FAIL {test_rel} helper under library-only: "
              f"still real, want ignored")
        return 1
    only, rest = library_only_from_args(["--library-only", "root"])
    if not only or rest != ["root"]:
        print("bare selftest FAIL --library-only flag not parsed")
        return 1
    os.environ["BESTOWEN_LIBRARY_ONLY"] = "1"
    try:
        only, rest = library_only_from_args(["root"])
    finally:
        del os.environ["BESTOWEN_LIBRARY_ONLY"]
    if not only or rest != ["root"]:
        print("bare selftest FAIL BESTOWEN_LIBRARY_ONLY=1 not honoured")
        return 1
    # Manifest classification: an exact entry classifies this candidate
    # site, and the same entry at the wrong line, wrong symbol, or wrong
    # kind classifies nothing -- an unlisted candidate must still fail.
    exc_line = _line_of(root, "lib/real.ex",
                        "def run(x), do: helper(x)") + 1
    entries = [{"kind": "bare_probe",
                "corpus": gate_exceptions.corpus_label(root),
                "file": "lib/real.ex", "line": exc_line, "column": 7,
                "symbol": "helper", "arity": 1, "category": "selftest",
                "reason": "selftest entry"}]
    hit = exception_match(entries, "bare_probe", root, root / "lib/real.ex",
                          exc_line, 7, "helper", 1)
    if hit is None:
        print("bare selftest FAIL: an exact manifest entry did not "
              "classify a candidate site")
        return 1
    for bad in (dict(entries[0], line=exc_line + 1),
                dict(entries[0], column=8),
                dict(entries[0], symbol="other"),
                dict(entries[0], kind="qualified_probe")):
        if exception_match([bad], "bare_probe", root,
                           root / "lib/real.ex", exc_line, 7, "helper", 1):
            print(f"bare selftest FAIL: non-exact entry {bad} classified "
                  f"a candidate site")
            return 1
    print("bare selftest ok: external import, use-injected and quoted calls "
          "are not misses; a same-module definition still is; a test/ miss "
          "is active by default and ignored under --library-only; an exact "
          "manifest entry classifies a candidate and a non-exact one does not")
    return 0


def qualified_selftest() -> int:
    root, scope = _fixture_scope()
    cases = [
        ("lib/caller.ex", "FixtureError.exception(x)", "exception",
         "FixtureError", 1, "macro"),
        ("lib/caller.ex", "FixtureReal.__info__", "__info__",
         "FixtureReal", 1, "compiler"),
        ("lib/caller.ex", "FixtureReal.gone(x)", "gone",
         "FixtureReal", 1, "real", {"FixtureReal": "FixtureReal"}),
        ("lib/caller.ex", "FixtureReal.pub(x)", "pub",
         "FixtureReal", 1, "real", {"FixtureReal": "FixtureReal"}),
        ("lib/caller.ex", "FixtureDyn.made(x)", "made",
         "FixtureDyn", 1, "macro"),
        ("lib/caller.ex", "FixtureDyn.thingy(x)", "thingy",
         "FixtureDyn", 1, "macro"),
        ("lib/caller.ex", "FixtureExternal.foo(x)", "foo",
         "FixtureExternal", 1, "external"),
        ("lib/caller.ex", "FixtureReal.unquote(x)", "unquote",
         "FixtureReal", 1, "macro"),
    ]
    for rel, needle, name, qualifier, arity, want, *rest in cases:
        aliases = rest[0] if rest else {}
        got = classify_qualified(scope, root / rel,
                                 _line_of(root, rel, needle), name, qualifier,
                                 arity, aliases, set())
        if got != want:
            print(f"qualified selftest FAIL {rel} {qualifier}.{name}: "
                  f"got {got}, want {want}")
            return 1

    # Library-only: a test/ caller into a defined module's missing
    # function is real by default; the library scan does not scan
    # test/ at all (the probe drops the site before asking), while
    # the same lib/ call stays real under the library scan.
    test_rel = "test/caller.ex"
    alias_real = {"FixtureReal": "FixtureReal"}
    got = classify_qualified(
        scope, root / test_rel,
        _line_of(root, test_rel, "FixtureReal.gone(x)"), "gone",
        "FixtureReal", 1, alias_real, set())
    if got != "real":
        print(f"qualified selftest FAIL {test_rel} FixtureReal.gone: "
              f"got {got}, want real (a test/ miss must be active by default)")
        return 1
    lib_scope = scan(root, library_only=True)
    if any(is_test_path(p, root) for p, _ln in lib_scope.enclosing):
        print("qualified selftest FAIL: a test/ file was scanned "
              "under library-only")
        return 1
    got = classify_qualified(
        lib_scope, root / "lib/caller.ex",
        _line_of(root, "lib/caller.ex", "FixtureReal.gone(x)"), "gone",
        "FixtureReal", 1, alias_real, set())
    if got != "real":
        print(f"qualified selftest FAIL lib/caller.ex FixtureReal.gone "
              f"under library-only: got {got}, want real")
        return 1
    # Manifest classification: an exact entry classifies this candidate
    # site, and the same entry at the wrong line, column, symbol, or kind
    # classifies nothing -- an unlisted candidate must still fail.
    exc_line = _line_of(root, "lib/caller.ex", "FixtureReal.gone(x)") + 1
    entries = [{"kind": "qualified_probe",
                "corpus": gate_exceptions.corpus_label(root),
                "file": "lib/caller.ex", "line": exc_line, "column": 3,
                "symbol": "FixtureReal.gone", "arity": 1,
                "category": "selftest", "reason": "selftest entry"}]
    hit = exception_match(entries, "qualified_probe", root,
                          root / "lib/caller.ex", exc_line, 3,
                          "FixtureReal.gone", 1)
    if hit is None:
        print("qualified selftest FAIL: an exact manifest entry did not "
              "classify a candidate site")
        return 1
    for bad in (dict(entries[0], line=exc_line + 1),
                dict(entries[0], column=4),
                dict(entries[0], symbol="FixtureReal.other"),
                dict(entries[0], kind="bare_probe")):
        if exception_match([bad], "qualified_probe", root,
                           root / "lib/caller.ex", exc_line, 3,
                           "FixtureReal.gone", 1):
            print(f"qualified selftest FAIL: non-exact entry {bad} "
                  f"classified a candidate site")
            return 1
    print("qualified selftest ok: defexception, defrecord, dynamic def, "
          "__info__ and unquote are not misses; a defined module's missing "
          "function still is; a test/ miss is active by default and its "
          "file is unscanned under --library-only; an exact manifest entry "
          "classifies a candidate and a non-exact one does not")
    return 0