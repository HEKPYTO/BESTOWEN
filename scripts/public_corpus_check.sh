#!/usr/bin/env bash
# Ratchet on public, production Elixir, split by what the failure actually is.
#
#   scripts/public_corpus_check.sh
#
# Run `scripts/fetch_public_corpus.sh` first. This is a SECOND measurement, not
# a replacement baseline: the initial milestone exit bar is written against a default
# baseline, and folding these clones into that default would move its
# denominator and invalidate every figure the README publishes. So this runs
# and reports its own numbers beside nothing else.
#
# Why two ratchets and not one. A flat `total <= 28` lets a library regression
# hide inside a test-file improvement: fix three `.exs` fixtures, break one
# `lib/` file, the total falls to 26 and a flat ratchet stays green. Library
# source and test fixtures are not the same defect -- a navigation tool is
# defeated by the first and merely incomplete on the second -- so each gets its
# own number, and neither can be traded against the other.
#
# Not zero: a parser will never cover the whole ecosystem, and an assert of zero
# would be red on day one and disabled within a week. Both bars are the counts
# measured on 2026-10-05 and fail the moment either rises.
#
# See the corpus inventory, "Second tier: public
# production Elixir", for the per-repo table and the construct families.

set -uo pipefail
cd "$(dirname "$0")/.." || exit 2

DEST="${BESTOWEN_PUBLIC_CORPUS:-}"
BASELINE_TOTAL=2
BASELINE_LIB=0
MIN_REPOS=8

if [ -z "$DEST" ]; then
  echo "  (public corpus: BESTOWEN_PUBLIC_CORPUS unset -- skipping; fetch with BESTOWEN_PUBLIC_CORPUS=/path/to/public_corpus scripts/fetch_public_corpus.sh)"
  exit 0
fi

if [ ! -d "$DEST" ]; then
  echo "  (no public corpus at $DEST -- fetch with BESTOWEN_PUBLIC_CORPUS=$DEST scripts/fetch_public_corpus.sh)"
  exit 0
fi

roots=("$DEST"/*/*)
present=0
files=0
for r in "${roots[@]}"; do
  if [ -d "$r" ]; then
    present=$((present + 1))
    files=$((files + $(find "$r" \( -name '*.ex' -o -name '*.exs' \) \
                   -not -path '*/.git/*' -not -path '*/deps/*' \
                   -not -path '*/_build/*' 2>/dev/null | wc -l | tr -d ' ')))
  fi
done
echo "  public corpus: $present repos, $files .ex/.exs files"

if [ "$present" -lt "$MIN_REPOS" ]; then
  # A thin fetch would otherwise read as "0 errors over a small corpus", which
  # looks like success over the ecosystem while testing three repositories.
  echo "  FAIL only $present of $MIN_REPOS expected repos present; a thin fetch" >&2
  echo "       is not a pass. Re-run with BESTOWEN_PUBLIC_CORPUS=$DEST scripts/fetch_public_corpus.sh." >&2
  exit 1
fi

corpus=$(IFS=:; echo "${roots[*]}")
out=$(BESTOWEN_CORPUS="$corpus" BESTOWEN_EBIN="${BESTOWEN_EBIN:-}" \
      cargo test --release --test corpus -- --nocapture 2>&1)
out_tmp=$(mktemp)
trap 'rm -f "$out_tmp"' EXIT
printf '%s\n' "$out" > "$out_tmp"
rg "^corpus:|files with errors|lost bytes|empty trees|structural problems" "$out_tmp" \
  | sed 's/^ *//; s/^/  /'

# `tests/corpus.rs` prints one `failing file:` line per offending path, so the
# split is read off the same measurement the total comes from rather than from
# a second, differently-scoped walk.
failing=$(rg "failing file:" "$out_tmp" | sed 's/.*failing file: //')
[ -z "$failing" ] && rg -q "files with errors:  0 " "$out_tmp" && failing=""
if [ -z "$failing" ] && ! rg -q "failing file:" "$out_tmp"; then
  echo "  FAIL the sweep printed no file list; the ratchet cannot classify it" >&2
  exit 1
fi

# A path under a test directory, or named `*_test.ex{,s}`, is a fixture. Anything
# else is shipped library source -- including Elixir's own suites, which live at
# `lib/<app>/test/...`, and `doctests.ex`, which is not a test file.
fixtures=$(echo "$failing" | rg -c "/(test|tests)/|_test\.(ex|exs)$" || echo 0)
total=$(echo "$failing" | rg -c . || echo 0)
lib=$((total - fixtures))
echo "  library source: $lib (baseline $BASELINE_LIB)   test fixtures: $fixtures"

fail=0
if [ "$lib" -gt "$BASELINE_LIB" ]; then
  echo "  FAIL $lib library files with errors, baseline $BASELINE_LIB:" >&2
  echo "$failing" | rg -v "/(test|tests)/|_test\.(ex|exs)$" \
    | sed "s|$DEST/||; s/^/        /" >&2
  fail=1
fi
if [ "$total" -gt "$BASELINE_TOTAL" ]; then
  echo "  FAIL $total files with errors, baseline $BASELINE_TOTAL. Which repo:" >&2
  for r in "${roots[@]}"; do
    n=$(BESTOWEN_CORPUS="$r" cargo test --release --test corpus -- --nocapture 2>&1 \
        | rg -c "failing file:" || echo 0)
    [ "${n:-0}" -gt 0 ] && echo "        ${r#$DEST/}: $n" >&2
  done
  fail=1
fi
[ "$fail" -eq 0 ] && echo "  public corpus: ok ($lib library, $fixtures test)"
exit "$fail"
