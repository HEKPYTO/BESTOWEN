#!/usr/bin/env python3
"""Measure `bestowen` over the LSP protocol on a real project.

    scripts/measure_lsp.py <corpus-root>
    scripts/measure_lsp.py <corpus-root> --sites sites.json

Why this is a committed script and not a throwaway. Every latency figure this
project publishes has to be re-runnable by whoever reads it, and the ones
taken from `/tmp` were not: this box cleared `/tmp` mid-session and took the
driver, the corpora and the numbers' only means of reproduction with it. A
figure nobody can re-measure is an assertion.

Two numbers, because they are different operations and quoting one for the
other is how the README was wrong three times:

* **load** -- every file in the corpus opened, through to the first answered
  request. What a client pays to open a project.
* **warm query** -- `textDocument/references` at each probe position, after the
  load. What a client pays to ask something.

File counts are printed because a timing means nothing without its population:
this script walks the tree, so it prints how many files it opened, and you can
check that against

    bestowen-cli index --json <corpus-root> | jq .files

A hand-written walk here once counted 2,680 files for a project whose actual
source is 120, because it did not skip `.muse` -- agent worktrees holding
byte-identical copies. That error is the reason for the printout and the note.

`--sites` takes the `sites.json` the differential harness emits, so the probe
positions are the ones `examples/sites.rs` chose rather than a hand-picked set.
"""
import argparse
import json
import pathlib
import subprocess
import sys
import threading
import time

SKIP = ("/_build/", "/deps/", "/.muse/", "/.git/", "/.elixir_ls/", "/node_modules/")


def sources(root: pathlib.Path) -> list[pathlib.Path]:
    """The project's own files, with the same exclusions `bestowen-cli` applies."""
    return sorted(
        p
        for p in list(root.rglob("*.ex")) + list(root.rglob("*.exs"))
        if not any(part in str(p) for part in SKIP) and "worktrees" not in str(p)
    )


class Server:
    def __init__(self, binary: str) -> None:
        self.proc = subprocess.Popen(
            [binary, "--stdio"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        self.replies: dict[int, dict] = {}
        self.notes: list[str] = []
        threading.Thread(target=self._read, daemon=True).start()
        threading.Thread(target=self._read_notes, daemon=True).start()

    def _read_notes(self) -> None:
        """Collect the server's own timing lines.

        `BESTOWEN_TIMING=1` makes it print where the load went, phase by phase.
        The one number this script reports -- "first answer in N ms" -- was
        100-290 ms against a 30 ms floor from the same binary doing the same
        file work, and that gap had to be attributable before it could be closed.
        """
        for raw in self.proc.stderr:
            line = raw.decode(errors="replace").strip()
            if line:
                self.notes.append(line)

    def _read(self) -> None:
        stream = self.proc.stdout
        while True:
            header = stream.readline()
            if not header:
                return
            if not header.lower().startswith(b"content-length"):
                continue
            stream.readline()
            message = json.loads(stream.read(int(header.split(b":")[1])))
            if "id" in message:
                self.replies[message["id"]] = message

    def send(self, payload: dict) -> None:
        body = json.dumps(payload).encode()
        self.proc.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        self.proc.stdin.flush()

    def await_reply(self, ident: int) -> dict:
        while ident not in self.replies:
            time.sleep(0.0005)
        return self.replies.pop(ident)

    def initialize(self, root: pathlib.Path) -> None:
        self.send(
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"processId": None, "rootUri": root.as_uri(), "capabilities": {}},
            }
        )
        self.await_reply(1)
        self.send({"jsonrpc": "2.0", "method": "initialized", "params": {}})

    def shutdown(self) -> list[str]:
        """Close the session properly and collect whatever the server printed.

        Without this the process is killed at exit, so a server that reports its
        own timings at shutdown never gets to: the table came back empty and
        the unaccounted time had nowhere to go.
        """
        self.send({"jsonrpc": "2.0", "id": 9999, "method": "shutdown", "params": {}})
        try:
            self.await_reply(9999)
        except Exception:
            pass
        self.send({"jsonrpc": "2.0", "method": "exit", "params": {}})
        try:
            self.proc.wait(timeout=10)
        except Exception:
            self.proc.kill()
        return self.drain_notes()

    def drain_notes(self) -> list[str]:
        """Take the notes read so far, leaving any that arrive later.

        Draining rather than reading is what stops `--phases` printing the
        server's own timings twice with identical values -- once here after the
        load and once again at the end. Two lines that look like a doubled cost
        are worse than no line at all.
        """
        out, self.notes = list(self.notes), []
        return out

    def open_file(self, path: pathlib.Path) -> None:
        self.send(
            {
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {
                    "textDocument": {
                        "uri": path.as_uri(),
                        "languageId": "elixir",
                        "version": 1,
                        "text": path.read_text(errors="replace"),
                    }
                },
            }
        )

    def edit(self, path: pathlib.Path, text: str, version: int) -> None:
        self.send(
            {
                "jsonrpc": "2.0",
                "method": "textDocument/didChange",
                "params": {
                    "textDocument": {"uri": path.as_uri(), "version": version},
                    "contentChanges": [{"text": text}],
                },
            }
        )

    def references(self, ident: int, path: pathlib.Path, line: int, column: int) -> None:
        self.position_request(ident, "textDocument/references", path, line, column,
                              extra={"context": {"includeDeclaration": False}})

    def position_request(self, ident: int, method: str, path: pathlib.Path,
                         line: int, column: int, extra: dict | None = None) -> None:
        params = {
            "textDocument": {"uri": path.as_uri()},
            "position": {"line": line, "character": column},
        }
        params.update(extra or {})
        self.send({"jsonrpc": "2.0", "id": ident, "method": method, "params": params})


def percentile(values: list[float], q: float) -> float:
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, int(len(ordered) * q))]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("corpus", help="a project root to open over LSP")
    parser.add_argument("--sites", help="sites.json from examples/sites.rs")
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--edits", type=int, default=15,
                        help="one-character edits to time after the warm queries")
    parser.add_argument("--binary", default="target/release/bestowen")
    parser.add_argument(
        "--phases",
        action="store_true",
        help="print the server's per-phase timings; needs BESTOWEN_TIMING=1 in the env",
    )
    args = parser.parse_args()

    root = pathlib.Path(args.corpus)
    if not root.is_dir():
        print(f"no such corpus: {root}", file=sys.stderr)
        return 2
    files = sources(root)
    if not files:
        print(f"no Elixir sources under {root}", file=sys.stderr)
        return 2

    server = Server(args.binary)
    server.initialize(root)

    started = time.time()
    for path in files:
        server.open_file(path)
    server.references(2, files[0], 0, 0)
    server.await_reply(2)
    load_ms = (time.time() - started) * 1000
    print(f"{root.name}: {len(files)} files opened, first answer in {load_ms:.0f} ms")
    if args.phases:
        for note in server.drain_notes():
            print(f"  {note}")

    if not args.sites:
        print("no --sites given; load only")
        return 0
    probes = json.loads(pathlib.Path(args.sites).read_text())["probes"]
    latencies: list[float] = []
    for position, probe in enumerate(probes):
        target = root / probe["file"]
        if not target.is_file():
            continue
        for repeat in range(args.repeats):
            ident = 1000 + position * 10 + repeat
            started = time.time()
            server.references(ident, target, probe["line"], probe["char"])
            server.await_reply(ident)
            latencies.append((time.time() - started) * 1000)
    if latencies:
        print(
            f"references warm: n={len(latencies)}  median {percentile(latencies, 0.5):.2f} ms  "
            f"p95 {percentile(latencies, 0.95):.2f} ms  max {max(latencies):.2f} ms"
        )

    # The bar in `architecture.md` is every feature on every file, not the one
    # that was convenient to measure. `definition` and `hover` go through the
    # same position machinery and are worth knowing separately; `documentSymbol`
    # takes no position at all.
    def timed(label: str, method: str, positional: bool) -> None:
        samples: list[float] = []
        base = 7000
        for position, probe in enumerate(probes):
            for repeat in range(args.repeats):
                ident = base + position * 10 + repeat
                target = root / probe["file"]
                started = time.time()
                if positional:
                    server.position_request(ident, method, target,
                                            probe["line"], probe["char"])
                else:
                    server.send({
                        "jsonrpc": "2.0", "id": ident, "method": method,
                        "params": {"textDocument": {"uri": target.as_uri()}},
                    })
                server.await_reply(ident)
                samples.append((time.time() - started) * 1000)
        if samples:
            print(
                f"{label:16} n={len(samples)}  median {percentile(samples, 0.5):.2f} ms  "
                f"p95 {percentile(samples, 0.95):.2f} ms  max {max(samples):.2f} ms"
            )

    timed("definition", "textDocument/definition", True)
    timed("hover", "textDocument/hover", True)
    timed("documentSymbol", "textDocument/documentSymbol", False)


    # A one-character edit, then the query it triggers. This is the operation an
    # editor feels on every keystroke, and it is a different number from the one
    # above: the edit has to be folded into the derived view and the file
    # revalidated.
    editable = [p for p in files if p.stat().st_size > 0]
    if editable:
        target = editable[0]
        base = target.read_text(errors="replace")
        edits: list[float] = []
        for i in range(args.edits):
            server.edit(target, base + (" " if i % 2 else "\n"), 100 + i)
            probe = probes[0]
            ident = 5000 + i
            started = time.time()
            server.references(ident, root / probe["file"], probe["line"], probe["char"])
            server.await_reply(ident)
            edits.append((time.time() - started) * 1000)
        print(
            f"warm edit + query: n={len(edits)}  median {percentile(edits, 0.5):.2f} ms  "
            f"p95 {percentile(edits, 0.95):.2f} ms  max {max(edits):.2f} ms"
        )
    for note in server.shutdown():
        print(f"  {note}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())