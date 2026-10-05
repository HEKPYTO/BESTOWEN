#!/usr/bin/env bash
# Ratchet on public, production Elixir.
#
#   scripts/public_corpus_check.sh
#
# Run `scripts/fetch_public_corpus.sh` first. This is a SECOND measurement, not
# a replacement baseline: the initial milestone exit bar is written against the public
# corpus, and folding these clones into that default would move its denominator
# and invalidate every figure the README publishes. So this runs its own sweep
# and reports its own number beside nothing else.
#
# Why a ratchet and not a zero: a parser is never going to parse 100% of the
# ecosystem, and an assert of zero would be red on day one and get disabled
# within a week. The bar is the number measured on 2026-10-05. It passes today
# and fails the moment a twenty-ninth file appears -- which is the only way a
# regression announces itself before the release.
#
# The 28 are real deployed code, not fixtures. See
# `docs/research/evidence/corpus-inventory.md (second tier: public production Elixir)` for the breakdown.

set -uo pipefail
cd "$(dirname "$0")/.." || exit 2

DEST="${BESTOWEN_PUBLIC_CORPUS:-$HOME/<public_corpus>}"
BASELINE=28
MIN_REPOS=8

if [ ! -d "$DEST" ]; then
  echo "  (no public corpus at $DEST -- run scripts/fetch_public_corpus.sh)"
  exit 0
fi

roots=("$DEST"/*/*)
present=0
for r in "${roots[@]}"; do
  [ -d "$r" ] && present=$((present + 1))
done
files=$(find "$DEST" \( -name '*.ex' -o -name '*.exs' \) \
        -not -path '*/.git/*' -not -path '*/deps/*' -not -path '*/_build/*' \
        2>/dev/null | wc -l | tr -d ' ')
echo "  public corpus: $present repos, $files .ex/.exs files"

if [ "$present" -lt "$MIN_REPOS" ]; then
  # A thin fetch would otherwise read as "0 errors over a small corpus", which
  # looks like success over the ecosystem while testing three repositories.
  echo "  FAIL only $present of $MIN_REPOS expected repos present; a thin fetch" >&2
  echo "       is not a pass. Re-run scripts/fetch_public_corpus.sh." >&2
  exit 1
fi

corpus=$(IFS=:; echo "${roots[*]}")
out=$(BESTOWEN_CORPUS="$corpus" BESTOWEN_EBIN="${BESTOWEN_EBIN:-}" \
      cargo test --release --test corpus -- --nocapture 2>&1)
line=$(echo "$out" | grep "files with errors")
got=$(echo "$line" | grep -oE "files with errors: +[0-9]+" | grep -oE "[0-9]+$")
[ -z "$got" ] && got=$(echo "$line" | grep -oE "[0-9]+" | head -1)
echo "  $line"
echo "$out" | grep -E "lost bytes|empty trees|structural problems" | sed 's/^ */  /'

if [ -z "$got" ]; then
  echo "  FAIL the sweep printed no file count" >&2
  exit 1
fi

if [ "$got" -gt "$BASELINE" ]; then
  # Library source and test fixtures are not the same defect. A navigation tool
  # is defeated by the former; the latter is a scoping question. Reported apart
  # so a regression in either is attributable.
  echo "  FAIL $got files with errors, baseline $BASELINE. Which repo:" >&2
  for r in "${roots[@]}"; do
    n=$(BESTOWEN_CORPUS="$r" cargo test --release --test corpus -- --nocapture 2>&1 \
        | grep -oE "files with errors: +[0-9]+" | grep -oE "[0-9]+$")
    [ -n "$n" ] && [ "$n" -gt 0 ] && echo "        ${r#$DEST/}: $n" >&2
  done
  exit 1
fi

echo "  public corpus: $got files with errors (baseline $BASELINE) -- ok"
