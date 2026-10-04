#!/usr/bin/env bash
# Fetch `expert` so the differential harness and the benchmark have an oracle.
#
#   scripts/fetch_expert.sh            # download and warm its engine
#   scripts/fetch_expert.sh --check    # report whether it is usable, change nothing
#
# `expert` is the reference this project is measured against (roadmap 3.9). It is
# not a dependency of the engine and nothing in `src/` imports it; it exists so
# `tests/differential/` has something independent to compare against. The steps
# are the ones in `tests/differential/README.md` -- this only saves typing them,
# and it writes nothing outside the target directory and the expert cache.
#
# It performs a network download. That is why it is a script and not a build
# step: running it is a decision, and not running it costs nothing but the one
# measurement described in the README.
#
#   expert 0.1.11, darwin/arm64
#   https://github.com/expert-lsp/expert/releases/download/v0.1.11/expert_darwin_arm64
set -euo pipefail

VERSION="0.1.11"
DEST="${EXPERT_BIN:-/tmp/expert-bin}"
BIN="$DEST/expert"
URL="https://github.com/expert-lsp/expert/releases/download/v${VERSION}/expert_$(uname -s | tr 'A-Z' 'a-z')_$(uname -m)"

check_only=0
[ "${1:-}" = "--check" ] && check_only=1

if [ -x "$BIN" ]; then
  echo "expert is present at $BIN"
  "$BIN" --version 2>/dev/null || true
else
  echo "expert is not at $BIN"
fi

if [ "$check_only" = 1 ]; then
  [ -x "$BIN" ] || exit 1
  exit 0
fi

mkdir -p "$DEST"
echo "fetching $URL"
curl --fail --location --silent --show-error -o "$BIN" "$URL"
chmod +x "$BIN"
echo "downloaded $(wc -c < "$BIN" | tr -d ' ') bytes to $BIN"

# The first run builds expert's ElixirSense engine, which is where `Mix.install`
# needs the network. It takes a couple of minutes and caches under
# ~/Library/Caches/expert, so later runs are quick.
#
# `HEX_HOME` is pointed somewhere clean on purpose: an expired OAuth token in
# ~/.hex/hex.config fails the whole fetch with "Unchecked dependencies", and that
# is the documented way this goes wrong.
echo "building expert's engine (a few minutes, then cached)"
HEX_HOME="${HEX_HOME:-/tmp/expert-hex}" "$BIN" --version >/dev/null 2>&1 || true

echo
echo "expert is ready. Record the oracle against the current engine with:"
echo "  cargo build --bins"
echo "  python3 tests/differential/capture.py \\"
echo "      --expert $BIN --bestowen target/debug/bestowen \\"
echo "      --sites tests/differential/sites.json \\"
echo "      --out tests/differential/expert-oracle.json"
echo
echo "then score it with:"
echo "  cargo test --release --test differential -- --nocapture"
echo "  scripts/benchmark.sh"