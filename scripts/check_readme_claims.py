#!/usr/bin/env python3
"""Assert that the README's derived figures still match what the engine reports.

    scripts/check_readme_claims.py <corpus-root>[:<corpus-root>...]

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
    "broken_project_check",
}


# Timing instruments, not gates. Both need a sites file and a quiet host, and
# both produce a median rather than a verdict, so neither belongs in a gate that
# must be reproducible on a loaded machine. Their README rows say so. Naming
# them here rather than weakening the check is the point: an exemption with a
# reason is reviewable, a missing step is invisible.
NOT_STEPS = {"edit_profile", "measure_lsp"}

WORDS = {"eleven": 11, "ten": 10,"nine": 9, "eight": 8, "ten": 10, "five": 5, "seven": 7, "four": 4}


def _same(quoted, value) -> bool:
    """Compare a README figure with an engine figure.

    The README writes thousands with a separator ("4,829") and small counts as
    words ("nine checkers"), and both are deliberate. Treating either as a
    mismatch would make the gate red for the wrong reason, which is how a
    checker earns being ignored.
    """
    q = quoted.strip().lower()
    if q in WORDS:
        return WORDS[q] == value
    return q.replace(",", "").strip() == str(value)


def main() -> int:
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

    claim("corpus file count", files,
          r"across ([\d,]+) files in seven projects")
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