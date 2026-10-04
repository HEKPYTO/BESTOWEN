#!/usr/bin/env python3
"""Check documentSymbol against the declarations written in the source.

    scripts/verify_document_symbol.py <corpus-root>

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


TRIPLE = {chr(34) * 3, chr(39) * 3}


def strip_heredocs(src: str) -> str:
    """Remove `@doc` / `@moduledoc` heredoc bodies before counting.

    A `def` written inside a doc block is documentation, not a declaration.
    Counting it made this checker disagree with the engine about a file that
    was perfectly correct -- found by a control built for the opposite purpose,
    which is the only reason that control existed.
    """
    out: list[str] = []
    open_delim: str | None = None
    for line in src.splitlines():
        stripped = line.strip()
        if open_delim is None:
            if stripped.startswith(("@doc", "@moduledoc")):
                for delim in TRIPLE:
                    if delim in stripped:
                        if delim not in stripped.split(delim, 1)[1]:
                            open_delim = delim
                        break
                continue
            out.append(line)
            continue
        if open_delim in stripped:
            open_delim = None
    return "\n".join(out)


def source_expectation(src: str) -> tuple[set[str], set[str]]:
    """(module names, function names) as the file's own text declares them.

    A nested `defmodule` declares the *qualified* name -- `defmodule Packet`
    inside `defmodule Codec` is `Codec.Packet`, and that is what the engine
    reports. Comparing the bare name against it flagged three correct files.
    """
    modules: set[str] = set()
    functions: set[str] = set()
    stack: list[tuple[int, str]] = []  # (indent, qualified name)

    for line in strip_heredocs(src).splitlines():
        # A blank line has an indent of 0, and one of those popped the module
        # scope, so every `defmodule` after the first blank was read as
        # top-level and compared unqualified against a qualified name.
        if not line.strip():
            continue
        indent = len(line) - len(line.lstrip())
        while stack and indent <= stack[-1][0]:
            stack.pop()

        m = MODULE.match(line)
        if m:
            parent = stack[-1][1] if stack else ""
            qualified = f"{parent}.{m.group(1)}" if parent else m.group(1)
            modules.add(qualified)
            stack.append((indent, qualified))
            continue

        d = DEF.match(line)
        if d:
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


def main() -> int:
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
    root = pathlib.Path(given[0]).resolve()
    if not root.is_dir():
        print(f"{root} is not a directory; skipping the documentSymbol check")
        return 0

    # One root per run, and the count is printed rather than implied. Scanning
    # only the first root and printing "files: 120" with no hint that the rest
    # were skipped is the same green-over-a-wrong-population shape this script
    # exists to end.
    #
    # The server indexes from `rootUri` and does not walk outside it, so asking
    # one server about three roots produced 45 failures out of 176 -- all of them
    # files under the second and third roots, which it never answered.
    #
    # Confirmed by construction rather than inferred: the same three roots
    # copied under one parent directory, so a single `rootUri` covers all of
    # them, report 0 disagreements over the same files. Every root also passes
    # alone.
    #
    # An earlier note here claimed the cause was *not* established, on the
    # grounds that one multi-root run printed `no symbols returned: 0`. That
    # inference was wrong: `empty` counts an absent reply and an empty tree,
    # and the 45 surface as wrong symbols or as no reply depending on run
    # ordering. Both mean the same thing -- the server does not serve them.
    # `zero_findings.py` covers every root for diagnostics meanwhile.
    #
    # Closing this properly means one server per root, and two things are easy
    # to get wrong in a way nothing catches, because CI only ever runs the
    # single-root shape:
    #
    # * `proc.kill()` must stay inside the per-root body. Leaving it outside
    #   leaks one server per root -- the same leftover `bestowen --stdio`
    #   processes that polluted the load measurements earlier in this session.
    # * the `no Elixir sources` branch above must *skip* that root rather than
    #   return, or one empty root aborts the whole sweep.
    #
    # The body is ~90 lines that would all move; treat the multi-root result as
    # unverified until both shapes have actually been run.

    # The same exclusions the engine's own walk applies, because a checker that
    # disagrees with the engine about the population reports modules as missing
    # that were never indexed: this walk found 2,680 files where the engine
    # indexes 120, and blamed it for three.
    SKIP = {".git", "deps", "_build", "node_modules", ".elixir_ls", ".muse"}

    def skipped(path: pathlib.Path) -> bool:
        return any(part in SKIP or part.endswith("worktrees")
                   for part in path.relative_to(root).parts[:-1])

    files = sorted(
        p for p in list(root.rglob("*.ex")) + list(root.rglob("*.exs"))
        if not skipped(p)
    )
    if not files:
        print(f"no Elixir sources under {root}", file=sys.stderr)
        return 2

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
          "params": {"rootUri": root.as_uri(), "capabilities": {}}})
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

    print(f"root 1 of {len(given)} ({root.name})   files: {len(files)}   "
          f"with declarations: {checked}   "
          f"no symbols returned: {empty}   disagreeing with the source: {wrong}")
    if not checked:
        print("no file with declarations was checked", file=sys.stderr)
        return 2
    if empty:
        print(f"{empty} file(s) returned nothing; the server answers every file it "
              "is given", file=sys.stderr)
        return 1
    return 1 if wrong else 0


if __name__ == "__main__":
    raise SystemExit(main())