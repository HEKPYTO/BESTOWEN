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
import shutil
import tempfile

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent
MIN_POPULATION = 500

ELIXIR_WALKER = r"""
root = System.argv() |> hd() |> Path.expand()
# The skip list mirrors tests/corpus.rs exactly. Matching semantics, not just
# this corpus's layout, is what keeps the two halves on one universe.
skip = ~w(.git deps _build node_modules .elixir_ls)

# Two traps here, both of which made this script compare nothing and report
# success while doing it:
#
#   * `Path.wildcard/2` returns nil, not [], on a brace pattern that matches
#     nothing -- and `Enum.each(nil, ...)` raises. Two patterns, each defaulted.
#   * `Path.wildcard/2` defaults to `match_dot: false`, so it silently dropped
#     every file under a dot-directory: 41 of them, mostly `.formatter.exs`,
#     plus all of `.github/single-file-samples/`. That is why this walker saw
#     4,064 while the Rust sweep saw 4,106.
files =
  Enum.concat([
    Path.wildcard(Path.join(root, "**/*.ex"), match_dot: true) || [],
    Path.wildcard(Path.join(root, "**/*.exs"), match_dot: true) || []
  ])
  |> Enum.uniq()
  |> Enum.reject(fn path ->
    path
    |> Path.split()
    |> Enum.any?(&(&1 in skip))
  end)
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
    # The walker is generated, so it goes in a temp dir. Writing it into
    # scripts/ left an untracked file in a directory whose every other entry is
    # hand-written, one `git add -A` away from the packaged file count and
    # another `check_readme_claims` failure.
    tmp = tempfile.mkdtemp(prefix="bestowen-oracle-")
    try:
        script = pathlib.Path(tmp) / "walk.exs"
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
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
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
        corpus_env = os.environ.get("BESTOWEN_PUBLIC_CORPUS", "")
        if not corpus_env:
            print("  BESTOWEN_PUBLIC_CORPUS unset; skipping rather than comparing nothing")
            print("  fetch with: BESTOWEN_PUBLIC_CORPUS=/path/to/public_corpus "
                  "scripts/fetch_public_corpus.sh")
            return 0
        dest = pathlib.Path(corpus_env)
        if not dest.is_dir():
            print(f"  no corpus at {dest}; skipping rather than comparing nothing")
            print("  fetch with: BESTOWEN_PUBLIC_CORPUS=" + str(dest) +
                  " scripts/fetch_public_corpus.sh")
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
    # Both sides skip the same five directories and the oracle walks dotfiles,
    # so the counts must be **equal**. When they are not, the comparison is over
    # two different populations and agrees with itself for the wrong reason.
    print(f"  corpus: sweep walked {total}, oracle walked {oracle_seen}; "
          f"elixir rejects {len(theirs)}, this parser rejects {len(mine)}")
    if oracle_seen != total:
        print(f"  FAIL the two walks cover different file sets ({oracle_seen} vs "
              f"{total})", file=sys.stderr)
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
