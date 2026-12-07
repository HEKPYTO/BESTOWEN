#!/usr/bin/env python3
"""Does goto-definition resolve *bare* calls on real code?

    scripts/bare_call_probe.py [--library-only] corpus-root [limit]

`limit` of 0, or no argument, covers every bare call site in the tree. A cap
truncates in path order, so a capped run describes the alphabetically-first
files and nothing else -- it is a sample and has to be reported as one.

`--library-only` (or `BESTOWEN_LIBRARY_ONLY=1`) drops sites under test
paths (`test`, `tests`, `test_fixtures`) before scanning and probing, so
deliberate test-fixture calls are not production misses. Default: all files.

Candidate false negatives (a name defined in the caller's own module but
unresolved) fail unless they exactly match a reviewed entry in
`scripts/gate_exceptions.json`; classified sites are counted by category.

Bare calls are a large share of real call sites but not the majority: across the
7 corpus roots `bestowen-cli sites` counts 4,829 bare against 6,307 qualified,
43%. An earlier version of this docstring claimed 91%, from a text scan that
skipped every line beginning `def` or `defp` -- which is where most qualified
calls live -- and so overcounted bare calls as well. The engine's count is the
one to use.

The population comes from `bestowen-cli sites`, so what counts as a call site is
the engine's own `call_sites`, not a text match for `name(`. Three things are
then checked, each stronger than the last because each earlier version passed
while measuring nothing:

  1. `textDocument/definition` at every bare site, with the answer read back out
     of the source to confirm the returned line really declares that name. A
     wrong answer is a failure, not a miss.
  2. Whether the returned definition's *name* is defined in the caller's own
     module. A name defined only elsewhere is not a miss.
  3. A closed loop: `references` at one site of each function must return
     *every* sibling site of the same name and arity. Asking whether it returns
     the site it was handed only measures self-inclusion.

It is deliberately *not* a parity check: without `expert` there is nothing to
compare against. Qualified calls are not in the population -- deciding whether a
`Mod.fun` answer landed in the right module needs `as:` aliases, grouped
`alias A.B.{C, D}`, and nested `defmodule`, which is a second implementation of
alias resolution. `compare_compiler` settles that against Elixir's own compiler.

Writes nothing. Read-only over the corpus.
"""
import json
import pathlib
import re
import subprocess
import sys
import threading
import time

import probe_scope
import collections
import gate_exceptions

def _rel(root, path):
    try:
        return str(pathlib.Path(path).relative_to(root))
    except ValueError:
        return pathlib.Path(path).name


BIN = "target/release/bestowen"
CLI = "target/release/bestowen-cli"
SKIP = {"deps", "_build", "node_modules"}

def sites(root: pathlib.Path, limit: int, library_only: bool = False):
    """Bare call sites as (file, line, column, name), from the engine.

    The population comes from `bestowen-cli sites`, which uses the same
    `call_sites` the features use. A text scan for `name(` cannot tell a call
    from `attr :name, :boolean`, cannot tell a bare call from `Mod.name(`, and
    cannot tell a cons cell from a pipe -- so it put non-calls in the denominator
    and invented false negatives out of them. Asking the engine costs one process
    for the whole tree instead of one per candidate position.
    """
    listing = subprocess.run([CLI, "sites", str(root)],
                             capture_output=True, text=True)
    found = []
    skipped = 0
    qualified = 0
    for row in listing.stdout.splitlines():
        parts = row.split("\t")
        if len(parts) != 3:
            continue
        rel, position, called = parts
        if library_only and probe_scope.is_test_path(rel):
            skipped += 1
            continue
        name, _, arity = called.rpartition("/")
        # A dotted name is a qualified call. It is counted here, in the same pass
        # that builds the population, so the bare and qualified figures come from
        # one listing and cannot drift apart -- measuring them separately is how
        # two denominators ended up disagreeing.
        #
        # It is then excluded from the checks below, and only from the *module*
        # claim: deciding whether a `Mod.fun` answer landed in the right module
        # needs the caller's alias table, and `alias X.Y, as: Z`, grouped
        # `alias A.B.{C, D}` and a nested `defmodule` each rename what a name
        # means. Reimplementing that in a checker is how two copies of one rule
        # drift apart. `compare_compiler` settles module attribution against
        # Elixir's own compiler, which is the authority.
        if "." in name:
            qualified += 1
            continue
        line, col = position.split(":")
        # The cap bounds the population, not the scan: the qualified total has to
        # come from the whole listing, or a capped run prints a share taken from
        # a partial one -- the sample-reported-as-population trap.
        if limit and len(found) >= limit:
            continue
        found.append((root / rel, int(line), int(col), name, int(arity)))
    return found, qualified, skipped


def main() -> int:
    library_only, argv = probe_scope.library_only_from_args(sys.argv[1:])
    if argv[:1] == ["--selftest"]:
        return probe_scope.bare_selftest()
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

    wanted, n_qualified, skipped = sites(root, limit, library_only)
    if not wanted:
        print("no bare call sites found; nothing to probe", file=sys.stderr)
        return 2
    span = "every site in the tree" if not limit else f"capped at {limit}"
    total = len(wanted) + n_qualified
    print(f"  call sites: {n_qualified + len(wanted)} in this listing "
          f"({len(wanted)} bare probed, {n_qualified} qualified) -- {span}, "
          f"from the engine's own call-site scan")
    if library_only:
        print(f"  library-only: skipped {skipped} site(s) under test paths")
    if limit:
        print(f"  the split is PARTIAL: {len(wanted)} bare sites were probed out "
              f"of a listing holding {n_qualified} qualified ones, so no share is "
              f"reported -- a cap describes the files it reached, not the tree")
    else:
        print(f"  bare calls are {100.0 * len(wanted) / total:.1f}% of them")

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
    for path, i, col, _name, _a in wanted:
        if path in opened:
            continue
        opened.add(path)
        send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": path.as_uri(), "languageId": "elixir",
                             "version": 1,
                             "text": path.read_text(errors="replace")}}})
    for n, (path, i, col, _name, _a) in enumerate(wanted):
        send({"jsonrpc": "2.0", "id": 100 + n, "method": "textDocument/definition",
              "params": {"textDocument": {"uri": path.as_uri()},
                         "position": {"line": i, "character": col}}})

    deadline = time.time() + 600
    while len(replies) < len(wanted) + 1 and time.time() < deadline:
        time.sleep(0.01)
    time.sleep(0.3)

    # What counts as resolved is *the right target*, not "something came back".
    # A bare call answered with the wrong module or the wrong arity would pass a
    # bare "did it resolve" check, and wrong-module is the failure this project
    # has already shipped once (a grouped alias binding to a same-named module
    # elsewhere). So each answer is read back out of the source: the returned
    # line must be a definition declaring that name. It does *not* check the
    # module the definition sits in, or its arity -- a bare call answered with a
    # same-named definition from another module would pass.

    # The "no answer" bucket is only innocent if every name in it really is
    # absent from the workspace. Asserting that without checking hides real
    # false negatives in the same pile as guards and stdlib, which is how a low
    # resolution rate on a small project goes unnoticed. Split it.
    # A name defined in *another* module is not a miss. A bare `foo(` resolves
    # against the enclosing module's own defs plus its imports, so `chunk`
    # defined in module X is correctly invisible from module Y that never
    # imports it. The test is therefore same-module only: defined in the
    # caller's own module, or nowhere in this tree that could be called.
    # Segmentation is per enclosing block, not per file: a file holding several
    # modules (or, like Ecto's query/inspect.ex, several defimpl blocks and no
    # defmodule at all) must not pool their definitions. `probe_scope` also
    # knows which lines sit inside a `quote do ... end` block -- AST a macro
    # will splice into its caller, not a call this module makes -- and which
    # names an import or a `use`d macro provides. A same-block definition at
    # the call's arity is checked first and stays a miss: a local definition
    # shadows an import of the same name and arity, so an external import
    # must never hide it.
    scope = probe_scope.scan(root, library_only=library_only)

    resolved = unresolved = wrong = 0
    absent = present = external = macro = 0
    present_names = {}
    classified = collections.Counter()
    exceptions = gate_exceptions.load()
    for n, (path, i, _c, name, arity) in enumerate(wanted):
        result = (replies.get(100 + n) or {}).get("result")
        if not result:
            unresolved += 1
            # Same module only (see above): a name defined in the caller's own
            # block at this arity is a miss; a name an import or a `use`d
            # macro provides, or one called from inside a quote block, is
            # not -- its target is external or macro-generated by evidence,
            # not by assumption.
            verdict = probe_scope.classify_bare(scope, path, i, name, arity)
            if verdict == "real":
                # A candidate false negative. An exact reviewed entry in
                # gate_exceptions.json classifies this one site; anything
                # unlisted still fails the probe.
                entry = probe_scope.exception_match(
                    exceptions, "bare_probe", root, path, i + 1, _c,
                    name, arity)
                if entry is not None:
                    classified[gate_exceptions.category_of(entry)] += 1
                else:
                    present += 1
                    present_names.setdefault(name, []).append(
                        f"{_rel(root, path)}:{i+1}:{_c}/{arity}")
            elif verdict == "external":
                external += 1
            elif verdict == "macro":
                macro += 1
            else:
                absent += 1
            continue
        where = result.get("uri") or result.get("targetUri") or ""
        line = (result.get("range") or {}).get("start", {}).get("line")
        target = pathlib.Path(where.replace("file://", ""))
        checked = False
        if target.is_file() and line is not None:
            src = target.read_text(errors="replace").splitlines()
            if 0 <= line < len(src):
                defn = re.match(r"\s*def[a-z]*\s+([a-z_]\w*[?!]?)\s*(\(|[,(]|\bdo\b)", src[line])
                if defn and defn.group(1) == name:
                    checked = True
                elif defn:
                    wrong += 1
        if checked:
            resolved += 1
        else:
            wrong += 1
            shown = src[line].strip()[:60] if 0 <= line < len(src) else "?"
            if d := re.match(r"\s*def[a-z]*\s+([a-z_]\w*[?!]?)\s*(\(|[,(]|\bdo\b)", shown):
                got = d.group(1)
            else:
                got = "not a definition"
            print(f"      WRONG {name!r} called at {_rel(root, path)}:{i+1} -> "
                  f"{_rel(root, target)}:{line+1} declares {got!r}")
    pct = 100.0 * resolved / len(wanted) if wanted else 0.0
    print(f"  resolved to a definition of that name at that call site: {resolved} "
          f"({pct:.1f}%)")
    print(f"  answered with the wrong definition: {wrong}")
    print(f"  no answer: {unresolved}  -- name absent from this workspace "
          f"(guards, Kernel, stdlib): {absent}; provided by an external "
          f"import: {external}; macro-generated (quote block or use): "
          f"{macro}; name DEFINED in the caller's own module but "
          f"unresolved: {present}")
    n_classified = sum(classified.values())
    if n_classified:
        by = ", ".join(f"{c} x{n}" for c, n in sorted(classified.items()))
        print(f"  classified candidate false negatives: {n_classified} "
              f"(gate_exceptions.json: {by})")
    for nm, where in sorted(present_names.items()):
        print(f"      UNCLASSIFIED false negative {nm!r} x{len(where)} "
              f"at {', '.join(where)}")
    # Closed loop. `definition` and `references` answer different questions, so a
    # site resolving does not by itself prove the site is findable: `references`
    # asks "does this bare call mean module M", `definition` asks "what is this
    # bare call", and their bare rules are separate code paths.
    #
    # Checking that `references` returns the site it was asked about proves
    # nothing -- it echoes the cursor's own call. The test that has power asks at
    # one site of a function and requires a *different* site of the same function
    # to come back. That is the recall direction, and it is the only way to tell a
    # real index from one that simply agrees with the position it was handed.
    # Grouped by name *and arity*, because that is what `references` matches on.
    # Keying on the definition alone put `defp f(a, b \\ 1)` -- which defines
    # `f/1` and `f/2` -- in one bucket, so asking at an `f/1` site could never
    # return its `f/2` siblings and every defaulted function read as a miss.
    # The arity comes from the engine's own scan rather than a local recount.
    # A local count reads one line, so a call written across several --
    # `handle(\n  transport: fn _, _ -> ...\n)` -- looked like it took no
    # arguments, which grouped a defaulted `handle/1` with the `handle/0` sites
    # and reported half its siblings as missing. Both paths the engine exposes
    # return all seven, so the loss was entirely in here.
    groups = {}
    for n, (path, i, col, name, arity) in enumerate(wanted):
        result = (replies.get(100 + n) or {}).get("result")
        if not result:
            continue
        key = (result.get("uri") or result.get("targetUri") or "",
               (result.get("range") or {}).get("start", {}).get("line"),
               name, arity)
        groups.setdefault(key, []).append((n, path, i, col, arity))

    # `references` decides `local_module || imported` against the workspace, so a
    # site in a file that was never opened cannot be attributed and comes back
    # missing. Opening only the sampled files made this look like a recall gap
    # when it was a harness. Open everything first, then ask.
    for path in sorted(set(root.rglob("*.ex")) | set(root.rglob("*.exs"))):
        if any(pp.startswith(".") or pp in SKIP for pp in path.parts):
            continue
        if library_only and probe_scope.is_test_path(path, root):
            continue
        if path in opened:
            continue
        opened.add(path)
        send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": path.as_uri(), "languageId": "elixir",
                             "version": 1,
                             "text": path.read_text(errors="replace")}}})
    deadline_open = time.time() + 120
    while time.time() < deadline_open:
        time.sleep(0.2)
        if len(replies) >= len(wanted) + 1:
            break
    print(f"  workspace opened for the references phase: {len(opened)} files")

    multi = {k: v for k, v in groups.items() if len(v) > 1}
    if not multi:
        print("  closed loop: no function has two bare call sites in the sample, "
              "so it has no power to fail -- skipped")
        print("  Not a parity figure: without `expert` there is nothing to compare "
              "against.")
        return 1 if (wrong or present) else 0

    # References ids sit past every definition id (100 + n for n in wanted):
    # a fixed 5000 base reused ids once wanted passed 4900 sites, so later
    # replies overwrote earlier ones in `replies` and the distinct count
    # below could never reach `expected` -- a phantom 600s timeout.
    ref_base = 100 + len(wanted)
    probe_n = {}
    for key, members in multi.items():
        first = members[0]
        probe_n[first[0]] = key
        path, i, col = first[1], first[2], first[3]
        send({"jsonrpc": "2.0", "id": ref_base + first[0], "method": "textDocument/references",
              "params": {"textDocument": {"uri": path.as_uri()},
                         "position": {"line": i, "character": col},
                         "context": {"includeDeclaration": False}}})
    # The wait reports itself. A loaded host used to produce a red step whose
    # only symptom was a missing reply counted as a miss, which reads as a
    # recall failure and is not one -- so a timeout is stated as a timeout, with
    # the deadline and the shortfall, and never folded into the miss count.
    expected = len(probe_n) + len(wanted) + 1
    deadline2 = time.time() + 600
    while len(replies) < expected and time.time() < deadline2:
        time.sleep(0.01)
    waited = 600 - max(0.0, deadline2 - time.time())
    short = expected - len(replies)
    if short > 0:
        print(f"  TIMED OUT after {waited:.0f}s of a 600s deadline: "
              f"{len(replies)} of {expected} replies arrived, {short} missing")
    time.sleep(0.3)
    proc.kill()

    # Every member, not one. Asking for "at least one other site" passes a
    # function whose remaining sites were all dropped, which is precisely the
    # failure this is meant to catch -- `header(headers, "Port"),
    # header(headers, "Infohash")` share a line, and a range that merged them
    # would still satisfy "some other site came back". A group of N >= 2 has to
    # return all N-1 of its siblings, and the figure is reported per member so
    # the denominator is sites rather than groups.
    cross = 0
    singles = 0
    unanswered = 0
    members_total = 0
    for n, key in probe_n.items():
        result = (replies.get(ref_base + n) or {}).get("result") or []
        # Tracked to the column, not the line: `wait_of(gv), wait_of(tv)` is two
        # sites on one line, and keying on the line made the probe site and its
        # sibling indistinguishable -- subtracting the probe emptied the set and
        # every such function read as a miss.
        here = (wanted[n][0].as_posix(), wanted[n][1], wanted[n][3])
        others = {(q.as_posix(), i, c) for _n2, q, i, c, _a2 in multi[key]} - {here}
        seen = set()
        for r in result:
            uri = r.get("uri") or r.get("targetUri") or ""
            st = (r.get("range") or r).get("start", {})
            seen.add((pathlib.Path(uri.replace("file://", "")).as_posix(),
                      st.get("line"), st.get("character")))
        # A reply that never arrived is a harness problem, not a recall miss.
        # Counting it as a miss turns a slow run into a phantom defect, so those
        # are reported separately and excluded from the figure.
        if ref_base + n not in replies:
            unanswered += 1
            continue
        members_total += len(others)
        got = others & seen
        cross += len(got)
        singles += len(others) - len(got)
        if others - seen:
            print(f"      MISS {key[2]}/{key[3]} @ {pathlib.Path(key[0]).name}:"
                  f"{key[1]+1} -- group of {len(multi[key])}, "
                  f"{len(got)} of {len(others)} siblings returned")
            print(f"        wanted but absent: "
                  f"{sorted((q.split('/')[-1], i, c) for q, i, c in (others - seen))}")
            print(f"        engine returned: "
                  f"{sorted((u.split('/')[-1], ln, cn) for u, ln, cn in seen)}")
    # Control. The 98/98 above is only worth reading if the matching can tell two
    # sites apart at all. `header(headers, "Port"), header(headers, "Infohash")`
    # are three calls on one line, and a reference range that covered the whole
    # line would satisfy "a sibling came back" while reporting one site for
    # three. So find a group whose members share a line and require at least two
    # *distinct columns* back. If ranges were merged this fails, and the figure
    # above would have been measuring the wrong thing.
    same_line_checked = same_line_distinct = 0
    for n, key in probe_n.items():
        members = multi[key]
        by_line = {}
        for _n2, q, i, c, _a2 in members:
            by_line.setdefault((q.as_posix(), i), []).append(c)
        shared = [(file, cols) for (file, _line), cols in by_line.items() if len(cols) > 1]
        if not shared:
            continue
        same_line_checked += 1
        result = (replies.get(ref_base + n) or {}).get("result") or []
        distinct = False
        for file, cols in shared:
            seen = {
                (r.get("range") or r).get("start", {}).get("character")
                for r in result
                if pathlib.Path((r.get("uri") or r.get("targetUri") or "").replace("file://", "")).as_posix()
                == file
            }
            if len(seen & set(cols)) > 1:
                distinct = True
                break
        same_line_distinct += 1 if distinct else 0
    if same_line_checked and same_line_distinct < same_line_checked:
        print(f"  control FAILED: a group sharing one line returned a single "
              f"merged range ({same_line_distinct}/{same_line_checked}) -- the "
              f"match cannot separate two sites on one line")
        return 1
    if same_line_checked:
        print(f"  control: {same_line_checked} group(s) share a line; "
              f"{same_line_distinct} returned distinct columns, so the match "
              f"can separate two calls on one line")

    pct3 = 100.0 * cross / members_total if members_total else 0.0
    print(f"  closed loop: functions with 2+ bare sites: {len(multi)}; "
          f"of their {members_total} sibling sites, `references` returned "
          f"{cross} ({pct3:.1f}%), missed {singles}")
    if unanswered:
        print(f"  {unanswered} of {len(probe_n)} probes never answered and are "
              f"excluded from the figure above, not counted as misses")
    print("  Not a parity figure: without `expert` there is nothing to compare "
          "against.")
    return 1 if (wrong or singles or unanswered or present) else 0


if __name__ == "__main__":
    raise SystemExit(main())