#!/usr/bin/env bash
# Validate `bestowen-cli check` output against the published SARIF 2.1.0 schema.
#
# The release bar is "validates against the SARIF 2.1.0 schema". The Rust test
# in tests/sarif.rs pins the invariants the schema requires so a regression
# names itself without any tooling; this script is the stronger check, running
# a real JSON Schema validator over a real corpus.
#
set -euo pipefail

project="${1:-.}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
ajv_cli_version="5.0.0"
schema_url="https://json.schemastore.org/sarif-2.1.0.json"
schema_sha256="c96eb2d311c37b0a38cbd18c52d79a68f778bbd2d831abed7412d9850740f785"

if ! curl --fail --location --silent --show-error -o "$work/sarif-schema.json" "$schema_url"; then
  echo "error: could not fetch the SARIF 2.1.0 schema from $schema_url" >&2
  echo "error: validation did not run; restore network access to the schema store and retry" >&2
  exit 1
fi
if command -v sha256sum >/dev/null 2>&1; then
  actual_sha256="$(sha256sum "$work/sarif-schema.json" | cut -d' ' -f1)"
else
  actual_sha256="$(shasum -a 256 "$work/sarif-schema.json" | cut -d' ' -f1)"
fi
if [ "$actual_sha256" != "$schema_sha256" ]; then
  echo "error: fetched schema sha256 $actual_sha256 does not match the pinned $schema_sha256" >&2
  echo "error: the published schema changed or the download was corrupted; update the pin deliberately" >&2
  exit 1
fi
if ! command -v npx >/dev/null 2>&1; then
  echo "error: npx is required to run the pinned ajv-cli $ajv_cli_version; install Node.js" >&2
  exit 1
fi

check_status=0
cargo run --release --quiet --bin bestowen-cli -- check "$project" > "$work/out.json" || check_status=$?
if [ "$check_status" -gt 1 ]; then
  echo "error: bestowen-cli check exited $check_status for $project; no SARIF output to validate" >&2
  exit 1
fi

results="$(jq -r '.runs[0].results | length' "$work/out.json")"
echo "validating $results results from $project"

# `--strict=false`: the SARIF schema annotates `format: uri` / `date-time` on
# optional fields, and ajv without format plugins warns about those keywords.
# They are annotations on fields this tool does not emit.
npx --yes "ajv-cli@$ajv_cli_version" validate \
  --spec=draft7 \
  --strict=false \
  -s "$work/sarif-schema.json" \
  -d "$work/out.json"