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
ASSET="expert_$(uname -s | tr 'A-Z' 'a-z')_$(uname -m)"
URL="https://github.com/expert-lsp/expert/releases/download/v${VERSION}/${ASSET}"

# The digest of the binary, pinned before it is trusted. Every number the
# `>=95% references parity` bar reports is measured against this file, so
# verifying it is the difference between a reproducible measurement and an
# anecdote about whatever arrived over the network.
#
# Taken from the release's own per-asset digests, and cross-checked against
# the `expert_checksums.txt` published beside them. An unpinned platform is an
# error, not a warning: an oracle that cannot be verified but runs anyway is
# precisely what this prevents.
case "$ASSET" in
  expert_darwin_arm64) EXPECTED_SHA256=3ee75d20b494c065856cf3aa8ff0d6ab6dec5109e10b25d4f93fca57bf94050c ;;
  expert_darwin_amd64) EXPECTED_SHA256=524977923fce54a097999b6a950aa329f219aa5279b5e6a6fedb144af06b24a3 ;;
  expert_linux_arm64)  EXPECTED_SHA256=742b6b1381585dc34627ac3de123d8efd2f9c57e1b56e7224802c6256c709fc8 ;;
  expert_linux_amd64)  EXPECTED_SHA256=59435e56710dcacae26062a7c8b43913f04c2b9cb1d3bc8a229fa47421e30ab4 ;;
  *)
    echo "no pinned digest for $ASSET" >&2
    echo "refusing to fetch an oracle this project cannot verify." >&2
    exit 1 ;;
esac

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

check_only=0
[ "${1:-}" = "--check" ] && check_only=1

if [ -x "$BIN" ]; then
  echo "expert is present at $BIN"
  got="$(sha256_of "$BIN")"
  if [ "$got" = "$EXPECTED_SHA256" ]; then
    echo "digest matches the pinned sha256"
  else
    echo "digest mismatch: $got is not the pinned $EXPECTED_SHA256" >&2
    echo "this is not the expert this project measured against. Delete it and refetch." >&2
    exit 1
  fi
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
TMP="$BIN.part"
curl --fail --location --silent --show-error -o "$TMP" "$URL"

got="$(sha256_of "$TMP")"
if [ "$got" != "$EXPECTED_SHA256" ]; then
  rm -f "$TMP"
  echo "digest mismatch: downloaded $got, pinned $EXPECTED_SHA256" >&2
  echo "refusing to make it executable. Nothing was written to $BIN." >&2
  exit 1
fi

mv "$TMP" "$BIN"
chmod +x "$BIN"
echo "verified sha256, wrote $(wc -c < "$BIN" | tr -d ' ') bytes to $BIN"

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