#!/usr/bin/env bash
set -euo pipefail
ELS_VERSION="0.31.1"
ELS_ASSET="elixir-ls-v${ELS_VERSION}.zip"
ELS_URL="https://github.com/elixir-lsp/elixir-ls/releases/download/v${ELS_VERSION}/${ELS_ASSET}"
ELS_SHA256="bac08322ea3698157eb2373bb5b65e38c15df9dd41e1c06f142f874367fa472f"
LEX_VERSION="0.7.3"
LEX_ASSET="lexical-v${LEX_VERSION}.tar.gz"
LEX_URL="https://github.com/lexical-lsp/lexical/archive/refs/tags/v${LEX_VERSION}.tar.gz"
LEX_SHA256="2b6d02cd98d63d9d7263ba159601b2a948a5a7821cefa49123bdfe981ed3a7dc"
DEST="${BESTOWEN_COMPETITORS_DIR:-/tmp/bestowen-competitors}"
CHECK_ONLY=0
usage() {
    echo "usage: $0 [--dest DIR] [--check]" >&2
    echo "  --dest DIR  write only under DIR (default: BESTOWEN_COMPETITORS_DIR or /tmp/bestowen-competitors)" >&2
    echo "  --check     verify pinned downloads and unpacked or built tools; change nothing" >&2
}
while [ $# -gt 0 ]; do
    case "$1" in
        --check) CHECK_ONLY=1; shift ;;
        --dest) [ $# -ge 2 ] || { usage; exit 2; }; DEST="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "unknown argument: $1" >&2; usage; exit 2 ;;
    esac
done
case "$DEST" in
    ""|/) echo "refusing to use destination '$DEST'" >&2; exit 1 ;;
esac
REPO_DIR="$(cd "$(dirname "$0")/.." && pwd)"
PATCH_FILE="$REPO_DIR/scripts/lexical-version-gate.patch"
DOWNLOADS="$DEST/downloads"
ELS_DIR="$DEST/elixir-ls"
ELS_CACHES="$ELS_DIR/caches"
LEX_DIR="$DEST/lexical"
LEX_SRC="$DEST/lexical-src"
LEX_BUILD_HOME="$DEST/lexical-build"
sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    else
        shasum -a 256 "$1" | cut -d' ' -f1
    fi
}
verify_file() {
    local label="$1"
    local path="$2"
    local expected="$3"
    local got
    if [ ! -f "$path" ]; then
        echo "$label: missing $path" >&2
        return 1
    fi
    got="$(sha256_of "$path")"
    if [ "$got" != "$expected" ]; then
        echo "$label: sha256 mismatch for $path (got $got, want $expected)" >&2
        return 1
    fi
    echo "$label: sha256 ok $path"
}
download() {
    local label="$1"
    local url="$2"
    local path="$3"
    local expected="$4"
    local tmp
    if [ -f "$path" ]; then
        verify_file "$label" "$path" "$expected"
        return
    fi
    echo "fetching $url"
    tmp="$path.part"
    curl --fail --location --silent --show-error -o "$tmp" "$url"
    verify_file "$label" "$tmp" "$expected"
    mv "$tmp" "$path"
}
run_check() {
    local status=0
    verify_file "elixir-ls $ELS_VERSION" "$DOWNLOADS/$ELS_ASSET" "$ELS_SHA256" || status=1
    verify_file "lexical $LEX_VERSION source" "$DOWNLOADS/$LEX_ASSET" "$LEX_SHA256" || status=1
    if [ -f "$ELS_DIR/launch.exs" ]; then
        echo "elixir-ls: unpacked at $ELS_DIR"
    else
        echo "elixir-ls: not unpacked under $ELS_DIR" >&2
        status=1
    fi
    if [ -x "$ELS_DIR/language_server.sh" ]; then
        echo "elixir-ls: launcher present"
    else
        echo "elixir-ls: language_server.sh missing" >&2
        status=1
    fi
    if [ -x "$LEX_DIR/bin/start_lexical.sh" ]; then
        echo "lexical: built package at $LEX_DIR"
    else
        echo "lexical: built package missing under $LEX_DIR" >&2
        status=1
    fi
    return "$status"
}
if [ "$CHECK_ONLY" = 1 ]; then
    run_check
    exit 0
fi
mkdir -p "$DOWNLOADS" "$ELS_DIR"
download "elixir-ls $ELS_VERSION" "$ELS_URL" "$DOWNLOADS/$ELS_ASSET" "$ELS_SHA256"
if [ ! -f "$ELS_DIR/launch.exs" ]; then
    echo "unpacking elixir-ls into $ELS_DIR"
    if command -v unzip >/dev/null 2>&1; then
        unzip -q -o "$DOWNLOADS/$ELS_ASSET" -d "$ELS_DIR"
    else
        echo "unzip is required to unpack elixir-ls" >&2; exit 1
    fi
fi
if command -v elixir >/dev/null 2>&1; then
    mkdir -p "$ELS_CACHES/mix-installs" "$ELS_CACHES/hex" "$ELS_CACHES/mix"
    if [ -z "$(find "$ELS_CACHES/mix-installs" -mindepth 1 -maxdepth 1 -type d 2>/dev/null)" ]; then
        echo "pre-installing elixir-ls into $ELS_CACHES/mix-installs"
        (
            cd "$ELS_DIR"
            env -u HEX_OFFLINE MIX_INSTALL_DIR="$ELS_CACHES/mix-installs" HEX_HOME="$ELS_CACHES/hex" MIX_HOME="$ELS_CACHES/mix" elixir quiet_install.exs >/dev/null
        )
    fi
else
    echo "warning: elixir not on PATH; skipping elixir-ls pre-install" >&2
fi
download "lexical $LEX_VERSION source" "$LEX_URL" "$DOWNLOADS/$LEX_ASSET" "$LEX_SHA256"
if [ ! -x "$LEX_DIR/bin/start_lexical.sh" ]; then
    rm -rf "$LEX_SRC"
    mkdir -p "$LEX_SRC"
    tar -xzf "$DOWNLOADS/$LEX_ASSET" -C "$LEX_SRC" --strip-components=1
    cat "$PATCH_FILE" | (cd "$LEX_SRC" && patch -p1)
    mkdir -p "$LEX_BUILD_HOME/hex" "$LEX_BUILD_HOME/mix"
    echo "building lexical $LEX_VERSION from source"
    (
        cd "$LEX_SRC"
        export HEX_HOME="$LEX_BUILD_HOME/hex"
        export MIX_HOME="$LEX_BUILD_HOME/mix"
        mix local.hex --force >/dev/null
        mix local.rebar --force >/dev/null
        mix deps.get >/dev/null
        MIX_ENV=prod mix package >/dev/null
    )
    rm -rf "$LEX_DIR"
    mkdir -p "$LEX_DIR"
    cp -R "$LEX_SRC/_build/prod/package/lexical/." "$LEX_DIR/"
fi
run_check
echo
echo "competitors ready under $DEST"
echo "example:"
echo "  scripts/fetch_expert.sh"
echo "  cargo run --quiet --manifest-path harness-bench/Cargo.toml -- benchmark \\"
echo "    --tool 'bestowen=target/release/bestowen --stdio' \\"
echo "    --tool 'expert=/tmp/expert-bin/expert --stdio' \\"
echo "    --tool 'elixir-ls=env -u HEX_OFFLINE ELS_MODE=language_server MIX_INSTALL_DIR=$ELS_CACHES/mix-installs HEX_HOME=$ELS_CACHES/hex MIX_HOME=$ELS_CACHES/mix elixir $ELS_DIR/launch.exs' \\"
echo "    --tool 'lexical=$LEX_DIR/bin/start_lexical.sh' \\"
echo "    --corpus /path/to/corpus --probes 30 --cold-rounds 3 --warm-repeats 5 --timeout 900"
