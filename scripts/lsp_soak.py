#!/usr/bin/env python3
"""Soak one LSP server over a real corpus: many edits, queries, a rename, a restart.

    scripts/lsp_soak.py CORPUS [--cycles N] [--queries Q] [--binary PATH]

One server is started and every project source is opened. Each cycle sends a
real didChange edit (a trailing comment toggled on the probe file), then Q
query rounds of references, definition, hover and documentSymbol at a probe
whose caller and definition both exist in the source text, so an empty answer
is a failure and not an absence of targets. The probe declaration is then
renamed across the corpus by didChange (never by writing files), renamed
back, and the server is restarted and asked again. Server RSS is sampled
before and after the cycles; growth past the printed bound fails the run.
Exits 1 on crash, timeout, empty answer or RSS growth; 2 when the corpus or
binary cannot be tested at all. --selftest drives a fake server at the
process boundary over a tiny fixture; the corpus path always uses the real
binary named by --binary.
"""
import argparse
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from measure_lsp import Server, percentile, sources

MARKER = "# bestowen-soak cycle\n"
DEF_RE = re.compile(r"^\s*def\s+([a-z_][a-z0-9_]*[?!]?)\b")
CALL_RE = re.compile(r"([a-z_][a-z0-9_]*[?!]?)\s*\(")
FEATURES = ("references", "definition", "hover", "documentSymbol")


class SoakError(Exception):
    pass


class EmptyAnswer(SoakError):
    pass


class SoakServer(Server):
    """measure_lsp.Server plus a deadline, so a hang or a dead server is a
    failure here rather than an infinite wait."""

    def __init__(self, binary, timeout):
        self.timeout = timeout
        super().__init__(binary)

    def await_reply(self, ident):
        deadline = time.time() + self.timeout
        while ident not in self.replies:
            code = self.proc.poll()
            if code is not None:
                raise SoakError(f"server exited rc={code} awaiting id={ident}")
            if time.time() > deadline:
                raise SoakError(f"timeout after {self.timeout:.0f}s awaiting id={ident}")
            time.sleep(0.001)
        return self.replies.pop(ident)

    def send(self, payload):
        """Bounded non-blocking send with the same deadline as await_reply.

        measure_lsp.Server.send flushes a buffered writer, which blocks
        forever when the pipe fills because the server stopped reading
        stdin. Writing the frame with os.write on a non-blocking fd turns
        that hang into a timeout. open_file and edit below call send, so
        didOpen and didChange take the bounded path too.
        """
        body = json.dumps(payload).encode()
        frame = b"Content-Length: %d\r\n\r\n" % len(body) + body
        fd = self.proc.stdin.fileno()
        os.set_blocking(fd, False)
        view = memoryview(frame)
        deadline = time.time() + self.timeout
        while view:
            code = self.proc.poll()
            if code is not None:
                raise SoakError(
                    f"server exited rc={code} sending {payload.get('method')}")
            try:
                view = view[os.write(fd, view):]
            except BlockingIOError:
                if time.time() > deadline:
                    raise SoakError(
                        f"timeout after {self.timeout:.0f}s sending "
                        f"{payload.get('method')} (server stopped reading stdin)")
                time.sleep(0.001)

    def open_file(self, path):
        super().open_file(path)

    def edit(self, path, text, version):
        super().edit(path, text, version)


class Client:
    """A SoakServer with timed requests, versions and an in-memory text mirror.
    The corpus on disk is never written; every edit goes through didChange."""

    def __init__(self, binary, timeout, root, files):
        self.server = SoakServer(binary, timeout)
        self.ident = 100
        self.versions = {}
        self.texts = {p: p.read_text(errors="replace") for p in files}
        try:
            self.server.initialize(root)
            for path in files:
                self.server.open_file(path)
                self.versions[path] = 1
        except BaseException:
            self.server.proc.kill()
            raise

    def close(self):
        try:
            self.server.shutdown()
        except Exception:
            pass
        if self.server.proc.poll() is None:
            self.server.proc.kill()

    def request(self, method, params):
        self.ident += 1
        started = time.perf_counter()
        try:
            self.server.send({"jsonrpc": "2.0", "id": self.ident,
                              "method": method, "params": params})
        except (BrokenPipeError, OSError) as exc:
            raise SoakError(f"send failed for {method}: {exc}") from exc
        message = self.server.await_reply(self.ident)
        ms = (time.perf_counter() - started) * 1000
        if "error" in message:
            raise SoakError(f"{method} returned an error: {message['error']}")
        return message.get("result"), ms

    def position(self, method, path, line, char, extra=None):
        params = {"textDocument": {"uri": path.as_uri()},
                  "position": {"line": line, "character": char}}
        params.update(extra or {})
        return self.request(method, params)

    def edit(self, path, text):
        self.versions[path] = self.versions.get(path, 1) + 1
        self.texts[path] = text
        self.server.edit(path, text, self.versions[path])

    def alive(self):
        code = self.server.proc.poll()
        if code is not None:
            raise SoakError(f"server exited rc={code}")


def rss_mib(pid):
    """Resident set in MiB from ps, or None when ps cannot report it."""
    try:
        out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)],
                             capture_output=True, text=True, timeout=10)
        return int(out.stdout.split()[0]) / 1024
    except (OSError, ValueError, IndexError, subprocess.SubprocessError):
        return None


def find_candidates(texts):
    """Probe candidates: a public def plus a caller in a different file.

    Caller tokens are word-paren matches with the definition site itself
    excluded. Only name-paren call sites count, so bare calls with no paren
    are invisible here; that is the conservative direction, since a candidate
    must also answer non-empty on the real server during warmup.
    """
    defs = {}
    callers = {}
    for path, text in texts.items():
        for lineno, line in enumerate(text.splitlines()):
            found = DEF_RE.match(line)
            if found and found.group(1) != "unquote":
                defs.setdefault(found.group(1), []).append(
                    (path, lineno, found.start(1)))
            for match in CALL_RE.finditer(line):
                if line[:match.start(1)].rstrip().endswith(("def", "defp")):
                    continue
                callers.setdefault(match.group(1), []).append(
                    (path, lineno, match.start(1)))
    candidates = []
    for name, sites in callers.items():
        for def_path, def_line, def_char in defs.get(name, []):
            cross = [s for s in sites if s[0] != def_path]
            if cross:
                candidates.append({
                    "name": name, "def_path": def_path, "def_line": def_line,
                    "def_char": def_char, "caller": cross[0],
                    "caller_files": sorted({s[0] for s in sites}),
                    "n_callers": len(sites)})
                break
    candidates.sort(key=lambda c: (-c["n_callers"], c["name"]))
    return candidates


def hover_text(result):
    if not result:
        return ""
    if isinstance(result, list):
        return "".join(hover_text(item) for item in result)
    contents = result.get("contents") if isinstance(result, dict) else None
    if isinstance(contents, dict):
        return str(contents.get("value") or "")
    if isinstance(contents, str):
        return contents
    if isinstance(result, dict):
        return str(result.get("value") or "")
    return ""


def symbol_names(symbols):
    for symbol in symbols or []:
        if isinstance(symbol, dict):
            yield symbol.get("name")
            yield from symbol_names(symbol.get("children"))


def check_all(client, probe, latencies=None):
    """Ask all four features at the probe; EmptyAnswer names the culprit."""
    caller_path, caller_line, caller_char = probe["caller"]

    def record(feature, ms):
        if latencies is not None:
            latencies[feature].append(ms)

    result, ms = client.position(
        "textDocument/references", caller_path, caller_line, caller_char,
        {"context": {"includeDeclaration": False}})
    record("references", ms)
    if not result:
        raise EmptyAnswer("references answered empty at a known caller")
    result, ms = client.position(
        "textDocument/definition", caller_path, caller_line, caller_char)
    record("definition", ms)
    if not result:
        raise EmptyAnswer("definition answered empty at a known caller")
    result, ms = client.position(
        "textDocument/hover", caller_path, caller_line, caller_char)
    record("hover", ms)
    if not hover_text(result):
        raise EmptyAnswer("hover answered empty at a known caller")
    result, ms = client.request("textDocument/documentSymbol", {
        "textDocument": {"uri": probe["def_path"].as_uri()}})
    record("documentSymbol", ms)
    if probe["name"] not in set(symbol_names(result)):
        raise EmptyAnswer(
            f"documentSymbol does not list {probe['name']} in its def file")


def rename_phase(client, probe, texts):
    """Rename the probe declaration by didChange only, verify, rename back.

    Only definition-head and name-paren call sites are rewritten, which is
    the rename a client can defend from source text alone. Line numbers do
    not move, so the probe position stays valid under the new name.
    """
    old = probe["name"]
    new = old + "_soak"
    while any(re.search(rf"\b{re.escape(new)}\b", t) for t in texts.values()):
        new += "_soak"
    touched = [probe["def_path"]] + [
        p for p in probe["caller_files"] if p != probe["def_path"]]
    originals = {}
    call_re = re.compile(rf"\b{re.escape(old)}(?=\s*\()")
    def_re = re.compile(rf"(\bdef\s+){re.escape(old)}\b")
    for path in touched:
        originals[path] = client.texts[path]
        renamed = def_re.sub(lambda m: m.group(1) + new, client.texts[path])
        renamed = call_re.sub(new, renamed)
        client.edit(path, renamed)
    renamed_probe = dict(probe)
    renamed_probe["name"] = new
    try:
        check_all(client, renamed_probe)
    finally:
        for path in touched:
            client.edit(path, originals[path])
    return new, len(touched)


def run(root, binary, cycles, queries, timeout, max_growth_mib):
    files = sources(root)
    if not files:
        print(f"lsp_soak: no Elixir sources under {root}", file=sys.stderr)
        return 2
    disk_texts = {p: p.read_text(errors="replace") for p in files}
    candidates = find_candidates(disk_texts)
    if not candidates:
        print(f"lsp_soak: no def with a cross-file caller under {root}",
              file=sys.stderr)
        return 2
    print(f"lsp_soak: {root} files={len(files)} binary={binary} "
          f"cycles={cycles} queries={queries} timeout={timeout:.0f}s")
    print(f"rss bound: growth at most {max_growth_mib:.0f} MiB")
    clients = []
    try:
        client = Client(binary, timeout, root, files)
        clients.append(client)
        probe = None
        last_empty = None
        for candidate in candidates[:25]:
            try:
                check_all(client, candidate)
            except EmptyAnswer as exc:
                last_empty = exc
                continue
            probe = candidate
            break
        if probe is None:
            print(f"lsp_soak: no candidate answered all four features; "
                  f"last empty: {last_empty}", file=sys.stderr)
            return 2
        caller_path, caller_line, _ = probe["caller"]
        print(f"probe: {probe['name']} def "
              f"{probe['def_path'].relative_to(root)}:{probe['def_line'] + 1} "
              f"caller {caller_path.relative_to(root)}:{caller_line + 1} "
              f"callers={probe['n_callers']}")
        rss_before = rss_mib(client.server.proc.pid)
        latencies = {feature: [] for feature in FEATURES}
        def_path = probe["def_path"]
        for cycle in range(cycles):
            current = client.texts[def_path]
            toggled = current[:-len(MARKER)] if current.endswith(MARKER) \
                else current + MARKER
            client.edit(def_path, toggled)
            for _round in range(queries):
                check_all(client, probe, latencies)
            client.alive()
        rss_after = rss_mib(client.server.proc.pid)
        new_name, n_touched = rename_phase(client, probe, disk_texts)
        print(f"rename: {probe['name']} -> {new_name} across "
              f"{n_touched} files by didChange, then renamed back: ok")
        check_all(client, probe)
        client.close()
        restarted = Client(binary, timeout, root, files)
        clients.append(restarted)
        check_all(restarted, probe)
        print("restart: server restarted, reopened all files, "
              "all four features answered: ok")
        restarted.close()
    except SoakError as exc:
        print(f"soak: FAIL {exc}", file=sys.stderr)
        return 1
    finally:
        for client in clients:
            if client.server.proc.poll() is None:
                client.server.proc.kill()
    failed = False
    if rss_before is None or rss_after is None:
        print("rss: unmeasured (ps gave no value)")
    else:
        growth = rss_after - rss_before
        print(f"rss: before {rss_before:.1f} MiB after {rss_after:.1f} MiB "
              f"growth {growth:.1f} MiB (bound {max_growth_mib:.0f} MiB)")
        if growth > max_growth_mib:
            print(f"soak: FAIL rss growth {growth:.1f} MiB exceeds bound "
                  f"{max_growth_mib:.0f} MiB", file=sys.stderr)
            failed = True
    for feature in FEATURES:
        samples = latencies[feature]
        if samples:
            print(f"{feature}: n={len(samples)} "
                  f"p50 {percentile(samples, 0.5):.2f} ms "
                  f"p95 {percentile(samples, 0.95):.2f} ms "
                  f"max {max(samples):.2f} ms")
    print("soak: FAIL" if failed else "soak: PASS")
    return 1 if failed else 0


FAKE_SERVER = r"""#!/usr/bin/env python3
import json, os, re, sys, time
mode = os.environ.get("SOAK_FAKE_MODE", "ok")
stream_in = sys.stdin.buffer
stream_out = sys.stdout.buffer
refs = 0
symbol_by_uri = {}

def send(obj):
    body = json.dumps(obj).encode()
    stream_out.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    stream_out.flush()

while True:
    length = None
    while True:
        line = stream_in.readline()
        if not line:
            sys.exit(0)
        if line.strip() == b"":
            break
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":")[1])
    if length is None:
        continue
    message = json.loads(stream_in.read(length))
    method = message.get("method")
    if method == "exit":
        break
    if "id" not in message:
        if method in ("textDocument/didOpen", "textDocument/didChange"):
            note_params = message.get("params") or {}
            note_doc = note_params.get("textDocument") or {}
            changes = note_params.get("contentChanges") or []
            note_text = note_doc.get("text") or (changes[0].get("text") if changes else "")
            found = re.search(r"def\s+([a-z_][a-z0-9_]*)", note_text or "")
            if found:
                symbol_by_uri[note_doc.get("uri", "")] = found.group(1)
        continue
    params = message.get("params") or {}
    text_doc = params.get("textDocument") or {}
    position = params.get("position") or {"line": 0, "character": 0}
    location = {"uri": text_doc.get("uri", ""), "range": {"start": position, "end": position}}
    if method == "initialize":
        result = {"capabilities": {}}
    elif method == "shutdown":
        result = None
    elif method == "textDocument/references":
        refs += 1
        if mode == "die":
            os._exit(3)
        result = [] if (mode == "empty" and refs > 1) else [location]
    elif method == "textDocument/definition":
        result = location
    elif method == "textDocument/hover":
        result = {"contents": {"kind": "markdown", "value": "go/1"}}
    elif method == "textDocument/documentSymbol":
        result = [{"name": symbol_by_uri.get(text_doc.get("uri", ""), "go"), "kind": 12,
                   "range": {"start": {"line": 0, "character": 0}, "end": {"line": 2, "character": 3}},
                   "selectionRange": {"start": {"line": 1, "character": 6}, "end": {"line": 1, "character": 8}},
                   "children": []}]
    else:
        result = None
    send({"jsonrpc": "2.0", "id": message["id"], "result": result})
    if mode == "hang" and method == "initialize":
        time.sleep(3600)
"""


def _selftest():
    """Pass a well-behaved fake; prove empty answers and a dying server fail.

    The fake sits only at the process boundary: the soak logic, probe
    picking, rename and restart all run for real against its framed JSON.
    """
    import subprocess as sp
    import tempfile

    failures = []
    with tempfile.TemporaryDirectory() as tmp:
        base = pathlib.Path(tmp)
        fake = base / "fake_lsp.py"
        fake.write_text(FAKE_SERVER)
        fake.chmod(0o755)
        fixture = base / "proj"
        (fixture / "lib").mkdir(parents=True)
        (fixture / "lib" / "a.ex").write_text(
            "defmodule A do\n  def go(x), do: x\nend\n")
        (fixture / "lib" / "b.ex").write_text(
            "defmodule B do\n  def go2, do: A.go(1)\nend\n")
        (fixture / "lib" / "big.ex").write_text(
            "# soak padding pad pad pad pad pad\n" * 6000)

        def run_fake(mode, timeout="10"):
            env = dict(os.environ)
            env["SOAK_FAKE_MODE"] = mode
            return sp.run([sys.executable, str(pathlib.Path(__file__).resolve()),
                           str(fixture), "--binary", str(fake),
                           "--cycles", "2", "--queries", "1", "--timeout", timeout],
                          capture_output=True, text=True, env=env, timeout=120)

        out = run_fake("ok")
        if out.returncode != 0:
            failures.append(f"well-behaved fake exited {out.returncode}: "
                            f"{(out.stderr or out.stdout).strip()[:160]}")
        if "soak: PASS" not in out.stdout or "rss bound" not in out.stdout:
            failures.append("well-behaved fake did not report PASS and the bound")
        out = run_fake("empty")
        if out.returncode != 1:
            failures.append(f"empty-references fake exited {out.returncode}, expected 1")
        out = run_fake("die")
        if out.returncode == 0:
            failures.append("dying fake exited 0, expected a failure")
        started = time.time()
        out = run_fake("hang", timeout="5")
        elapsed = time.time() - started
        if out.returncode != 1:
            failures.append(f"hanging fake exited {out.returncode}, expected 1")
        if elapsed > 20:
            failures.append(f"hanging fake took {elapsed:.0f}s, "
                            f"expected exit within the 5s deadline")
        if "timeout" not in out.stderr or "sending" not in out.stderr:
            failures.append("hanging fake did not fail on the bounded send: "
                            + out.stderr.strip()[:160])

    for failure in failures:
        print(f"selftest: {failure}", file=sys.stderr)
    print(f"selftest: passes a good fake, refuses empty, dying and hanging "
          f"ones, {len(failures)} failed")
    return 1 if failures else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("corpus", nargs="?", help="a project root to open over LSP")
    parser.add_argument("--cycles", type=int, default=20,
                        help="didChange edit cycles (default 20)")
    parser.add_argument("--queries", type=int, default=2,
                        help="query rounds per cycle; each round asks references, "
                             "definition, hover and documentSymbol (default 2)")
    parser.add_argument("--binary", default="target/release/bestowen")
    parser.add_argument("--timeout", type=float, default=30.0,
                        help="per-request timeout in seconds (default 30)")
    parser.add_argument("--max-rss-growth-mib", type=float, default=64.0,
                        help="fail when server RSS grows past this (default 64 MiB)")
    parser.add_argument("--selftest", action="store_true",
                        help="run the fake-server selftest on a tiny fixture")
    args = parser.parse_args()
    if args.selftest:
        return _selftest()
    if not args.corpus:
        parser.print_usage(sys.stderr)
        return 2
    if not (args.cycles >= 1 and args.queries >= 1 and args.timeout > 0):
        print("lsp_soak: cycles, queries and timeout must be positive",
              file=sys.stderr)
        return 2
    root = pathlib.Path(args.corpus)
    if not root.is_dir():
        print(f"lsp_soak: no such corpus: {root}", file=sys.stderr)
        return 2
    binary_path = pathlib.Path(args.binary)
    if "/" in args.binary:
        if not binary_path.exists():
            print(f"lsp_soak: no such binary: {args.binary} "
                  f"(run cargo build --release --bin bestowen first)",
                  file=sys.stderr)
            return 2
    elif shutil.which(args.binary) is None:
        print(f"lsp_soak: binary not on PATH: {args.binary}", file=sys.stderr)
        return 2
    return run(root.resolve(), args.binary, args.cycles, args.queries,
               args.timeout, args.max_rss_growth_mib)


if __name__ == "__main__":
    raise SystemExit(main())
