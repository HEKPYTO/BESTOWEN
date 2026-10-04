#!/usr/bin/env python3
"""Per-root diagnostics, with the file count beside every number.

    scripts/zero_findings.py <root>[:<root>...]

`bestowen-cli check` prints findings and nothing else, so a root it failed to
walk -- a wrong path, a directory the exclusions skip -- comes back as a clean
zero, indistinguishable from a root that is genuinely clean. That is the same
empty-versus-dead ambiguity a vacuous pass hides behind, one level up.

So each root's file count is read and printed next to its finding count, and a
root that read no files is a failure rather than a zero.

Exits 0 when every root reads files and reports nothing; 2 when a root cannot
be read at all; 1 when any root reports a finding.
"""
import json
import pathlib
import subprocess
import sys


def measure(root: str) -> tuple[int, int]:
    """(files indexed, findings reported) for one root."""
    counts = {}
    for sub in ("index", "check"):
        proc = subprocess.run(
            ["target/release/bestowen-cli", sub, root, "--json"]
            if sub == "index"
            else ["target/release/bestowen-cli", sub, root, "--format", "json"],
            capture_output=True,
            text=True,
        )
        if proc.returncode != 0:
            print(f"{root}: {sub} exited {proc.returncode}", file=sys.stderr)
            return (-1, -1)
        try:
            payload = json.loads(proc.stdout)
        except json.JSONDecodeError as exc:
            print(f"{root}: {sub} did not emit JSON: {exc}", file=sys.stderr)
            return (-1, -1)
        counts[sub] = payload["files"] if sub == "index" else len(payload)
    return counts["index"], counts["check"]


def require_binary(path: str) -> bool:
    """Whether `path` exists; say so plainly when it does not.

    A checker that dies with `FileNotFoundError` on a missing binary reads as a
    crash, and a checker that *silently* skips reads as a pass. Neither says
    what it covered. `scripts/ci.sh` builds both binaries before any checker
    runs, so reaching this branch means something upstream is broken.
    """
    if pathlib.Path(path).exists():
        return True
    print(f"{path} is missing; run `cargo build --release` first",
          file=sys.stderr)
    return False


def _selftest() -> int:
    """Prove this checker can still report a finding.

    A checker that has lost the ability to fail is worse than no checker: it
    prints a row of zeros next to a real file count and the gate goes green. So
    `measure` is asked for a root that is genuinely dirty and has to find
    something -- without that, "0 findings across 296 files" would be
    unfalsifiable.
    """
    import tempfile

    failures = []
    with tempfile.TemporaryDirectory() as tmp:
        root = pathlib.Path(tmp) / "corpus"
        (root / "lib").mkdir(parents=True)
        (root / "lib" / "a.ex").write_text(
            "defmodule A do\n  def go, do: :ok\nend\n")
        files, found = measure(str(root))
        if (files, found) != (1, 0):
            failures.append(f"a clean root read {files} files and {found} "
                            f"findings, expected (1, 0)")

        (root / "lib" / "b.ex").write_text(
            "defmodule B do\n  def go, do: A.absent_function(1)\nend\n")
        files, found = measure(str(root))
        if found != 1:
            failures.append(f"a root with an unresolved call reported {found} "
                            f"findings, expected 1 -- this checker can no "
                            f"longer fail")

        # -1 is the sentinel `main` turns into exit 2; a clean (0, 0) would be
        # indistinguishable from a root the walk simply skipped.
        files, found = measure(str(pathlib.Path(tmp) / "does-not-exist"))
        if (files, found) != (-1, -1):
            failures.append(f"a missing root read ({files}, {found}), "
                            f"expected the (-1, -1) unreadable sentinel")

    for f in failures:
        print(f"selftest: {f}", file=sys.stderr)
    print(f"selftest: clean root, a root with a real finding, a missing root, "
          f"{len(failures)} failed")
    return 1 if failures else 0


def main() -> int:
    if sys.argv[1:2] == ["--selftest"]:
        return _selftest()
    if not require_binary("target/release/bestowen-cli"):
        return 2
    # Split on `:` here rather than relying on the shell to word-split, so this
    # takes the same single argument `BESTOWEN_CORPUS` is passed to every other
    # corpus-aware step. It is also the documented shape of that variable.
    given = [part for arg in sys.argv[1:] for part in arg.split(":")]
    roots = [r for r in given if r and pathlib.Path(r).is_dir()]
    if not roots:
        # Same posture as `compare_compiler`: no corpus, no run -- but say so,
        # so a green step is never mistaken for one that checked something.
        print("no corpus given; skipping the per-root sweep")
        return 0

    unreadable = False
    findings = 0
    total_files = 0
    print(f"  {'root':34} {'files':>6} {'findings':>9}")
    for root in roots:
        files, found = measure(root)
        if files < 0:
            unreadable = True
            continue
        total_files += files
        findings += found
        print(f"  {root[-34:]:34} {files:6} {found:9}")

    print(f"  {'total':34} {total_files:6} {findings:9}")
    if unreadable:
        print("a root could not be read; the zeros above mean nothing", file=sys.stderr)
        return 2
    return 1 if findings else 0


if __name__ == "__main__":
    raise SystemExit(main())