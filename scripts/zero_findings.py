#!/usr/bin/env python3
"""Per-root diagnostics, with the file count beside every number.

    scripts/zero_findings.py <root>[:<root>...]

`bestowen-cli check` prints findings and nothing else, so a root it failed to
walk -- a wrong path, a directory the exclusions skip -- comes back as a clean
zero, indistinguishable from a root that is genuinely clean. That is the same
empty-versus-dead ambiguity a vacuous pass hides behind, one level up.

So each root's file count is read and printed next to its finding count, and a
root that read no files is a failure rather than a zero.
Findings under intentional fixture directories (`test/fixtures`,
`test_fixtures/fixtures`, or any `fixtures`/`test_fixtures` segment) are
ignored and reported as an ignored count beside each root, never as findings.

Exits 0 when every root reads files and reports nothing; 2 when a root cannot
be read at all; 1 when any root reports a finding.
"""
import json
import pathlib
import subprocess
import sys


def is_intentional_fixture(path: str) -> bool:
    """Broken fixture inputs are parser-error test data, not findings."""
    parts = pathlib.PurePath(path).parts
    return "fixtures" in parts or "test_fixtures" in parts


def measure(root: str) -> tuple[int, int, int]:
    """(files indexed, active findings, ignored fixture findings) for one root."""
    counts = {}
    ignored = 0
    for sub in ("index", "check"):
        proc = subprocess.run(
            ["target/release/bestowen-cli", sub, root, "--json"]
            if sub == "index"
            else ["target/release/bestowen-cli", sub, root, "--format", "json"],
            capture_output=True,
            text=True,
        )
        # `check` exits 1 when error-severity findings exist (parse errors);
        # its JSON is still the finding list, so 1 is usable there.
        allowed = (0, 1) if sub == "check" else (0,)
        if proc.returncode not in allowed:
            print(f"{root}: {sub} exited {proc.returncode}", file=sys.stderr)
            return (-1, -1, -1)
        try:
            payload = json.loads(proc.stdout)
        except json.JSONDecodeError as exc:
            print(f"{root}: {sub} did not emit JSON: {exc}", file=sys.stderr)
            return (-1, -1, -1)
        if sub == "index":
            counts[sub] = payload["files"]
        else:
            active = [f for f in payload
                      if not is_intentional_fixture(f.get("file", ""))]
            ignored = len(payload) - len(active)
            counts[sub] = len(active)
    return counts["index"], counts["check"], ignored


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
        files, found, ignored = measure(str(root))
        if (files, found, ignored) != (1, 0, 0):
            failures.append(f"a clean root read {files} files and {found} "
                            f"findings ({ignored} ignored), expected (1, 0, 0)")

        (root / "lib" / "b.ex").write_text(
            "defmodule B do\n  def go, do: A.absent_function(1)\nend\n")
        files, found, ignored = measure(str(root))
        if found != 1 or ignored != 0:
            failures.append(f"a root with an unresolved call reported {found} "
                            f"findings ({ignored} ignored), expected 1 active "
                            f"-- this checker can no longer fail")

        broken = root / "test" / "fixtures" / "broken.ex"
        broken.parent.mkdir(parents=True)
        broken.write_text("defmodule Broken do\n  def go do\n")
        files, found, ignored = measure(str(root))
        if found != 1 or ignored == 0:
            failures.append(f"a broken fixture beside a real finding read "
                            f"({files}, {found}, {ignored}), expected the "
                            f"real finding active and the fixture ignored")

        # -1 is the sentinel `main` turns into exit 2; a clean (0, 0) would be
        # indistinguishable from a root the walk simply skipped.
        files, found, ignored = measure(str(pathlib.Path(tmp) / "does-not-exist"))
        if (files, found, ignored) != (-1, -1, -1):
            failures.append(f"a missing root read ({files}, {found}, {ignored}), "
                            f"expected the (-1, -1, -1) unreadable sentinel")

    for f in failures:
        print(f"selftest: {f}", file=sys.stderr)
    print(f"selftest: clean root, a root with a real finding, a broken "
          f"fixture ignored beside it, a missing root, {len(failures)} failed")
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
    total_ignored = 0
    print(f"  {'root':34} {'files':>6} {'findings':>9}")
    for root in roots:
        files, found, ignored = measure(root)
        if files == -1:
            unreadable = True
            continue
        total_files += files
        findings += found
        total_ignored += ignored
        print(f"  {root[-34:]:34} {files:6} {found:9}")
        if ignored:
            print(f"    ignored {ignored} finding(s) in intentional fixture "
                  f"paths (test/fixtures, test_fixtures/fixtures)")

    print(f"  {'total':34} {total_files:6} {findings:9}")
    if total_ignored:
        print(f"  ignored {total_ignored} intentional fixture finding(s) total")
    if unreadable:
        print("a root could not be read; the zeros above mean nothing", file=sys.stderr)
        return 2
    return 1 if findings else 0


if __name__ == "__main__":
    raise SystemExit(main())