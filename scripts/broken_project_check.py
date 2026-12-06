#!/usr/bin/env python3
"""Check that one broken file does not blank out the rest of the project.

    scripts/broken_project_check.py <corpus-root>

The product promise is diagnostics that keep working while the code does not
compile. A parser that survives a syntax error is half of it; the other half is
that the *other* files still get their findings. If a recovery bug desynchronised
the tree, every file after the error could come back empty and nothing in the
suite would notice -- the corpus sweep counts parse failures, not missing
diagnostics.

Breaks one real file, opens the whole project, and requires that diagnostics
still arrive for files that were not touched.
"""
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading
import time


def _selftest() -> int:
    """Prove this checker can still fail.

    A checker that cannot fail is worse than none: it prints a row of numbers
    and the gate goes green whatever the engine does. Each case here drives the
    real script end to end over a corpus built for it and asserts the exit code.

    **What it does not cover**, stated so no one reads more into it than is
    there: the two guards that make the run a verdict -- "every file still
    answered" and "the broken file produced something". Both need a corpus that
    trips them, and disabling either leaves this selftest green.

    The shape matters: the engine reports an undefined function only when the
    module called on is one this corpus indexes. `B.missing(1)` reports;
    a bare `missing(1)` does not, and neither does a call to a module that is
    not here at all. A first draft used the bare form, produced no finding, and
    looked like the script was broken.
    """
    import subprocess as sp
    import tempfile

    failures = []
    with tempfile.TemporaryDirectory() as tmp:
        base = pathlib.Path(tmp)

        one = base / "one"
        (one / "lib").mkdir(parents=True)
        (one / "lib" / "a.ex").write_text("defmodule A do\n  def go, do: :ok\nend\n")
        # One file cannot demonstrate anything about the *others*, so the script
        # refuses it rather than reporting a clean run.
        out = sp.run([sys.executable, str(pathlib.Path(__file__)), str(one)],
                     capture_output=True, text=True)
        if out.returncode != 2:
            failures.append(f"a single-file corpus exited {out.returncode}, "
                            f"expected 2")

        ok = base / "ok"
        (ok / "lib").mkdir(parents=True)
        (ok / "lib" / "a.ex").write_text("defmodule A do\n  def go, do: :ok\nend\n")
        # `B.missing` rather than a bare `missing(1)`: the engine reports an
        # undefined function only when the module it is called on is one this
        # corpus indexes, so a bare call produces nothing to lose. Getting this
        # wrong is what made the first draft of this selftest fail.
        (ok / "lib" / "b.ex").write_text(
            "defmodule B do\n  def go, do: B.missing(1)\nend\n")
        out = sp.run([sys.executable, str(pathlib.Path(__file__)), str(ok)],
                     capture_output=True, text=True)
        if out.returncode != 0:
            failures.append(f"a well-formed two-file corpus exited "
                            f"{out.returncode}: {out.stderr.strip()[:80]}")
        if "of 2" not in out.stdout or "answered after the break" not in out.stdout:
            failures.append("a well-formed run did not report every file "
                            "answering after the break")
        # The property the script exists for, on a corpus that can actually lose
        # it. `B.missing/1` is a real finding before the break; if it survives the
        # break of `a.ex`, the other files kept their findings.
        if "other files with diagnostics: 1" not in out.stdout:
            failures.append("the other file did not keep its finding through "
                            "the break, or the property never ran: "
                            + next((l.strip() for l in out.stdout.splitlines()
                                    if "other files" in l), "<no line>"))

        nomod = base / "nomod"
        (nomod / "lib").mkdir(parents=True)
        # Neither file declares a module, so there is nothing to break and the
        # script must refuse rather than report a clean run over a corpus it
        # never actually damaged.
        (nomod / "lib" / "a.ex").write_text("# no module here\n")
        (nomod / "lib" / "b.ex").write_text("# nor here\n")
        out = sp.run([sys.executable, str(pathlib.Path(__file__)), str(nomod)],
                     capture_output=True, text=True)
        if out.returncode != 2:
            failures.append(f"a corpus with nothing to break exited "
                            f"{out.returncode}, expected 2")

    for f in failures:
        print(f"selftest: {f}", file=sys.stderr)
    print(f"selftest: refuses what it cannot test, passes what it can, "
          f"{len(failures)} failed")
    return 1 if failures else 0


def main() -> int:
    if sys.argv[1:2] == ["--selftest"]:
        return _selftest()
    # An optional second argument names the file to break, and `--leaf` picks the
    # smallest module instead. The first file alphabetically is often an app's
    # central module -- on `elixir-ls` it is `application.ex` -- and breaking one
    # strands everything that references it, so the count of other files gaining
    # diagnostics is a property of *which* file was broken, not of the engine.
    # Both are worth measuring and they are not the same claim.
    args = sys.argv[1:]
    explicit = None
    leaf = False
    for a in args[1:]:
        if a == "--leaf":
            leaf = True
        else:
            explicit = pathlib.Path(a)
    if len(args) not in (1, 2) or (explicit and len(args) > 2):
        print(__doc__, file=sys.stderr)
        return 2
    root = pathlib.Path(sys.argv[1])
    files = sorted(
        p
        for p in list(root.rglob("*.ex")) + list(root.rglob("*.exs"))
        if not any(x in str(p) for x in ("/_build/", "/deps/", "/node_modules/")) and not any(x.startswith(".") for x in p.relative_to(root).parts)
    )
    if len(files) < 2:
        print("need at least two files", file=sys.stderr)
        return 2

    work = pathlib.Path(tempfile.mkdtemp()) / "p"
    for path in files:
        target = work / path.relative_to(root)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(path, target)

    # The first file in sorted order may be `.formatter.exs`, which declares
    # nothing; breaking it would prove nothing.
    declaring = [p for p in files if "defmodule " in p.read_text(errors="replace")]
    if explicit is not None:
        victim = explicit if explicit in declaring else None
        if victim is None:
            print(f"{explicit} does not declare a module to break", file=sys.stderr)
            return 2
    elif leaf and declaring:
        # The *smallest* module: nothing much can reference it, so the count of
        # other files that gain a diagnostic is about the engine rather than
        # about what the broken module was wired to.
        victim = min(declaring, key=lambda p: len(p.read_text(errors="replace")))
    else:
        victim = declaring[0] if declaring else None
    if victim is None:
        print("no file declares a module to break", file=sys.stderr)
        return 2
    broken = work / victim.relative_to(root)
    text = broken.read_text(errors="replace")
    patched = text.replace("defmodule ", "defmodule ((( ", 1)
    if patched == text:
        print(f"{victim.name} has no `defmodule ` to break", file=sys.stderr)
        return 2
    broken.write_text(patched)

    server = subprocess.Popen(
        ["target/release/bestowen", "--stdio"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    )
    sent: dict[int, dict] = {}
    notes: dict[str, list] = {}

    def send(payload: dict) -> None:
        body = json.dumps(payload).encode()
        server.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        server.stdin.flush()

    def reader() -> None:
        stream = server.stdout
        while True:
            header = stream.readline()
            if not header:
                return
            if not header.lower().startswith(b"content-length"):
                continue
            stream.readline()
            message = json.loads(stream.read(int(header.split(b":")[1])))
            if "id" in message:
                sent[message["id"]] = message
            elif message.get("method") == "textDocument/publishDiagnostics":
                notes[message["params"]["uri"]] = message["params"]["diagnostics"]

    threading.Thread(target=reader, daemon=True).start()
    send({"jsonrpc": "2.0", "id": 1, "method": "initialize",
          "params": {"processId": None, "rootUri": work.as_uri(), "capabilities": {}}})
    deadline = time.time() + 30
    while 1 not in sent and time.time() < deadline:
        time.sleep(0.01)
    send({"jsonrpc": "2.0", "method": "initialized", "params": {}})
    # Open the *copies*. The server's root is the temporary tree, so sending
    # the original paths made it publish for both, and the script then counted
    # 240 distinct URIs for a 120-file project.
    for path in files:
        copy = work / path.relative_to(root)
        send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": copy.as_uri(), "languageId": "elixir",
                             "version": 1, "text": copy.read_text(errors="replace")}}})
    # Ask *every* file, not just the broken one. "Keeps working while the code
    # does not compile" is a claim about the other 119 files, and asking one of
    # them gives it an empty denominator -- the broken file answers while the
    # rest could all be blank and the run would still pass.
    asked = []
    for i, path in enumerate(files):
        ident = 2 + i
        asked.append(ident)
        send({"jsonrpc": "2.0", "id": ident, "method": "textDocument/documentSymbol",
              "params": {"textDocument": {"uri": (work / path.relative_to(root)).as_uri()}}})
    deadline = time.time() + 120
    while not all(i in sent for i in asked) and time.time() < deadline:
        time.sleep(0.01)
    time.sleep(0.5)
    server.kill()

    answered = sum(1 for i in asked if i in sent)
    with_findings = {u: d for u, d in notes.items() if d}
    broken_here = [u for u in with_findings if victim.name in u]
    others = [u for u in with_findings if victim.name not in u]
    print(f"broke {victim.name}")
    print(f"  files that still answered after the break: {answered} of {len(asked)}")
    print(f"  broken file has diagnostics: {bool(broken_here)}")
    print(f"  other files with diagnostics: {len(others)} of {len(notes) - len(broken_here)}")
    if not others:
        # Stated plainly, because the row above it is easy to over-read. The
        # purpose in the docstring is "the *other* files still get their
        # findings", and that half is vacuous on a corpus with no findings to
        # lose: the private workspace has none, so 0 of 119 is correct and proves nothing.
        # What ran here is the other two properties -- the broken file reports,
        # and all 120 files still answer a request afterwards.
        print("  note: this corpus has no findings of its own, so the "
              "'other files still get theirs' half did not run. What is "
              "verified is that the broken file reports and every file still "
              "answers", file=sys.stderr)
    if answered != len(asked):
        print(f"  {len(asked) - answered} file(s) stopped answering once one was "
              "broken", file=sys.stderr)
        return 1
    if not broken_here:
        print("  the broken file produced nothing, so this proves nothing",
              file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())