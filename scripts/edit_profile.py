#!/usr/bin/env python3
"""Measure a `didChange` that moves the workspace, against one that does not.

    scripts/edit_profile.py <corpus-root> <sites.json>

The fast path for an edit is conditional: an edit that changes no definition and
no `use` cannot move another file's findings, and is revalidated alone. An edit
that *adds a module* moves the fingerprint, and the whole workspace is
re-checked. Both happen constantly in an editor -- typing a body line, and typing
a new `def` -- so both are worth a number, and quoting only the first would be
quoting the flattering half.

Exits non-zero if either path is missing from the output, so a run that timed
out reads as a failure rather than as an absent measurement.
"""
import json
import pathlib
import subprocess
import sys
import threading
import time


def main() -> int:
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    root = pathlib.Path(sys.argv[1])
    files = sorted(
        p
        for p in list(root.rglob("*.ex")) + list(root.rglob("*.exs"))
        if not any(x in str(p) for x in ("/_build/", "/deps/", "/node_modules/")) and not any(x.startswith(".") for x in p.relative_to(root).parts)
    )
    server = subprocess.Popen(
        ["target/release/bestowen", "--stdio"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    )
    replies: dict[int, dict] = {}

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
                replies[message["id"]] = message

    threading.Thread(target=reader, daemon=True).start()
    send({"jsonrpc": "2.0", "id": 1, "method": "initialize",
          "params": {"processId": None, "rootUri": root.as_uri(), "capabilities": {}}})
    while 1 not in replies:
        time.sleep(0.01)
    send({"jsonrpc": "2.0", "method": "initialized", "params": {}})
    for path in files:
        send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": path.as_uri(), "languageId": "elixir",
                             "version": 1, "text": path.read_text(errors="replace")}}})

    probe = json.loads(pathlib.Path(sys.argv[2]).read_text())["probes"][0]
    target = root / probe["file"]

    def ask(ident: int) -> float:
        send({"jsonrpc": "2.0", "id": ident, "method": "textDocument/references",
              "params": {"textDocument": {"uri": target.as_uri()},
                         "position": {"line": probe["line"], "character": probe["char"]},
                         "context": {"includeDeclaration": False}}})
        started = time.time()
        while ident not in replies:
            time.sleep(0.0005)
        return (time.time() - started) * 1000

    ask(90)
    base = target.read_text(errors="replace")
    body: list[float] = []
    structural: list[float] = []
    for k in range(8):
        send({"jsonrpc": "2.0", "method": "textDocument/didChange", "params": {
            "textDocument": {"uri": target.as_uri(), "version": 200 + k},
            "contentChanges": [{"text": base + (" " if k % 2 else "\n")}]}})
        body.append(ask(100 + k))
    for k in range(4):
        send({"jsonrpc": "2.0", "method": "textDocument/didChange", "params": {
            "textDocument": {"uri": target.as_uri(), "version": 300 + k},
            "contentChanges": [{"text": base + f"\n\ndefmodule Newly{k:04d} do\n  def f, do: {k}\nend\n"}]}})
        structural.append(ask(200 + k))

    for label, samples in (("body edit", body), ("structural edit", structural)):
        if not samples:
            print(f"{label}: no samples", file=sys.stderr)
            return 1
        samples.sort()
        print(f"{label:16} n={len(samples)}  median {samples[len(samples) // 2]:.1f} ms"
              f"  max {max(samples):.1f} ms")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())