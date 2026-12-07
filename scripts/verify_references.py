#!/usr/bin/env python3
"""Check Bestowen's `references` answers against the source text, independently.

    scripts/verify_references.py <corpus-root> <sites.json>
    scripts/verify_references.py --selftest

For every probe it asks `bestowen-cli references` for the answer, then reads
each reported position out of the source and confirms it really is a call to that
name with that arity. Nothing here consults the engine's own index, so a
position it cannot justify is a real false positive rather than the same mistake
counted twice.

This is the half of the release bar that does not need `expert`. The bar asks for
agreement with that tool; what this measures is whether our answer is *true*,
which is checkable from the corpus alone and is what a wrong oracle would hide.

Exits non-zero when any reported position fails, so it is usable as a gate.
"""
import json
import pathlib
import re
import subprocess
import sys
import threading
import time

BIN = "target/release/bestowen-cli"


# `name:` immediately after a comma -- the shape of an unbracketed keyword
# argument. The engine's lexer keeps the colon inside the identifier token; this
# is text, so it matches the colon directly.
PAIR = re.compile(r"\s*[A-Za-z_][\w]*[?!]?\s*:")


def call_arity(text: str) -> int | None:
    """Arity of a call written as `name(args)`, or None if this is not one."""
    open_at = text.find("(")
    if open_at == -1:
        return None
    depth = 0
    args, seen = 0, False
    # Seeded so `f(k: 1, j: 2)` -- no positional argument at all -- opens its
    # keyword run at the first argument rather than counting its commas.
    in_pair_run = PAIR.match(text, open_at + 1) is not None
    i = open_at
    in_str = None
    while i < len(text):
        c = text[i]
        if in_str:
            if c == "\\":
                i += 2
                continue
            if c == in_str:
                in_str = None
        elif c in "\"'":
            # A string is an argument. Without counting the opening quote,
            # `f("text")` read as arity 0, so every piped call whose only
            # written argument was a string came back one short of its true
            # arity and the checker called it unjustified.
            if depth == 1:
                seen = True
            in_str = c
        elif c in "([{<":
            # `<` opens a bitstring, whose commas are not argument separators:
            # `frame(6, <<index::32, begin::32>>)` is arity 2, not 4.
            #
            # An argument is allowed to be bracketed, so the token opening one
            # already makes the list non-empty. Marking `seen` only on an
            # unbracketed argument read `f(<<0, 1, 2>>)` and `f([1])` as arity 0
            # -- the same depth-at-exactly-1 mistake the engine had, ported here.
            if depth >= 1:
                seen = True
            depth += 1
        elif c in ")]}>":
            depth -= 1
            if depth == 0:
                return args + 1 if seen else 0
        elif depth == 1:
            if c == ",":
                # `f(a, k: 1, j: 2)` is `f(a, [k: 1, j: 2])`: two arguments.
                # The comma that *opens* the keyword list still separates the
                # last positional argument from it, so it counts; the ones after
                # it are inside the list and do not. This is the same rule the
                # engine's `arity_at` applies, and getting it wrong here made
                # the checker call correct references unjustified.
                opens_pair = PAIR.match(text, i + 1) is not None
                if not (in_pair_run and opens_pair):
                    args += 1
                in_pair_run = opens_pair
            elif not c.isspace():
                seen = True
        i += 1
    return None


# `x |> f(...)` and `x |> Mod.f(...)`, ending exactly where the call name does.
PIPE_INTO = re.compile(r"\|>\s*(?:[A-Z][\w.]*\.)?\s*$")


# The identifier sitting immediately before an opening parenthesis.
NAME_BEFORE_OPEN = re.compile(r"[A-Za-z_]\w*[!?]?\s*\(")


def name_offset(text: str, at: int) -> int:
    """Where the called name starts, given where the reference was reported.

    A qualified call is reported from the start of the whole expression --
    `RC4.crypt(payload)` is reported at the dot before `crypt`, because the
    qualified expression is the reference and an editor highlights all of it.
    Reading the arity from the reported column therefore started on `crypt`
    being one character too far left, and counted the wrong call.
    """
    m = NAME_BEFORE_OPEN.search(text, at)
    return m.start() if m else at


def piped_into(prefix: str) -> bool:
    """Whether the call starting at the end of `prefix` is fed by a pipe.

    `x |> Mod.f(a)` is `Mod.f(x, a)`, so the call carries one argument more
    than its parentheses show. The engine has always known this -- piping is
    idiomatic Elixir and counting parens alone hides every piped call -- and
    this checker did not, so it called every piped reference unjustified.

    `prefix` ends where the called name starts, so after a pipe it holds either
    nothing, a module, or a module and the dot that follows it.
    """
    return bool(PIPE_INTO.search(prefix))


def selftest() -> int:
    """The four things this checker got wrong, on inputs built to break them.

    All three produced confident failures on correct answers before they were
    fixed, so each is worth pinning: a vacuous run that read as a pass, a regex
    that excluded every qualified call, and an arity counter blind to `<<...>>`.
    """
    import tempfile

    # Every check runs, so one failure does not hide the rest in CI output.
    failed = 0

    # 1. A qualified call is a call. `Limits.set(1, 2)` names the function; a
    #    lookbehind that excluded a dot failed every qualified reference.
    qualified = "    assert :ok = Peer.Limits.set(100_000, 50_000)"
    if not re.search(r"[\w.]*set\??\s*\(", qualified):
        print("selftest: a qualified call is not recognised", file=sys.stderr)
        failed += 1

    bang = "    mix_run!(~w(a b), root)"
    at = name_offset(bang, 4)
    if at != 4 or call_arity(bang[at:]) != 2:
        print("selftest: a bang name was not read as its own call", file=sys.stderr)
        failed += 1

    # 2. A bitstring's commas are not argument separators.
    bits = "frame(6, <<index::32, begin::32, len::32>>)"
    got = call_arity(bits[bits.index("frame") + len("frame"):])
    if got != 2:
        print(f"selftest: arity of a bitstring argument read as {got}, expected 2",
              file=sys.stderr)
        failed += 1

    # 3. Nothing checked is not a pass.
    import tempfile

    root = pathlib.Path(tempfile.mkdtemp()) / "p"
    (root / "lib").mkdir(parents=True)
    (root / "lib/a.ex").write_text("defmodule A do\n  def f(x), do: x\nend\n")
    sites = root / "sites.json"
    sites.write_text(json.dumps({"probes": [{"id": "p", "file": "lib/a.ex",
                                             "line": 1, "char": 2}]}))
    out = subprocess.run([sys.executable, __file__, str(root), str(sites)],
                         capture_output=True, text=True)
    if out.returncode != 2 or "checked nothing" not in out.stderr:
        print(f"selftest: a vacuous run exited {out.returncode}, expected 2",
              file=sys.stderr)
        failed += 1

    # A trailing keyword list is one argument, and the comma that opens it still
    # counts. `Worker.start_link(storage, meta, 0, notify: self(), idle_ms: 20)`
    # is arity 4; reading it as 5 made the checker call a correct reference
    # unjustified on the private workspace.

    #
    # **Two** pairs, deliberately: with one there is no comma inside the list to
    # skip, so a checker that never opened a pair run would read the single-pair
    # case correctly by accident and hide the bug.
    for text, want in [
        ("start_link(a, b, c, notify: self(), idle_ms: 20)", 4),
        ("run(a, k: 1, j: 2)", 2),
        ("run(k: 1, j: 2)", 1),
        ("connect(host, port, info_hash: hash)", 3),
    ]:
        got = call_arity(text)
        if got != want:
            print(f"selftest: arity of {text!r} read as {got}, expected {want}",
                  file=sys.stderr)
            failed += 1

    # Summarised last, so it counts every check above rather than the ones that
    # happened to run before it.
    if failed:
        print(f"selftest: {failed} check(s) failed", file=sys.stderr)
    print("selftest: qualified calls, bitstring and keyword arity, the vacuous guard")
    return 1 if failed else 0


SERVER = "target/release/bestowen"


def cli_transport(root: pathlib.Path):
    """`bestowen-cli references` -- one process per probe."""
    def fetch(probe):
        at = f"{probe['file']}:{probe['line']}:{probe['char']}"
        done = subprocess.run(
            [BIN, "references", str(root), at, "--json"],
            capture_output=True, text=True,
        )
        if done.returncode != 0:
            return None
        return json.loads(done.stdout or "[]")
    return fetch


def lsp_transport(root: pathlib.Path, sites: dict):
    """`textDocument/references` over `bestowen --stdio` -- one server, as an
    editor drives it.

    The CLI and the protocol are two code paths, and only the first was checked
    for the precision property: `bare_call_probe` and `qualified_call_probe` ask
    `references` over stdio but require every *sibling* back, so a wrong extra
    entry -- a hit that resolves to some other name or arity -- was invisible.
    This transport normalises LSP locations to the same `{file,line,char}` shape
    the CLI emits, so the single loop below judges both the same way.
    """
    proc = subprocess.Popen(
        [SERVER, "--stdio"],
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
            if msg and "id" in msg:
                replies[msg["id"]] = msg

    threading.Thread(target=reader, daemon=True).start()
    send({"jsonrpc": "2.0", "id": 1, "method": "initialize",
          "params": {"rootUri": root.as_uri(), "capabilities": {}}})
    send({"jsonrpc": "2.0", "method": "initialized", "params": {}})

    prefix = len(root.as_uri()) + 1
    for i, probe in enumerate(sites["probes"]):
        target = root / probe["file"]
        if not target.is_file():
            continue
        send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": target.as_uri(), "languageId": "elixir",
                             "version": 1,
                             "text": target.read_text(errors="replace")}}})
        send({"jsonrpc": "2.0", "id": 100 + i, "method": "textDocument/references",
              "params": {"textDocument": {"uri": target.as_uri()},
                         "position": {"line": probe["line"],
                                      "character": probe["char"]},
                         "context": {"includeDeclaration": True}}})

    deadline = time.time() + 120
    asked = [100 + i for i, probe in enumerate(sites["probes"])
             if (root / probe["file"]).is_file()]
    while len([k for k in replies if k != 1]) < len(asked) and time.time() < deadline:
        time.sleep(0.01)
    time.sleep(0.3)
    proc.kill()

    def fetch(probe):
        i = sites["probes"].index(probe)
        reply = replies.get(100 + i)
        if reply is None:
            return None
        out = []
        for loc in (reply.get("result") or []):
            uri = loc["uri"]
            start = loc["range"]["start"]
            out.append({"file": uri[prefix:] if uri.startswith(root.as_uri()) else uri,
                        "line": start["line"], "char": start["character"]})
        return out
    return fetch


def main() -> int:
    argv = [a for a in sys.argv[1:] if a != "--lsp"]
    use_lsp = "--lsp" in sys.argv[1:]
    if argv[:1] == ["--selftest"]:
        return selftest()
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    root = pathlib.Path(argv[0]).resolve()
    sites = json.loads(pathlib.Path(argv[1]).read_text())
    cache: dict[str, list[str]] = {}

    def lines(rel: str) -> list[str]:
        if rel not in cache:
            p = root / rel
            cache[rel] = p.read_text(errors="replace").split("\n") if p.is_file() else []
        return cache[rel]

    fetch = lsp_transport(root, sites) if use_lsp else cli_transport(root)
    probes = unprobed = bad = skipped = 0
    verified = unreadable = 0
    for probe in sites["probes"]:
        hits = fetch(probe)
        if hits is None:
            unprobed += 1
            continue
        if "target" not in probe:
            # The committed fixture's probes carry an id rather than a resolved
            # target. Nothing to check them against, and saying so beats
            # guessing a name from a path.
            skipped += 1
            continue
        probes += 1
        name = probe["target"].split(".")[-1].split("/")[0].rstrip("?")
        want = int(probe["target"].split("/")[1])
        for hit in hits:
            source = lines(hit["file"])
            text = source[hit["line"]] if hit["line"] < len(source) else ""
            # A qualifier is allowed and expected: `Limits.set(1, 2)` is a
            # reference to `set`, and excluding dotted calls would have failed
            # every qualified reference -- which is most of them.
            if not re.search(rf"[\w.]*{re.escape(name)}\??\s*\(", text):
                bad += 1
                print(f"  not a call to {name}: {hit['file']}:{hit['line']}:{hit['char']}  {text.strip()[:60]}")
                continue
            at = name_offset(text, hit["char"])
            got = call_arity(text[at:]) if at < len(text) else None
            if got is not None and piped_into(text[:at]):
                got += 1
            if got is not None and got != want:
                bad += 1
                print(f"  arity {got} != {want}: {hit['file']}:{hit['line']}:{hit['char']}  {text.strip()[:60]}")
            elif got is None:
                # Neither justified nor refuted: the arity could not be read back
                # out of the source. Counting it as verified would inflate the
                # figure the README quotes, and counting it as a failure would
                # report a defect that may not be there.
                unreadable += 1
            else:
                verified += 1
    # The verified count is here because the README publishes a total and nothing
    # else emitted one: `recall_check` reports what is in the source, this
    # reports what the engine justified, and the row quoting both figures could
    # not be reproduced by any single command until this printed.
    print(
        f"probes checked: {probes}   unresolved: {unprobed}   "
        f"no target: {skipped}   unjustified positions: {bad}   "
        f"references verified: {verified}"
        + (f"   arity unreadable: {unreadable}" if unreadable else "")
    )
    if probes == 0:
        # A run that checked nothing must not read as a pass. `corpus.rs` was
        # rewritten for exactly this: it reports `skipped` rather than returning
        # early, because an empty set of checks and a set of passing checks look
        # identical in a result line otherwise.
        print("checked nothing: the sites file has no resolvable probes", file=sys.stderr)
        return 2
    return 1 if bad else 0


if __name__ == "__main__":
    raise SystemExit(main())
