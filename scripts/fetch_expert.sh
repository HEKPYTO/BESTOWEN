#!/usr/bin/env bash
# Fetch `expert` so the differential harness and the benchmark have an oracle.
#
#   scripts/fetch_expert.sh            # download and warm its engine
#   scripts/fetch_expert.sh --check    # report whether it is usable, change nothing
#
# `expert` is the reference this project is measured against (the release bar). It is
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

# `uname -m` is not the release's arch name: it reports `x86_64` where the
# assets are `amd64`, and `aarch64` where they are `arm64`. Mapping it here --
# before both the URL and the digest lookup -- is what keeps those two from
# disagreeing. Building the URL straight from `uname -m` produced
# `expert_linux_x86_64`, which 404s, and made the `expert_linux_amd64` digest
# below unreachable: the script looked like it supported Linux and could not
# fetch there. The unlisted-platform branch was hiding it.
case "$(uname -s)/$(uname -m)" in
  Darwin/arm64)  ASSET=expert_darwin_arm64 ;;
  Darwin/x86_64) ASSET=expert_darwin_amd64 ;;
  Linux/aarch64|Linux/arm64) ASSET=expert_linux_arm64 ;;
  Linux/x86_64)  ASSET=expert_linux_amd64 ;;
  *)
    echo "expert 0.1.11 publishes no binary for $(uname -s)/$(uname -m)" >&2
    echo "refusing to fetch an oracle this project cannot verify." >&2
    exit 1 ;;
esac

URL="https://github.com/expert-lsp/expert/releases/download/v${VERSION}/${ASSET}"

# The digest of the binary, pinned before it is trusted. Every number the
# `>=95% references parity` bar reports is measured against this file, so
# verifying it is the difference between a reproducible measurement and an
# anecdote about whatever arrived over the network.
#
# Keyed on the same $ASSET the URL uses, so a lookup cannot succeed for a
# different binary than the one downloaded. Taken from the release's own
# per-asset digests and cross-checked against the `expert_checksums.txt`
# published beside them.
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
# needs the network. It takes a couple of minutes and is cached for later runs.
#
# `HEX_HOME` is pointed somewhere clean on purpose: an expired OAuth token in
# the default hex config fails the whole fetch with "Unchecked dependencies",
# and that is the documented way this goes wrong.
echo "building expert's engine (a few minutes, then cached)"
HEX_HOME="${HEX_HOME:-/tmp/expert-hex}" "$BIN" --version >/dev/null 2>&1 || true

echo
echo "expert is ready. Record the oracle against the current engine with:"
echo "  cargo build --bins"
echo "  cargo run --quiet --manifest-path harness-bench/Cargo.toml -- capture \\"
echo "      --expert $BIN --bestowen target/debug/bestowen \\"
echo "      --sites tests/differential/sites.json \\"
echo "      --out tests/differential/expert-oracle.json"
echo
echo "then score it with:"
echo "  cargo test --release --test differential -- --nocapture"
echo "  scripts/benchmark.sh"