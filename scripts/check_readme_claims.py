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
117, and four rows quote the umbrella; summing the roots of the population
cannot recover it, so it arrives as a second argument.

The corpus figures belong to a population of record: the eight roots the
README's corpus rows describe. The list lives in `scripts/ci.sh` and is read
from there, so the gate and this checker cannot drift into measuring two
different populations. A root of that population missing from the machine means
the published totals cannot be verified here, so the checker names the root and
refuses to compare rather than measuring the roots that are here and reporting
the difference as a mismatch. A figure measured over part of a population is
not a smaller version of the published figure, it is a different figure.

Exits non-zero when the README and the engine disagree, when the population of
record is not on this machine, or when no corpus is given -- an empty check is
not a pass.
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

# The population of record is declared once, in scripts/ci.sh, and read from
# there. A copy in this file would be a second list, and a second list is the
# drift this checker exists to catch.
_CORPUS_ROOTS = re.compile(r'^CORPUS_ROOTS="([^"]*)"', re.M)


def _population(ci_text: str):
    """The roots of the population of record, or None when ci.sh lost them."""
    m = _CORPUS_ROOTS.search(ci_text)
    if m is None:
        return None
    return m.group(1).split()


def _matches(path: pathlib.Path, rel: str) -> bool:
    """True when `path` ends with the population root `rel`.

    The population is written as paths relative to the corpus base and the
    roots arrive as absolute paths, so a root is matched on its trailing
    components. Components and not a string suffix: `.../example` must not
    match `example_optimized_backup`.
    """
    parts = tuple(rel.split("/"))
    return len(path.parts) >= len(parts) and path.parts[-len(parts):] == parts


def _coverage(population, roots):
    """Which population roots the given roots cover, and which are not.

    The base is read off a covered root, which is what lets an absent root be
    named with the path it would have had.
    """
    covered, missing, base = [], [], None
    for rel in population:
        hit = next((r for r in roots if _matches(r, rel)), None)
        if hit is None:
            missing.append(rel)
            continue
        covered.append(rel)
        if base is None:
            base = hit
            for _ in rel.split("/"):
                base = base.parent
    outside = [r for r in roots
               if not any(_matches(r, rel) for rel in population)]
    return covered, missing, outside, base


def _claim(readme: str, label: str, value, pattern: str):
    """Check one figure the README quotes.

    Returns (line, failure). The line is the matched text and is printed as
    evidence: a regex can land on the wrong span and still agree, and a check
    whose evidence is hidden cannot be told apart from one that is right by
    accident. The failure is None when the figure agrees.
    """
    found = re.search(pattern, readme)
    if not found:
        return None, (f"{label}: the README no longer quotes {value} "
                      f"(looked for {pattern!r})")
    quoted = found.group(0).strip()
    line = f"  {label}: {quoted[:72]}"
    if not _same(found.group(1), value):
        return line, (f"{label}: README says {found.group(1)}, the engine "
                      f"reports {value}")
    return line, None


def _measure(roots):
    """The figures the engine reports over the roots given."""
    def measure():
        files = bare = qualified = 0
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
        return {
            # "eight", not a wildcard: the root count is part of the claim.
            # Left as `\w+` it would keep passing after the corpus changed and
            # the prose did not, which is the rot this checker exists to catch.
            # A root set that moves now breaks the check, on purpose.
            "corpus file count": (files,
                                  r"across ([\d,]+) files in eight projects"),
            # The parse-error row quotes the corpus size in its own words, on a
            # different row from the one above. Two rows holding the same
            # figure is exactly how a document ends up contradicting itself,
            # and it costs nothing to check: the number is the same one,
            # already derived.
            "parse-error row file count": (files,
                                           r"\*\*0 of ([\d,]+) \(0\.00%\)\*\*"),
            "bare call sites": (bare, r"of ([\d,]+) bare call sites"),
            "qualified call sites": (qualified,
                                     r"of ([\d,]+) qualified call sites"),
            "qualified share": (f"{100.0 * qualified / (bare + qualified):.0f}",
                                r"\| Qualified calls, (\d+)% of all call sites \|"),
            "bare share": (f"{100.0 * bare / (bare + qualified):.0f}",
                           r"\| Bare calls, (\d+)% of all call sites \|"),
        }
    return measure


def _corpus_check(population, roots, readme, measure):
    """The corpus half of the check, over the population of record.

    `measure` reports the figures the engine derives, and is called only when
    the whole population is here: measuring a population that is short produces
    numbers that must not be compared with the published ones.

    Returns a dict: the unverified findings, the mismatches, the evidence
    lines, the figures that were measured and the summary.
    """
    covered, missing, outside, base = _coverage(population, roots)
    out = {"unverified": [], "failures": [], "lines": [], "figures": {},
           "summary": ""}
    if missing:
        for rel in missing:
            if base is None:
                where, why = rel, "was not given"
            else:
                where = str(base / rel)
                why = ("is not on disk" if not (base / rel).is_dir()
                       else "was not given")
            out["unverified"].append(
                f"corpus population: the root {rel} {why} ({where}); the "
                f"published totals cannot be verified on this machine, because "
                f"the population of record is {len(population)} roots and "
                f"{len(missing)} of them "
                f"{'is' if len(missing) == 1 else 'are'} not measured here")
    if outside:
        names = ", ".join(str(r) for r in outside)
        out["unverified"].append(
            f"corpus population: {names} is not a root of the population of "
            f"record, so the figures measured over it describe a different "
            f"population and the published totals cannot be verified here")
    if missing or outside:
        out["summary"] = (f"corpus population of record: {len(population)} "
                          f"roots, {len(covered)} of them given, "
                          f"{len(outside)} outside it")
        return out
    figures = measure()
    for label, (value, pattern) in figures.items():
        line, failure = _claim(readme, label, value, pattern)
        if line:
            out["lines"].append(line)
        if failure:
            out["failures"].append(failure)
    out["figures"] = figures
    return out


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

    # The population of record, and the two ways the corpus half of the check
    # has to fail. A root missing with the figures matching must still fail:
    # a figure measured over part of the population is a different figure, and
    # reporting it as a mismatch says the README is wrong when the corpus is
    # short. The population whole with the figures differing must fail too.
    with _tf.TemporaryDirectory() as tmp:
        base = pathlib.Path(tmp)
        (base / "alpha").mkdir()
        (base / "beta").mkdir()
        population = ["alpha", "beta"]
        readme_pop = ("| Measurement | Result |\n|---|---|\n"
                      "| corpus | across 10 files in eight projects |\n")
        pattern = r"across ([\d,]+) files in eight projects"

        measured = []

        def measure_whole():
            measured.append(True)
            return {"corpus file count": (10, pattern)}

        got = _corpus_check(population, [base / "alpha"], readme_pop,
                            measure_whole)
        if not got["unverified"]:
            failed += 1
            print("selftest: a missing root with matching figures was accepted",
                  file=sys.stderr)
        if got["failures"]:
            failed += 1
            print("selftest: a missing root was reported as a figure mismatch",
                  file=sys.stderr)
        if not any("beta" in u for u in got["unverified"]):
            failed += 1
            print("selftest: the missing root was not named", file=sys.stderr)
        if measured:
            failed += 1
            print("selftest: a short population was measured anyway",
                  file=sys.stderr)

        got = _corpus_check(population, [base / "alpha", base / "beta"],
                            readme_pop,
                            lambda: {"corpus file count": (9, pattern)})
        if not got["failures"]:
            failed += 1
            print("selftest: a differing figure was accepted", file=sys.stderr)
        if got["unverified"]:
            failed += 1
            print("selftest: a whole population was called short",
                  file=sys.stderr)

        # The control: the population whole and the figures matching.
        got = _corpus_check(population, [base / "alpha", base / "beta"],
                            readme_pop,
                            lambda: {"corpus file count": (10, pattern)})
        if got["failures"] or got["unverified"]:
            failed += 1
            print("selftest: a whole population with matching figures was "
                  "reported as a failure", file=sys.stderr)

    print(f"selftest: {len(cases)} table shapes, 4 index cases, 2 comparisons "
          f"and 3 population cases, {failed} failed")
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
    # umbrella. Deriving it from the roots above is not possible -- they sum
    # the eight roots of the population, not the umbrella -- so it is passed
    # explicitly.
    umbrella = pathlib.Path(sys.argv[2]) if len(sys.argv) > 2 else None
    roots = [pathlib.Path(r) for r in sys.argv[1].split(":") if r]
    roots = [r for r in roots if r.is_dir()]
    if not roots:
        print("none of the given roots exist", file=sys.stderr)
        return 2

    readme = README.read_text()
    failures = []
    unverified = []
    lines = []

    # The population of record is the eight roots the published figures
    # describe. The list is read from `scripts/ci.sh` rather than copied here,
    # so the gate and this checker cannot measure two different populations.
    population = _population(CI.read_text())
    if population is None:
        unverified.append("corpus population: scripts/ci.sh no longer declares "
                          "CORPUS_ROOTS, so the population of record is "
                          "unknown and the published totals cannot be verified "
                          "here")
        corpus = {"unverified": [], "failures": [], "lines": [], "figures": {},
                  "summary": "corpus population of record: unknown"}
    else:
        corpus = _corpus_check(population, roots, readme, _measure(roots))
    unverified.extend(corpus["unverified"])
    failures.extend(corpus["failures"])
    lines.extend(corpus["lines"])

    # The umbrella is a population of its own and its row is checked on its
    # own: it does not depend on the eight roots above, and it is on disk
    # wherever the owner's `<example_project>` is. A missing umbrella is reported
    # rather than skipped, because a skipped claim is a claim nobody checked.
    if umbrella is not None:
        if umbrella.is_dir():
            out = subprocess.run([CLI, "index", str(umbrella), "--json"],
                                 capture_output=True, text=True).stdout
            line, failure = _claim(readme, "<example_project> umbrella",
                                   json.loads(out)["files"] if out.strip()
                                   else 0, r"([\d,]+) files, 71-89 ms")
            if line:
                lines.append(line)
            if failure:
                failures.append(failure)
        else:
            unverified.append(f"<example_project> umbrella: {umbrella} is not on disk, "
                              f"so the row quoting its file count cannot be "
                              f"verified here")

    steps = set(re.findall(r'step "(\w+)', CI.read_text()))
    checkers = sorted(CHECKERS & steps)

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
    line, failure = _claim(readme, "checker count", len(checkers),
                           r"The (nine|\w+) corpus-driven checkers")
    if line:
        lines.append(line)
    if failure:
        failures.append(failure)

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

    # The refusal comes first: it is the headline, and on a terminal the
    # standard error is unbuffered while the standard output is not.
    for u in unverified:
        print(f"  NOT VERIFIED {u}", file=sys.stderr)
    for line in lines:
        print(line)
    if corpus["figures"]:
        figures = corpus["figures"]
        print(f"  corpus files {figures['corpus file count'][0]} · "
              f"bare {figures['bare call sites'][0]} · "
              f"qualified {figures['qualified call sites'][0]} · "
              f"corpus-driven checkers {len(checkers)}")
    else:
        print(f"  {corpus['summary']} · corpus-driven checkers {len(checkers)}")
    for f in failures:
        print(f"  MISMATCH {f}", file=sys.stderr)
    if failures or unverified:
        return 1
    print("  every derived figure the README quotes matches the engine")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())