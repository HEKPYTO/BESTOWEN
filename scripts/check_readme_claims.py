#!/usr/bin/env python3
"""Check the README's public figures against the full public corpus.

    scripts/check_readme_claims.py <root>[:<root>...]
    scripts/check_readme_claims.py --selftest

Pass the whole public root set, not the single root used for feature probes.
The script derives the file counts, broken-file split and call-site counts from
those roots, then compares them with the README. It also checks documentation
links against tracked files, table shapes, the package file count and the
no-em-dash rule.

Exits non-zero when a root cannot be read, a figure has moved, a documentation
link is untracked, a table is malformed, or tracked markdown carries an em dash.
"""
import json
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
README = ROOT / "README.md"
CLI = ROOT / "target/release/bestowen-cli"
INDEX_HEADER = "| Document | Contents |"
PACKAGE = r"(\d+) files, ([\d.]+) (?:MiB|KiB) \(([\d.]+) KiB compressed\)"
SKIP_DIRS = {".git", "deps", "_build"}


def _tracked(patterns=()):
    out = subprocess.run(["git", "-C", str(ROOT), "ls-files", *patterns],
                         capture_output=True, text=True, check=True)
    return set(out.stdout.splitlines())


def _collected(roots):
    """Count source files the same way the public corpus ratchet does."""
    total = 0
    for root in roots:
        for _, dirs, files in os.walk(root):
            dirs[:] = [d for d in dirs if d not in SKIP_DIRS]
            total += sum(f.endswith((".ex", ".exs")) for f in files)
    return total


def _is_fixture(path):
    p = path.replace("\\", "/")
    return "/test/" in p or "/tests/" in p or bool(re.search(r"_test\.(ex|exs)$", p))


def _corpus_test(roots):
    env = dict(os.environ,
               BESTOWEN_CORPUS=":".join(str(r) for r in roots))
    run = subprocess.run(["cargo", "test", "--release", "--test", "corpus",
                          "--", "--nocapture"], cwd=ROOT, env=env,
                         capture_output=True, text=True)
    text = run.stdout + run.stderr
    values = {}
    defects = []
    for label, pattern in [
        ("indexed", r"corpus:\s+(\d+) files"),
        ("files with errors", r"files with errors:\s+(\d+)"),
        ("lost bytes", r"lost bytes:\s+(\d+)"),
    ]:
        found = re.search(pattern, text)
        if found is None:
            defects.append(f"corpus test did not report {label}")
        else:
            values[label] = int(found.group(1))
    failing = [line.strip().partition("failing file: ")[2].strip()
               for line in text.splitlines()
               if "failing file: " in line]
    values["library errors"] = sum(not _is_fixture(p) for p in failing)
    values["test fixtures"] = sum(_is_fixture(p) for p in failing)
    return values, {"failing": failing}, defects


def _sites(roots):
    bare = qualified = 0
    for root in roots:
        run = subprocess.run([str(CLI), "sites", str(root)], cwd=ROOT,
                             capture_output=True, text=True)
        if run.returncode:
            return None, [f"{root}: could not list call sites"]
        for line in run.stdout.splitlines():
            parts = line.split("\t")
            if len(parts) != 3:
                continue
            target = parts[2].rpartition("/")[0]
            if "." in target:
                qualified += 1
            else:
                bare += 1
    return {"bare": bare, "qualified": qualified}, []


def _measure(roots):
    values = {"public repositories": len(roots), "collected": _collected(roots)}
    evidence, _, defects = _corpus_test(roots)
    values.update(evidence)
    sites, site_defects = _sites(roots)
    if sites:
        values.update(sites)
    defects.extend(site_defects)
    return values, evidence, defects


def _claim(readme, label, value, pattern):
    found = re.search(pattern, readme)
    if found is None:
        return None, (f"{label}: the README no longer quotes {value} "
                      f"(looked for {pattern!r})")
    quoted = found.group(1).replace(",", "")
    line = f"  {label}: {found.group(0)[:72]}"
    if quoted != str(value):
        return line, (f"{label}: README says {found.group(1)}, the corpus "
                      f"reports {value}")
    return line, None


CLAIMS = [
    ("public repositories", r"(\d+)\s+public(?:\s+open-source)?\s+repositories"),
    ("collected", r"([\d,]+) collected files"),
    ("indexed", r"([\d,]+) indexed after hidden-directory exclusion"),
    ("library errors", r"(\d+) library parse errors"),
    ("test fixtures", r"(\d+) intentionally broken fixtures"),
    ("lost bytes", r"(\d+) lost bytes"),
    ("bare", r"([\d,]+) bare call sites"),
    ("qualified", r"([\d,]+) qualified call sites"),
]


def _table_defects(readme, where="README.md"):
    """Check each table against its own header, across wrapped rows."""
    def cells(text):
        return len(re.findall(r"(?<!\\)\|", text))

    out = []
    header = None
    acc = 0
    start = 0
    for n, line in enumerate(readme.splitlines(), 1):
        if not line.strip():
            if acc:
                out.append(f"{where}: table row at line {start} ends with {acc} "
                           f"pipes, its header has {header}")
            header, acc = None, 0
            continue
        if line.startswith("|"):
            if header is None:
                header, acc, start = cells(line), 0, n
            if not acc:
                start = n
            acc += cells(line)
            if acc >= header:
                if acc != header:
                    out.append(f"{where}: table row at line {start} has {acc} "
                               f"pipes, its header has {header}")
                acc = 0
        elif header is None:
            continue
    if acc:
        out.append(f"{where}: table row at line {start} ends with {acc} "
                   f"pipes, its header has {header}")
    return out


def _index_defects(readme, tracked):
    """Every path in the documentation index must be tracked."""
    if INDEX_HEADER not in readme:
        return ["the documentation index table is missing"]
    idx = readme[readme.index(INDEX_HEADER):]
    if "\n\n" in idx:
        idx = idx[:idx.index("\n\n")]
    paths = re.findall(r"`([\w./-]+)`", idx)
    if not paths:
        return ["the documentation index yielded no paths, so it was not checked"]
    return [f"documentation index names {p}, which is not tracked"
            for p in paths if p not in tracked]


def _em_dash_defects(texts):
    return [f"{name} carries an em dash" for name, text in texts.items()
            if "\u2014" in text]


def _package_defects(readme):
    run = subprocess.run(["cargo", "package", "--allow-dirty", "--quiet",
                          "--list"], cwd=ROOT, capture_output=True, text=True)
    if run.returncode:
        return ["cargo package --list could not enumerate the crate"]
    count = len(run.stdout.strip().splitlines())
    found = re.search(PACKAGE, readme)
    if found is None:
        return ["the release readiness row no longer quotes a package size"]
    if int(found.group(1)) != count:
        return [f"package file count: README says {found.group(1)}, cargo "
                f"lists {count}"]
    return []


def _selftest():
    """Prove each check can still fail, without a corpus or a build."""
    failures = []
    good = "19 public open-source repositories. 4,157 collected files."
    if _claim(good, "collected", 4157, r"([\d,]+) collected files")[1]:
        failures.append("selftest: a right figure was rejected")
    if not _claim(good, "collected", 4116, r"([\d,]+) collected files")[1]:
        failures.append("selftest: a wrong figure was accepted")
    table = ("| Measurement | Result |\n|---|---|\n"
             "| good | 1 |\ncontinued cell |\n")
    for what, text, want in [
        ("a well-formed table", table, False),
        ("an unescaped pipe", table.replace("1 |", "a | b |"), True),
        ("a missing separator", table.replace("| 1 |", "1 |"), True),
    ]:
        if bool(_table_defects(text)) != want:
            failures.append(f"selftest: {what} was not classified")
    for what, text, want in [
        ("a tracked path", "| Document | Contents |\n|---|---|\n"
         "| `README.md` | a |\n", False),
        ("an untracked path", "| Document | Contents |\n|---|---|\n"
         "| `absent.md` | a |\n", True),
        ("no index", "no table here\n", True),
    ]:
        if bool(_index_defects(text, {"README.md"})) != want:
            failures.append(f"selftest: {what} was not classified")
    if not _em_dash_defects({"a.md": "one \u2014 two"}):
        failures.append("selftest: an em dash was accepted")
    if _em_dash_defects({"a.md": "one, two"}):
        failures.append("selftest: a comma was called an em dash")
    fixtures = ["/root/test/fixtures/broken.ex",
                "/root/test_fixtures/broken_test.exs"]
    if not all(_is_fixture(p) for p in fixtures):
        failures.append("selftest: a broken fixture was called library source")
    if _is_fixture("/root/lib/app.ex"):
        failures.append("selftest: library source was called a fixture")
    print(f"selftest: 2 figure cases, 3 table cases, 3 index cases, 2 text "
          f"cases and 2 split cases, {len(failures)} failed")
    return 1 if failures else 0


def main():
    if sys.argv[1:2] == ["--selftest"]:
        return _selftest()
    if len(sys.argv) < 2 or not sys.argv[1]:
        print("check_readme_claims needs the full public root set; an empty "
              "check is not a pass", file=sys.stderr)
        return 2
    roots = [pathlib.Path(r) for r in sys.argv[1].split(":") if r]
    missing = [str(r) for r in roots if not r.is_dir()]
    if not roots or missing:
        print(f"public roots missing: {missing or 'none given'}", file=sys.stderr)
        return 2

    readme = README.read_text()
    tracked = _tracked()
    texts = {name: (ROOT / name).read_text()
             for name in sorted(_tracked(["*.md"]))}

    values, evidence, failures = _measure(roots)
    lines = []
    for label, pattern in CLAIMS:
        if label not in values:
            continue
        line, failure = _claim(readme, label, values[label], pattern)
        if line:
            lines.append(line)
        if failure:
            failures.append(failure)

    failures.extend(_index_defects(readme, tracked))
    failures.extend(_em_dash_defects(texts))
    for name, text in texts.items():
        failures.extend(_table_defects(text, name))
    failures.extend(_package_defects(readme))

    print(f"  public roots {values.get('public repositories', len(roots))} · "
          f"collected {values.get('collected', '?')} · "
          f"indexed {values.get('indexed', '?')} · "
          f"bare {values.get('bare', '?')} · "
          f"qualified {values.get('qualified', '?')}")
    for line in lines:
        print(line)
    for failure in failures:
        print(f"  MISMATCH {failure}", file=sys.stderr)
    if failures:
        return 1
    print("  README figures match the full public corpus and the tracked tree")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
