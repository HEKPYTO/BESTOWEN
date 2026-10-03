#!/usr/bin/env python3
"""Capture the differential oracle: what `expert` and what `bestowen` answer
to `textDocument/references` at every position in `sites.json`.

`spec/testing.md` Part 4 asks for one script driving both servers with an
identical request sequence. This is that script. `expert` is the oracle;
`bestowen`'s answers are recorded alongside so the test can check that the
library call it makes is the same thing the server does.

Neither binary is a project dependency, so this is a measurement step, not a
test. Run it once on a machine with Elixir and `expert`, then run
`cargo test --test differential`. See tests/differential/README.md.

    python3 tests/differential/capture.py \
        --expert /path/to/expert \
        --bestowen target/debug/bestowen \
        --out tests/differential/expert-oracle.json
"""
import argparse
import json
import re
import subprocess
import os
import sys
import threading
import time
from pathlib import Path
from urllib.parse import urlparse

HERE = Path(__file__).resolve().parent
IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_.]*[?!]?")


class Server:
    """Just enough LSP: framed JSON over a subprocess's stdio."""

    def __init__(self, argv, log):
        self.proc = subprocess.Popen(argv, stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE,
                                     stderr=open(log, "wb"))
        self.responses = {}
        self.sent = 0
        self.lock = threading.Lock()
        self.reader = threading.Thread(target=self._pump, daemon=True)
        self.reader.start()

    def _pump(self):
        f = self.proc.stdout
        while True:
            length = None
            while True:
                line = f.readline()
                if not line:
                    return
                line = line.decode("utf-8", "replace").strip()
                if line == "":
                    break
                if line.lower().startswith("content-length:"):
                    length = int(line.split(":", 1)[1])
            if length is None:
                continue
            message = json.loads(f.read(length))
            with self.lock:
                if "id" in message and "method" in message:
                    # A server->client request. Answer it, or the server blocks.
                    self._raw({"jsonrpc": "2.0", "id": message["id"], "result": None})
                elif "id" in message:
                    self.responses[message["id"]] = message
                else:
                    note(message)

    def _raw(self, obj):
        body = json.dumps(obj).encode()
        self.proc.stdin.write(b"Content-Length: %d\r\n\r\n%s" % (len(body), body))
        self.proc.stdin.flush()

    # String ids, because `expert` numbers its own server->client requests from
    # 1 and would otherwise answer -- or be answered by -- our own responses.
    def request(self, method, params, timeout=300):
        self.sent += 1
        request_id = "c%d" % self.sent
        self._raw({"jsonrpc": "2.0", "id": request_id, "method": method,
                   "params": params})
        deadline = time.time() + timeout
        while time.time() < deadline:
            with self.lock:
                if request_id in self.responses:
                    return self.responses.pop(request_id)
            if self.proc.poll() is not None:
                raise SystemExit("server exited; see its stderr log")
            time.sleep(0.02)
        raise SystemExit("timed out waiting for %s" % method)

    def notify(self, method, params):
        self._raw({"jsonrpc": "2.0", "method": method, "params": params})

    def initialize(self, root, open_files):
        uri = "file://" + str(root)
        self.request("initialize", {
            "processId": None,
            "rootUri": uri,
            "workspaceFolders": [{"uri": uri, "name": root.name}],
            "capabilities": {},
        }, timeout=60)
        self.notify("initialized", {})
        for path in open_files:
            self.notify("textDocument/didOpen", {
                "textDocument": {
                    "uri": "file://" + str(path),
                    "languageId": "elixir",
                    "version": 1,
                    "text": path.read_text(),
                }
            })

    def references(self, root, site, timeout=300):
        """The result set at one position; `None` only for a null result."""
        response = self.request("textDocument/references", {
            "textDocument": {"uri": "file://" + str(root / site["file"])},
            "position": {"line": site["line"], "character": site["char"]},
            "context": {"includeDeclaration": False},
        }, timeout=timeout)
        result = response.get("result")
        if result is None:
            return None
        out = set()
        for location in result:
            path = Path(urlparse(location["uri"]).path)
            out.add((path.relative_to(root).as_posix(),
                     location["range"]["start"]["line"],
                     location["range"]["start"]["character"]))
        return sorted([list(hit) for hit in out])

    def kill(self):
        self.proc.kill()


# Set once expert announces it has started its project node. Before that line an
# empty references answer is not yet meaningful; after it, `[]` is a real answer
# meaning "no callers". Measured on example: attempt 0 returned None, every
# attempt from 1 returned `0 refs`, and the line appeared between them.
_started = threading.Event()


def engine_started() -> bool:
    return _started.is_set()


def note(message):
    """Progress goes to stderr; the engine build is minutes of nothing useful."""
    text = str(message.get("params", {}).get("message", ""))
    if "Started project node" in text:
        _started.set()
    if text.startswith(("Received request textDocument", "ebin paths", "[")):
        return
    print("%s %s" % (message["method"], text[:180]), file=sys.stderr, flush=True)


def check_position(root, site, must_call):
    """A stale `sites.json` would silently measure the wrong thing, so say so."""
    line = (root / site["file"]).read_text().split("\n")[site["line"]]
    token = IDENT.match(line, site["char"])
    if not token:
        raise SystemExit("%s:%d:%d is not an identifier -- %r"
                         % (site["file"], site["line"], site["char"], line))
    if must_call and not line[token.end():].startswith("("):
        raise SystemExit("%s:%d:%d is not a call -- %r"
                         % (site["file"], site["line"], site["char"], line))
    if not must_call and not line[:site["char"]].strip().startswith("def"):
        raise SystemExit("%s:%d:%d is not a definition -- %r"
                         % (site["file"], site["line"], site["char"], line))


# Set once a server has returned a non-empty answer in this session. Only then
# is an empty answer trustworthy: before an engine has built anything, every
# probe answers `[]`, and treating that as the final word records "this callee
# has no references" for every probe in the corpus -- an oracle that validates,
# scores, and is entirely fabricated.
_ready = {}


# `expert` builds its reference index by shelling out to `mix deps.converge`,
# which reaches the Hex registry over the network. With no route to hex.pm that
# call times out after 60 s and the build never starts: `.expert/indexes` stays
# at 0K indefinitely -- not slow, stalled. `HEX_OFFLINE=1` makes Hex converge
# from the project's local `deps/` instead. Measured: 0K after 24 minutes
# without it, 94,822K twenty seconds after with it.
os.environ.setdefault("HEX_OFFLINE", "1")

# Process liveness is not enough to trust an empty answer. Measured on a
# 274-file project: the same request answered `[]` at 0 s and correctly at
# 15 s, with the process running throughout. Gating on the project node
# starting recorded "no references" for every probe in the corpus -- an oracle
# that validates, scores, and is entirely fabricated.
SETTLE_SECONDS = 25

# When each server was first polled. Named apart from `_started`, which is the
# project-node Event.
_first_seen = {}


def wait_until_answered(server, root, site, tries, timeout):
    """Poll until the answer stops changing.

    `expert` answers `[]` both while its index is still building and when a
    callee genuinely has no callers. The two are indistinguishable from the
    value alone, so this waits for a *repeated* answer and refuses to settle on
    an empty one until the server has been up long enough to have built one.
    """
    key = id(server)
    _first_seen.setdefault(key, time.monotonic())
    previous = None
    stable = 0
    for attempt in range(tries):
        answer = server.references(root, site, timeout=timeout)
        sys.stderr.write("  attempt %d: %s\n" % (
            attempt, "no response" if answer is None else "%d reference(s)" % len(answer)))
        sys.stderr.flush()
        if answer is not None and len(answer) > 0:
            _ready[key] = True
        # An empty answer settles only once the engine has started its project
        # node. Before that, expert answers nothing at all rather than `[]`, so
        # `None` still means "keep waiting" and `[]` now genuinely means "no
        # references here". The previous non-empty-answer gate never opened on a
        # corpus where every probe was uncalled, which is most of example.
        warm = time.monotonic() - _first_seen[key] >= SETTLE_SECONDS
        if answer is not None and answer == previous and (
                len(answer) > 0 or _ready.get(key) or warm):
            stable += 1
            if stable >= 2:
                return True
        else:
            stable = 0
        previous = answer
        time.sleep(5)
    return False


def ask(server, root, sites, results, label, timeout):
    """The request sequence, sent once per server."""
    for site, result in zip(sites, results):
        answer = server.references(root, site, timeout=timeout)
        print("  %-9s %-26s %s" % (
            label, site["id"], "no answer" if answer is None else len(answer)),
            flush=True)
        result[label] = answer


def sources_of(root):
    """Every Elixir source under `root`, in a fixed order.

    The fixture keeps its sources in `lib/`; a corpus keeps them wherever the
    project does, `test/` included, because references live there too. Build
    output and dependency trees are skipped: they are not the project.
    """
    # `.muse` holds agent worktrees: byte-identical copies of the same source.
    # Counting them made this report 2,680 files where the project has 120, and
    # made Bestowen answer for trees `expert` never opens.
    skip = {".git", "_build", "deps", "node_modules", ".expert", ".elixir_ls", ".muse"}
    out = []
    for path in sorted(root.rglob("*")):
        if any(part in skip for part in path.relative_to(root).parts):
            continue
        if path.suffix in (".ex", ".exs") and path.is_file():
            out.append(path)
    return out


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--expert", required=True)
    parser.add_argument("--bestowen", help="path to the bestowen binary")
    parser.add_argument("--fixture", default=str(HERE / "fixture"))
    parser.add_argument("--sites", default=str(HERE / "sites.json"))
    parser.add_argument("--out", default=str(HERE / "expert-oracle.json"))
    parser.add_argument("--log", default="/tmp/expert-differential.log")
    parser.add_argument("--tries", type=int, default=40)
    # A corpus build runs minutes, and each request blocks until the server
    # answers. 300 s was enough for a seven-module fixture and not for 300.
    parser.add_argument("--timeout", type=int, default=1800)
    args = parser.parse_args()

    root = Path(args.fixture).resolve()
    sites = json.loads(Path(args.sites).read_text())
    sequence = [(kind, site) for kind, group in (("probe", sites["probes"]),
                                                 ("definition", sites.get("definitions", [])))
                for site in group]
    for kind, site in sequence:
        check_position(root, site, kind == "probe")
    sources = sources_of(root)
    print("%d source file(s) under %s" % (len(sources), root.name))
    results = [{"kind": kind, "id": site["id"]} for kind, site in sequence]
    degenerate = {"checked": False}

    def write():
        Path(args.out).write_text(json.dumps({
            "expert_version": subprocess.run([args.expert, "--version"],
                                             capture_output=True, text=True
                                             ).stdout.strip().split("\n")[-1],
            "corpus": root.name,
            "source_files": len(sources),
            "results": results,
        }, indent=2) + "\n")

    # Checkpoint after each server. A corpus run is an hour of expert's time;
    # losing every answer to a later timeout would waste the measurement, not
    # just the machine.
    expert = Server([args.expert, "--stdio"], args.log)
    try:
        expert.initialize(root, sources)
        if not wait_until_answered(expert, root, sequence[0][1], args.tries, args.timeout):
            raise SystemExit("expert never answered; the project build did not "
                             "finish. See " + args.log)
        ask(expert, root, [site for _, site in sequence], results, "expert", args.timeout)
    finally:
        expert.kill()
    write()

    if args.bestowen:
        ours = Server([args.bestowen, "--stdio"], "/tmp/bestowen-differential.log")
        try:
            ours.initialize(root, sources)
            ask(ours, root, [site for _, site in sequence], results, "bestowen", args.timeout)
        finally:
            ours.kill()

    write()
    # An oracle in which `expert` answered nothing is not a measurement. On
    # example it returns `[]` for every probe because it cannot index that
    # project, and writing it produces a log that scores 0.0% -- a number
    # describing the oracle's failure dressed as the engine's. Refuse to write it.
    answered = [r for r in results if r["kind"] == "probe" and r.get("expert") is not None]
    nonempty = [r for r in answered if r.get("expert")]
    if answered and not nonempty:
        sys.stderr.write(
            "UNMEASURABLE: expert returned no references for any of the %d probes "
            "on %s. It cannot index this project, so no parity number from it "
            "would mean anything. Refusing to write the oracle.\n"
            % (len(answered), root.name))
        # The checkpoint written after each server is still on disk, and it
        # holds expert's all-empty answers. Anything that reads it would score
        # 0.0% and look like a real measurement, so it goes too.
        try:
            Path(args.out).unlink()
        except OSError:
            pass
        return 1

    print("wrote " + args.out)




if __name__ == "__main__":
    main()