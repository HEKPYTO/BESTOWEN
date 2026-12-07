#!/usr/bin/env python3
"""Reviewed exceptions for the all-files semantic gate.

`scripts/gate_exceptions.json` lists, entry by entry, the findings and probe
candidates that a human inspected and classified as intentional test
artifacts: broken fixtures, duplicate-definition tests, quoted fake modules,
protocol/introspection calls, test-harness captures, and the like. Matching
is exact -- corpus root, relative file, line, and (when present) column,
symbol/arity, or message must all agree -- so a new finding at a new site
fails the gate until a human reviews it and adds an entry with a reason.

Entry shape:
    {"kind": "zero_findings" | "bare_probe" | "qualified_probe",
     "corpus": "elixir-lang/elixir",          # last two path components
     "file": "lib/.../file.exs",              # relative to the corpus root
     "line": 123, "column": 45,                # column as the checker reports it
     "symbol": "Foo.bar", "arity": 2,          # probes; zero_findings uses message
     "message": "exact checker message",      # zero_findings only
     "category": "quoted_fake_module",
     "reason": "human sentence justifying the entry"}
"""
import json
import pathlib

DEFAULT = pathlib.Path(__file__).with_name("gate_exceptions.json")


def load(path=None):
    """All manifest entries; a missing manifest is an empty one, never an error."""
    p = pathlib.Path(path) if path else DEFAULT
    try:
        data = json.loads(p.read_text())
    except FileNotFoundError:
        return []
    return data.get("exceptions", []) if isinstance(data, dict) else data


def corpus_label(root) -> str:
    """`.../public_corpus/elixir-lang/elixir` -> `elixir-lang/elixir`."""
    parts = pathlib.Path(root).parts
    return "/".join(parts[-2:]) if len(parts) >= 2 else (parts[0] if parts else "")


def rel_file(root, path) -> str:
    """`path` relative to `root` (raw or resolved), else the path unchanged."""
    p = pathlib.Path(path)
    for base in (pathlib.Path(root), pathlib.Path(root).resolve()):
        try:
            return str(p.relative_to(base))
        except ValueError:
            continue
    return str(p)


def find(entries, kind, corpus, file, line=None, column=None, symbol=None,
         arity=None, message=None):
    """The entry exactly matching this site, or None.

    Every field present on the entry must agree with the site; an entry
    without a line never matches, so no entry is broader than one site.
    """
    for e in entries:
        if e.get("kind") != kind or e.get("corpus") != corpus \
                or e.get("file") != file or "line" not in e:
            continue
        if e["line"] != line:
            continue
        if "column" in e and e["column"] != column:
            continue
        if "symbol" in e and e["symbol"] != symbol:
            continue
        if "arity" in e and e["arity"] != arity:
            continue
        if "message" in e and e["message"] != message:
            continue
        return e
    return None


def category_of(entry) -> str:
    return entry.get("category") or entry.get("reason") or "classified"
