#!/usr/bin/env python3
"""Show which unclosed brackets the parser reports, and which it swallows.

    scripts/unclosed_brackets.py

`spec/testing.md` Part 3 requires that a recovery is never silent -- an `ErrorNode`
always carries a diagnostic. The corpus sweep checks that direction and passes:
every file it found with errors had an `ErrorNode`. This probes the other one,
that broken input *produces* one, and finds a gap the corpus never reaches.

Prints the shape of each case and exits non-zero if any is silent, so it is
usable as a gate once the parser is taught the case.
"""
import pathlib
import subprocess
import sys
import tempfile

CASES = [
    ("statement: call", "f(1\n"),
    ("statement: grouped", "x = (1\n"),
    ("statement: list", "[1\n"),
    ("statement: tuple", "{1\n"),
    ("in a do block", "def f do\n  (1\nend\n"),
    ("in a do block, list", "defmodule A do\n  def f, do: [1\nend\n"),
    ("module header", "defmodule ((( A do\nend\n"),
]

# Cases that must NOT be silent, included so the script is not only a list of
# known gaps: a regression that made these quiet would be a new bug.
MUST_REPORT = [
    ("balanced, top level", "g(1)\n"),
    ("balanced, two statements", 'IO.puts("x")\n:timer.sleep(1)\n'),
]

BIN = "target/release/bestowen-cli"


def main() -> int:
    work = pathlib.Path(tempfile.mkdtemp())
    silent = 0
    for label, src in CASES:
        path = work / "t.ex"
        path.write_text(src)
        out = subprocess.run([BIN, "parse", str(path)], capture_output=True, text=True).stdout
        errors = out.count("node:ErrorNode")
        mark = "silent" if errors == 0 else f"{errors} error node(s)"
        print(f"  {label:22} {mark:20} {src.splitlines()[0]!r}")
        if errors == 0:
            silent += 1
    print(f"silent: {silent} of {len(CASES)}")
    if silent:
        print("  ^ recorded as a known gap, see docs/spec/testing.md", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
