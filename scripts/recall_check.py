#!/usr/bin/env python3
"""Bound `references` recall without an oracle, for qualified calls only.

    scripts/recall_check.py <corpus-root> <sites.json>

`verify_references.py` establishes precision: every position the engine reports
is a real call. This asks the other half -- how many real calls did it *miss* --
and it can, for one class, without `expert`.

A qualified call names its own target in the source: `Example.pause(x)` is a
reference to `Example.pause/1`, whatever any index believes. So for a probe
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


def main() -> int:
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    root = pathlib.Path(sys.argv[1]).resolve()
    sites = json.loads(pathlib.Path(sys.argv[2]).read_text())
    sources = {
        str(p.relative_to(root)): p.read_text(errors="replace")
        for p in list(root.rglob("*.ex")) + list(root.rglob("*.exs"))
        if not any(x in str(p) for x in ("/_build/", "/deps/", "/.muse/", "/.git/"))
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
        # `Example.Peer.Wire.frame(...)`, so keying on the full name finds
        # almost nothing. The aliases are read out of each file's own `alias`
        # lines here, as text -- deliberately not through the engine's
        # AliasTable, which would make the check agree with the thing it is
        # checking.
        def local_spellings(text: str) -> set[str]:
            out = {module}
            for line in text.split("\n"):
                m = re.match(
                    r"\s*alias\s+([A-Z][\w.]*)(?:\s*,\s*as:\s*([A-Z][\w.]*))?", line
                )
                if not m:
                    continue
                full, renamed = m.group(1), m.group(2)
                if full == module:
                    out.add(renamed or full.rsplit(".", 1)[-1])
            return out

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
            quals = sorted(local_spellings(text), key=len, reverse=True)
            pattern = re.compile(
                rf"(?<![\w.:])({'|'.join(re.escape(q) for q in quals)})\.{re.escape(name)}\("
            )
            for row, line in enumerate(text.split("\n")):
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
                    if (args + 1 if seen else 0) != want_arity:
                        continue
                    checked += 1
                    if (rel, row) not in reported:
                        missed += 1
                        print(f"  missed: {rel}:{row}: {line.strip()[:64]}")
    print(f"qualified references found in source: {checked}   not reported: {missed}")
    if checked == 0:
        print("found nothing to check; that is not a pass", file=sys.stderr)
        return 2
    return 1 if missed else 0


if __name__ == "__main__":
    raise SystemExit(main())
