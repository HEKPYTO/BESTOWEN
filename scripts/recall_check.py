#!/usr/bin/env python3
"""Bound `references` recall without an oracle, for qualified calls only.

    scripts/recall_check.py <corpus-root> <sites.json>
    scripts/recall_check.py --selftest

`verify_references.py` establishes precision: every position the engine reports
is a real call. This asks the other half -- how many real calls did it *miss* --
and it can, for one class, without `expert`.

A qualified call names its own target in the source: `Peer.pause(x)` is a
reference to `Peer.pause/1`, whatever any index believes. So for a probe
targeted at `Some.Module.fun/arity`, every occurrence of
`Module.fun(` in the corpus is a reference the engine is obliged to report.

The measure is therefore exact for qualified calls and blind to bare ones, which
are counted nowhere here rather than counted wrong. A bare `fun(` could belong
to any module, and attributing it would manufacture misses.

Exits non-zero when qualified references were found and any were missed, so it
is usable as a gate.
"""
import json
import pathlib
import re
import subprocess
import sys

BIN = "target/release/bestowen-cli"


def strip_typespecs(text: str) -> str:
    """Blank `@type`/`@spec`/`@callback` bodies; they are not call sites."""
    out: list[str] = []
    block_indent: int | None = None
    for line in text.splitlines():
        stripped = line.strip()
        if block_indent is not None:
            if stripped and len(line) - len(line.lstrip()) <= block_indent:
                block_indent = None
            else:
                out.append("")
                continue
        if re.match(r"\s*@(?:type|typep|opaque|spec|callback|macrocallback)\b", line):
            block_indent = len(line) - len(line.lstrip())
            out.append("")
            continue
        out.append(line)
    return "\n".join(out)


def code_only(text: str) -> str:
    out = list(text)

    def blank(i: int) -> None:
        if out[i] != "\n":
            out[i] = " "

    i = 0
    while i != len(text):
        if text[i] == "#":
            while i != len(text) and text[i] != "\n":
                blank(i)
                i += 1
            continue
        heredoc = text[i:i + 3] if text[i:i + 3] in ('"""', "'''") else None
        if heredoc or text[i] in "\"'":
            quote = heredoc or text[i]
            for _ in quote:
                blank(i)
                i += 1
            while i != len(text):
                if text[i] == "\\":
                    blank(i)
                    i += 1
                    if i != len(text):
                        blank(i)
                        i += 1
                    continue
                if text.startswith(quote, i):
                    for _ in quote:
                        blank(i)
                        i += 1
                    break
                blank(i)
                i += 1
            continue
        i += 1
    return "".join(out)


def selftest() -> int:
    """The per-module scoping, on a fixture built to break a file-wide map.

    One file, two modules. Only the first aliases `Tool`; both then write
    `T.run(v, v)`. A file-wide alias map counts both and invents a reference
    that does not exist -- the check would then demand an answer nobody
    reported and call it a miss.
    """
    import tempfile

    root = pathlib.Path(tempfile.mkdtemp()) / "p"
    (root / "lib").mkdir(parents=True)
    (root / "lib/tool.ex").write_text("defmodule Tool do\n  def run(a, b), do: a\nend\n")
    caller = (
        "defmodule First do\n  alias Tool, as: T\n  def go(v), do: T.run(v, v)\nend\n"
        "defmodule Second do\n  def go(v), do: T.run(v, v)\nend\n"
    )
    (root / "lib/caller.ex").write_text(caller)
    rows = caller.split("\n")
    col = rows[2].index("T.run(") + len("T.")
    sites = root / "sites.json"
    sites.write_text(json.dumps({"probes": [
        {"id": "p", "file": "lib/caller.ex", "line": 2, "char": col,
         "target": "Tool.run/2"}
    ]}))
    def run(root_arg, sites_arg):
        return subprocess.run([sys.executable, __file__, str(root_arg), str(sites_arg)],
                              capture_output=True, text=True)

    # Every check runs, so one failure does not hide the rest in CI output.
    failed = 0

    out = run(root, sites)
    got = out.stdout.strip()
    print(got)
    if "found in source: 1" not in got:
        print("selftest: the alias leaked across modules", file=sys.stderr)
        failed += 1

    nc_root = pathlib.Path(tempfile.mkdtemp()) / "nc"
    (nc_root / "lib").mkdir(parents=True)
    (nc_root / "lib/tool.ex").write_text("defmodule Tool do\n  def run(a, b), do: a\nend\n")
    nc = (
        "defmodule Caller do\n"
        "  alias Tool, as: T\n"
        "  @doc \"\"\"\n"
        "  iex> T.run(v, v)\n"
        "  \"\"\"\n"
        "  def go(v) do\n"
        "    # T.run(v, v)\n"
        "    x = \"T.run(v, v)\"\n"
        "    T.run(v, v)\n"
        "  end\n"
        "end\n"
    )
    (nc_root / "lib/caller.ex").write_text(nc)
    nc_col = nc.split("\n")[8].index("T.run(") + len("T.")
    nc_sites = root / "nc_sites.json"
    nc_sites.write_text(json.dumps({"probes": [
        {"id": "p", "file": "lib/caller.ex", "line": 8, "char": nc_col,
         "target": "Tool.run/2"}
    ]}))
    nc_got = run(nc_root, nc_sites).stdout.strip()
    print(nc_got)
    if "found in source: 1" not in nc_got or "not reported: 0" not in nc_got:
        print("selftest: a comment or string call was counted", file=sys.stderr)
        failed += 1

    # And the vacuous guard this script also carries: finding nothing must not
    # read as a pass. Without this assertion the self-test above would still be
    # green with the guard disabled.
    empty = root / "empty.json"
    empty.write_text(json.dumps({"probes": []}))
    guard = run(root, empty)
    if guard.returncode != 2 or "found nothing" not in guard.stderr:
        print(
            f"selftest: an empty corpus exited {guard.returncode}, expected 2",
            file=sys.stderr,
        )
        failed += 1

    if failed:
        print(f"selftest: {failed} check(s) failed", file=sys.stderr)
    return 1 if failed else 0


def main() -> int:
    if sys.argv[1:2] == ["--selftest"]:
        return selftest()
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    root = pathlib.Path(sys.argv[1]).resolve()
    sites = json.loads(pathlib.Path(sys.argv[2]).read_text())
    sources = {
        str(p.relative_to(root)): p.read_text(errors="replace")
        for p in list(root.rglob("*.ex")) + list(root.rglob("*.exs"))
        if not any(x in str(p) for x in ("/_build/", "/deps/", "/node_modules/")) and not any(x.startswith(".") for x in p.relative_to(root).parts)
    }
    # Every qualified spelling of a module, longest first so `A.B.C` wins over `C`.
    checked = missed = 0
    for probe in sites["probes"]:
        target = probe.get("target")
        if not target:
            continue
        module, rest = target.rsplit(".", 1)
        name, arity = rest.split("/")
        # The full module name, and every *file-local* spelling of it.
        #
        # Real code writes `Wire.frame(...)`, not
        # `Peer.Wire.frame(...)`, so keying on the full name finds
        # almost nothing. The aliases are read out of each file's own `alias`
        # lines here, as text -- deliberately not through the engine's
        # AliasTable, which would make the check agree with the thing it is
        # checking.
        def spellings_by_line(text: str) -> list[set[str]]:
            """Spellings of `module` visible at each line, per calling module.

            Scoped **per module**, not per file: `alias A.B` inside one
            `defmodule` does not apply to a sibling module in the same file, and
            a file-wide map invents expected calls that are not real -- turning
            a recall check into a machine for manufacturing misses.

            Aliases belong to the *calling* module and apply to the lines after
            them inside it, so this walks the file once, tracking the module
            each line sits in and the aliases that module has accumulated.
            """
            rows: list[set[str]] = []
            owner: str | None = None
            top_indent: int | None = None
            seen: dict[str, set[str]] = {}
            for line in text.split("\n"):
                indent = len(line) - len(line.lstrip())
                opening = re.match(r"\s*defmodule\s+([A-Z][\w.]*)", line)
                if opening and (top_indent is None or indent <= top_indent):
                    owner, top_indent = opening.group(1), indent
                    seen.setdefault(owner, {module})
                elif re.match(r"\s*end\s*$", line) and owner is not None and indent == top_indent:
                    owner, top_indent = None, None
                if owner is None:
                    rows.append(set())
                    continue
                m = re.match(
                    r"\s*alias\s+([A-Z][\w.]*)(?:\s*,\s*as:\s*([A-Z][\w.]*))?", line
                )
                if m and m.group(1) == module:
                    seen[owner].add(m.group(2) or m.group(1).rsplit(".", 1)[-1])
                rows.append(set(seen.get(owner, {module})))
            return rows

        found = subprocess.run(
            [BIN, "references", str(root),
             f"{probe['file']}:{probe['line']}:{probe['char']}", "--json"],
            capture_output=True, text=True,
        )
        if found.returncode != 0:
            continue
        reported = {
            (h["file"], h["line"]) for h in json.loads(found.stdout or "[]")
        }
        want_arity = int(arity)
        for rel, text in sources.items():
            clean = strip_typespecs(code_only(text))
            rows = spellings_by_line(clean)
            original = text.split("\n")
            for row, line in enumerate(clean.split("\n")):
                quals = sorted(rows[row], key=len, reverse=True)
                if not quals:
                    continue
                pattern = re.compile(
                    rf"(?<![\w.:])({'|'.join(re.escape(q) for q in quals)})"
                    rf"\.{re.escape(name)}\("
                )
                for m in pattern.finditer(line):
                    open_at = m.end() - 1
                    depth, args, seen, i = 0, 0, False, open_at
                    while i < len(line):
                        c = line[i]
                        if c in "([{<":
                            depth += 1
                        elif c in ")]}>":
                            depth -= 1
                            if depth == 0:
                                break
                        elif depth == 1:
                            if c == ",":
                                args += 1
                            elif not c.isspace():
                                seen = True
                        i += 1
                    if depth != 0:
                        continue
                    if (args + 1 if seen else 0) != want_arity:
                        continue
                    checked += 1
                    if (rel, row) not in reported:
                        missed += 1
                        print(f"  missed: {rel}:{row}: {original[row].strip()[:64]}")
    print(f"qualified references found in source: {checked}   not reported: {missed}")
    if checked == 0:
        print("found nothing to check; that is not a pass", file=sys.stderr)
        return 2
    return 1 if missed else 0


if __name__ == "__main__":
    raise SystemExit(main())
