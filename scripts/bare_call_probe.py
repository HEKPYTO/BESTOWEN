#!/usr/bin/env python3
"""Does goto-definition resolve *bare* calls on real code?

    scripts/bare_call_probe.py <corpus-root> [limit]

Bare calls are the overwhelming majority of call sites in real Elixir -- 1,325
against 128 qualified in `<example_project>`'s engine alone -- and every expert-free
measurement so far covers only the qualified ones. That is a coverage fact worth
naming, and a product question worth asking: does the server answer when the
cursor is on a bare `helper(1)`?

This asks the server `textDocument/definition` at every bare call site it can
find and reports how many resolved. It is deliberately *not* a parity check:
without `expert` there is nothing to compare against, and the source text cannot
attribute a bare call to a module. What it can say is whether the feature works
at all on the common case, and how often it declines.

Writes nothing. Read-only over the corpus.
"""
import json
import pathlib
import re
import subprocess
import sys
import threading
import time

BIN = "target/release/bestowen"
SKIP = {".git", "deps", "_build", "node_modules", ".elixir_ls", ".muse"}

# `foo(` where the previous non-space character is not `.` or `:`.
BARE = re.compile(r"(?<![\w.:])([a-z_]\w*[?!]?)\s*\(")
SKIP_LINE = re.compile(r"^\s*(#|@|defp?\s|defmacrop?\s|defguardp?\s)")


def sites(root: pathlib.Path, limit: int):
    """Bare call sites as (file, line-1, column, name)."""
    found = []
    for path in sorted(root.rglob("*.ex")):
        if any(p in SKIP or p.endswith("worktrees") for p in path.parts):
            continue
        for i, line in enumerate(path.read_text(errors="replace").splitlines()):
            if SKIP_LINE.match(line):
                continue
            for m in BARE.finditer(line):
                before = line[: m.start()].rstrip()
                if before.endswith(".") or before.endswith(":"):
                    continue  # qualified, already covered
                found.append((path, i, m.start(1), m.group(1)))
                if len(found) >= limit:
                    return found
    return found


def main() -> int:
    if len(sys.argv) < 2:
        print(__doc__, file=sys.stderr)
        return 2
    root = pathlib.Path(sys.argv[1]).resolve()
    limit = int(sys.argv[2]) if len(sys.argv) > 2 else 400
    if not root.is_dir():
        print(f"{root} is not a directory", file=sys.stderr)
        return 2

    wanted = sites(root, limit)
    if not wanted:
        print("no bare call sites found; nothing to probe", file=sys.stderr)
        return 2
    print(f"  bare call sites found: {len(wanted)} (capped at {limit})")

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

    for path, i, col, _name in wanted:
        send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": path.as_uri(), "languageId": "elixir",
                             "version": 1,
                             "text": path.read_text(errors="replace")}}})
    for n, (path, i, col, _name) in enumerate(wanted):
        send({"jsonrpc": "2.0", "id": 100 + n, "method": "textDocument/definition",
              "params": {"textDocument": {"uri": path.as_uri()},
                         "position": {"line": i, "character": col}}})

    deadline = time.time() + 180
    while len(replies) < len(wanted) + 1 and time.time() < deadline:
        time.sleep(0.01)
    time.sleep(0.3)
    proc.kill()

    resolved = 0
    unresolved = 0
    for n, (_path, _i, _c, name) in enumerate(wanted):
        result = (replies.get(100 + n) or {}).get("result")
        if result:
            resolved += 1
        else:
            unresolved += 1
    pct = 100.0 * resolved / len(wanted) if wanted else 0.0
    print(f"  goto-definition on a bare call: resolved {resolved}, "
          f"unresolved {unresolved}  ({pct:.1f}%)")
    print("  This is not parity: without `expert` there is nothing to compare "
          "against.\n  It says the feature answers on the call form that is 91% "
          "of the corpus.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())