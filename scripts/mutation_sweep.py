#!/usr/bin/env python3
"""Break a real file by mangling only its code, and require a complaint.

    scripts/mutation_sweep.py <file> [--tokens N]

Deleting a character from a string or a comment is not a syntax error --
`"BEP 3 pee"` is still a string, `# a note` is still a comment -- so a sweep
over raw offsets measures the mutation, not the parser, and reports a mass of
false alarms. An earlier version of this script did exactly that and claimed 67
silent failures out of 86, every one of them inside a heredoc.

So the offsets come from the token stream instead: `bestowen-cli parse` prints
every token with its text, and only keywords are touched. Deleting one character
from `defmodule`, `end`, `do` or `def` is *guaranteed* to break the file, which
is what makes silence a defect rather than a shrug. Identifiers are deliberately
excluded: `encode` becomes `encod` and still compiles.

Counts diagnostics, not `ErrorNode`s: a mutation that eats the file's last
character leaves nothing to wrap, and a node-less report is still a report.

Prints the silent count and exits non-zero if any survived, so it is a gate.
"""
import argparse
import json
import pathlib
import re
import subprocess
import sys
import tempfile

BIN = "target/release/bestowen-cli"

KEYWORDS = ("defmodule", "defp", "defmacro", "defmacrop", "defguard", "defguardp",
            "defdelegate", "defexception", "defstruct", "def", "end", "do")

TOKEN = re.compile(r'^token:(\w+) "(.*)"$')


def parse_tree(path: pathlib.Path) -> str:
    return subprocess.run([BIN, "parse", str(path)], capture_output=True,
                          text=True).stdout


def diagnostics(path: pathlib.Path) -> int:
    out = parse_tree(path)
    return out.count("unexpected") + out.count("unterminated")


def code_offsets(tree: str, src: str) -> list[tuple[int, str]]:
    """Source offsets of identifier and keyword tokens, in source order.

    The tree dump carries no offsets and has more lines than the source, so
    counting dump lines puts offsets past the end of the file -- deleting there
    truncates rather than breaks, and every one of those reads as "silent".
    Tokens are emitted in source order, so they are matched against the source
    with a cursor that only moves forward.
    """
    found: list[tuple[int, str]] = []
    cursor = 0
    for raw in tree.split("\n"):
        m = TOKEN.match(raw.lstrip())
        if not m:
            continue
        # Keywords only. Deleting a character from `encode` leaves `encod`,
        # which is a perfectly good identifier and a file that still compiles --
        # so mangling identifiers measures nothing. A keyword is structural:
        # removing a character from `end` or `defmodule` cannot leave valid
        # Elixir behind.
        if m.group(2) not in KEYWORDS:
            continue
        text = m.group(2)
        at = src.find(text, cursor)
        if at == -1:
            continue
        found.append((at, text))
        cursor = at + len(text)
    return found


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("file")
    ap.add_argument("--tokens", type=int, default=60,
                    help="how many keyword tokens to mangle")
    args = ap.parse_args()

    src = pathlib.Path(args.file).read_text(errors="replace")
    if not src:
        print("empty file", file=sys.stderr)
        return 2
    base = diagnostics(pathlib.Path(args.file))
    print(f"{args.file}: {len(src)} chars, {base} diagnostic(s) as written")

    tokens = code_offsets(parse_tree(pathlib.Path(args.file)), src)
    print(f"keyword tokens: {len(tokens)}")
    if not tokens:
        print("no code tokens found; refusing to report a rate", file=sys.stderr)
        return 2
    step = max(1, len(tokens) // max(1, args.tokens))
    chosen = tokens[::step][: args.tokens]

    work = pathlib.Path(tempfile.mkdtemp()) / "mutant.ex"
    silent = []
    for offset, text in chosen:
        work.write_text(src[:offset] + src[offset + 1:])
        if diagnostics(work) == 0:
            silent.append((offset, text, src[max(0, offset - 24):offset + 12].replace("\n", " ")))
    print(f"keywords mangled: {len(chosen)}   silent: {len(silent)}")
    for offset, text, context in silent[:12]:
        print(f"  offset {offset} in {text!r}: ...{context}...")
    return 1 if silent else 0


if __name__ == "__main__":
    raise SystemExit(main())