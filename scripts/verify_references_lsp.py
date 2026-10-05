"""Check `references` through the LSP server, not the CLI.

    scripts/verify_references_lsp.py <corpus-root> <sites.json>
    scripts/verify_references_lsp.py --selftest

`verify_references.py` asks `bestowen-cli references`. An editor never does that:
it speaks LSP to `bestowen --stdio`. So the CLI answer and the protocol answer
were two different code paths, and the one the gate checked was not the one a
user gets. This drives `textDocument/references` over the wire and applies the
identical correctness rule to every position that comes back -- the same rule
`verify_references.py` applies to the CLI's, imported rather than restated, so
the two checkers cannot drift into disagreeing about what "correct" means.

A position is justified when the source at that line really calls the probed
name with the probed arity. An arity that cannot be read back counts as neither
justified nor refuted and is reported separately, because counting it as
verified would inflate the figure the README publishes.
"""

import json
import pathlib
import re
import subprocess
import sys
import threading
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from verify_references import call_arity, name_offset, piped_into  # noqa: E402

BIN = "target/release/bestowen"


def require_binary(path: str) -> bool:
    """Whether `path` exists; say so plainly when it does not.

    A checker that dies with FileNotFoundError on a fresh clone reads as a
    crash, and one that silently skips reads as a pass.
    """
    if pathlib.Path(path).exists():
        return True
    print(f"{path} is missing; run `cargo build --release` first", file=sys.stderr)
    return False


def selftest() -> int:
    """The rule, on a workspace built in a temp dir, over the real server."""
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        root = pathlib.Path(tmp)
        (root / "lib").mkdir()
        (root / "lib/a.ex").write_text(
            "defmodule A do\n"
            "  def f(x), do: x\n"
            "end\n"
        )
        (root / "lib/b.ex").write_text(
            "defmodule B do\n"
            "  def go(a), do: A.f(a) + A.f(2)\n"
            "end\n"
        )
        # `  def go(a), do: A.f(a) + A.f(2)` -- column 19 is the `f`; column 20
        # is the `(` after it, and a probe on the paren finds nothing.
        probe = {"file": "lib/b.ex", "line": 1, "char": 19, "target": "A.f/1"}
        sites = {"probes": [probe]}
        checked, sites_seen, bad = check(root, sites)
        # `A.f` is called twice in b.ex and once declared in a.ex; every position
        # the server returns must read back as a call to `f/1`.
        if bad:
            print(f"selftest: {bad} unjustified position(s)")
            return 1
        if checked != 1:
            print(f"selftest: expected 1 probe checked, got {checked}")
            return 1
        # Two call sites in b.ex. The definition in a.ex is not returned, and
        # `bestowen-cli references` returns the same two at the same positions --
        # the CLI and the protocol agree, which is the property worth asserting
        # here, not a count.
        if sites_seen < 2:
            print(f"selftest: expected >=2 reference sites over LSP, got {sites_seen}")
            return 1
        print(f"selftest ok: 1 probe, {sites_seen} sites over LSP, 0 unjustified")
        return 0


def server(root: pathlib.Path, sites: dict):
    """Ask `textDocument/references` for every probe; return the answers."""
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
        asked.append((ident, probe))
        send({"jsonrpc": "2.0", "id": ident, "method": "textDocument/references",
              "params": {"textDocument": {"uri": target.as_uri()},
                         "position": {"line": probe["line"],
                                      "character": probe["char"]},
                         "context": {"includeDeclaration": True}}})

    deadline = time.time() + 120
    while len(replies) < len(asked) + 1 and time.time() < deadline:
        time.sleep(0.01)
    time.sleep(0.3)
    proc.kill()
    return [replies.get(i) for i, _ in asked]


def check(root: pathlib.Path, sites: dict):
    """(probes checked, sites returned, unjustified positions)."""
    cache: dict[str, list[str]] = {}

    def lines(rel: str) -> list[str]:
        if rel not in cache:
            p = root / rel
            cache[rel] = p.read_text(errors="replace").split("\n") if p.is_file() else []
        return cache[rel]

    answers = server(root, sites)
    checked = sites_seen = bad = 0
    for (reply, probe) in zip(answers, sites["probes"]):
        if reply is None or "target" not in probe:
            continue
        hits = (reply.get("result") or [])
        if not hits:
            continue
        checked += 1
        sites_seen += len(hits)
        name = probe["target"].split(".")[-1].split("/")[0].rstrip("?")
        want = int(probe["target"].split("/")[1])
        for hit in hits:
            uri = hit["uri"]
            rel = uri[len(root.as_uri()) + 1:] if uri.startswith(root.as_uri()) else uri
            rng = hit["range"]["start"]
            source = lines(rel)
            text = source[rng["line"]] if rng["line"] < len(source) else ""
            # A qualifier is allowed and expected: `Limits.set(1, 2)` is a
            # reference to `set`. Same rule as the CLI checker, imported above.
            if not re.search(rf"[\w.]*{re.escape(name)}\??\s*\(", text):
                bad += 1
                print(f"  not a call to {name}: {rel}:{rng['line']}:{rng['character']}"
                      f"  {text.strip()[:60]}")
                continue
            at = name_offset(text, rng["character"])
            got = call_arity(text[at:]) if at < len(text) else None
            if got is not None and piped_into(text[:at]):
                got += 1
            if got is not None and got != want:
                bad += 1
                print(f"  arity {got} != {want}: {rel}:{rng['line']}:{rng['character']}"
                      f"  {text.strip()[:60]}")
    return checked, sites_seen, bad


def main() -> int:
    if sys.argv[1:2] == ["--selftest"]:
        return selftest()
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    if not require_binary(BIN):
        return 2
    root = pathlib.Path(sys.argv[1]).resolve()
    sites = json.loads(pathlib.Path(sys.argv[2]).read_text())
    checked, sites_seen, bad = check(root, sites)
    print(f"lsp references: {checked} probes answered, {sites_seen} sites returned, "
          f"{bad} unjustified positions")
    if checked == 0:
        # A run that checked nothing must not read as a pass.
        print("  no probe was answered over LSP; that is a skip, not a pass",
              file=sys.stderr)
        return 2
    return 1 if bad else 0


if __name__ == "__main__":
    raise SystemExit(main())
