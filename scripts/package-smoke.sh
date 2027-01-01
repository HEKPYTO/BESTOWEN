#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
cd "$repo_root"

cargo run --quiet --locked --manifest-path harness-gates/Cargo.toml -- notice_check --selftest
cargo run --quiet --locked --manifest-path harness-gates/Cargo.toml -- notice_check

version=$(awk -F'"' '/^\[package\]/{in_package=1; next} /^\[/{in_package=0} in_package && /^version[[:space:]]*=/ {print $2; exit}' Cargo.toml)
if [ -z "$version" ]; then
    echo "package-smoke: cannot resolve package version" >&2
    exit 1
fi

package_flags=(--locked --quiet)
dirty_tracked="$(git status --porcelain --untracked-files=no)"
if [ -n "$dirty_tracked" ]; then
    if [ "${GITHUB_ACTIONS:-}" = "true" ]; then
        echo "package-smoke: refusing to package dirty tracked files in CI" >&2
        printf '%s\n' "$dirty_tracked" >&2
        exit 1
    fi
    echo "package-smoke: warning: packaging dirty tracked files:" >&2
    printf '%s\n' "$dirty_tracked" >&2
    package_flags+=(--allow-dirty)
fi
cargo package "${package_flags[@]}"
crate_file="target/package/bestowen-$version.crate"
if [ ! -f "$crate_file" ]; then
    echo "package-smoke: missing $crate_file" >&2
    exit 1
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tar -xzf "$crate_file" -C "$work"
pkg="$work/bestowen-$version"
if [ ! -d "$pkg" ]; then
    echo "package-smoke: crate did not unpack to $pkg" >&2
    exit 1
fi
if [ ! -f "$pkg/LICENSE" ] || [ ! -f "$pkg/NOTICE" ]; then
    echo "package-smoke: packaged crate is missing LICENSE or NOTICE" >&2
    exit 1
fi
(cd "$pkg" && env -u BESTOWEN_CORPUS cargo test --locked --offline --quiet)
printf 'package-smoke: %s verified (%s files)\n' "$crate_file" "$(cargo package "${package_flags[@]}" --list | wc -l | tr -d ' ')"
