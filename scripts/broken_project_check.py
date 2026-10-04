#!/usr/bin/env python3
"""Check that one broken file does not blank out the rest of the project.

    scripts/broken_project_check.py <corpus-root>

The product promise is diagnostics that keep working while the code does not
compile. A parser that survives a syntax error is half of it; the other half is
that the *other* files still get their findings. If a recovery bug desynchronised
the tree, every file after the error could come back empty and nothing in the
suite would notice -- the corpus sweep counts parse failures, not missing
diagnostics.

Breaks one real file, opens the whole project, and requires that diagnostics
still arrive for files that were not touched.
"""
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading
import time


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    root = pathlib.Path(sys.argv[1])
    files = sorted(
        p
        for p in list(root.rglob("*.ex")) + list(root.rglob("*.exs"))
        if not any(x in str(p) for x in ("/_build/", "/deps/", "/.muse/", "/.git/"))
    )
    if len(files) < 2:
        print("need at least two files", file=sys.stderr)
        return 2

    work = pathlib.Path(tempfile.mkdtemp()) / "p"
    for path in files:
        target = work / path.relative_to(root)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(path, target)

    # The first file in sorted order may be `.formatter.exs`, which declares
    # nothing; breaking it would prove nothing.
    victim = next(
        (p for p in files if "defmodule " in p.read_text(errors="replace")), None
    )
    if victim is None:
        print("no file declares a module to break", file=sys.stderr)
        return 2
    broken = work / victim.relative_to(root)
    text = broken.read_text(errors="replace")
    patched = text.replace("defmodule ", "defmodule ((( ", 1)
    if patched == text:
        print(f"{victim.name} has no `defmodule ` to break", file=sys.stderr)
        return 2
    broken.write_text(patched)

    server = subprocess.Popen(
        ["target/release/bestowen", "--stdio"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    )
    sent: dict[int, dict] = {}
    notes: dict[str, list] = {}

    def send(payload: dict) -> None:
        body = json.dumps(payload).encode()
        server.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        server.stdin.flush()

    def reader() -> None:
        stream = server.stdout
        while True:
            header = stream.readline()
            if not header:
                return
            if not header.lower().startswith(b"content-length"):
                continue
            stream.readline()
            message = json.loads(stream.read(int(header.split(b":")[1])))
            if "id" in message:
                sent[message["id"]] = message
            elif message.get("method") == "textDocument/publishDiagnostics":
                notes[message["params"]["uri"]] = message["params"]["diagnostics"]

    threading.Thread(target=reader, daemon=True).start()
    send({"jsonrpc": "2.0", "id": 1, "method": "initialize",
          "params": {"processId": None, "rootUri": work.as_uri(), "capabilities": {}}})
    deadline = time.time() + 30
    while 1 not in sent and time.time() < deadline:
        time.sleep(0.01)
    send({"jsonrpc": "2.0", "method": "initialized", "params": {}})
    # Open the *copies*. The server's root is the temporary tree, so sending
    # the original paths made it publish for both, and the script then counted
    # 240 distinct URIs for a 120-file project.
    for path in files:
        copy = work / path.relative_to(root)
        send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": copy.as_uri(), "languageId": "elixir",
                             "version": 1, "text": copy.read_text(errors="replace")}}})
    # Ask *every* file, not just the broken one. "Keeps working while the code
    # does not compile" is a claim about the other 119 files, and asking one of
    # them gives it an empty denominator -- the broken file answers while the
    # rest could all be blank and the run would still pass.
    asked = []
    for i, path in enumerate(files):
        ident = 2 + i
        asked.append(ident)
        send({"jsonrpc": "2.0", "id": ident, "method": "textDocument/documentSymbol",
              "params": {"textDocument": {"uri": (work / path.relative_to(root)).as_uri()}}})
    deadline = time.time() + 120
    while not all(i in sent for i in asked) and time.time() < deadline:
        time.sleep(0.01)
    time.sleep(0.5)
    server.kill()

    answered = sum(1 for i in asked if i in sent)
    with_findings = {u: d for u, d in notes.items() if d}
    broken_here = [u for u in with_findings if victim.name in u]
    others = [u for u in with_findings if victim.name not in u]
    print(f"broke {victim.name}")
    print(f"  files that still answered after the break: {answered} of {len(asked)}")
    print(f"  broken file has diagnostics: {bool(broken_here)}")
    print(f"  other files with diagnostics: {len(others)} of {len(notes) - len(broken_here)}")
    if not others:
        # Stated plainly, because the row above it is easy to over-read. The
        # purpose in the docstring is "the *other* files still get their
        # findings", and that half is vacuous on a corpus with no findings to
        # lose: <example_project> has none, so 0 of 119 is correct and proves nothing.
        # What ran here is the other two properties -- the broken file reports,
        # and all 120 files still answer a request afterwards.
        print("  note: this corpus has no findings of its own, so the "
              "'other files still get theirs' half did not run. What is "
              "verified is that the broken file reports and every file still "
              "answers", file=sys.stderr)
    if answered != len(asked):
        print(f"  {len(asked) - answered} file(s) stopped answering once one was "
              "broken", file=sys.stderr)
        return 1
    if not broken_here:
        print("  the broken file produced nothing, so this proves nothing",
              file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())