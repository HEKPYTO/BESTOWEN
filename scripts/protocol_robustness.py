#!/usr/bin/env python3
"""Prove the server survives a malformed stream, and the CLI survives bad input.

    scripts/protocol_robustness.py [--selftest]

The two binaries are the whole product surface an editor touches, and a crash in
either kills a session rather than a test. Nothing else in the gate sends
deliberately broken bytes at them, so a regression to a panic or a hang would
show up as a working product that occasionally takes the editor down with it.

Two halves:

  * the CLI, given a nonexistent directory, a file where a directory is
    expected, binary input, an empty file and a malformed position;
  * the LSP server, given framing it cannot recover from, a truncated header,
    a null byte, valid traffic followed by garbage, and `"params": null` --
    which JSON-RPC 2.0 explicitly allows.

The framing cases that make message boundaries unknowable are *expected* to
end the process: the spec says a server that cannot tell where the next message
begins should exit. What is asserted is that it exits rather than hangs or
panics, and that the well-framed cases leave it running.

Exits non-zero on any hang, any panic (a signal, or a Rust panic message on
stderr), and any CLI case that does not fail cleanly with a message.
"""
import json
import subprocess
import sys
import time

SERVER = "target/release/bestowen"
CLI = "target/release/bestowen-cli"

# A framed message, as the protocol requires.
def frame(obj):
    body = json.dumps(obj).encode()
    return b"Content-Length: %d\r\n\r\n" % len(body) + body


# Unrecoverable: the server cannot know where the next message starts, so
# exiting is the specified behaviour rather than a defect.
UNRECOVERABLE = {
    "garbage bytes": b"this is not lsp at all\r\n\r\n",
    "no content-length":
        b'{"jsonrpc":"2.0","id":1,"method":"initialize"}\r\n\r\n',
}

# Recoverable framing, or well-formed JSON the server should absorb.
RECOVERABLE = {
    "truncated header": b"Content-Length: 999\r\n\r\n{\"jsonrpc\"",
    "null byte": b"\x00\x00\x00\x00",
    "valid then garbage": frame({"jsonrpc": "2.0", "id": 1,
                                 "method": "initialize",
                                 "params": {"capabilities": {}}})
    + b"\xff\xfe garbage",
    "params null": frame({"jsonrpc": "2.0", "id": 1,
                          "method": "initialize", "params": None}),
    "params wrong type": frame({"jsonrpc": "2.0", "id": 1,
                                "method": "initialize", "params": "nope"}),
    "params omitted": frame({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
    "unknown method": frame({"jsonrpc": "2.0", "id": 1,
                             "method": "no/such/method", "params": {}}),
}


def cli_cases(failures):
    """Bad input must produce a message and a non-zero exit, never a panic."""
    corpus = "tests/differential/fixture"
    cases = [
        ("index", [CLI, "index", "/nope/nope"], 2),
        ("index a file", [CLI, "index", f"{corpus}/mix.exs"], 2),
        ("check", [CLI, "check", "/nope/nope"], 2),
        ("parse missing", [CLI, "parse", "/nope.ex"], 2),
        ("parse binary", [CLI, "parse", "/bin/ls"], 2),
        ("parse empty", [CLI, "parse", "/dev/null"], 0),
        ("references bad pos", [CLI, "references", corpus, "nonsense"], 2),
        ("references unknown file",
         [CLI, "references", corpus, "lib/zzz.ex:1:1"], 2),
        ("sites missing", [CLI, "sites", "/nope/nope"], 2),
    ]
    for label, cmd, want in cases:
        try:
            done = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
        except subprocess.TimeoutExpired:
            failures.append(f"cli {label}: HUNG")
            continue
        err = done.stderr.strip()
        if "panicked" in err:
            failures.append(f"cli {label}: panicked")
        elif done.returncode != want:
            failures.append(f"cli {label}: exit {done.returncode}, "
                            f"expected {want}")
        elif want != 0 and not err:
            failures.append(f"cli {label}: failed with no message, which is "
                            f"indistinguishable from a crash")


def server_cases(failures):
    for label, payload in list(UNRECOVERABLE.items()) + list(RECOVERABLE.items()):
        expect_alive = label in RECOVERABLE
        p = subprocess.Popen([SERVER, "--stdio"], stdin=subprocess.PIPE,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            p.stdin.write(payload)
            p.stdin.flush()
        except BrokenPipeError:
            pass  # the server already decided the framing was hopeless
        time.sleep(0.4)
        alive = p.poll() is None
        try:
            _out, err = p.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            p.kill()
            failures.append(f"server {label}: HUNG after answering")
            continue
        text = err.decode(errors="replace")
        if "panicked" in text:
            failures.append(f"server {label}: panicked")
        if expect_alive and not alive:
            failures.append(f"server {label}: exited on input it should have "
                            f"absorbed -- a spec-legal `params: null` must not "
                            f"end the session")
        if not expect_alive and alive:
            failures.append(f"server {label}: still running on framing it "
                            f"cannot recover from; the spec says exit")


def load_case(failures):
    """Every request answered, none dropped, none starved, under interleaving.

    An editor opens files and fires queries faster than a human reads results,
    and it sends them interleaved rather than one at a time. A server that
    answers the first request correctly and then loses the rest is not usable,
    and nothing else here sends overlapping traffic.
    """
    import pathlib
    import threading

    root = pathlib.Path("tests/differential/fixture").resolve()
    files = sorted(root.rglob("*.ex"))
    if not files:
        failures.append("load: no fixture files to drive")
        return
    p = subprocess.Popen([SERVER, "--stdio"], stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    replies: dict[int, dict] = {}
    lock = threading.Lock()

    def reader():
        while True:
            try:
                line = p.stdout.readline()
                if line in (b"\r\n", b"\n", b""):
                    return
                headers = {}
                while line not in (b"\r\n", b"\n", b""):
                    k, _, v = line.decode().partition(":")
                    headers[k.strip().lower()] = v.strip()
                    line = p.stdout.readline()
                n = int(headers.get("content-length", 0))
                msg = json.loads(p.stdout.read(n)) if n else {}
                if "id" in msg:
                    with lock:
                        replies[msg["id"]] = msg
            except Exception:
                return

    threading.Thread(target=reader, daemon=True).start()

    def send(obj):
        p.stdin.write(frame(obj))
        p.stdin.flush()

    send({"jsonrpc": "2.0", "id": 1, "method": "initialize",
          "params": {"rootUri": root.as_uri(), "capabilities": {}}})
    send({"jsonrpc": "2.0", "method": "initialized", "params": {}})
    for f in files:
        send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": f.as_uri(), "languageId": "elixir",
                             "version": 1, "text": f.read_text()}}})
    n_req = 400
    for i in range(n_req):
        send({"jsonrpc": "2.0", "id": 200 + i,
              "method": "textDocument/documentSymbol",
              "params": {"textDocument": {"uri": files[i % len(files)].as_uri()}}})

    deadline = time.time() + 30
    while time.time() < deadline:
        with lock:
            if len(replies) >= n_req + 1:
                break
        time.sleep(0.02)
    with lock:
        got = len(replies)
        missing = [200 + i for i in range(n_req) if (200 + i) not in replies]
        empty = [i for i in range(200, 200 + n_req)
                 if i in replies and not replies[i].get("result")]
    alive = p.poll() is None
    p.kill()
    if missing:
        failures.append(f"load: {len(missing)} of {n_req} interleaved requests "
                        f"were never answered, first is id {missing[0]}")
    if empty:
        failures.append(f"load: {len(empty)} interleaved requests came back "
                        f"empty although every fixture file declares symbols")
    if not alive:
        failures.append("load: the server did not survive the burst")


def main() -> int:
    if sys.argv[1:2] == ["--selftest"]:
        print("selftest: this script has no oracle of its own -- it asserts "
              "that the binaries do not crash, hang or panic, which is checked "
              "by running them, not by inspecting this file")
        return 0
    failures: list[str] = []
    cli_cases(failures)
    server_cases(failures)
    load_case(failures)
    for f in failures:
        print(f"  FAIL {f}", file=sys.stderr)
    total = len(UNRECOVERABLE) + len(RECOVERABLE) + 9 + 1
    print(f"  {total} malformed inputs across the CLI and the server, "
          f"{len(failures)} failures")
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())