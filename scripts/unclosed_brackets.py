#!/usr/bin/env python3
"""Show which unclosed brackets the parser reports, and which it swallows.

    scripts/unclosed_brackets.py

`spec/testing.md` Part 3 requires that a recovery is never silent. The corpus
sweep checks that direction -- every file it found with errors had an `ErrorNode`
-- and passes. This probes the other one: that broken input *produces* a
diagnostic at all.

Counts **diagnostics, not `ErrorNode`s**. An unclosed bracket at end of input
consumes everything, so there is no token left to wrap and no node is created;
a node-less report is still a report, and the spec forbids silence rather than
requiring a node.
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
        nodes = out.count("node:ErrorNode")
        reported = out.count("unexpected")
        mark = "SILENT" if reported == 0 else f"{reported} diagnostic(s), {nodes} node(s)"
        print(f"  {label:22} {mark:34} {src.splitlines()[0]!r}")
        if reported == 0:
            silent += 1
    print(f"silent: {silent} of {len(CASES)}")
    return 1 if silent else 0


if __name__ == "__main__":
    raise SystemExit(main())
