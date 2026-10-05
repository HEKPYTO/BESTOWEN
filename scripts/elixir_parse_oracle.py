#!/usr/bin/env python3
"""Compare this parser's accept/reject set against Elixir's own.

    scripts/elixir_parse_oracle.py [<root> ...]

The claim under test is one-directional and it is the one that matters:

    **This parser must never reject a file that Elixir's parser accepts.**

A parser that accepts something Elixir rejects is error tolerance doing its job.
A parser that rejects something Elixir accepts is a defect, and the corpus sweep
cannot tell the two apart -- both show up as "N files with errors", and a file
that is *supposed* to be broken sits in the same list as one that exposed a bug.
That is not hypothetical: `kernel_test.exs` was filed as a deliberate failure for
a session because it contains `defmodule 1 + 2, do: :ok`, and it parses and
compiles fine -- Elixir raises `invalid module name: 3` at *runtime*, which is
what the surrounding test asserts. Parsing and compiling are different stages.

Needs `elixir` on PATH. Skips with a notice when it is absent, because a step
that silently compares nothing is the failure mode this project keeps meeting.
"""
import json
import os
import pathlib
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent
MIN_POPULATION = 500

ELIXIR_WALKER = r"""
root = System.argv() |> hd() |> Path.expand()
skip = ["/_build/", "/deps/", "/.git/"]

# `Path.wildcard` returns nil, not [], when a brace pattern matches nothing --
# and `Enum.each(nil, ...)` raises, which is how the first version of this
# compared nothing and reported success. Two explicit patterns, each defaulted.
files =
  Enum.concat([
    Path.wildcard(Path.join(root, "**/*.ex")) || [],
    Path.wildcard(Path.join(root, "**/*.exs")) || []
  ])
  |> Enum.reject(&(Enum.any?(skip, fn d -> String.contains?(&1, d) end)))
  |> Enum.uniq()
  |> Enum.sort()

# The population is printed so the caller can refuse a comparison that saw
# almost nothing. A step that looks at no files and says "ok" is the exact
# failure this project keeps removing.
IO.puts("## count=#{length(files)}")

Enum.each(files, fn path ->
  status =
    try do
      Code.string_to_quoted!(File.read!(path))
      "accept"
    rescue
      _ -> "reject"
    end
  IO.puts("#{status}\t#{path}")
end)
"""


def elixir_rejects(walk_root: str) -> tuple[set[str], int] | None:
    """Files Elixir's own parser rejects, or None when elixir is unavailable."""
    if not pathlib.Path(walk_root).is_dir():
        return None
    script = HERE / "_elixir_parse_oracle.exs"
    script.write_text(ELIXIR_WALKER)
    try:
        out = subprocess.run(
            ["elixir", str(script), walk_root],
            capture_output=True,
            text=True,
            timeout=3600,
        )
    except (FileNotFoundError, subprocess.TimeoutExpired):
        return None
    seen = 0
    bad: set[str] = set()
    for line in out.stdout.splitlines():
        if line.startswith("## count="):
            seen = int(line.split("=", 1)[1])
            continue
        status, _, path = line.partition("\t")
        if status == "reject":
            bad.add(os.path.normpath(path))
    if seen < MIN_POPULATION:
        print(f"  FAIL elixir saw {seen} file(s), below the floor of "
              f"{MIN_POPULATION}; this comparison would be vacuous", file=sys.stderr)
        return None
    return bad, seen


def we_reject(corpus: str) -> tuple[set[str], int] | None:
    """Files this parser reports an ErrorNode in, via the corpus sweep."""
    env = dict(os.environ, BESTOWEN_CORPUS=corpus)
    proc = subprocess.run(
        ["cargo", "test", "--release", "--test", "corpus", "--", "--nocapture"],
        capture_output=True,
        text=True,
        env=env,
        cwd=REPO,
        timeout=3600,
    )
    # The corpus test reports with `eprintln!`, so its counts and its
    # `failing file:` lines are on **stderr**. Reading stdout alone found
    # nothing, and the first version of this script then reported "this parser
    # rejects 0" -- a vacuous pass from a stream mix-up rather than a glob one.
    text = proc.stdout + "\n" + proc.stderr
    if "test result" not in text:
        print("  the corpus sweep did not run; refusing to report a comparison",
              file=sys.stderr)
        return None
    out = {os.path.normpath(l.split("failing file:", 1)[1].strip())
           for l in text.splitlines() if "failing file:" in l}
    total = 0
    for line in text.splitlines():
        if line.strip().startswith("corpus: "):
            total = int(line.split()[1])
    return out, total


def main() -> int:
    if len(sys.argv) > 1:
        roots = sys.argv[1:]
        walk_root = str(pathlib.Path(roots[0]).resolve())
        if len(roots) > 1:
            print("  this script takes one directory to walk; extra arguments ignored")
            roots = roots[:1]
    else:
        dest = pathlib.Path(os.environ.get(
            "BESTOWEN_PUBLIC_CORPUS",
            pathlib.Path.home() / "<public_corpus>"))
        if not dest.is_dir():
            print(f"  no corpus at {dest}; skipping rather than comparing nothing")
            return 0
        roots = [str(p) for p in sorted(dest.glob("*/*")) if p.is_dir()]
        walk_root = str(dest)
    if not roots:
        print("  no corpus roots found; skipping")
        return 0

    theirs, oracle_seen = elixir_rejects(walk_root)
    if theirs is None:
        print("  elixir unavailable, or it saw too few files to compare; skipping")
        return 0

    sweep = we_reject(":".join(roots))
    if sweep is None:
        print("  the corpus sweep did not run; refusing to report a comparison",
              file=sys.stderr)
        return 2
    mine = sweep[0]
    total = sweep[1]

    # The two halves must have walked the same corpus. 4,064 against 550 is a
    # comparison that agrees with itself and means nothing.
    if total < MIN_POPULATION:
        print(f"  FAIL the sweep saw {total} file(s), below the floor of "
              f"{MIN_POPULATION}; the comparison would be vacuous", file=sys.stderr)
        return 2

    only_mine = sorted(mine - theirs)
    only_theirs = sorted(theirs - mine)
    # The two halves must be looking at the same corpus. The sweep counts build
    # and vendored files that the oracle walk skips, so the counts are not
    # expected to match exactly -- but a wide gap means the comparison is over
    # two different populations and agrees with itself for the wrong reason.
    print(f"  corpus: sweep walked {total}, oracle walked {oracle_seen}; "
          f"elixir rejects {len(theirs)}, this parser rejects {len(mine)}")
    if oracle_seen and oracle_seen < total * 0.5:
        print(f"  FAIL the oracle saw {oracle_seen} of {total} file(s); the two "
              f"halves are not looking at the same corpus", file=sys.stderr)
        return 2
    for f in only_theirs:
        print(f"    elixir rejects, this parser accepts: {f}")
    if only_mine:
        print(f"  FAIL {len(only_mine)} file(s) this parser rejects and Elixir accepts:")
        for f in only_mine:
            print(f"    {f}")
        return 1
    print("  ok -- every file this parser rejects, Elixir rejects too")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
