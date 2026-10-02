#!/usr/bin/env python3
"""Re-record *this engine's* answers in the differential oracle.

`tests/differential/expert-oracle.json` holds two answers per probe: what
`expert` said, and what this engine said when the oracle was captured. The
cross-check in `tests/differential.rs` asserts the recorded answer matches what
the current library computes, so the headline describes code a client actually
runs rather than a build nobody has.

Any parser or index change moves that number and the recorded copy goes stale.
This re-records **only** the `bestowen` field, by asking the current release
server, and leaves every `expert` answer byte-identical -- those can only be
refreshed by re-running `capture.py` against a real `expert` binary.

    cargo build --release
    python3 scripts/refresh_oracle_answers.py
    git diff --stat tests/differential/expert-oracle.json

It refuses to write if any `expert` answer would change.
"""
import importlib.util
import json
import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
HERE = ROOT / "tests/differential"
ORACLE = HERE / "expert-oracle.json"
SITES = HERE / "sites.json"
FIXTURE = HERE / "fixture"
BINARY = ROOT / "target/release/bestowen"


def load_capture():
    spec = importlib.util.spec_from_file_location("capture", HERE / "capture.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def main():
    if not BINARY.exists():
        raise SystemExit(f"missing {BINARY}; run `cargo build --release` first")
    capture = load_capture()
    root = FIXTURE.resolve()
    sites = json.loads(SITES.read_text())
    probes = sites["probes"]

    oracle = json.loads(ORACLE.read_text())
    expert_before = json.dumps([r.get("expert") for r in oracle["results"]], sort_keys=True)

    sources = capture.sources_of(root)
    results = [{} for _ in probes]
    server = capture.Server([str(BINARY), "--stdio"], "/tmp/refresh-oracle.log")
    try:
        server.initialize(root, sources)
        capture.ask(server, root, probes, results, "bestowen", timeout=60)
    finally:
        server.kill()

    fresh = {site["id"]: result.get("bestowen") for site, result in zip(probes, results)}
    changed = 0
    for record in oracle["results"]:
        new = fresh.get(record["id"], record.get("bestowen"))
        if new != record.get("bestowen"):
            record["bestowen"] = new
            changed += 1
    if expert_before != json.dumps([r.get("expert") for r in oracle["results"]], sort_keys=True):
        raise SystemExit("an expert answer would change; refusing to write")
    ORACLE.write_text(json.dumps(oracle, indent=2) + "\n")
    print(f"refreshed {changed} bestowen answer(s); expert answers untouched")


if __name__ == "__main__":
    main()
