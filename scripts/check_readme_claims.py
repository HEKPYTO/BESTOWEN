#!/usr/bin/env python3
"""Assert that the README's derived figures still match what the engine reports.

    scripts/check_readme_claims.py <corpus-root>[:<corpus-root>...] [umbrella]
    scripts/check_readme_claims.py --selftest

Every stale claim found in this project so far was prose holding a number that
some script already produces: a corpus of "299 files" when the corpus held 296,
"five checkers" when there were nine, a "91%" share that a later, engine-based
count put at 43%. None of them failed anything. A sentence does not go stale
loudly -- it just stops being true while still reading confidently, and the only
detector is re-measuring, which nobody does on the day.

So this re-derives each figure from the tool that owns it and asserts the README
still quotes it. When the corpus moves and the prose does not, the gate goes red
instead of the README quietly lying.

It checks *counts the engine derives*, not timings and not historical figures.
A row marked as taken on a corpus that no longer exists is deliberately left
alone: restating it would be the error, not the fix.

A second population is passed explicitly rather than derived. The owner's
`<example_project>` umbrella holds 120 files while `<example_project>/apps/engine` inside it holds
117, and four rows quote the umbrella; summing the seven projects cannot recover
it, so it arrives as a second argument.

Exits non-zero when the README and the engine disagree, or when no corpus is
given -- an empty check is not a pass.
"""
import json
import pathlib
import re
import subprocess
import sys

CLI = "target/release/bestowen-cli"
CI = pathlib.Path(__file__).resolve().parent / "ci.sh"
README = pathlib.Path(__file__).resolve().parent.parent / "README.md"

# The nine corpus-driven checkers, named once. ci.sh's header carries the same
# list and it went stale twice, so the count is compared against the steps that
# actually run rather than against a number typed into the README.
CHECKERS = {
    "compare_compiler", "zero_findings", "verify_definition", "verify_hover",
    "verify_document_symbol", "recall_check", "verify_references",
    "unclosed_brackets", "bare_call_probe", "check_readme_claims",
    "broken_project_check", "qualified_call_probe", "protocol_robustness",
}


# Timing instruments, not gates. Both need a sites file and a quiet host, and
# both produce a median rather than a verdict, so neither belongs in a gate that
# must be reproducible on a loaded machine. Their README rows say so. Naming
# them here rather than weakening the check is the point: an exemption with a
# reason is reviewable, a missing step is invisible.
NOT_STEPS = {"edit_profile", "measure_lsp", "elixir_parse_oracle"}

def _same(quoted, value) -> bool:
    """Compare a README figure with an engine figure.

    Thousands separators are deliberate and are stripped. Counts are digits on
    both sides, so there is no word table here to fall behind: one that needs an
    entry every time a checker is added will eventually be missing one, and it
    then fails on the *current* number, which is the worst time to find out.
    """
    return quoted.strip().replace(",", "").strip() == str(value)


ROOT = pathlib.Path(__file__).resolve().parent.parent


def _index_defects(readme: str, root_dir=ROOT):
    """Every path the documentation index lists has to exist.

    An index naming a file nobody can open is worse than no index. Two ways it
    can check nothing while reporting success are both failures here: no table
    at all, and a table whose entries are not in backticks so nothing extracts.
    """
    out = []
    if "| Document | Contents |" not in readme:
        return ["the documentation index table is missing, so the claim it "
                "makes cannot be checked"]
    idx = readme[readme.index("| Document | Contents |"):]
    if "\n\n" in idx:
        idx = idx[:idx.index("\n\n")]
    indexed = re.findall(r"`([\w./-]+\.(?:md|toml|lock))`", idx)
    if not indexed:
        return ["the documentation index yielded no paths, so it was not "
                "checked; an index whose entries are not in backticks reads as "
                "a clean pass"]
    for target in indexed:
        if not (root_dir / target).exists():
            out.append(f"documentation index names {target}, which does not "
                       f"exist")
    return out


def _table_defects(readme: str, where: str = "README.md"):
    """Every table row must carry the same number of cells as its header.

    A literal `|` breaks a GFM table cell even inside backticks, and a row that
    lost a separator does the same -- both read as prose and render wrong.

    The count is cumulative across a row's continuation lines, because these
    files wrap long cells over several physical lines. Counting per physical
    line reports a well-formed row as broken, and a check that cries wolf gets
    tuned off rather than fixed. Only `\\|` is escaped, so it does not count.

    Each table is compared to *its own* header. A file holding a second table
    with a different column count is not broken, and comparing every row to the
    first header in the file reports it as one.
    """
    lines = readme.splitlines()

    def cells(text):
        return len(re.findall(r"(?<!\\)\|", text))

    out = []
    header = None
    acc = 0
    start = 0
    for n, line in enumerate(lines, 1):
        if not line.strip():
            header, acc = None, 0
            continue
        if line.startswith("|"):
            if header is None:
                header, acc, start = cells(line), 0, n
            if not acc:
                start = n
            acc += cells(line)
            # A row ends when it has as many pipes as the header. Comparing only
            # then is what makes the continuation lines count.
            if acc >= header:
                if acc != header:
                    out.append(f"{where}: table row at line {start} has {acc} "
                               f"pipes, its header has {header}; an unescaped "
                               f"`|` inside a cell, or a missing separator, "
                               f"breaks the row")
                acc = 0
        elif header is None:
            continue
    return out


def _selftest() -> int:
    """Prove this script can still fail.

    A check that has never been shown to fail is not a check -- it is an
    assumption with a green result attached. Every mutation here is applied to a
    small README built for the purpose, so the test needs no corpus and runs in
    milliseconds.
    """
    clean = ("| Measurement | Result | How |\n"
             "|---|---|---|\n"
             "| a row | **1 of 296** | over 296 files in seven projects |\n"
             "| wrapped | 1 | 71-89 ms and more text |\n"
             "continued here |\n")
    cases = [
        ("a well-formed table", clean, False),
        ("an unescaped `|` in a cell",
         clean.replace("71-89 ms", "`a | b` 71-89 ms"), True),
        ("a dropped separator",
         clean.replace("| **1 of 296** |", "**1 of 296** |"), True),
        ("a row wrapped over lines", clean + "| x | 1 | 2 |\n", False),
    ]
    failed = 0
    for what, text, want_defect in cases:
        got = bool(_table_defects(text))
        if got != want_defect:
            failed += 1
            print(f"selftest: {what}: expected "
                  f"{'a defect' if want_defect else 'no defect'}, got "
                  f"{'one' if got else 'none'}", file=sys.stderr)

    # The documentation index must fail three ways, including the two that check
    # nothing while looking fine.
    import tempfile as _tf
    with _tf.TemporaryDirectory() as tmp:
        good = pathlib.Path(tmp) / "README.md"
        good.write_text("x")
        cases_index = [
            ("an index naming a file that is gone",
             "| Document | Contents |\n|---|---|\n| `nope.md` | a |\n",
             True),
            ("an index whose entries lost their backticks",
             "| Document | Contents |\n|---|---|\n| nope.md | a |\n",
             True),
            ("no index table at all", "no table here\n", True),
            ("an index naming a file that exists",
             f"| Document | Contents |\n|---|---|\n| `{good.name}` | a |\n",
             False),
        ]
        for what, text, want_defect in cases_index:
            got = bool(_index_defects(text, pathlib.Path(tmp)))
            if got != want_defect:
                failed += 1
                print(f"selftest: {what}: expected "
                      f"{'a defect' if want_defect else 'no defect'}, got "
                      f"{'one' if got else 'none'}", file=sys.stderr)

    # The claim comparison must reject a wrong figure and accept a right one,
    # with the thousands separator stripped.
    if _same("4,829", 4829) is not True:
        failed += 1
        print("selftest: a separated figure did not match its plain value",
              file=sys.stderr)
    if _same("296", 117) is not False:
        failed += 1
        print("selftest: a wrong figure was accepted", file=sys.stderr)

    print(f"selftest: {len(cases)} table shapes, 4 index cases and 2 "
          f"comparisons, {failed} failed")
    return 1 if failed else 0


def main() -> int:
    if sys.argv[1:2] == ["--selftest"]:
        return _selftest()
    if len(sys.argv) < 2 or not sys.argv[1]:
        print("check_readme_claims needs a corpus root; an empty check is not "
              "a pass", file=sys.stderr)
        return 2
    # The owner's umbrella is a separate population: `<example_project>` holds 120 files
    # while `<example_project>/apps/engine` inside it holds 117, and four rows quote the
    # umbrella. Deriving it from the roots above is not possible -- they sum the
    # seven projects, not the umbrella -- so it is passed explicitly.
    umbrella = pathlib.Path(sys.argv[2]) if len(sys.argv) > 2 else None
    roots = [pathlib.Path(r) for r in sys.argv[1].split(":") if r]
    roots = [r for r in roots if r.is_dir()]
    if not roots:
        print("none of the given roots exist", file=sys.stderr)
        return 2

    readme = README.read_text()
    failures = []

    files = 0
    bare = 0
    qualified = 0
    for root in roots:
        out = subprocess.run([CLI, "index", str(root), "--json"],
                             capture_output=True, text=True).stdout
        files += json.loads(out)["files"] if out.strip() else 0
        listing = subprocess.run([CLI, "sites", str(root)],
                                 capture_output=True, text=True).stdout
        for row in listing.splitlines():
            parts = row.split("\t")
            if len(parts) != 3:
                continue
            if "." in parts[2].rpartition("/")[0]:
                qualified += 1
            else:
                bare += 1

    steps = set(re.findall(r'step "(\w+)', CI.read_text()))
    checkers = sorted(CHECKERS & steps)

    def claim(label: str, value, pattern: str) -> None:
        found = re.search(pattern, readme)
        if not found:
            failures.append(f"{label}: the README no longer quotes {value} "
                            f"(looked for {pattern!r})")
            return
        # The matched text is printed, not just the verdict. A regex can land on
        # the wrong span and still agree, and a check whose evidence is hidden
        # cannot be told apart from one that is right by accident.
        quoted = found.group(0).strip()
        print(f"  {label}: {quoted[:72]}")
        if not _same(found.group(1), value):
            failures.append(f"{label}: README says {found.group(1)}, "
                            f"the engine reports {value}")

    # "eight", not a wildcard: the root count is part of the claim. Left as
    # `\w+` it would keep passing after the corpus changed and the prose did
    # not, which is the rot this checker exists to catch. A root set that moves
    # now breaks the check, on purpose.
    claim("corpus file count", files,
          r"across ([\d,]+) files in eight projects")
    # The parse-error row quotes the corpus size in its own words, on a different
    # row from the one above. Two rows holding the same figure is exactly how a
    # document ends up contradicting itself, and it costs nothing to check: the
    # number is the same one, already derived.
    claim("parse-error row file count", files,
          r"\*\*0 of ([\d,]+) \(0\.00%\)\*\*")
    claim("bare call sites", bare, r"of ([\d,]+) bare call sites")
    if umbrella is not None and umbrella.is_dir():
        out = subprocess.run([CLI, "index", str(umbrella), "--json"],
                             capture_output=True, text=True).stdout
        claim("<example_project> umbrella", json.loads(out)["files"],
              r"([\d,]+) files, 71-89 ms")
    claim("qualified call sites", qualified,
          r"of ([\d,]+) qualified call sites")
    claim("qualified share", f"{100.0 * qualified / (bare + qualified):.0f}",
          r"\| Qualified calls, (\d+)% of all call sites \|")
    claim("bare share", f"{100.0 * bare / (bare + qualified):.0f}",
          r"\| Bare calls, (\d+)% of all call sites \|")
    if len(checkers) != len(CHECKERS):
        missing = sorted(CHECKERS - steps)
        failures.append(f"checker list: ci.sh no longer runs {missing}")
    # The reverse, and the one that catches a script nobody wired in: any script
    # whose docstring says it takes a corpus root has to appear as a step. Without
    # this, a check can sit in scripts/ doing nothing while a README row calls it
    # verified -- which is how `broken_project_check.py` went ungated.
    scripts = pathlib.Path(__file__).resolve().parent
    for cand in sorted(scripts.glob("*.py")):
        if cand.name == pathlib.Path(__file__).name:
            continue
        if "corpus-root" not in cand.read_text():
            continue
        if cand.stem in NOT_STEPS:
            continue
        if cand.stem not in steps:
            failures.append(f"{cand.stem}.py takes a corpus but ci.sh never runs "
                            f"it, so nothing checks what it checks")
    claim("checker count", len(checkers),
          r"The (nine|\w+) corpus-driven checkers")

    # The documentation index is a claim too: every path it lists has to exist.
    # An index that names a file nobody can open is worse than no index, and
    # nothing else would notice -- git does not track the empty directory a
    # moved file leaves behind.
    failures.extend(_index_defects(readme, ROOT))

    md = ROOT
    failures.extend(_table_defects(readme, "README.md"))
    for other in sorted(md.rglob("*.md")):
        if ".git" in other.parts or "target" in other.parts or "notes" in other.parts:
            continue
        if other == md / "README.md":
            continue
        failures.extend(_table_defects(other.read_text(),
                                       str(other.relative_to(md))))

    pack = subprocess.run(["cargo", "package", "--allow-dirty", "--quiet",
                           "--list"], capture_output=True, text=True)
    if pack.returncode == 0 and pack.stdout.strip():
        n_pkg = len(pack.stdout.strip().splitlines())
        m = re.search(r"(\d+) files, ([\d.]+) MiB \(([\d.]+) KiB compressed\)",
                      readme)
        if m is None:
            failures.append("the release row no longer quotes a package size")
        elif m.group(1) != str(n_pkg):
            failures.append(f"package file count: README says {m.group(1)}, "
                            f"`cargo package` lists {n_pkg}")

    print(f"  corpus files {files} · bare {bare} · qualified {qualified} "
          f"· corpus-driven checkers {len(checkers)}")
    if failures:
        for f in failures:
            print(f"  MISMATCH {f}", file=sys.stderr)
        return 1
    print("  every derived figure the README quotes matches the engine")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())