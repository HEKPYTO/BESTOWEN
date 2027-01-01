#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
cd "$repo_root"

version=$(awk -F'"' '/^\[package\]/{in_package=1; next} /^\[/{in_package=0} in_package && /^version[[:space:]]*=/ {print $2; exit}' Cargo.toml)
target=$(rustc -vV | sed -n 's/^host:[[:space:]]*//p')
if [ -z "$version" ] || [ -z "$target" ]; then
    echo "package-release: cannot resolve package version or target" >&2
    exit 1
fi

if ! cargo build --locked --release --bin bestowen --bin bestowen-cli; then
    echo "package-release: build failed" >&2
    exit 1
fi

for bin in bestowen bestowen-cli; do
    if ! "target/release/$bin" --version; then
        echo "package-release: $bin --version failed" >&2
        exit 1
    fi
done

stage="dist/bestowen-$version-$target"
archive="$stage.tar.gz"
rm -rf "$stage"
mkdir -p "$stage"
cp target/release/bestowen target/release/bestowen-cli README.md LICENSE NOTICE "$stage/"
chmod 755 "$stage/bestowen" "$stage/bestowen-cli"
chmod 644 "$stage/README.md" "$stage/LICENSE" "$stage/NOTICE"
find "$stage" -exec touch -t 200001010000 {} +

tmp_archive="$archive.tmp.$$"
trap 'rm -f "$tmp_archive"' EXIT
(cd dist && tar -cf - \
    "${stage#dist/}/bestowen" \
    "${stage#dist/}/bestowen-cli" \
    "${stage#dist/}/README.md" \
    "${stage#dist/}/LICENSE" \
    "${stage#dist/}/NOTICE") | gzip -n > "$tmp_archive"
mv "$tmp_archive" "$archive"
trap - EXIT

if command -v shasum >/dev/null 2>&1; then
    checksum=$(shasum -a 256 "$archive" | awk '{print $1}')
else
    checksum=$(sha256sum "$archive" | awk '{print $1}')
fi
printf 'archive: %s\nsha256: %s\n' "$archive" "$checksum"
