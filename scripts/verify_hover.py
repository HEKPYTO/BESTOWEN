#!/usr/bin/env python3
"""Check that hover names the function the probe was asking about.

    scripts/verify_hover.py <corpus-root> <sites.json>

The fourth feature with a corpus-level check, and the last one that had none.
`verify_references.py` covers the precision of references, `verify_definition.py`
the target of goto-definition, and nothing at all checked what hover *says*.

Each answer is read out of the response and must name the function the probe
asked for, with the arity that was asked for. The name is derived from the
probe's own `target`, so a hover card describing the wrong function -- the shape
an alias or arity mistake takes -- is caught here and nowhere else.

An unresolved probe fails. Every probe in this file was emitted by
`examples/sites.rs` only because it resolved when the list was generated, so one
that stops answering is a regression or a stale list.
"""
import json
import pathlib
import re
import subprocess
import sys
import threading
import time

BIN = "target/release/bestowen"

# `Module.fun/2` and `fun/2`. The module is captured, not discarded: a probe
# asking `Example.call/2` that resolved to `Other.call/2` produces a card naming
# the wrong function and would pass a name-and-arity comparison -- which is the
# shape a grouped alias bound to a same-named module elsewhere, seen for real.
TARGET = re.compile(r"(?:([A-Z][\w.]*)\.)?([A-Za-z_]\w*[?!]?)/(\d+)")


def want(probe: dict) -> tuple[str | None, str, str] | None:
    """(module, name, arity) the probe is asking about."""
    m = TARGET.search(probe.get("target") or "")
    return (m.group(1), m.group(2), m.group(3)) if m else None


def qualifies(card: str) -> str | None:
    """The module the card's signature names, if it names one."""
    m = TARGET.search(card)
    return m.group(1) if m else None


def server(root: pathlib.Path, sites: dict):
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
    for i, probe in enumerate(sites["probes"]):
        target = root / probe["file"]
        if not target.is_file():
            continue
        send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": target.as_uri(), "languageId": "elixir",
                             "version": 1,
                             "text": target.read_text(errors="replace")}}})
        ident = 100 + i
        asked.append(ident)
        send({"jsonrpc": "2.0", "id": ident, "method": "textDocument/hover",
              "params": {"textDocument": {"uri": target.as_uri()},
                         "position": {"line": probe["line"],
                                      "character": probe["char"]}}})

    deadline = time.time() + 120
    while len(replies) < len(asked) + 1 and time.time() < deadline:
        time.sleep(0.01)
    time.sleep(0.3)
    proc.kill()
    return [replies.get(i) for i in asked]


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
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    given = [p for p in sys.argv[1].split(":") if p]
    if not given or not pathlib.Path(sys.argv[2]).is_file():
        print("no corpus and probe file; skipping the hover check")
        return 0
    root = pathlib.Path(given[0]).resolve()
    sites = json.loads(pathlib.Path(sys.argv[2]).read_text())
    if not sites.get("probes"):
        print("the probe file has no probes; skipping")
        return 0

    answers = server(root, sites)
    checked = unanswered = wrong = 0
    for probe, reply in zip(sites["probes"], answers):
        result = (reply or {}).get("result")
        text = ""
        if result:
            contents = result.get("contents") or {}
            text = contents.get("value") or ""
        if not text:
            unanswered += 1
            continue
        checked += 1
        asked = want(probe)
        if asked is None:
            continue
        module, name, arity = asked
        # The card's first line carries the signature, e.g. `Mod.fun/2 :: ...`.
        first = text.splitlines()[0] if text.splitlines() else ""
        got = TARGET.search(first)
        if not got:
            wrong += 1
            print(f"  {probe['file']}: hover card has no signature: {first[:60]!r}")
        elif got.group(2) != name or got.group(3) != arity:
            wrong += 1
            print(f"  {probe['file']}: asked for {name}/{arity}, hover says "
                  f"{got.group(2)}/{got.group(3)}")
        elif module and qualifies(first) != module:
            wrong += 1
            print(f"  {probe['file']}: asked for {module}.{name}/{arity}, hover "
                  f"card names {qualifies(first)}")

    print(f"probes: {len(sites['probes'])}   with a card: {checked}   "
          f"no card: {unanswered}   naming the wrong function: {wrong}")
    if not checked:
        print("nothing produced a card, so nothing was checked", file=sys.stderr)
        return 2
    if unanswered:
        print(f"{unanswered} probe(s) produced no card; every one of them "
              "resolved when the probe list was generated", file=sys.stderr)
        return 1
    return 1 if wrong else 0


if __name__ == "__main__":
    raise SystemExit(main())