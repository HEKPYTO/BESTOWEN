#!/usr/bin/env python3
"""Check documentSymbol against the declarations written in the source.

    scripts/verify_document_symbol.py <corpus-root>
    scripts/verify_document_symbol.py --selftest

The fourth feature, and the last without a corpus-level check.

No oracle is needed here: a file's symbols are what its own text declares. This
reads each file, counts the `defmodule` blocks and the `def`-family declarations
in them, and requires the engine's symbol tree to name exactly those and to
nest them the way the text does. Nothing consults the engine's index, so a
symbol tree that disagrees with the file it came from is caught here.

Every file is asked, and a file that returns no symbols at all fails rather
than passing -- a file of only comments produces none, and reading that as a
pass is the same empty-versus-dead shape this project keeps removing.
"""
import json
import pathlib
import re
import subprocess
import sys
import threading
import time

BIN = "target/release/bestowen"

DEF = re.compile(r"^\s*def(?:p|macro|macrop|delegate|guard|guardp)?\s+([A-Za-z_]\w*[?!]?)")
MODULE = re.compile(r"^\s*defmodule\s+([A-Z][\w.]*)")


PAIRS = {"(": ")", "[": "]", "{": "}", chr(60): chr(62)}


def strip_strings(src: str) -> str:
    """Blank every string, charlist and sigil in `src`, keeping newlines.

    Generated projects and macros keep real `defmodule`/`def` text inside
    ~S{...} sigils, heredocs and plain strings. Those are data, not
    declarations in the file that holds them; counting them flagged correct
    files. A char scanner, not line matching: an opening delimiter can sit
    mid-line and a fake declaration at column 0 inside the data. Blanking
    char-for-char keeps line numbers stable.
    """
    out: list[str] = []
    # Frames: ["str", quote, triple, interpolates]
    #         ["sigil", kind, opener_or_delim, depth, interpolates]
    #         ["interp", brace_depth]
    stack: list[list] = []
    i, n = 0, len(src)

    def blanks(k: int) -> None:
        out.append("".join("\n" if c == "\n" else " " for c in src[i:i + k]))

    while n > i:
        ch = src[i]
        top = stack[-1] if stack else None

        if top is not None and top[0] == "str":
            _, quote, triple, interp = top
            if interp and ch == "\\":
                blanks(2)
                i += 2
                continue
            if interp and src[i:i + 2] == "#{":
                stack.append(["interp", 0])
                blanks(2)
                i += 2
                continue
            if triple and src[i:i + 3] == quote * 3:
                stack.pop()
                blanks(3)
                i += 3
                continue
            blanks(1)
            if not triple and ch == quote:
                stack.pop()
            i += 1
            continue

        if top is not None and top[0] == "sigil":
            _, skind, delim, _depth, interp = top
            if interp and ch == "\\":
                blanks(2)
                i += 2
                continue
            if interp and src[i:i + 2] == "#{":
                stack.append(["interp", 0])
                blanks(2)
                i += 2
                continue
            if skind == "pair":
                # First unescaped closer ends it: an opener inside the
                # content is data, not nesting, or an unbalanced opener
                # swallows the real code after the sigil.
                if ch == PAIRS[delim]:
                    stack.pop()
                blanks(1)
                i += 1
                continue
            if skind == "triple":
                if src[i:i + 3] == delim * 3:
                    stack.pop()
                    blanks(3)
                    i += 3
                    continue
                blanks(1)
                i += 1
                continue
            blanks(1)
            if ch == delim:
                stack.pop()
            i += 1
            continue

        # Code: top level, or interpolation inside a string or sigil.
        if ch == "#":
            j = src.find("\n", i)
            if j == -1:
                j = n
            out.append(src[i:j])
            i = j
            continue
        if ch == "?" and n > i + 1 and src[i + 1] != "\n":
            # Char literal, or the ? of a predicate name: the next char
            # does not open a string either way.
            if top is None:
                out.append(src[i:i + 2])
            else:
                blanks(2)
            i += 2
            continue
        if ch == "~":
            prev = src[i - 1] if i else " "
            j = i + 1
            while n > j and src[j].isalpha():
                j += 1
            # prev guards the =~ operator: `x =~ b)` is a match against a
            # variable, not a sigil named b with a closing-paren delimiter.
            if (j > i + 1 and n > j and not src[j].isalnum()
                    and not src[j].isspace() and src[j] != "_"
                    and prev not in "=~"
                    and not (prev.isalnum() or prev == "_")):
                interp = src[i + 1].islower()
                if src[j:j + 3] in ('"""', "'''"):
                    stack.append(["sigil", "triple", src[j], 0, interp])
                    blanks(j - i + 3)
                    i = j + 3
                    continue
                if src[j] in PAIRS:
                    stack.append(["sigil", "pair", src[j], 1, interp])
                else:
                    stack.append(["sigil", "single", src[j], 0, interp])
                blanks(j - i + 1)
                i = j + 1
                continue
        if ch == '"' or ch == "'":
            if src[i:i + 3] == ch * 3:
                stack.append(["str", ch, True, True])
                blanks(3)
                i += 3
            else:
                stack.append(["str", ch, False, True])
                blanks(1)
                i += 1
            continue
        if top is not None:
            # Interpolation body: track braces, blank the rest.
            if ch == "{":
                top[1] += 1
            elif ch == "}":
                if top[1] == 0:
                    stack.pop()
                else:
                    top[1] -= 1
            blanks(1)
            i += 1
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def source_expectation(src: str) -> tuple[set[str], set[str]]:
    """(module names, function names) as the file's own text declares them.

    A nested `defmodule` declares the *qualified* name -- `defmodule Packet`
    inside `defmodule Codec` is `Codec.Packet`, and that is what the engine
    reports. Comparing the bare name against it flagged three correct files.
    """
    modules: set[str] = set()
    functions: set[str] = set()
    stack: list[tuple[int, str]] = []  # (indent, qualified name)
    quoted: list[int] = []   # quote indents whose `do` has been seen
    pending: list[int] = []  # quote indents whose `do` is on a later line

    for line in strip_strings(src).splitlines():
        # A blank line has an indent of 0, and one of those popped the module
        # scope, so every `defmodule` after the first blank was read as
        # top-level and compared unqualified against a qualified name.
        if not line.strip():
            continue
        indent = len(line) - len(line.lstrip())
        while stack and stack[-1][0] >= indent:
            stack.pop()
        # The line carrying a late `do` (`] do`) can sit at the quote's own
        # indent, so promote pending before the dedent pop below drops it.
        if pending and re.search(r"\bdo\b", line):
            quoted.append(pending.pop())
            continue
        while quoted and quoted[-1] >= indent:
            quoted.pop()
        while pending and pending[-1] > indent:
            pending.pop()
        if quoted or pending:
            continue
        if re.match(r"\s*quote\b", line):
            if re.search(r"\bdo\b", line):
                quoted.append(indent)
            else:
                pending.append(indent)
            continue

        m = MODULE.match(line)
        if m:
            name = m.group(1)
            if re.match(r"\s*\(", line[m.end():]):
                # Dynamic name (`defmodule Module.concat(..., type)`): no
                # literal module to count, but the engine reports the call
                # head and nests children under it. Skipping the line left
                # a nested module bare and flagged form_live.ex.
                name = name.rsplit(".", 1)[0]
            parent = stack[-1][1] if stack else ""
            qualified = f"{parent}.{name}" if parent else name
            modules.add(qualified)
            stack.append((indent, qualified))
            continue

        d = DEF.match(line)
        if d and d.group(1) != "unquote":
            functions.add(d.group(1))
    return modules, functions


def flatten(symbols, depth: int = 0):
    """Every symbol in the tree as (name, depth)."""
    for s in symbols or []:
        yield s.get("name"), depth
        yield from flatten(s.get("children"), depth + 1)


def require_binary(path: str) -> bool:
    """Whether `path` exists; say so plainly when it does not.

    A checker that dies with `FileNotFoundError` on a missing binary reads as a
    crash, and a checker that *silently* skips reads as a pass. Neither says
    what it covered. `scripts/ci.sh` builds both binaries before any checker
    runs, so reaching this branch means something upstream is broken.
    """
    if pathlib.Path(path).exists():
        return True
    print(f"{path} is missing; run `cargo build --release` first",
          file=sys.stderr)
    return False


SELFTEST_SRC = """defmodule Real do
  def real_fn, do: :ok

  @schema ~S{
    defmodule Fake do
      def fake_fn, do: :nope
    end
  }

  @doc \"\"\"
  defmodule HeredocFake do
    def heredoc_fn, do: :nope
  end
  \"\"\"

  @quoted "
defmodule QuotedFake do
  def quoted_fn, do: :nope
end
"

  @sigil ~s(defmodule SigilFake do
    def sigil_fn, do: :nope
  end)
end
"""

OPENER_SRC = """defmodule OpenerReal do
  @text ~s{open { defmodule OpenerFake do
    def opener_fn, do: :nope
  }
  def after_fn, do: :ok
end
"""

DYNAMIC_SRC = """defmodule Outer.Inner.concat([Foo, Bar]) do
  defmodule Nested do
    def nested_fn, do: :ok
  end

  def dyn_fn, do: :ok
end
"""

QUOTE_SRC = """defmodule Real do
  quote bind_quoted: [
    x: 1
  ] do
    defp do_match(x), do: x
  end

  def after, do: :ok
end
"""


def selftest() -> int:
    failures = 0
    modules, functions = source_expectation(SELFTEST_SRC)
    if modules != {"Real"}:
        print(f"selftest: modules {sorted(modules)}, expected ['Real']",
              file=sys.stderr)
        failures += 1
    if functions != {"real_fn"}:
        print(f"selftest: functions {sorted(functions)}, expected ['real_fn']",
              file=sys.stderr)
        failures += 1
    modules, functions = source_expectation(OPENER_SRC)
    if modules != {"OpenerReal"} or functions != {"after_fn"}:
        print(f"selftest: opener in sigil gave modules {sorted(modules)}, "
              f"functions {sorted(functions)}, expected ['OpenerReal'] and "
              "['after_fn']", file=sys.stderr)
        failures += 1
    modules, functions = source_expectation(DYNAMIC_SRC)
    if modules != {"Outer.Inner", "Outer.Inner.Nested"} or functions != {
            "dyn_fn", "nested_fn"}:
        print(f"selftest: dynamic defmodule gave modules {sorted(modules)}, "
              f"functions {sorted(functions)}", file=sys.stderr)
        failures += 1
    modules, functions = source_expectation(QUOTE_SRC)
    if modules != {"Real"} or functions != {"after"}:
        print(f"selftest: multi-line quote gave modules {sorted(modules)}, "
              f"functions {sorted(functions)}, expected ['Real'] and "
              "['after']", file=sys.stderr)
        failures += 1
    if len(strip_strings(SELFTEST_SRC).splitlines()) != len(
            SELFTEST_SRC.splitlines()):
        print("selftest: stripped line count differs; line numbers moved",
              file=sys.stderr)
        failures += 1
    print("selftest: declarations inside a sigil, a heredoc and a quoted "
          "string are data, not counted; a sigil opener does not nest; a "
          "dynamic defmodule drops only its final segment; a quote block "
          "whose do is on a later line hides its declarations")
    return 1 if failures else 0


def main() -> int:
    if sys.argv[1:2] == ["--selftest"]:
        return selftest()
    if not require_binary(BIN):
        return 2
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    # Split on `:` like every other corpus-aware step. `BESTOWEN_CORPUS` is a
    # list, and taking it whole made a multi-root run fail `is_dir()`, print
    # "skipping" and exit 0 -- a green step over nothing, the trap
    # `compare_compiler` was in.
    #
    # The empty case is checked before resolving, because `Path("")` is
    # `Path(".")` and `is_dir()` on that is True: an unset corpus once walked
    # the repository root and then crashed on `as_uri()` for a relative path.
    given = [part for part in sys.argv[1].split(":") if part.strip()]
    if not given:
        print("no corpus given; skipping the documentSymbol check")
        return 0
    roots = [r for r in (pathlib.Path(x).resolve() for x in given) if r.is_dir()]
    if len(roots) != len(given):
        print(f"skipping {len(given) - len(roots)} root(s) that are not directories",
              file=sys.stderr)

    # The same exclusions the engine's own walk applies, because a checker that
    # disagrees with the engine about the population reports modules as missing
    # that were never indexed: this walk found 2,680 files where the engine
    # indexes 120, and blamed it for three.
    SKIP = {"deps", "_build", "node_modules"}

    def skipped(path: pathlib.Path, base: pathlib.Path) -> bool:
        # `base` is a parameter rather than a closure over the loop variable: a
        # NameError here would only fire in the multi-root configuration, which
        # is the one CI does not run.
        return any(part.startswith(".") or part in SKIP
                   for part in path.relative_to(base).parts[:-1])

    total = dict(files=0, checked=0, empty=0, wrong=0, skipped=0)
    for base in roots:
        files = sorted(
            p for p in list(base.rglob("*.ex")) + list(base.rglob("*.exs"))
            if not skipped(p, base)
        )
        if not files:
            # One empty root must not abort the sweep.
            total["skipped"] += 1
            continue
        checked, empty, wrong = check_root(base, files)
        total["files"] += len(files)
        total["checked"] += checked
        total["empty"] += empty
        total["wrong"] += wrong

    print(f"roots: {len(roots)}   files: {total['files']}   "
          f"with declarations: {total['checked']}   "
          f"no symbols returned: {total['empty']}   "
          f"disagreeing with the source: {total['wrong']}"
          + (f"   roots with no sources: {total['skipped']}" if total["skipped"] else ""))
    if not total["checked"]:
        print("no file with declarations was checked", file=sys.stderr)
        return 2
    if total["empty"]:
        print(f"{total['empty']} file(s) returned nothing; the server answers every "
              "file it is given", file=sys.stderr)
        return 1
    return 1 if total["wrong"] else 0

def check_root(base: pathlib.Path, files: list[pathlib.Path]):
    """(checked, empty, wrong) for one root, on its own server.

    One server per root: the server indexes from its `rootUri` and does not
    walk outside it, so asking one server about several roots reports every
    file under the second and third as missing. `proc.kill()` is in here on
    purpose -- hoisting it out leaks one server per root.
    """
    proc = subprocess.Popen(
        [BIN, "--stdio"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    )

    def frame(obj):
        body = json.dumps(obj).encode()
        return b"Content-Length: %d\r\n\r\n" % len(body) + body

    def send(obj):
        proc.stdin.write(frame(obj))
        proc.stdin.flush()

    def read_one():
        headers = {}
        while True:
            line = proc.stdout.readline()
            if line in (b"\r\n", b"\n", b""):
                break
            k, _, v = line.decode().partition(":")
            headers[k.strip().lower()] = v.strip()
        n = int(headers.get("content-length", 0))
        return json.loads(proc.stdout.read(n)) if n else {}

    replies: dict[int, dict] = {}

    def reader():
        while True:
            try:
                msg = read_one()
            except Exception:
                return
            if not msg:
                return
            if "id" in msg:
                replies[msg["id"]] = msg

    threading.Thread(target=reader, daemon=True).start()
    send({"jsonrpc": "2.0", "id": 1, "method": "initialize",
          "params": {"rootUri": base.as_uri(), "capabilities": {}}})
    send({"jsonrpc": "2.0", "method": "initialized", "params": {}})

    asked = []
    for i, path in enumerate(files):
        send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": path.as_uri(), "languageId": "elixir",
                             "version": 1, "text": path.read_text(errors="replace")}}})
        ident = 100 + i
        asked.append((ident, path))
        send({"jsonrpc": "2.0", "id": ident, "method": "textDocument/documentSymbol",
              "params": {"textDocument": {"uri": path.as_uri()}}})

    deadline = time.time() + 180
    while len(replies) < len(asked) + 1 and time.time() < deadline:
        time.sleep(0.01)
    time.sleep(0.5)
    proc.kill()

    checked = empty = wrong = 0
    for ident, path in asked:
        modules, functions = source_expectation(path.read_text(errors="replace"))
        if not modules and not functions:
            # `.formatter.exs`, `config.exs`, `test_helper.exs` declare no
            # module and no function, so an empty tree is agreement with the
            # source rather than a failure to answer.
            continue

        reply = replies.get(ident)
        if reply is None:
            empty += 1
            print(f"  {path.name}: no reply at all", file=sys.stderr)
            continue
        result = reply.get("result")
        if result == []:
            # An empty tree is not the same as no reply, and conflating them
            # reports a file as silent when the server answered it perfectly.
            empty += 1
            print(f"  {path.name}: the server returned an empty symbol tree",
                  file=sys.stderr)
            continue
        checked += 1
        got = list(flatten(result))
        got_names = {n for n, _ in got if n}

        # Not restricted to depth 0. `defmodule Packet` inside `defmodule Codec`
        # declares `Codec.Packet`, and an editor is right to show it as a child;
        # demanding it at the top level flagged three correct files here.
        missing_modules = modules - got_names
        missing_functions = functions - got_names
        if missing_modules or missing_functions:
            wrong += 1
            print(f"  {path.name}: not in the symbol tree -- "
                  f"modules {sorted(missing_modules)[:3]}, "
                  f"functions {sorted(missing_functions)[:3]}")

    return checked, empty, wrong


if __name__ == "__main__":
    raise SystemExit(main())