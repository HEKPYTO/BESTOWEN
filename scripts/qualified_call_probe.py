#!/usr/bin/env python3
"""Does goto-definition resolve *qualified* calls on real code?

    scripts/qualified_call_probe.py <corpus-root> [limit]

The bare-call half of this is `bare_call_probe.py`, and it found three real
defects across 4,829 sites. Qualified calls are the larger half -- 6,307 against
4,829 -- and only 17 had ever been checked, so the sweep that pays was left
pointed at the smaller share.

This asks `textDocument/definition` at every `Mod.fun(...)` the engine's own
`call_sites` reports, and reads each answer back out of the source to confirm the
returned line really declares `fun`.

**What it deliberately does not check.** Whether the answer landed in the right
*module*. `alias X.Y, as: Z` and `alias A.B.{C, D}` both rename what a name
means, and a nested `defmodule` changes which module a line belongs to, so a
text oracle cannot decide it. Reimplementing alias resolution in a checker is
how two copies of one rule drift apart. `compare_compiler` settles module
attribution against Elixir's own compiler, which is the authority; this covers
the half that needs no authority at all.

Not a parity check: without `expert` there is nothing to compare against.
"""
import json
import pathlib
import re
import subprocess
import sys
import threading
import time

BIN = "target/release/bestowen"
CLI = "target/release/bestowen-cli"
# `def`, `defp`, `defmacro`, `defmacrop`, `defguard`, `defguardp`, `defdelegate`,
# each in four headless shapes: `def f(a)`, `def f a, do:`, `def f, do:` and
# `def f do`. Matching only the first scored correct answers as wrong.
DEF = re.compile(r"\s*def[a-z]*\s+([a-z_]\w*[?!]?)\s*(\(|[,(]|\bdo\b)")


def qualified_sites(root: pathlib.Path, limit: int):
    """`Mod.fun` call sites as (file, line, column, name, qualifier)."""
    listing = subprocess.run([CLI, "sites", str(root)],
                             capture_output=True, text=True)
    found = []
    for row in listing.stdout.splitlines():
        parts = row.split("\t")
        if len(parts) != 3:
            continue
        rel, position, called = parts
        name, _, _arity = called.rpartition("/")
        if "." not in name:
            continue
        qualifier, _, name = name.rpartition(".")
        line, col = position.split(":")
        found.append((root / rel, int(line), int(col), name, qualifier))
        if limit and len(found) >= limit:
            break
    return found


def main() -> int:
    if len(sys.argv) < 2:
        print(__doc__, file=sys.stderr)
        return 2
    root = pathlib.Path(sys.argv[1]).resolve()
    limit = int(sys.argv[2]) if len(sys.argv) > 2 else 0
    if not root.is_dir():
        print(f"{root} is not a directory", file=sys.stderr)
        return 2

    wanted = qualified_sites(root, limit)
    if not wanted:
        print("no qualified call sites found; nothing to probe", file=sys.stderr)
        return 2
    span = "every site in the tree" if not limit else f"capped at {limit}"
    print(f"  qualified call sites: {len(wanted)} ({span}, from the engine's own "
          f"call-site scan)")

    proc = subprocess.Popen([BIN, "--stdio"], stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)

    def frame(o):
        b = json.dumps(o).encode()
        return b"Content-Length: %d\r\n\r\n" % len(b) + b

    def send(o):
        proc.stdin.write(frame(o))
        proc.stdin.flush()

    replies: dict[int, dict] = {}

    def reader():
        while True:
            try:
                line = proc.stdout.readline()
                if line in (b"\r\n", b"\n", b""):
                    return
                headers = {}
                while line not in (b"\r\n", b"\n", b""):
                    k, _, v = line.decode().partition(":")
                    headers[k.strip().lower()] = v.strip()
                    line = proc.stdout.readline()
                n = int(headers.get("content-length", 0))
                msg = json.loads(proc.stdout.read(n)) if n else {}
                if "id" in msg:
                    replies[msg["id"]] = msg
            except Exception:
                return

    threading.Thread(target=reader, daemon=True).start()
    send({"jsonrpc": "2.0", "id": 1, "method": "initialize",
          "params": {"rootUri": root.as_uri(), "capabilities": {}}})
    send({"jsonrpc": "2.0", "method": "initialized", "params": {}})
    for path, i, _c, _n, _q in wanted:
        send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": path.as_uri(), "languageId": "elixir",
                             "version": 1,
                             "text": path.read_text(errors="replace")}}})
    for n, (path, i, col, _name, _q) in enumerate(wanted):
        send({"jsonrpc": "2.0", "id": 100 + n, "method": "textDocument/definition",
              "params": {"textDocument": {"uri": path.as_uri()},
                         "position": {"line": i, "character": col}}})

    expected = len(wanted) + 1
    deadline = time.time() + 180
    while len(replies) < expected and time.time() < deadline:
        time.sleep(0.01)
    short = expected - len(replies)
    if short > 0:
        print(f"  TIMED OUT: {len(replies)} of {expected} replies arrived, "
              f"{short} missing")
    time.sleep(0.3)
    proc.kill()

    resolved = unresolved = wrong = unanswered = 0
    for n, (path, i, _c, name, qualifier) in enumerate(wanted):
        if 100 + n not in replies:
            unanswered += 1
            continue
        result = (replies.get(100 + n) or {}).get("result")
        if not result:
            unresolved += 1
            continue
        where = result.get("uri") or result.get("targetUri") or ""
        line = (result.get("range") or {}).get("start", {}).get("line")
        target = pathlib.Path(where.replace("file://", ""))
        ok = False
        shown = "?"
        if target.is_file() and line is not None:
            src = target.read_text(errors="replace").splitlines()
            if 0 <= line < len(src):
                shown = src[line].strip()[:56]
                d = DEF.match(src[line])
                ok = bool(d and d.group(1) == name)
        if ok:
            resolved += 1
        else:
            wrong += 1
            if wrong <= 8:
                print(f"      WRONG {qualifier}.{name} at "
                      f"{_rel(path, root)}:{i+1} -> {shown!r}")
    pct = 100.0 * resolved / len(wanted) if wanted else 0.0
    print(f"  resolved to a definition of that name: {resolved} ({pct:.1f}%)")
    print(f"  answered with the wrong definition: {wrong}")
    print(f"  no answer: {unresolved}")
    if unanswered:
        print(f"  no reply before the deadline, excluded: {unanswered}")
    print("  The returned definition's *module* is not checked; "
          "`compare_compiler` owns that, against Elixir's own compiler.")
    return 1 if (wrong or unanswered) else 0


def _rel(path, root):
    try:
        return str(pathlib.Path(path).relative_to(root))
    except ValueError:
        return str(path)


if __name__ == "__main__":
    raise SystemExit(main())