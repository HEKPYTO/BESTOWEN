#!/usr/bin/env bash
# Validate `bestowen-cli check` output against the published SARIF 2.1.0 schema.
#
# Roadmap 3.8's bar is "validates against the SARIF 2.1.0 schema". The Rust test
# in tests/sarif.rs pins the invariants the schema requires so a regression
# names itself without any tooling; this script is the stronger check, running
# a real JSON Schema validator over a real corpus.
#
# Requires `ajv-cli` (npm i -g ajv-cli). Exits non-zero on invalid output.
set -euo pipefail

project="${1:-.}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl -sSL -o "$work/sarif-schema.json" https://json.schemastore.org/sarif-2.1.0.json

cargo run --release --quiet --bin bestowen-cli -- check "$project" > "$work/out.json"

results="$(python3 -c "import json,sys;print(len(json.load(open(sys.argv[1]))['runs'][0]['results']))" "$work/out.json")"
echo "validating $results results from $project"

# `--strict=false`: the SARIF schema annotates `format: uri` / `date-time` on
# optional fields, and ajv without format plugins warns about those keywords.
# They are annotations on fields this tool does not emit.
ajv validate \
  --spec=draft7 \
  --strict=false \
  -s "$work/sarif-schema.json" \
  -d "$work/out.json"