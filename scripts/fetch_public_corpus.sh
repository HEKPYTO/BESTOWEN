#!/usr/bin/env bash
# Fetch public, production Elixir repositories to test against.
#
#   scripts/fetch_public_corpus.sh            # clone what is missing
#   scripts/fetch_public_corpus.sh --check    # report what is present, fetch nothing
#   scripts/fetch_public_corpus.sh --list     # print the list and stop
#
# The baseline corpus is a private workspace: seven apps, one house style, one
# set of library choices. A parser that only ever sees that will be reported on
# by nobody who does not know it. These are the repositories an Elixir shop
# actually deploys -- the web framework, the database layer, the job system, the
# GraphQL server -- so the parse-failure rate and the warm-latency figures are
# measured over code the ecosystem wrote, not code one workspace wrote.
#
# Shallow clones (`--depth 1`), and a repo that fails to clone is reported and
# skipped rather than failing the run: a network hiccup on one project must not
# look like a parser defect on the other nine.

set -uo pipefail

DEST="${BESTOWEN_PUBLIC_CORPUS:-}"
need_dest() {
  if [ -z "$DEST" ]; then
    echo "  BESTOWEN_PUBLIC_CORPUS is unset; set it to the clone destination, then re-run:" >&2
    echo "    BESTOWEN_PUBLIC_CORPUS=/path/to/public_corpus scripts/fetch_public_corpus.sh" >&2
    exit 2
  fi
}

# org/repo -- real projects with production deployments behind them.
REPOS=(
  "phoenixframework/phoenix"
  "elixir-ecto/ecto"
  "phoenixframework/phoenix_live_view"
  "oban-bg/oban"
  "dashbitco/broadway"
  "elixir-plug/plug"
  "absinthe-graphql/absinthe"
  "elixir-mint/mint"
  "livebook-dev/livebook"
  "nerves-project/nerves"
  "swoosh/swoosh"
  "elixir-lang/elixir"
  # 1007 files / 120k lines: the release scale bar, and a deployed
  # language server rather than a web app.
  "elixir-lsp/elixir-ls"
  # Added after the first sweep: every defect so far came from public code, and
  # GenDAP was only reachable through elixir-ls' vendored copy rather than as a
  # project in its own right.
  "hexpm/hex"
  "elixir-ecto/ecto_sql"
  "sneako/finch"
  "wojianda/req"
  "nccgroup/sobelow"
  "open-telemetry/opentelemetry-elixir"
  "elixir-lang/gen_stage"
  "dashbitco/nimble_options"
)

list() { printf '%s\n' "${REPOS[@]}"; }

check() {
  local present=0 missing=0
  for r in "${REPOS[@]}"; do
    if [ -d "$DEST/$r" ]; then
      present=$((present + 1))
    else
      missing=$((missing + 1))
      echo "  missing: $r"
    fi
  done
  echo "  public corpus: $present present, $missing missing (in $DEST)"
  [ "$missing" -eq 0 ]
}

case "${1:-}" in
  --list) list; exit 0 ;;
  --check) need_dest; check; exit $? ;;
esac
need_dest

mkdir -p "$DEST" || exit 2
for r in "${REPOS[@]}"; do
  if [ -d "$DEST/$r/.git" ]; then
    echo "  have  $r"
    continue
  fi
  printf '  fetch %-42s ' "$r"
  if git clone --depth 1 --quiet "https://github.com/$r.git" "$DEST/$r" 2>/dev/null; then
    n=$(find "$DEST/$r" \( -name '*.ex' -o -name '*.exs' \) \
         -not -path '*/deps/*' -not -path '*/_build/*' -not -path '*/.git/*' \
         2>/dev/null | wc -l | tr -d ' ')
    echo "ok ($n .ex/.exs files)"
  else
    # A missing repo is a skip, not a failure -- the inventory doc's own rule.
    echo "SKIPPED (clone failed; not a parser result)"
    rm -rf "$DEST/$r"
  fi
done
check
