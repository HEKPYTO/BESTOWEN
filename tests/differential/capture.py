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


def note(message):
    """Progress goes to stderr; the engine build is minutes of nothing useful."""
    text = str(message.get("params", {}).get("message", ""))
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


def wait_until_answered(server, root, site, tries):
    """`expert` answers `null` until its engine has finished building the
    project and analysing the file, so poll until a non-empty answer repeats."""
    previous = None
    stable = 0
    for attempt in range(tries):
        answer = server.references(root, site)
        sys.stderr.write("  attempt %d: %s\n" % (
            attempt, json.dumps(answer) if answer else "no answer (still building)"))
        sys.stderr.flush()
        if answer and answer == previous:
            stable += 1
            if stable >= 2:
                return True
        else:
            stable = 0
        previous = answer
        time.sleep(5)
    return False


def ask(server, root, sites, results, label):
    """The request sequence, sent once per server."""
    for site, result in zip(sites, results):
        answer = server.references(root, site)
        print("  %-9s %-26s %s" % (
            label, site["id"], "no answer" if answer is None else len(answer)),
            flush=True)
        result[label] = answer


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--expert", required=True)
    parser.add_argument("--bestowen", help="path to the bestowen binary")
    parser.add_argument("--fixture", default=str(HERE / "fixture"))
    parser.add_argument("--sites", default=str(HERE / "sites.json"))
    parser.add_argument("--out", default=str(HERE / "expert-oracle.json"))
    parser.add_argument("--log", default="/tmp/expert-differential.log")
    parser.add_argument("--tries", type=int, default=40)
    args = parser.parse_args()

    root = Path(args.fixture).resolve()
    sites = json.loads(Path(args.sites).read_text())
    sequence = [(kind, site) for kind, group in (("probe", sites["probes"]),
                                                 ("definition", sites["definitions"]))
                for site in group]
    for kind, site in sequence:
        check_position(root, site, kind == "probe")
    sources = sorted((root / "lib").rglob("*.ex"))
    results = [{"kind": kind, "id": site["id"]} for kind, site in sequence]

    expert = Server([args.expert, "--stdio"], args.log)
    try:
        expert.initialize(root, sources)
        if not wait_until_answered(expert, root, sequence[0][1], args.tries):
            raise SystemExit("expert never answered; the project build did not "
                             "finish. See " + args.log)
        ask(expert, root, [site for _, site in sequence], results, "expert")
    finally:
        expert.kill()

    if args.bestowen:
        ours = Server([args.bestowen, "--stdio"], "/tmp/bestowen-differential.log")
        try:
            ours.initialize(root, sources)
            ask(ours, root, [site for _, site in sequence], results, "bestowen")
        finally:
            ours.kill()

    Path(args.out).write_text(json.dumps({
        "expert_binary": args.expert,
        "expert_version": subprocess.run([args.expert, "--version"],
                                         capture_output=True, text=True
                                         ).stdout.strip().split("\n")[-1],
        "fixture": root.name,
        "results": results,
    }, indent=2) + "\n")
    print("wrote " + args.out)


if __name__ == "__main__":
    main()