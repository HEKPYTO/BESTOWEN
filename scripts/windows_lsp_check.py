#!/usr/bin/env python3
"""Windows-compatible stdio smoke check for the bestowen LSP server.

    scripts/windows_lsp_check.py [--binary PATH] [--timeout SECONDS]

Starts the server binary with --stdio (bestowen.exe on Windows), runs
initialize/initialized over framed stdio, opens a self-contained temp
fixture (a def in one file, a caller in another), and asserts that
definition, references, hover and documentSymbol all answer with the
expected shape. Exits 1 on any failed assertion, 2 when the binary is
missing. Standard library only, binary-mode pipes throughout, so the
same script runs unchanged on macOS/Linux for local proof.
"""
import argparse
import json
import pathlib
import subprocess
import sys
import tempfile
import threading
import time

A_EX = "defmodule A do\n  def go(x), do: x + 1\nend\n"
B_EX = "defmodule B do\n  def run(v), do: A.go(v)\nend\n"


class CheckError(Exception):
    pass


class StdioClient:
    def __init__(self, argv, timeout):
        self.timeout = timeout
        self.proc = subprocess.Popen(
            argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE)
        self.replies = {}
        self.lock = threading.Lock()
        self.next_id = 0
        self.reader = threading.Thread(target=self._pump, daemon=True)
        self.reader.start()

    def _pump(self):
        stream = self.proc.stdout
        while True:
            length = None
            while True:
                line = stream.readline()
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
                message = json.loads(stream.read(length).decode("utf-8"))
            except Exception:
                return
            with self.lock:
                if "id" in message and "method" in message:
                    self._send({"id": message["id"], "result": None})
                elif "id" in message:
                    self.replies[message["id"]] = message

    def _send(self, payload):
        body = json.dumps(payload).encode("utf-8")
        frame = b"Content-Length: %d\r\n\r\n" % len(body) + body
        try:
            self.proc.stdin.write(frame)
            self.proc.stdin.flush()
        except (BrokenPipeError, OSError) as exc:
            raise CheckError(f"send failed: {exc}") from exc

    def request(self, method, params):
        self.next_id += 1
        ident = self.next_id
        self._send({"jsonrpc": "2.0", "id": ident, "method": method,
                    "params": params})
        deadline = time.time() + self.timeout
        while True:
            with self.lock:
                if ident in self.replies:
                    return self.replies.pop(ident)
            code = self.proc.poll()
            if code is not None:
                raise CheckError(f"server exited rc={code} awaiting {method}")
            if time.time() >= deadline:
                raise CheckError(f"timeout awaiting {method}")
            time.sleep(0.005)

    def notify(self, method, params):
        self._send({"jsonrpc": "2.0", "method": method, "params": params})

    def close(self):
        try:
            if self.proc.poll() is None:
                self.proc.kill()
        except Exception:
            pass
        try:
            self.proc.wait(timeout=5)
        except Exception:
            pass


def require(cond, message):
    if not cond:
        raise CheckError(message)
    print(f"ok: {message}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default=None,
                        help="server binary (default: target/release/bestowen[.exe] "
                             "beside this repo, .exe on Windows)")
    parser.add_argument("--timeout", type=float, default=30.0,
                        help="per-request timeout in seconds (default 30)")
    args = parser.parse_args()

    if args.binary:
        binary = pathlib.Path(args.binary)
    else:
        exe = ".exe" if sys.platform == "win32" else ""
        binary = (pathlib.Path(__file__).resolve().parent.parent
                  / "target" / "release" / f"bestowen{exe}")
    if not binary.is_file():
        print(f"windows_lsp_check: binary not found: {binary}", file=sys.stderr)
        return 2

    failures = []
    client = None
    try:
        with tempfile.TemporaryDirectory(prefix="bestowen-windows-check-") as tmp:
            root = pathlib.Path(tmp)
            a_path = root / "a.ex"
            b_path = root / "b.ex"
            a_path.write_text(A_EX, encoding="utf-8")
            b_path.write_text(B_EX, encoding="utf-8")
            def_line = A_EX.splitlines()[1]
            def_char = def_line.index("go(")
            call_line = B_EX.splitlines()[1]
            call_char = call_line.index("go(")

            client = StdioClient([str(binary), "--stdio"], args.timeout)
            resp = client.request("initialize", {
                "processId": None,
                "rootUri": root.as_uri(),
                "capabilities": {}})
            require("error" not in resp, "initialize answered without error")
            caps = (resp.get("result") or {}).get("capabilities") or {}
            for provider in ("definitionProvider", "referencesProvider",
                             "hoverProvider", "documentSymbolProvider"):
                require(bool(caps.get(provider)),
                        f"capabilities.{provider} present")
            client.notify("initialized", {})
            for path, text in ((a_path, A_EX), (b_path, B_EX)):
                client.notify("textDocument/didOpen", {"textDocument": {
                    "uri": path.as_uri(), "languageId": "elixir",
                    "version": 1, "text": text}})

            def at(path, line, char):
                return {"textDocument": {"uri": path.as_uri()},
                        "position": {"line": line, "character": char}}

            resp = client.request(
                "textDocument/definition", at(b_path, 1, call_char))
            require("error" not in resp, "definition answered without error")
            result = resp.get("result")
            locations = result if isinstance(result, list) else [result]
            require(locations and all(isinstance(loc, dict) for loc in locations),
                    "definition returns a location")
            require(any(str(loc.get("uri", "")).endswith("a.ex")
                        for loc in locations),
                    "definition points at a.ex")

            params = at(a_path, 1, def_char)
            params["context"] = {"includeDeclaration": True}
            resp = client.request("textDocument/references", params)
            require("error" not in resp, "references answered without error")
            refs = resp.get("result")
            require(isinstance(refs, list) and len(refs) >= 1,
                    f"references returns {len(refs) if isinstance(refs, list) else refs!r} locations")

            resp = client.request("textDocument/hover", at(a_path, 1, def_char))
            require("error" not in resp, "hover answered without error")
            contents = (resp.get("result") or {}).get("contents") or {}
            value = contents.get("value") if isinstance(contents, dict) else contents
            require(isinstance(value, str) and value.strip() != "",
                    "hover returns non-empty contents")

            resp = client.request("textDocument/documentSymbol",
                                  {"textDocument": {"uri": a_path.as_uri()}})
            require("error" not in resp, "documentSymbol answered without error")
            symbols = resp.get("result")
            require(isinstance(symbols, list) and len(symbols) >= 1,
                    "documentSymbol returns symbols")
            def symbol_names(items):
                names = []
                for item in items:
                    if isinstance(item, dict):
                        names.append(item.get("name"))
                        names.extend(symbol_names(item.get("children") or []))
                return names

            names = symbol_names(symbols)
            require("go" in names, f"documentSymbol includes go (got {names})")

            resp = client.request("shutdown", None)
            require("error" not in resp and resp.get("result") is None,
                    "shutdown answered null")
            client.notify("exit", None)
            rc = client.proc.wait(timeout=10)
            require(rc == 0, f"exit rc=0 (got {rc})")
    except CheckError as exc:
        failures.append(str(exc))
    except Exception as exc:  # harness bugs must fail loudly, not pass
        failures.append(f"{type(exc).__name__}: {exc}")
    finally:
        if client is not None:
            client.close()

    for failure in failures:
        print(f"FAIL: {failure}", file=sys.stderr)
    print("windows_lsp_check: FAIL" if failures else "windows_lsp_check: PASS")
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
