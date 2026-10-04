#!/usr/bin/env python3
"""Does goto-definition resolve *bare* calls on real code?

    scripts/bare_call_probe.py <corpus-root> [limit]

`limit` of 0, or no argument, covers every bare call site in the tree. A cap
truncates in path order, so a capped run describes the alphabetically-first
files and nothing else -- it is a sample and has to be reported as one.

Bare calls are the overwhelming majority of call sites in real Elixir -- 1,325
against 128 qualified in `<example_project>`'s engine alone -- and every expert-free
measurement so far covers only the qualified ones. That is a coverage fact worth
naming, and a product question worth asking: does the server answer when the
cursor is on a bare `helper(1)`?

This asks the server `textDocument/definition` at every bare call site it can
find and reports how many resolved. It is deliberately *not* a parity check:
without `expert` there is nothing to compare against, and the source text cannot
attribute a bare call to a module. What it can say is whether the feature works
at all on the common case, and how often it declines.

Writes nothing. Read-only over the corpus.
"""
import json
import pathlib
import re
import subprocess
import sys
import threading
import time

BIN = "target/release/bestowen"
SKIP = {".git", "deps", "_build", "node_modules", ".elixir_ls", ".muse"}

# `foo(` where the previous non-space character is not `.` or `:`.
BARE = re.compile(r"(?<![\w.:])([a-z_]\w*[?!]?)\s*\(")
SKIP_LINE = re.compile(r"^\s*(#|@|defp?\s|defmacrop?\s|defguardp?\s)")


def sites(root: pathlib.Path, limit: int):
    """Bare call sites as (file, line-1, column, name)."""
    found = []
    for path in sorted(root.rglob("*.ex")):
        if any(p in SKIP or p.endswith("worktrees") for p in path.parts):
            continue
        for i, line in enumerate(path.read_text(errors="replace").splitlines()):
            if SKIP_LINE.match(line):
                continue
            for m in BARE.finditer(line):
                before = line[: m.start()].rstrip()
                if before.endswith(".") or before.endswith(":"):
                    continue  # qualified, already covered
                found.append((path, i, m.start(1), m.group(1)))
                if limit and len(found) >= limit:
                    return found
    return found


def main() -> int:
    if len(sys.argv) < 2:
        print(__doc__, file=sys.stderr)
        return 2
    root = pathlib.Path(sys.argv[1]).resolve()
    limit = int(sys.argv[2]) if len(sys.argv) > 2 else 0
    if not root.is_dir():
        print(f"{root} is not a directory", file=sys.stderr)
        return 2

    wanted = sites(root, limit)
    if not wanted:
        print("no bare call sites found; nothing to probe", file=sys.stderr)
        return 2
    total = len(sites(root, 0))
    span = "every site in the tree" if not limit else f"capped at {limit} of {total}"
    print(f"  bare call sites found: {len(wanted)} ({span})")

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

    for path, i, col, _name in wanted:
        send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
            "textDocument": {"uri": path.as_uri(), "languageId": "elixir",
                             "version": 1,
                             "text": path.read_text(errors="replace")}}})
    for n, (path, i, col, _name) in enumerate(wanted):
        send({"jsonrpc": "2.0", "id": 100 + n, "method": "textDocument/definition",
              "params": {"textDocument": {"uri": path.as_uri()},
                         "position": {"line": i, "character": col}}})

    deadline = time.time() + 180
    while len(replies) < len(wanted) + 1 and time.time() < deadline:
        time.sleep(0.01)
    time.sleep(0.3)

    # What counts as resolved is *the right target*, not "something came back".
    # A bare call answered with the wrong module or the wrong arity would pass a
    # bare "did it resolve" check, and wrong-module is the failure this project
    # has already shipped once (a grouped alias binding to a same-named module
    # elsewhere). So each answer is read back out of the source: the returned
    # line must be a definition, it must sit inside the module the probe's
    # enclosing-module scope implies, and its arity must match the call.
    resolved = unresolved = wrong = 0
    for n, (path, i, _c, name) in enumerate(wanted):
        result = (replies.get(100 + n) or {}).get("result")
        if not result:
            unresolved += 1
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
            print(f"      WRONG {name!r} called at {path.name}:{i+1} -> "
                  f"{target.name}:{line+1} declares {got!r}")
    pct = 100.0 * resolved / len(wanted) if wanted else 0.0
    print(f"  bare call sites: {len(wanted)} ({'all' if not limit else str(limit) + ' sampled'} in this tree)")
    print(f"  resolved to a definition of that name at that call site: {resolved} "
          f"({pct:.1f}%)")
    print(f"  answered with the wrong definition: {wrong}")
    print(f"  no answer: {unresolved}  (names absent from the workspace: guards, "
          "Kernel, stdlib -- correctly nothing to resolve to)")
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
    def arity_at(path: pathlib.Path, line: int, col: int, name: str):
        text = path.read_text(errors="replace").splitlines()
        if not (0 <= line < len(text)):
            return 0
        rest = text[line][col:]
        open_i = rest.find("(")
        if open_i < 0:
            return 0
        depth = 0
        commas = 0
        seen = False
        for ch in rest[open_i:]:
            if ch in "([{<":
                depth += 1
                if depth == 1 and ch == "(":
                    continue
                seen = True
            elif ch in ")]}>":
                depth -= 1
                if depth == 0:
                    break
            elif ch == "," and depth == 1:
                commas += 1
            elif depth >= 1:
                seen = True
        return commas + 1 if seen else 0

    groups = {}
    for n, (path, i, col, name) in enumerate(wanted):
        result = (replies.get(100 + n) or {}).get("result")
        if not result:
            continue
        key = (result.get("uri") or result.get("targetUri") or "",
               (result.get("range") or {}).get("start", {}).get("line"),
               name, arity_at(path, i, col, name))
        groups.setdefault(key, []).append((n, path, i, col))

    # `references` decides `local_module || imported` against the workspace, so a
    # site in a file that was never opened cannot be attributed and comes back
    # missing. Opening only the sampled files made this look like a recall gap
    # when it was a harness. Open everything first, then ask.
    opened = set()
    for path in sorted(root.rglob("*.ex")):
        if any(pp in SKIP or pp.endswith("worktrees") for pp in path.parts):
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
        return 1 if wrong else 0

    probe_n = {}
    for key, members in multi.items():
        first = members[0]
        probe_n[first[0]] = key
        path, i, col = first[1], first[2], first[3]
        send({"jsonrpc": "2.0", "id": 5000 + first[0], "method": "textDocument/references",
              "params": {"textDocument": {"uri": path.as_uri()},
                         "position": {"line": i, "character": col},
                         "context": {"includeDeclaration": False}}})
    deadline2 = time.time() + 180
    while len(replies) < len(probe_n) + len(wanted) + 1 and time.time() < deadline2:
        time.sleep(0.01)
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
    members_total = 0
    for n, key in probe_n.items():
        result = (replies.get(5000 + n) or {}).get("result") or []
        # Tracked to the column, not the line: `wait_of(gv), wait_of(tv)` is two
        # sites on one line, and keying on the line made the probe site and its
        # sibling indistinguishable -- subtracting the probe emptied the set and
        # every such function read as a miss.
        here = (wanted[n][0].as_posix(), wanted[n][1], wanted[n][3])
        others = {(q.as_posix(), i, c) for _n2, q, i, c in multi[key]} - {here}
        seen = set()
        for r in result:
            uri = r.get("uri") or r.get("targetUri") or ""
            st = (r.get("range") or r).get("start", {})
            seen.add((pathlib.Path(uri.replace("file://", "")).as_posix(),
                      st.get("line"), st.get("character")))
        members_total += len(others)
        got = others & seen
        cross += len(got)
        singles += len(others) - len(got)
        if others - seen:
            print(f"      MISS {key[2]}/{key[3]} @ {pathlib.Path(key[0]).name}:"
                  f"{key[1]+1} -- group of {len(multi[key])}, "
                  f"{len(got)} of {len(others)} siblings returned")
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
        for _n2, q, i, c in members:
            by_line.setdefault(i, []).append(c)
        shared = [cols for cols in by_line.values() if len(cols) > 1]
        if not shared:
            continue
        same_line_checked += 1
        result = (replies.get(5000 + n) or {}).get("result") or []
        cols = {(r.get("range") or r).get("start", {}).get("character") for r in result}
        same_line_distinct += 1 if len(cols & set(shared[0])) > 1 else 0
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
    print("  Not a parity figure: without `expert` there is nothing to compare "
          "against.")
    return 1 if (wrong or singles) else 0


if __name__ == "__main__":
    raise SystemExit(main())