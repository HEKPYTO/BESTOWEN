#!/usr/bin/env python3
"""LSP conformance, malformed-input, crash-recovery and memory-pressure matrix.

    scripts/lsp_conformance.py CORPUS [--server CMD] [--memory-files N]
    scripts/lsp_conformance.py --selftest

Reuses the differential harness client (`tests/differential/capture.py`,
whose `Server` owns the subprocess, reader thread and server->client request
replies) and the framing plus crash expectations of
`scripts/protocol_robustness.py` (`frame`, and its rule that framing which
makes message boundaries unknowable may end the process cleanly but must
never panic or hang).

Four client profiles (vscode, neovim, emacs, minimal capability sets) each
run initialize, initialized, didOpen, references/definition/hover/
documentSymbol, didChange, didClose, shutdown and exit, with response
shapes and error codes checked. A malformed matrix then sends invalid JSON,
bad/missing/negative/duplicate/zero Content-Length, oversized header, a
declared-oversized partial frame and a bounded (8 MiB) complete oversized
frame, a header line without a colon, invalid UTF-8, a request before
initialize, an unknown id, a duplicate initialize and a cancellation:
each case must end in an error reply, a safe ignore, or a clean exit with
no panic, and a valid request must be answered afterwards (in the same
process when it survives, after a restart when framing was unrecoverable).
Crash recovery kills the server mid-burst and proves a restarted server
answers. Memory pressure opens a bounded file set, queries every file
while sampling RSS after each answer, and fails on a crash, an unanswered
query, or sampled peak/growth past the printed explicit bounds (--rss-bound-mib
and --rss-growth-mib). Exits 1 on any failed check, 2 when corpus/server
missing.
--selftest runs the whole matrix against a fake server at the process
boundary only: a good fake passes, a bad-shape fake and a panicking fake
must be refused.
"""
import argparse
import json
import os
import pathlib
import re
import shlex
import subprocess
import sys
import tempfile
import time

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent
sys.path.insert(0, str(REPO / "tests" / "differential"))
sys.path.insert(0, str(HERE))
from capture import Server  # noqa: E402
from protocol_robustness import frame  # noqa: E402

KEYWORDS = {"def", "defp", "defmacro", "defmacrop", "do", "end", "if",
            "unless", "fn", "quote", "defmodule", "defprotocol", "defimpl",
            "defstruct", "alias", "import", "require", "use", "else",
            "rescue", "catch", "after", "case", "cond", "try", "receive",
            "and", "or", "not", "in", "when"}
CALL_RE = re.compile(r"([a-z_][a-z0-9_]*[?!]?)\s*\(")
OVERSIZED_FRAME_BYTES = 8 * 1024 * 1024

PROFILES = {
    "vscode": {
        "clientInfo": {"name": "Visual Studio Code", "version": "1.95.0"},
        "capabilities": {"textDocument": {
            "synchronization": {"didSave": True},
            "references": {"dynamicRegistration": True},
            "definition": {"dynamicRegistration": True,
                           "linkSupport": True},
            "hover": {"contentFormat": ["markdown", "plaintext"]},
            "documentSymbol": {"dynamicRegistration": True,
                               "symbolKind": {"valueSet": [12]}},
            "publishDiagnostics": {"relatedInformation": True}},
            "workspace": {"workspaceFolders": True}},
    },
    "neovim": {
        "capabilities": {"textDocument": {
            "references": {"dynamicRegistration": True},
            "hover": {"contentFormat": ["markdown", "plaintext"]},
            "definition": {"dynamicRegistration": True},
            "documentSymbol": {"dynamicRegistration": True}},
            "workspace": {"workspaceFolders": True}},
    },
    "emacs": {
        "capabilities": {"textDocument": {
            "hover": {"contentFormat": ["markdown"]},
            "references": {},
            "definition": {},
            "documentSymbol": {}},
            "workspace": {"workspaceFolders": True}},
    },
    "minimal": {"capabilities": {}},
}


class ConformanceError(Exception):
    pass


class Client(Server):
    """capture.Server with int ids, returned (not raised) errors, raw sends,
    and a reader that records notifications instead of printing them."""

    def __init__(self, argv, timeout):
        self.timeout = timeout
        self.notes = []
        self.next_id = 1_000_000
        fd, self.log_path = tempfile.mkstemp(prefix="lsp-conformance-", suffix=".log")
        os.close(fd)
        super().__init__(argv, self.log_path, poll_interval=0.005)

    def _pump(self):
        f = self.proc.stdout
        while True:
            length = None
            while True:
                line = f.readline()
                if not line:
                    return
                text = line.decode("utf-8", "replace").strip()
                if text == "":
                    break
                if text.lower().startswith("content-length:"):
                    try:
                        length = int(text.split(":", 1)[1])
                    except ValueError:
                        length = None
            if length is None:
                continue
            try:
                message = json.loads(f.read(length))
            except Exception:
                return
            with self.lock:
                if "id" in message and "method" in message:
                    self._raw({"jsonrpc": "2.0", "id": message["id"],
                               "result": None})
                elif "id" in message:
                    self.responses[message["id"]] = message
                else:
                    self.notes.append(message)

    def _raw(self, obj):
        self.raw_bytes(frame(obj))

    def raw_bytes(self, payload):
        try:
            self.proc.stdin.write(payload)
            self.proc.stdin.flush()
        except (BrokenPipeError, OSError) as exc:
            raise ConformanceError(f"send failed: {exc}") from exc

    def request(self, method, params, timeout=None):
        try:
            self.next_id += 1
        except AttributeError:
            self.next_id = 1_000_001
        request_id = self.next_id
        self._raw({"jsonrpc": "2.0", "id": request_id, "method": method,
                   "params": params})
        deadline = time.time() + (timeout or self.timeout)
        while True:
            with self.lock:
                if request_id in self.responses:
                    return self.responses.pop(request_id)
            code = self.proc.poll()
            if code is not None:
                raise ConformanceError(f"server exited rc={code} awaiting {method}")
            if time.time() >= deadline:
                raise ConformanceError(f"timeout awaiting {method}")
            time.sleep(0.005)

    def notify(self, method, params):
        self._raw({"jsonrpc": "2.0", "method": method, "params": params})

    def alive(self):
        return self.proc.poll() is None

    def wait_exit(self, timeout=10):
        deadline = time.time() + timeout
        while True:
            code = self.proc.poll()
            if code is not None:
                return code
            if time.time() >= deadline:
                return None
            time.sleep(0.01)

    def stderr_text(self):
        try:
            return pathlib.Path(self.log_path).read_text(errors="replace")
        except OSError:
            return ""

    def cleanup(self):
        try:
            if self.alive():
                self.proc.kill()
        except Exception:
            pass
        try:
            self.proc.wait(timeout=5)
        except Exception:
            pass
        try:
            os.unlink(self.log_path)
        except OSError:
            pass


def rss_mib(pid):
    """Resident set in MiB from ps (same sampling as lsp_soak.py), or None."""
    try:
        out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)],
                             capture_output=True, text=True, timeout=10)
        return int(out.stdout.split()[0]) / 1024
    except (OSError, ValueError, IndexError, subprocess.SubprocessError):
        return None


def sources(root, limit=None):
    skip = ("/_build/", "/deps/", "/node_modules/")
    out = []
    for path in sorted(root.rglob("*.ex")):
        if any(part in str(path) for part in skip):
            continue
        if any(part.startswith(".") for part in path.relative_to(root).parts):
            continue
        out.append(path)
        if limit is not None and len(out) >= limit:
            break
    return out


def call_candidates(path, max_candidates=40):
    """(line, character) for bare calls, in capture.py's convention:
    both are 0-based, as in sites.json probes."""
    try:
        text = path.read_text(errors="replace")
    except OSError:
        return []
    found = []
    for lineno, line in enumerate(text.splitlines()):
        for match in CALL_RE.finditer(line):
            if match.group(1) not in KEYWORDS:
                found.append((lineno, match.start(1), match.group(1)))
                if len(found) >= max_candidates:
                    return found
    return found


def is_position(value):
    return (isinstance(value, dict)
            and isinstance(value.get("line"), int) and value["line"] >= 0
            and isinstance(value.get("character"), int)
            and value["character"] >= 0)


def is_range(value):
    return (isinstance(value, dict) and is_position(value.get("start"))
            and is_position(value.get("end")))


def is_location(value):
    return (isinstance(value, dict)
            and isinstance(value.get("uri"), str)
            and value["uri"].startswith("file://")
            and is_range(value.get("range")))


def shape_problem(kind, result):
    """None when `result` is a legal LSP value of this kind, else a reason."""
    if kind == "documentSymbol":
        if result is None:
            return "null (file should declare symbols)"
        if not isinstance(result, list):
            return f"not a list: {type(result).__name__}"
        for entry in result:
            if not isinstance(entry, dict) or not isinstance(entry.get("name"), str):
                return "symbol without a string name"
            if not is_range(entry.get("range")):
                return "symbol without a valid range/location"
            if "kind" in entry and not isinstance(entry["kind"], int):
                return "symbol kind is not an integer"
        return None
    if kind == "definition":
        if result is None:
            return "null (no definition found)"
        entries = result if isinstance(result, list) else [result]
        for entry in entries:
            if is_location(entry):
                continue
            if (isinstance(entry, dict)
                    and isinstance(entry.get("targetUri"), str)
                    and is_range(entry.get("targetRange"))):
                continue
            return "definition entry is neither a Location nor a link"
        return None
    if kind == "references":
        if result is None:
            return "null (no references found)"
        if not isinstance(result, list):
            return f"not a list: {type(result).__name__}"
        for entry in result:
            if not is_location(entry):
                return "reference entry is not a Location"
        return None
    if kind == "hover":
        if result is None:
            return "null (no hover found)"
        if not isinstance(result, dict):
            return f"not an object: {type(result).__name__}"
        contents = result.get("contents")
        if isinstance(contents, str):
            return None
        if isinstance(contents, list):
            for item in contents:
                if not (isinstance(item, dict)
                        and isinstance(item.get("value"), str)):
                    return "hover contents entry without a string value"
            return None
        if (isinstance(contents, dict)
                and isinstance(contents.get("value"), str)
                and contents.get("kind", "markdown") in ("markdown", "plaintext")):
            return None
        return "hover contents is neither string nor marked string"
    return f"unknown kind {kind}"


class Report:
    def __init__(self):
        self.checks = []

    def add(self, section, name, ok, detail=""):
        self.checks.append((section, name, bool(ok), detail))
        mark = "PASS" if ok else "FAIL"
        suffix = f" -- {detail}" if detail else ""
        print(f"{mark} {section}/{name}{suffix}", flush=True)
        return bool(ok)

    def failed(self):
        return [c for c in self.checks if not c[2]]

    def summary(self):
        sections = []
        for section, _name, _ok, _detail in self.checks:
            if section not in sections:
                sections.append(section)
        for section in sections:
            rows = [c for c in self.checks if c[0] == section]
            bad = [c for c in rows if not c[2]]
            print(f"section {section}: {len(rows) - len(bad)}/{len(rows)} pass")
        print(f"conformance: {len(self.checks) - len(self.failed())}/"
              f"{len(self.checks)} checks pass")
        print("conformance: FAIL" if self.failed() else "conformance: PASS")


class Harness:
    def __init__(self, argv, root, timeout, report):
        self.argv = argv
        self.root = root
        self.timeout = timeout
        self.report = report
        self.probe = self._pick_probe()

    def _pick_probe(self):
        for path in sources(self.root, limit=60):
            try:
                text = path.read_text(errors="replace")
            except OSError:
                continue
            if "defmodule" in text and call_candidates(path, max_candidates=1):
                return path
        files = sources(self.root, limit=1)
        return files[0] if files else None

    def candidates(self, limit=25):
        out = []
        files = [self.probe] + [p for p in sources(self.root, limit=6)
                                if p != self.probe]
        for path in files:
            if path is None:
                continue
            for line, char, _name in call_candidates(path):
                out.append((path, line, char))
                if len(out) >= limit:
                    return out
        return out

    def spawn(self):
        return Client(self.argv, self.timeout)

    def initialize_params(self, profile):
        params = json.loads(json.dumps(PROFILES[profile]))
        params["processId"] = None
        params["rootUri"] = self.root.as_uri()
        if profile != "minimal":
            params["workspaceFolders"] = [
                {"uri": self.root.as_uri(), "name": self.root.name}]
        return params

    def initialize(self, client, profile):
        return client.request("initialize", self.initialize_params(profile),
                              timeout=max(self.timeout, 60))

    def capabilities_problem(self, resp):
        if not isinstance(resp, dict) or "error" in resp:
            return f"error reply: {resp.get('error') if isinstance(resp, dict) else resp}"
        if resp.get("jsonrpc") != "2.0" or "result" not in resp:
            return "response is not a JSON-RPC result envelope"
        result = resp["result"]
        if not isinstance(result, dict):
            return "initialize result is not an object"
        caps = result.get("capabilities")
        if not isinstance(caps, dict):
            return "initialize result has no capabilities object"
        for provider in ("definitionProvider", "referencesProvider",
                         "hoverProvider", "documentSymbolProvider"):
            if not caps.get(provider):
                return f"capabilities.{provider} missing or falsy: {caps.get(provider)!r}"
        sync = caps.get("textDocumentSync")
        if sync is not None and not isinstance(sync, (int, dict)):
            return "capabilities.textDocumentSync has a bad type"
        return None

    def open_probe(self, client, path=None, text=None):
        path = path or self.probe
        client.notify("textDocument/didOpen", {"textDocument": {
            "uri": path.as_uri(), "languageId": "elixir", "version": 1,
            "text": text if text is not None else path.read_text(errors="replace")}})

    def start_session(self, profile):
        client = self.spawn()
        resp = self.initialize(client, profile)
        problem = self.capabilities_problem(resp)
        if problem:
            client.cleanup()
            raise ConformanceError(problem)
        client.notify("initialized", {})
        self.open_probe(client)
        return client

    def valid_symbol(self, client, path=None):
        """A valid documentSymbol answer: no error, list result, legal entries."""
        path = path or self.probe
        resp = client.request("textDocument/documentSymbol",
                              {"textDocument": {"uri": path.as_uri()}})
        if "error" in resp:
            raise ConformanceError(f"documentSymbol error: {resp['error']}")
        problem = shape_problem("documentSymbol", resp.get("result"))
        if problem == "null (file should declare symbols)":
            raise ConformanceError("documentSymbol returned null")
        if problem:
            # An empty list is a legal answer for an arbitrary file; the
            # entry shapes are what valid-after-malformed must prove.
            if resp.get("result") == []:
                return resp["result"]
            raise ConformanceError(f"documentSymbol shape: {problem}")
        return resp["result"]

    def run_profiles(self, profiles):
        for profile in profiles:
            section = f"profile/{profile}"
            client = None
            try:
                client = self.spawn()
                resp = self.initialize(client, profile)
                problem = self.capabilities_problem(resp)
                self.report.add(section, "initialize", problem is None,
                                problem or "capabilities carry all four providers")
                if problem:
                    continue
                client.notify("initialized", {})
                self.open_probe(client)
                symbols = self.valid_symbol(client)
                self.report.add(section, "documentSymbol", bool(symbols),
                                f"{len(symbols)} symbols in {self.probe.name}")
                for feature in ("references", "definition", "hover"):
                    self._feature(client, section, feature)
                edited = self.probe.read_text(errors="replace") + "\n# lsp-conformance edit\n"
                client.notify("textDocument/didChange", {
                    "textDocument": {"uri": self.probe.as_uri(), "version": 2},
                    "contentChanges": [{"text": edited}]})
                symbols = self.valid_symbol(client)
                self.report.add(section, "didChange", bool(symbols),
                                f"still {len(symbols)} symbols after edit")
                client.notify("textDocument/didClose",
                              {"textDocument": {"uri": self.probe.as_uri()}})
                resp = client.request("shutdown", None)
                ok = "error" not in resp and resp.get("result") is None
                self.report.add(section, "shutdown", ok,
                                f"result={resp.get('result')!r} error={resp.get('error')}")
                client.notify("exit", None)
                rc = client.wait_exit(timeout=10)
                self.report.add(section, "exit", rc == 0, f"rc={rc}")
            except ConformanceError as exc:
                self.report.add(section, "lifecycle", False, str(exc))
            except Exception as exc:  # a harness bug must surface as a failure
                self.report.add(section, "lifecycle", False, f"{type(exc).__name__}: {exc}")
            finally:
                if client is not None:
                    client.cleanup()

    def _feature(self, client, section, feature):
        tried = 0
        last = "no candidate positions"
        for path, line, char in self.candidates():
            tried += 1
            params = {"textDocument": {"uri": path.as_uri()},
                      "position": {"line": line, "character": char}}
            if feature == "references":
                params["context"] = {"includeDeclaration": True}
            try:
                resp = client.request(f"textDocument/{feature}", params)
            except ConformanceError as exc:
                last = str(exc)
                continue
            if "error" in resp:
                last = f"error {resp['error']}"
                continue
            problem = shape_problem(feature, resp.get("result"))
            if problem is None:
                self.report.add(section, feature, True,
                                f"{path.name}:{line}:{char} after {tried - 1} null/bad tries")
                return
            last = problem
        self.report.add(section, feature, False,
                        f"no legal non-null answer in {tried} tries ({last})")

    def _valid_after(self, client):
        symbols = self.valid_symbol(client)
        return f"valid documentSymbol answered ({len(symbols)} symbols)"

    def _framing_case(self, label, payload, close_after=False):
        section = "malformed"
        clients = []
        try:
            client = self.start_session("minimal")
            clients.append(client)
            try:
                client.raw_bytes(payload)
            except ConformanceError:
                pass  # already exited while we wrote; judged below
            if close_after:
                time.sleep(0.5)
                exited = client.wait_exit(timeout=0)
                if exited is None:
                    try:
                        client.proc.stdin.close()
                    except Exception:
                        pass
                    exited = client.wait_exit(timeout=10)
                detail_exit = f"after stdin close rc={exited}"
            else:
                exited = client.wait_exit(timeout=2)
                detail_exit = f"rc={exited}"
            panic = "panicked" in client.stderr_text()
            if exited is not None:
                clean = exited >= 0 and not panic
                restarted = self.start_session("minimal")
                clients.append(restarted)
                try:
                    detail = self._valid_after(restarted)
                    valid_ok = True
                except ConformanceError as exc:
                    detail, valid_ok = str(exc), False
                ok = clean and valid_ok
                self.report.add(section, label, ok,
                                f"clean exit {detail_exit} panic={panic}; "
                                f"restarted: {detail}")
                return
            if panic:
                self.report.add(section, label, False, "server panicked on stderr")
                return
            try:
                detail = self._valid_after(client)
                self.report.add(section, label, True,
                                f"absorbed (still running); {detail}")
            except ConformanceError as exc:
                self.report.add(section, label, False,
                                f"still running but no valid answer after: {exc}")
        except ConformanceError as exc:
            self.report.add(section, label, False, str(exc))
        finally:
            for client in clients:
                client.cleanup()

    def _error_then_valid(self, label, act, allowed_codes, before_init=False):
        section = "malformed"
        client = None
        try:
            client = self.spawn() if before_init else self.start_session("minimal")
            resp = act(client)
            code = None
            if isinstance(resp, dict) and isinstance(resp.get("error"), dict):
                code = resp["error"].get("code")
            ok_code = code in allowed_codes
            if before_init:
                init = self.initialize(client, "minimal")
                if self.capabilities_problem(init):
                    ok_code = False
                    code = f"{code} (then initialize failed)"
                else:
                    client.notify("initialized", {})
                    self.open_probe(client)
            try:
                detail = self._valid_after(client)
                valid_ok = True
            except ConformanceError as exc:
                detail, valid_ok = str(exc), False
            self.report.add(section, label, ok_code and valid_ok,
                            f"error code={code}; {detail}")
        except ConformanceError as exc:
            self.report.add(section, label, False, str(exc))
        finally:
            if client is not None:
                client.cleanup()

    def run_malformed(self):
        def framed(body):
            return b"Content-Length: %d\r\n\r\n" % len(body) + body
        self._framing_case("invalid-json", framed(b"this is not json at all"))
        self._framing_case("invalid-utf8", framed(b"\xff\xfe\x00\x01bad"))
        self._framing_case("bad-content-length",
                           b"Content-Length: banana\r\n\r\n{}")
        self._framing_case("missing-content-length",
                           b'{"jsonrpc":"2.0","id":1,"method":"initialize",'
                           b'"params":{"capabilities":{}}}\r\n\r\n')
        self._framing_case("negative-content-length",
                           b"Content-Length: -5\r\n\r\nhello")
        self._framing_case("oversized-header",
                           b"X-Pad: " + b"a" * 70000 +
                           b"\r\nContent-Length: 2\r\n\r\n{}")
        self._framing_case("oversized-frame",
                           b"Content-Length: 67108864\r\n\r\n{\"partial\":",
                           close_after=True)
        oversized_body = (b'{"jsonrpc":"2.0","method":"$/conformanceNoop",'
                          b'"params":{"pad":"' + b"a" * OVERSIZED_FRAME_BYTES +
                          b'"}}')
        self._framing_case("oversized-complete-frame",
                           framed(oversized_body))
        self._framing_case("duplicate-content-length",
                           b"Content-Length: 2\r\nContent-Length: 999\r\n\r\n{}",
                           close_after=True)
        self._framing_case("zero-content-length",
                           b"Content-Length: 0\r\n\r\n")
        self._framing_case("header-without-colon",
                           b"garbage-line\r\nContent-Length: 2\r\n\r\n{}")
        self._error_then_valid(
            "request-before-initialize",
            lambda c: c.request("textDocument/documentSymbol",
                                {"textDocument": {"uri": self.probe.as_uri()}}),
            {-32002, -32600}, before_init=True)
        self._error_then_valid(
            "duplicate-initialize",
            lambda c: c.request("initialize", {"capabilities": {}}),
            {-32600, -32601})
        self._error_then_valid(
            "unknown-method",
            lambda c: c.request("conformance/noSuchMethod", {}),
            {-32601, -32600})
        self._error_then_valid(
            "bad-params",
            lambda c: c.request("textDocument/documentSymbol", "nope"),
            {-32600, -32601, -32602, -32603})

        def stray(client):
            client._raw({"jsonrpc": "2.0", "id": 987654321, "result": None})
            client._raw({"jsonrpc": "2.0", "id": 987654322,
                         "error": {"code": -1, "message": "stray"}})
            time.sleep(0.3)
            return {"error": {"code": "ignored"}}
        section_client = None
        try:
            section_client = self.start_session("minimal")
            stray(section_client)
            detail = self._valid_after(section_client)
            self.report.add("malformed", "unknown-id", True,
                            f"stray responses ignored; {detail}")
        except ConformanceError as exc:
            self.report.add("malformed", "unknown-id", False, str(exc))
        finally:
            if section_client is not None:
                section_client.cleanup()

        client = None
        try:
            client = self.start_session("minimal")
            client.raw_bytes(frame({
                "jsonrpc": "2.0", "id": 555001,
                "method": "textDocument/documentSymbol",
                "params": {"textDocument": {"uri": self.probe.as_uri()}}}))
            client.notify("$/cancelRequest", {"id": 555001})
            client.notify("$/cancelRequest", {"id": 555999})
            deadline = time.time() + 3
            while True:
                with client.lock:
                    replied = 555001 in client.responses
                    if replied:
                        client.responses.pop(555001)
                if replied or time.time() >= deadline or not client.alive():
                    break
                time.sleep(0.01)
            detail = self._valid_after(client)
            self.report.add("malformed", "cancellation", client.alive(),
                            f"in-flight reply seen={replied}; {detail}")
        except ConformanceError as exc:
            self.report.add("malformed", "cancellation", False, str(exc))
        finally:
            if client is not None:
                client.cleanup()

    def run_recovery(self):
        clients = []
        try:
            client = self.start_session("minimal")
            clients.append(client)
            for i in range(50):
                client.raw_bytes(frame({
                    "jsonrpc": "2.0", "id": 770000 + i,
                    "method": "textDocument/documentSymbol",
                    "params": {"textDocument": {"uri": self.probe.as_uri()}}}))
            client.proc.kill()  # SIGKILL mid-burst, replies unread
            rc = client.wait_exit(timeout=10)
            restarted = self.start_session("minimal")
            clients.append(restarted)
            detail = self._valid_after(restarted)
            ok = rc == -9
            self.report.add("recovery", "kill-mid-request-restart", ok,
                            f"killed rc={rc}; restarted: {detail}")
        except ConformanceError as exc:
            self.report.add("recovery", "kill-mid-request-restart", False, str(exc))
        finally:
            for client in clients:
                client.cleanup()

    def run_memory(self, max_files, bound_mib, growth_bound_mib):
        files = []
        for path in sources(self.root):
            try:
                if path.stat().st_size > 2_000_000:
                    continue
                text = path.read_text(errors="replace")
            except OSError:
                continue
            if "defmodule" in text:
                files.append((path, text))
            if len(files) >= max_files:
                break
        client = None
        try:
            client = self.spawn()
            resp = self.initialize(client, "vscode")
            problem = self.capabilities_problem(resp)
            if problem:
                raise ConformanceError(problem)
            client.notify("initialized", {})
            rss_before = rss_mib(client.proc.pid)
            for path, text in files:
                client.notify("textDocument/didOpen", {"textDocument": {
                    "uri": path.as_uri(), "languageId": "elixir",
                    "version": 1, "text": text}})
            rss_open = rss_mib(client.proc.pid)
            answered = 0
            bad = []
            sampled_peak = rss_open
            for path, _text in files:
                try:
                    result = self.valid_symbol(client, path)
                    answered += 1
                    sampled = rss_mib(client.proc.pid)
                    if sampled is not None:
                        sampled_peak = (sampled if sampled_peak is None
                                        else max(sampled_peak, sampled))
                    if not result:
                        bad.append(f"{path.name}: empty")
                except ConformanceError as exc:
                    bad.append(f"{path.name}: {exc}")
            rss_after = rss_mib(client.proc.pid)
            alive = client.alive()
            if None in (rss_before, rss_open, rss_after):
                self.report.add("memory", "rss-bound", False,
                                "ps gave no RSS for the server pid")
                return
            growth = rss_after - rss_before
            peak = max(rss_before, rss_open, rss_after, sampled_peak)
            ok = (alive and not bad and answered == len(files)
                  and bound_mib >= peak and growth_bound_mib >= growth)
            detail = (f"files={len(files)} answered={answered}/{len(files)} "
                      f"rss before={rss_before:.1f}MiB open={rss_open:.1f}MiB "
                      f"after={rss_after:.1f}MiB sampled_peak={sampled_peak:.1f}MiB "
                      f"peak={peak:.1f}MiB "
                      f"bound={bound_mib:.0f}MiB growth={growth:.1f}MiB "
                      f"growth_bound={growth_bound_mib:.0f}MiB alive={alive}")
            if bad:
                detail += f" bad={bad[:3]}"
            self.report.add("memory", "rss-bound", ok, detail)
        except ConformanceError as exc:
            self.report.add("memory", "rss-bound", False, str(exc))
        finally:
            if client is not None:
                client.cleanup()


FAKE_SERVER = r"""#!/usr/bin/env python3
import json, os, re, sys
mode = os.environ.get("LSP_FAKE_MODE", "ok")
inp, out = sys.stdin.buffer, sys.stdout.buffer
texts, initialized, shutdown = {}, False, False

def send(obj):
    body = json.dumps(obj).encode()
    out.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    out.flush()

def reply(ident, result):
    send({"jsonrpc": "2.0", "id": ident, "result": result})

def fail(ident, code, message):
    send({"jsonrpc": "2.0", "id": ident,
          "error": {"code": code, "message": message}})

def loc(uri, pos):
    return {"uri": uri, "range": {"start": pos, "end": pos}}

while True:
    length = None
    while True:
        line = inp.readline()
        if not line:
            sys.exit(0 if shutdown else 1)
        if len(line) > 65536:
            sys.exit(1)
        if line.strip() == b"":
            break
        if line.lower().startswith(b"content-length:"):
            try:
                length = int(line.split(b":", 1)[1])
            except ValueError:
                sys.exit(1)
            if 0 > length:
                sys.exit(1)
    if length is None:
        sys.exit(1)
    body = inp.read(length)
    if len(body) != length:
        sys.exit(1)
    try:
        message = json.loads(body.decode("utf-8"))
    except Exception:
        if mode == "panic":
            sys.stderr.write("thread 'main' panicked at fake: invalid json\n")
            sys.stderr.flush()
            os._exit(101)
        fail(None, -32700, "parse error")
        continue
    method = message.get("method")
    if method == "exit":
        sys.exit(0 if shutdown else 1)
    if "id" not in message:
        params = message.get("params") or {}
        doc = params.get("textDocument") or {}
        if method == "textDocument/didOpen":
            texts[doc.get("uri", "")] = doc.get("text", "")
        elif method == "textDocument/didChange":
            changes = params.get("contentChanges") or []
            if changes:
                texts[doc.get("uri", "")] = changes[-1].get("text", "")
        elif method == "textDocument/didClose":
            texts.pop(doc.get("uri", ""), None)
        continue
    ident = message["id"]
    params = message.get("params")
    if method != "initialize" and not initialized:
        fail(ident, -32002, "server not initialized")
        continue
    if method == "initialize":
        if initialized:
            fail(ident, -32600, "already initialized")
            continue
        initialized = True
        reply(ident, {"capabilities": {
            "definitionProvider": True, "referencesProvider": True,
            "hoverProvider": True, "documentSymbolProvider": True,
            "textDocumentSync": {"openClose": True, "change": 1}}})
    elif method == "shutdown":
        shutdown = True
        reply(ident, None)
    elif method == "textDocument/documentSymbol":
        if not isinstance(params, dict):
            fail(ident, -32602, "params must be an object")
            continue
        uri = (params.get("textDocument") or {}).get("uri", "")
        names = re.findall(r"def\s+([a-z_][a-z0-9_]*)", texts.get(uri, ""))
        reply(ident, [{"name": n, "kind": 12,
                       "range": {"start": {"line": 0, "character": 0},
                                 "end": {"line": 0, "character": 3}},
                       "selectionRange": {"start": {"line": 0, "character": 0},
                                          "end": {"line": 0, "character": 3}},
                       "children": []} for n in names] or
                      [{"name": "go", "kind": 12,
                        "range": {"start": {"line": 0, "character": 0},
                                  "end": {"line": 0, "character": 2}},
                        "selectionRange": {"start": {"line": 0, "character": 0},
                                           "end": {"line": 0, "character": 2}},
                        "children": []}])
    elif method in ("textDocument/references", "textDocument/definition"):
        p = params if isinstance(params, dict) else {}
        uri = (p.get("textDocument") or {}).get("uri", "")
        pos = p.get("position") or {"line": 0, "character": 0}
        reply(ident, [loc(uri, pos)] if method.endswith("references")
              else loc(uri, pos))
    elif method == "textDocument/hover":
        reply(ident, "oops" if mode == "badshape"
              else {"contents": {"kind": "markdown", "value": "Fake.go/1"}})
    else:
        fail(ident, -32601, f"unsupported request {method}")
"""


def _selftest():
    """Pass a good fake; prove a bad-shape fake and a panicking fake fail."""
    failures = []
    with tempfile.TemporaryDirectory() as tmp:
        base = pathlib.Path(tmp)
        fake = base / "fake_lsp.py"
        fake.write_text(FAKE_SERVER)
        fake.chmod(0o755)
        corpus = base / "proj"
        (corpus / "lib").mkdir(parents=True)
        (corpus / "lib" / "a.ex").write_text(
            "defmodule A do\n  def go(x), do: x + 1\n  def run(v), do: go(v)\nend\n")
        (corpus / "lib" / "b.ex").write_text(
            "defmodule B do\n  def back(v), do: A.go(v)\nend\n")

        def run_fake(mode):
            env = dict(os.environ)
            env["LSP_FAKE_MODE"] = mode
            return subprocess.run(
                [sys.executable, str(pathlib.Path(__file__).resolve()),
                 str(corpus), "--server", f"{sys.executable} {fake} --stdio",
                 "--memory-files", "2", "--timeout", "10"],
                capture_output=True, text=True, env=env, timeout=300)

        out = run_fake("ok")
        if out.returncode != 0 or "conformance: PASS" not in out.stdout:
            failures.append(f"well-behaved fake exited {out.returncode}: "
                            f"{(out.stderr or out.stdout).strip()[:200]}")
        for case in ("oversized-complete-frame", "duplicate-content-length",
                     "zero-content-length", "header-without-colon",
                     "sampled_peak"):
            if case not in out.stdout:
                failures.append(f"well-behaved fake run missing case {case}")
        out = run_fake("badshape")
        if out.returncode != 1 or "hover" not in out.stdout:
            failures.append(f"bad-shape fake exited {out.returncode}, expected "
                            f"1 with a hover failure: {out.stdout.strip()[:200]}")
        out = run_fake("panic")
        if out.returncode != 1 or "invalid-json" not in out.stdout \
                or "panic" not in out.stdout:
            failures.append(f"panicking fake exited {out.returncode}, expected "
                            f"1 naming invalid-json panic: {out.stdout.strip()[:200]}")
    for failure in failures:
        print(f"selftest: {failure}", file=sys.stderr)
    print(f"selftest: passes a good fake, refuses bad-shape and panicking "
          f"ones, {len(failures)} failed")
    return 1 if failures else 0


def default_corpus():
    env = os.environ.get("BESTOWEN_CORPUS", "")
    if env:
        return pathlib.Path(env.split(":")[0])
    home = pathlib.Path.home() / "tests/differential/fixture"
    for candidate in (home / "phoenixframework" / "phoenix",):
        if candidate.is_dir():
            return candidate
    return REPO / "tests" / "differential" / "fixture"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("corpus", nargs="?", type=pathlib.Path,
                        help="project root to open over LSP (default: Phoenix "
                             "in the public corpus, else the fixture)")
    parser.add_argument("--server", default=None,
                        help="server command (default: target/release/bestowen --stdio)")
    parser.add_argument("--profiles", nargs="+", choices=sorted(PROFILES),
                        default=sorted(PROFILES), help="client profiles to run")
    parser.add_argument("--memory-files", type=int, default=150,
                        help="bounded didOpen set for the RSS case (default 150)")
    parser.add_argument("--rss-bound-mib", type=float, default=512.0,
                        help="fail when peak server RSS passes this (default 512)")
    parser.add_argument("--rss-growth-mib", type=float, default=256.0,
                        help="fail when RSS growth passes this (default 256)")
    parser.add_argument("--timeout", type=float, default=30.0,
                        help="per-request timeout seconds (default 30)")
    parser.add_argument("--selftest", action="store_true",
                        help="run the fake-server selftest on a tiny fixture")
    args = parser.parse_args()
    if args.selftest:
        return _selftest()
    root = (args.corpus or default_corpus()).resolve()
    if not root.is_dir():
        print(f"conformance: corpus not found: {root}", file=sys.stderr)
        return 2
    if args.server:
        argv = shlex.split(args.server)
    else:
        binary = REPO / "target" / "release" / "bestowen"
        argv = [str(binary), "--stdio"]
        if not binary.is_file():
            print(f"conformance: server binary not found: {binary} "
                  f"(build it or pass --server)", file=sys.stderr)
            return 2
    report = Report()
    harness = Harness(argv, root, args.timeout, report)
    if harness.probe is None:
        print(f"conformance: no .ex probe file under {root}", file=sys.stderr)
        return 2
    print(f"server: {' '.join(argv)}")
    print(f"corpus: {root} probe={harness.probe}")
    print(f"bounds: rss at most {args.rss_bound_mib:.0f} MiB, growth at most "
          f"{args.rss_growth_mib:.0f} MiB, memory files {args.memory_files}")
    harness.run_profiles(args.profiles)
    harness.run_malformed()
    harness.run_recovery()
    harness.run_memory(args.memory_files, args.rss_bound_mib, args.rss_growth_mib)
    report.summary()
    return 1 if report.failed() else 0


if __name__ == "__main__":
    raise SystemExit(main())