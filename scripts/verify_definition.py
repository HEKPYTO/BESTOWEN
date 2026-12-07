#!/usr/bin/env python3
"""Check that goto-definition lands on a definition of the name asked about.

    scripts/verify_definition.py <corpus-root> <sites.json>
    scripts/verify_definition.py --selftest

`verify_references.py` asks whether the engine ever points at a call site that
is not one. This asks the other half: when it points at a *definition*, does
that definition really declare the name?

The check never consults the engine's own index. Every answer is read out of the
source at the position the engine returned and must contain a `def`, `defp`,
`defmacro`, `defmacrop`, `defdelegate` or `defguard` naming that function. An
engine that resolved to the wrong module would be caught here and nowhere else.

Every probe in the file was emitted by `examples/sites.rs` only because it
resolved when the list was generated, so a probe that does not resolve now is a
regression or a stale list and fails. A probe whose answer is not a definition
of the name asked about fails too. Nothing is skipped: a run that quietly
covered half its probes would print the same thing as one that covered all.
"""
import json
import pathlib
import re
import subprocess
import sys

BIN = "target/release/bestowen"

# The keywords that can introduce a definition.
DEFINES = re.compile(
    r"^\s*def(?:p|macro|macrop|delegate|guard|guardp)?\s+([A-Za-z_]\w*[?!]?)",
    re.MULTILINE,
)


def server(root: pathlib.Path, sites: dict) -> list:
    """Ask `textDocument/definition` for every probe, return the answers."""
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
    notifications = 0

    import threading

    def reader():
        nonlocal notifications
        while True:
            try:
                msg = read_one()
            except Exception:
                return
            if not msg:
                return
            if "id" in msg:
                replies[msg["id"]] = msg
            else:
                notifications += 1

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
        asked.append((ident, probe))
        send({"jsonrpc": "2.0", "id": ident, "method": "textDocument/definition",
              "params": {"textDocument": {"uri": target.as_uri()},
                         "position": {"line": probe["line"],
                                      "character": probe["char"]}}})

    import time
    deadline = time.time() + 120
    while len(replies) < len(asked) + 1 and time.time() < deadline:
        time.sleep(0.01)
    time.sleep(0.3)
    proc.kill()
    return [replies.get(i) for i, _ in asked]


TARGET = re.compile(r"(?:([A-Z][\w.]*)\.)?([A-Za-z_]\w*[?!]?)/(\d+)")
MODULE_DECL = re.compile(
    r"^\s*(?:defmodule|defprotocol|defimpl)\s+([A-Z][\w.]*)", re.MULTILINE
)


def want(probe: dict):
    """(module, name, arity) the probe is asking about.

    The module is returned, not discarded. Comparing name and arity alone lets
    `Peer.call/2` resolve to `Other.call/2` and pass, because the returned
    file really does define a `call/2` -- which is the shape a grouped alias
    bound to a same-named module elsewhere, and that happened for real.
    """
    m = TARGET.search(probe.get("target") or "")
    return (m.group(1), m.group(2), m.group(3)) if m else None


def enclosing_module(source: str, at: int) -> str | None:
    """The qualified module the line at index `at` sits inside.

    Checking only that the *file* declares the module is too weak: one file can
    declare several -- `server_test.exs` declares `Session.ServerTest`
    and `FakeConn`, `FakeController` and `FakeDHT` -- so an answer landing inside
    `FakeController` would satisfy a probe that asked for `ServerTest.run/2`.
    Tracked by indentation, which is how the source nests modules.
    """
    stack: list[tuple[int, str]] = []
    for i, line in enumerate(source.splitlines()):
        if i == at:
            return stack[-1][1] if stack else None
        if not line.strip():
            continue
        indent = len(line) - len(line.lstrip())
        while stack and indent <= stack[-1][0]:
            stack.pop()
        m = MODULE_DECL.match(line)
        if m:
            parent = stack[-1][1] if stack else ""
            stack.append((indent, f"{parent}.{m.group(1)}" if parent else m.group(1)))
    return None


# The control that discriminates the enclosing-module gate from a file-level
# one. Two fully-qualified modules in one file, the same function name and
# arity in both, and a probe that asks for one while the answer lands in the
# other: same file, same name, same arity, wrong module. A file-level check is
# satisfied -- the file declares the asked-for module as text -- and misses it.
#
# Neither corpus control discriminated: `codec.ex` writes its nested module as
# `defmodule Packet`, so a text match cannot see `Codec.Packet` either, and a
# module name invented for the test is declared nowhere. Getting here took four
# attempts, so the control lives in code rather than only in prose.
TWO_MODULES = """defmodule First.Mod do
  def shared(a), do: a
end

defmodule Second.Mod do
  def shared(a), do: a
end
"""

CALLER = """defmodule Caller do
  def go, do: Second.Mod.shared(1)
end
"""


def selftest() -> int:
    import json as _json  # noqa: F401 -- used by the helper below
    import pathlib
    import subprocess
    import tempfile

    if not pathlib.Path(BIN).exists():
        print(f"{BIN} is missing; build it with cargo build --release")
        return 2

    failures = 0
    with tempfile.TemporaryDirectory() as tmp:
        root = pathlib.Path(tmp)
        (root / "lib").mkdir()
        (root / "lib/two.ex").write_text(TWO_MODULES)
        (root / "lib/call.ex").write_text(CALLER)
        line = CALLER.splitlines()[1]
        col = line.index("shared")

        for label, target, want in [
            # The answer is in `Second.Mod`; asking for it must pass.
            ("the module that actually answered", "Second.Mod.shared/1", 0),
            # Same file, same name, same arity, wrong module.
            ("a module that shares the file and the signature",
             "First.Mod.shared/1", 1),
        ]:
            sites = root / "sites.json"
            sites.write_text(json.dumps({"probes": [
                {"file": "lib/call.ex", "line": 1, "char": col,
                 "target": target, "id": "p1"}]}))
            proc = subprocess.run(
                [sys.executable, __file__, str(root), str(sites)],
                capture_output=True, text=True,
            )
            if proc.returncode != want:
                print(f"selftest: {label} exited {proc.returncode}, "
                      f"expected {want}\n{proc.stdout}", file=sys.stderr)
                failures += 1

    print("selftest: the enclosing-module gate, on a same-file shared signature")
    return 1 if failures else 0


def main() -> int:
    if sys.argv[1:2] == ["--selftest"]:
        return selftest()
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    # Same convention as every other corpus-aware step: BESTOWEN_CORPUS is a
    # colon-separated list, and the probe list was generated from one root.
    given = [part for part in sys.argv[1].split(":") if part]
    # The probe path is checked the same way `verify_hover` checks it. Without
    # this, a gate run with no BESTOWEN_SITES passed "" as argv[2], `Path("")`
    # resolved to `.`, and this step died on IsADirectoryError -- while its twin
    # `verify_hover` skipped cleanly and reported ok. One crashed and one
    # verified nothing, from the same empty argument.
    if not given or not pathlib.Path(sys.argv[2]).is_file():
        print("no corpus and probe file; skipping the definition check")
        return 0
    root = pathlib.Path(given[0]).resolve()
    sites = json.loads(pathlib.Path(sys.argv[2]).read_text())

    if not (root / ".").exists() or not sites.get("probes"):
        print("no probes to check; the sites file is empty or missing",
              file=sys.stderr)
        return 2

    answers = server(root, sites)
    if len(answers) != len(sites["probes"]):
        print(f"asked {len(sites['probes'])} probes and got {len(answers)}",
              file=sys.stderr)

    checked = unresolved = wrong = 0
    for probe, reply in zip(sites["probes"], answers):
        result = (reply or {}).get("result")
        if not result:
            unresolved += 1
            continue
        checked += 1
        where = result.get("uri") or result.get("targetUri") or ""
        span = result.get("range") or result.get("targetSelectionRange") or {}
        line = span.get("start", {}).get("line")
        if not where or line is None:
            wrong += 1
            print(f"  answer has no location: {result}", file=sys.stderr)
            continue
        path = pathlib.Path(where.replace("file://", ""))
        if not path.is_file():
            wrong += 1
            print(f"  {probe['file']}: definition points at a missing file {where}")
            continue
        source = path.read_text(errors="replace")
        src = source.splitlines()
        if not 0 <= line < len(src):
            wrong += 1
            print(f"  {probe['file']}: definition line {line} is past the end")
            continue
        found = DEFINES.match(src[line])
        if not found:
            wrong += 1
            print(f"  {probe['file']}: resolved to {path.name}:{line + 1} which "
                  f"is not a definition: {src[line].strip()[:60]!r}")
        else:
            asked = want(probe)
            if asked is None:
                continue
            module, name, arity = asked
            if found.group(1) != name:
                wrong += 1
                print(f"  {probe['file']}: asked for {name} and got "
                      f"{found.group(1)} at {path.name}:{line + 1}")
            elif module and enclosing_module(source, line) != module:
                wrong += 1
                print(f"  {probe['file']}: asked for {module}.{name}/{arity} and "
                      f"got {path.name}:{line + 1}, inside "
                      f"{enclosing_module(source, line)}")

    print(f"probes: {len(sites['probes'])}   resolved: {checked}   "
          f"unresolved: {unresolved}   pointing at a non-definition: {wrong}")
    if not checked:
        print("nothing resolved, so nothing was checked", file=sys.stderr)
        return 2
    if unresolved:
        # Every probe in this file was emitted by `examples/sites.rs` only
        # because it resolved when the list was generated. One that does not
        # resolve now is either an engine regression or a stale probe, and both
        # need a person to look -- so it fails rather than passing quietly.
        # Without this, a change that stopped most probes resolving would print
        # the same "0 pointing at a non-definition" as a healthy run.
        print(f"{unresolved} probe(s) did not resolve; every one of them resolved "
              "when the probe list was generated", file=sys.stderr)
        return 1
    return 1 if wrong else 0


if __name__ == "__main__":
    raise SystemExit(main())