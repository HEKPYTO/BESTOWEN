#!/usr/bin/env python3
"""Per-root diagnostics, with the file count beside every number.

    scripts/zero_findings.py [--library-only] root[:root...]

`bestowen-cli check` prints findings and nothing else, so a root it failed to
walk -- a wrong path, a directory the exclusions skip -- comes back as a clean
zero, indistinguishable from a root that is genuinely clean. That is the same
empty-versus-dead ambiguity a vacuous pass hides behind, one level up.

So each root's file count is read and printed next to its finding count, and a
root that read no files is a failure rather than a zero.

The default scope is every file. A finding passes only when it exactly
matches a reviewed entry in `scripts/gate_exceptions.json` (corpus root,
relative file, line, column, and message), and classified findings are
printed with their counts by category. Anything else is unclassified and
fails: a new finding fails until a human inspects it and adds an entry with
a reason. There is no automatic fixture or test-path ignore in this mode.

With `--library-only`, findings under test paths (any `test`, `tests`, or
`test_fixtures` segment, fixtures included) are instead ignored, counted,
and labelled separately, so library source gates while test-suite artifacts
do not. That remains an explicit opt-in, never the default.

Exits 0 when every root reads files and reports nothing unclassified; 2
when a root cannot be read at all; 1 when any root reports an unclassified
finding.
"""
import collections
import json
import pathlib
import subprocess
import sys

import gate_exceptions


def is_intentional_fixture(path: str) -> bool:
    """Broken fixture inputs are parser-error test data, not findings."""
    parts = pathlib.PurePath(path).parts
    return "fixtures" in parts or "test_fixtures" in parts


def is_test_path(path: str) -> bool:
    """Whether `path` sits under a `test`/`tests`/`test_fixtures` segment."""
    parts = pathlib.PurePath(path).parts
    return "test" in parts or "tests" in parts or "test_fixtures" in parts


def measure(root: str, library_only: bool = False, exceptions=None):
    """(files, active, classified, library-only ignored) for one root.

    `active` is a list of {file, line, column, message} dicts with `file`
    relative to `root`; `classified` counts manifest matches by category.
    On an unreadable root this is the (-1, [], {}, 0) sentinel `main` turns
    into exit 2.
    """
    if exceptions is None:
        exceptions = gate_exceptions.load()
    counts = {}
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
            return (-1, [], {}, 0)
        try:
            payload = json.loads(proc.stdout)
        except json.JSONDecodeError as exc:
            print(f"{root}: {sub} did not emit JSON: {exc}", file=sys.stderr)
            return (-1, [], {}, 0)
        if sub == "index":
            counts[sub] = payload["files"]
        else:
            active = []
            classified = collections.Counter()
            ignored_test = 0
            label = gate_exceptions.corpus_label(root)
            for finding in payload:
                file = finding.get("file", "")
                rel = gate_exceptions.rel_file(root, file)
                if library_only and (is_test_path(file)
                                     or is_intentional_fixture(file)):
                    ignored_test += 1
                    continue
                entry = gate_exceptions.find(
                    exceptions, "zero_findings", label, rel,
                    line=finding.get("line"), column=finding.get("column"),
                    message=finding.get("message"))
                if entry is not None:
                    classified[gate_exceptions.category_of(entry)] += 1
                else:
                    active.append({
                        "file": rel,
                        "line": finding.get("line"),
                        "column": finding.get("column"),
                        "message": finding.get("message", ""),
                    })
            counts[sub] = (active, classified, ignored_test)
    active, classified, ignored_test = counts["check"]
    return counts["index"], active, classified, ignored_test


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
    """Prove this checker can still report a finding, classified or not.

    A checker that has lost the ability to fail is worse than no checker: it
    prints a row of zeros next to a real file count and the gate goes green. So
    `measure` is asked for a root that is genuinely dirty and has to find
    something -- without that, "0 findings across 296 files" would be
    unfalsifiable. The manifest path is exercised both ways: an entry built
    from the checker's own finding output classifies exactly that site, and
    the same entry at the wrong line classifies nothing.
    """
    import tempfile

    failures = []
    with tempfile.TemporaryDirectory() as tmp:
        # corpus_label() takes the last two components, so the fixture root
        # is shaped like a real corpus root (`fixture-org/fixture-repo`).
        root = pathlib.Path(tmp) / "fixture-org" / "fixture-repo"
        (root / "lib").mkdir(parents=True)
        (root / "lib" / "a.ex").write_text(
            "defmodule A do\n  def go, do: :ok\nend\n")
        files, active, classified, ignored_test = measure(str(root))
        if (files, active, classified, ignored_test) != (1, [], {}, 0):
            failures.append(f"a clean root read {files} files and "
                            f"{len(active)} findings ({dict(classified)} "
                            f"classified, {ignored_test} test ignored), "
                            f"expected (1, [], {{}}, 0)")

        (root / "lib" / "b.ex").write_text(
            "defmodule B do\n  def go, do: A.absent_function(1)\nend\n")
        files, active, classified, ignored_test = measure(str(root))
        if len(active) != 1 or classified or ignored_test:
            failures.append(f"a root with an unresolved call reported "
                            f"{len(active)} active findings "
                            f"({dict(classified)} classified, {ignored_test} "
                            f"test ignored), expected 1 active -- an "
                            f"unclassified finding must fail this checker")

        # A broken fixture is active by default now: fixtures pass only via
        # an exact manifest entry, built here from the checker's own output.
        broken = root / "test" / "fixtures" / "broken.ex"
        broken.parent.mkdir(parents=True)
        broken.write_text("defmodule Broken do\n  def go do\n")
        files, active, classified, ignored_test = measure(str(root))
        fixture = [f for f in active if f["file"].endswith("broken.ex")]
        if len(active) != 2 or not fixture:
            failures.append(f"a broken fixture beside a real finding read "
                            f"{len(active)} active findings, expected the "
                            f"real finding and the fixture both active by "
                            f"default (no automatic fixture ignore)")
        entry = None
        if fixture:
            f0 = fixture[0]
            entry = {
                "kind": "zero_findings",
                "corpus": gate_exceptions.corpus_label(str(root)),
                "file": f0["file"], "line": f0["line"],
                "column": f0["column"], "message": f0["message"],
                "category": "selftest_fixture",
                "reason": "selftest: exact classified finding must pass",
            }
            files, active, classified, ignored_test = measure(
                str(root), exceptions=[entry])
            if len(active) != 1 or classified.get("selftest_fixture") != 1:
                failures.append(f"an exactly classified fixture read "
                                f"{len(active)} active, "
                                f"{dict(classified)} classified, expected "
                                f"1 active (the lib/ finding) and the "
                                f"fixture classified")
            wrong = dict(entry, line=entry["line"] + 100)
            files, active, classified, ignored_test = measure(
                str(root), exceptions=[wrong])
            if len(active) != 2 or classified:
                failures.append(f"a manifest entry at the wrong line "
                                f"classified {dict(classified)} and left "
                                f"{len(active)} active, expected nothing "
                                f"classified -- matching must be exact")

        # A finding under test/ (not a fixture) is active by default and
        # ignored only under --library-only; the lib/ finding above still
        # fails either way, so the flag cannot blank a real finding.
        test_call = root / "test" / "broken_call.ex"
        test_call.write_text(
            "defmodule T do\n  def go, do: A.absent_function(1)\nend\n")
        files, active, classified, ignored_test = measure(str(root))
        if len(active) != 3 or ignored_test != 0:
            failures.append(f"a finding under test/ read {len(active)} "
                            f"active ({ignored_test} test ignored), "
                            f"expected it active by default beside the "
                            f"lib/ and fixture findings")
        files, active, classified, ignored_test = measure(
            str(root), library_only=True)
        if len(active) != 1 or classified or ignored_test != 2:
            failures.append(f"--library-only read {len(active)} active "
                            f"({dict(classified)} classified, "
                            f"{ignored_test} test ignored), expected the "
                            f"lib/ finding active and the test/ and "
                            f"fixture findings ignored")

        # -1 files is the sentinel `main` turns into exit 2; a clean
        # (0 files, no findings) would be indistinguishable from a root
        # the walk simply skipped.
        files, active, classified, ignored_test = measure(
            str(pathlib.Path(tmp) / "does-not-exist"))
        if (files, active, classified, ignored_test) != (-1, [], {}, 0):
            failures.append(f"a missing root read ({files}, {active}, "
                            f"{classified}, {ignored_test}), expected the "
                            f"(-1, [], {{}}, 0) unreadable sentinel")

    for f in failures:
        print(f"selftest: {f}", file=sys.stderr)
    print(f"selftest: clean root, a root with a real finding, a broken "
          f"fixture active by default and classified by an exact manifest "
          f"entry, a wrong-line entry classifying nothing, a test/ finding "
          f"active by default and ignored under --library-only, a missing "
          f"root, {len(failures)} failed")
    return 1 if failures else 0


def main() -> int:
    library_only = "--library-only" in sys.argv[1:]
    args = [arg for arg in sys.argv[1:] if arg != "--library-only"]
    if args == ["--selftest"]:
        return _selftest()
    if not require_binary("target/release/bestowen-cli"):
        return 2
    # Split on `:` here rather than relying on the shell to word-split, so this
    # takes the same single argument `BESTOWEN_CORPUS` is passed to every other
    # corpus-aware step. It is also the documented shape of that variable.
    given = [part for arg in args for part in arg.split(":")]
    roots = [r for r in given if r and pathlib.Path(r).is_dir()]
    if not roots:
        # Same posture as `compare_compiler`: no corpus, no run -- but say so,
        # so a green step is never mistaken for one that checked something.
        print("no corpus given; skipping the per-root sweep")
        return 0

    unreadable = False
    findings = 0
    total_files = 0
    total_classified = collections.Counter()
    total_ignored_test = 0
    if library_only:
        print("scope: library-only (findings under test/, tests/, "
              "test_fixtures/ ignored and counted separately)")
    else:
        print("scope: all files (findings pass only via an exact entry "
              "in scripts/gate_exceptions.json)")
    print(f"  {'root':34} {'files':>6} {'findings':>9}")
    for root in roots:
        files, active, classified, ignored_test = measure(root, library_only)
        if files == -1:
            unreadable = True
            continue
        total_files += files
        findings += len(active)
        total_classified.update(classified)
        total_ignored_test += ignored_test
        print(f"  {root[-34:]:34} {files:6} {len(active):9}")
        for category, count in sorted(classified.items()):
            print(f"    classified {count} finding(s) [{category}] "
                  f"(gate_exceptions.json)")
        if ignored_test:
            print(f"    ignored {ignored_test} finding(s) under test paths "
                  f"(library-only scope: test/, tests/, test_fixtures/)")
        for f in active:
            print(f"    UNCLASSIFIED {f['file']}:{f['line']}:"
                  f"{f['column']} {f['message']}")

    print(f"  {'total':34} {total_files:6} {findings:9}")
    n_classified = sum(total_classified.values())
    if n_classified:
        by = ", ".join(f"{c} x{n}" for c, n in sorted(total_classified.items()))
        print(f"  classified {n_classified} finding(s) total ({by})")
    if total_ignored_test:
        print(f"  ignored {total_ignored_test} test-path finding(s) total "
              f"(library-only scope)")
    if unreadable:
        print("a root could not be read; the zeros above mean nothing", file=sys.stderr)
        return 2
    return 1 if findings else 0


if __name__ == "__main__":
    raise SystemExit(main())
