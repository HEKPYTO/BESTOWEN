#!/usr/bin/env python3
"""Does goto-definition resolve *qualified* calls on real code?

    scripts/qualified_call_probe.py [--library-only] corpus-root [limit]

The bare-call half of this is `bare_call_probe.py`, and it found three real
defects across 4,829 sites. Qualified calls are the larger half -- 6,307 against
4,829 -- and only 17 had ever been checked, so the sweep that pays was left
pointed at the smaller share.

This asks `textDocument/definition` at every `Mod.fun(...)` the engine's own
`call_sites` reports, and reads each answer back out of the source to confirm the
returned line really declares `fun`.

`--library-only` (or `BESTOWEN_LIBRARY_ONLY=1`) drops sites under test
paths (`test`, `tests`, `test_fixtures`) before scanning and probing, so
deliberate test-fixture calls are not production misses. Default: all files.

Candidate false negatives (the qualifier is defined here but the call stays
unresolved) fail unless they exactly match a reviewed entry in
`scripts/gate_exceptions.json`; classified sites are counted by category.

**What it deliberately does not check.** Whether the answer landed in the right
*module*. `alias X.Y, as: Z` and `alias A.B.{C, D}` both rename what a name
means, and a nested `defmodule` changes which module a line belongs to, so a
text oracle cannot decide it. Reimplementing alias resolution in a checker is
how two copies of one rule drift apart. `compare_compiler` settles module
attribution against Elixir's own compiler, which is the authority; this covers
the half that needs no authority at all.

Not a parity check: without `expert` there is nothing to compare against.
"""
import json
import pathlib
import re
import subprocess
import sys
import threading
import time

from recall_check import code_only

import probe_scope
import collections
import gate_exceptions

BIN = "target/release/bestowen"
CLI = "target/release/bestowen-cli"
# `def`, `defp`, `defmacro`, `defmacrop`, `defguard`, `defguardp`, `defdelegate`,
# each in four headless shapes: `def f(a)`, `def f a, do:`, `def f, do:` and
# `def f do`. Matching only the first scored correct answers as wrong.
DEF = re.compile(r"\s*def[a-z]*\s+([a-z_]\w*[?!]?)\s*(\(|[,(]|\bdo\b)")


def qualified_sites(root: pathlib.Path, limit: int, library_only: bool = False):
    """`Mod.fun` call sites as (file, line, column, name, qualifier)."""
    listing = subprocess.run([CLI, "sites", str(root)],
                             capture_output=True, text=True)
    found = []
    skipped = 0
    for row in listing.stdout.splitlines():
        parts = row.split("\t")
        if len(parts) != 3:
            continue
        rel, position, called = parts
        name, _, arity = called.rpartition("/")
        if "." not in name:
            continue
        qualifier, _, name = name.rpartition(".")
        if library_only and probe_scope.is_test_path(rel):
            skipped += 1
            continue
        line, col = position.split(":")
        found.append((root / rel, int(line), int(col), name, qualifier,
                      int(arity)))
        if limit and len(found) >= limit:
            break
    return found, skipped


def macro_modules(root: pathlib.Path, defined, library_only: bool = False):
    """Modules whose bodies are `use <Macro>` -- where functions get injected.

    `use Ecto.Repo` gives a module `get/2`, `insert!/2` and `transaction/1`
    that appear in no file, so a call into one cannot resolve without macro
    expansion. Detected by the `use` in the module's own body, which is what
    distinguishes an injected function from one that was deleted.
    """
    out = set()
    for m in sorted(list(root.rglob("*.ex")) + list(root.rglob("*.exs"))):
        if library_only and probe_scope.is_test_path(m, root):
            continue
        try:
            text = m.read_text(errors="replace")
        except OSError:
            continue
        text = code_only(text)
        stack: list[tuple[int, str]] = []
        for line in text.splitlines():
            if not line.strip():
                continue
            indent = len(line) - len(line.lstrip())
            if re.match(r"end\b", line.lstrip()):
                while stack and indent <= stack[-1][0]:
                    stack.pop()
                continue
            module = re.match(r"\s*defmodule\s+([A-Z][\w.]*)", line)
            if module:
                name = module.group(1)
                parent = stack[-1][1] if stack else ""
                if "." not in name and parent:
                    name = f"{parent}.{name}"
                stack.append((indent, name))
                continue
            if stack and re.match(r"\s*use\s+[A-Z]", line) \
                    and indent <= stack[-1][0] + 2:
                out.add(stack[-1][1])
    return out & defined


def main() -> int:
    library_only, argv = probe_scope.library_only_from_args(sys.argv[1:])
    if argv[:1] == ["--selftest"]:
        return probe_scope.qualified_selftest()
    if not argv:
        print(__doc__, file=sys.stderr)
        return 2
    root = pathlib.Path(argv[0]).resolve()
    limit = int(argv[1]) if len(argv) > 1 else 0
    if not root.is_dir():
        print(f"{root} is not a directory", file=sys.stderr)
        return 2
    scope_note = ("library-only (test/, tests/, test_fixtures/ skipped)"
                  if library_only else "all files")
    print(f"  probe scope: {scope_note}")

    wanted, skipped = qualified_sites(root, limit, library_only)
    if not wanted:
        print("no qualified call sites found; nothing to probe", file=sys.stderr)
        return 2
    span = "every site in the tree" if not limit else f"capped at {limit}"
    print(f"  qualified call sites: {len(wanted)} ({span}, from the engine's own "
          f"call-site scan)")
    if library_only:
        print(f"  library-only: skipped {skipped} site(s) under test paths")

    proc = subprocess.Popen([BIN, "--stdio"], stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)

    def frame(o):
        b = json.dumps(o).encode()
        return b"Content-Length: %d\r\n\r\n" % len(b) + b

    def send(o):
        proc.stdin.write(frame(o))
        proc.stdin.flush()

    replies: dict[int, dict] = {}

    def reader():
        while True:
            try:
                line = proc.stdout.readline()
                if line in (b"\r\n", b"\n", b""):
                    return
                headers = {}
                while line not in (b"\r\n", b"\n", b""):
                    k, _, v = line.decode().partition(":")
                    headers[k.strip().lower()] = v.strip()
                    line = proc.stdout.readline()
                n = int(headers.get("content-length", 0))
                msg = json.loads(proc.stdout.read(n)) if n else {}
                if "id" in msg:
                    replies[msg["id"]] = msg
            except Exception:
                return

    threading.Thread(target=reader, daemon=True).start()
    send({"jsonrpc": "2.0", "id": 1, "method": "initialize",
          "params": {"rootUri": root.as_uri(), "capabilities": {}}})
    send({"jsonrpc": "2.0", "method": "initialized", "params": {}})
    opened = set()
    for path, i, _c, _n, _q, _a in wanted:
        if path in opened:
            continue
        opened.add(path)
        send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": path.as_uri(), "languageId": "elixir",
                             "version": 1,
                             "text": path.read_text(errors="replace")}}})
    for n, (path, i, col, _name, _q, _a) in enumerate(wanted):
        send({"jsonrpc": "2.0", "id": 100 + n, "method": "textDocument/definition",
              "params": {"textDocument": {"uri": path.as_uri()},
                         "position": {"line": i, "character": col}}})

    expected = len(wanted) + 1
    deadline = time.time() + 600
    while len(replies) < expected and time.time() < deadline:
        time.sleep(0.01)
    short = expected - len(replies)
    if short > 0:
        print(f"  TIMED OUT: {len(replies)} of {expected} replies arrived, "
              f"{short} missing")
    time.sleep(0.3)

    # The split, which is the part that finds defects. A flat "no answer" bucket
    # cannot tell a call into stdlib from a call into a module sitting right
    # there in the corpus, and the second is the grouped-alias class -- the one
    # the bare sweep's equivalent split exposed all three of its defects with.
    # Which modules exist here is read from the source, not the engine index:
    # the index is the thing under test, so using it as the oracle for
    # "defined here" lets an indexing miss reclassify itself as external.
    # `probe_scope` segments each file and records, per module, the defs,
    # types and generation mechanisms (`use`, `defexception`, `defrecord`,
    # `def unquote(...)` in a loop, `function_from_string`) that explain an
    # unresolved call without a written definition.
    scope = probe_scope.scan(root, library_only=library_only)
    defined = set(scope.modules)
    injected_modules = macro_modules(root, defined, library_only)

    aliases: dict[pathlib.Path, dict[str, str]] = {}

    def alias_map(path):
        """`alias X.Y, as: Z` and `alias X.{A, B}` -> {short: full}."""
        if path in aliases:
            return aliases[path]
        out = {}
        try:
            text = path.read_text(errors="replace")
        except OSError:
            text = ""
        for m in re.finditer(r"^\s*alias\s+([\w.]+)\s*(?:,\s*as:\s*(\w+))?", text, re.M):
            full, short = m.group(1), m.group(2)
            out[short or full.rsplit(".", 1)[-1]] = full
        for m in re.finditer(r"^\s*alias\s+([\w.]+)\.\{([^}]*)\}", text, re.M):
            base, group = m.group(1), m.group(2)
            for part in group.split(","):
                name = part.strip()
                if name:
                    out[name] = f"{base}.{name}"
        aliases[path] = out
        return out

    resolved = unresolved = wrong = unanswered = 0
    here = 0
    absent = 0
    injected_here = 0
    compiler_here = 0
    type_here = 0
    here_names = {}
    classified = collections.Counter()
    exceptions = gate_exceptions.load()
    for n, (path, i, _c, name, qualifier, arity) in enumerate(wanted):
        if 100 + n not in replies:
            unanswered += 1
            continue
        result = (replies.get(100 + n) or {}).get("result")
        if not result:
            unresolved += 1
            # Alias first, then the written-out name, then Elixir's own
            # relative expansion (`Diff` inside `Phoenix.LiveView` can mean
            # `Phoenix.LiveView.Diff` with no alias at all). Never a bare
            # last-segment match: `Application` written with no alias and no
            # enclosing module match is stdlib, not a same-named module here.
            # A textual def in the target module is checked before every
            # generation mechanism, so none of them can hide a real miss.
            verdict = probe_scope.classify_qualified(
                scope, path, i, name, qualifier, arity, alias_map(path),
                injected_modules)
            if verdict == "real":
                # A candidate false negative. An exact reviewed entry in
                # gate_exceptions.json classifies this one site; anything
                # unlisted still fails the probe.
                entry = probe_scope.exception_match(
                    exceptions, "qualified_probe", root, path, i + 1, _c,
                    f"{qualifier}.{name}", arity)
                if entry is not None:
                    classified[gate_exceptions.category_of(entry)] += 1
                else:
                    here += 1
                    here_names.setdefault(f"{qualifier}.{name}", []).append(
                        f"{_rel(path, root)}:{i+1}:{_c}/{arity}")
            elif verdict == "macro":
                injected_here += 1
            elif verdict == "compiler":
                compiler_here += 1
            elif verdict == "type":
                type_here += 1
            else:
                absent += 1
            continue
        where = result.get("uri") or result.get("targetUri") or ""
        line = (result.get("range") or {}).get("start", {}).get("line")
        target = pathlib.Path(where.replace("file://", ""))
        ok = False
        shown = "?"
        if target.is_file() and line is not None:
            src = target.read_text(errors="replace").splitlines()
            if 0 <= line < len(src):
                shown = src[line].strip()[:56]
                d = DEF.match(src[line])
                ok = bool(d and d.group(1) == name)
        if ok:
            resolved += 1
        else:
            wrong += 1
            if wrong <= 8:
                print(f"      WRONG {qualifier}.{name} at "
                      f"{_rel(path, root)}:{i+1} -> {shown!r}")
    # The closed loop, the same one the bare probe runs. `definition` and
    # `references` answer different questions, so a call resolving does not by
    # itself prove the site is findable. For every function called qualified from
    # two or more places, `references` at one site must return *every* sibling of
    # the same name and arity -- asking only for "an" other site would pass a
    # function whose remaining sites were all dropped, and asking whether the site
    # it was handed comes back measures nothing but self-inclusion.
    groups = {}
    for n, (path, i, _c, name, qualifier, arity) in enumerate(wanted):
        result = (replies.get(100 + n) or {}).get("result")
        if not result:
            continue
        key = (result.get("uri") or result.get("targetUri") or "",
               (result.get("range") or {}).get("start", {}).get("line"),
               name, arity)
        groups.setdefault(key, []).append((n, path, i, qualifier, _c))

    multi = {k: v for k, v in groups.items() if len(v) > 1}
    # Past every definition id (100 + n): a fixed 5000 base reused ids once
    # wanted passed 4900 sites, making the distinct reply count below
    # unreachable -- see bare_call_probe.
    ref_base = 100 + len(wanted)
    probes = {}
    for key, members in multi.items():
        first = members[0]
        probes[first[0]] = key
        path, i, _q, col = first[1], first[2], first[3], first[4]
        send({"jsonrpc": "2.0", "id": ref_base + first[0],
              "method": "textDocument/references",
              "params": {"textDocument": {"uri": path.as_uri()},
                         "position": {"line": i, "character": col},
                         "context": {"includeDeclaration": False}}})
    if probes:
        want = len(probes) + len(wanted) + 1
        dl = time.time() + 600
        while len(replies) < want and time.time() < dl:
            time.sleep(0.01)
        time.sleep(0.3)
    proc.kill()

    siblings = returned = 0
    missed = 0
    for n, key in probes.items():
        if ref_base + n not in replies:
            continue
        out = (replies.get(ref_base + n) or {}).get("result") or []
        seen = set()
        for r in out:
            st = (r.get("range") or r).get("start", {})
            seen.add((pathlib.Path((r.get("uri") or "")
                                 .replace("file://", "")).as_posix(),
                      st.get("line"), st.get("character")))
        probe_site = multi[key][0]
        others = {(m[1].as_posix(), m[2], m[4]) for m in multi[key]}
        here_pos = (probe_site[1].as_posix(), probe_site[2], probe_site[4])
        others.discard(here_pos)
        siblings += len(others)
        returned += len(others & seen)
        missed += len(others - seen)

    pct = 100.0 * resolved / len(wanted) if wanted else 0.0
    print(f"  resolved to a definition of that name: {resolved} ({pct:.1f}%)")
    print(f"  answered with the wrong definition: {wrong}")
    print(f"  no answer: {unresolved}  -- qualifier not a module this corpus "
          f"defines (external, mostly): {absent}; qualifier IS defined here "
          f"and the function is macro-generated, needing expansion: "
          f"{injected_here}; compiler-generated (__info__/module_info/"
          f"__struct__): {compiler_here}; a type reference, not a call: "
          f"{type_here}; qualifier defined here and still unresolved "
          f"(no written def, no generation evidence): {here}")
    n_classified = sum(classified.values())
    if n_classified:
        by = ", ".join(f"{c} x{n}" for c, n in sorted(classified.items()))
        print(f"  classified candidate false negatives: {n_classified} "
              f"(gate_exceptions.json: {by})")
    for k, where in sorted(here_names.items()):
        print(f"      UNCLASSIFIED CANDIDATE FALSE NEGATIVE {k} "
              f"at {', '.join(where)}")
    if unanswered:
        print(f"  no reply before the deadline, excluded: {unanswered}")
    if probes:
        pct_sib = 100.0 * returned / siblings if siblings else 0.0
        print(f"  closed loop: functions called qualified from 2+ sites: "
              f"{len(multi)}; of their {siblings} sibling sites, `references` "
              f"returned {returned} ({pct_sib:.1f}%), missed {missed}")
    print("  The returned definition's *module* is not checked; "
          "`compare_compiler` owns that, against Elixir's own compiler.")
    return 1 if (wrong or unanswered or here or missed) else 0


def _rel(path, root):
    try:
        return str(pathlib.Path(path).relative_to(root))
    except ValueError:
        return str(path)


if __name__ == "__main__":
    raise SystemExit(main())