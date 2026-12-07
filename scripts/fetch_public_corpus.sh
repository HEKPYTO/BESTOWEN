#!/usr/bin/env bash
# Fetch public, production Elixir repositories to test against.
#
#   scripts/fetch_public_corpus.sh            # clone what is missing
#   scripts/fetch_public_corpus.sh --check    # report what is present, fetch nothing
#   scripts/fetch_public_corpus.sh --list     # print the list and stop
#   scripts/fetch_public_corpus.sh --refs    # print org/repo and its pinned sha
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
# look like a parser defect on the other eighteen.
# The SHAs in PINS below are the local public_corpus HEADs the README counts
# were measured against; a missing repo fetches that exact commit. A repo
# with no pin falls back to the shallow latest clone above.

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
  "nccgroup/sobelow"
  "elixir-lang/gen_stage"
  "dashbitco/nimble_options"
)

# Pinned HEAD SHAs from the local public corpus, in REPOS order.
# Format: "org/repo sha".
PINS=(
  "phoenixframework/phoenix bbbf31dda6cfb08c8e776d1e99a3985d891c7e20"
  "elixir-ecto/ecto fdf5a7cc3aa72bc67a68aea75268a028ca0eaba3"
  "phoenixframework/phoenix_live_view efd5bd368d4b15d99c07784b7aeaf72604d95c0f"
  "oban-bg/oban 5203d0c7b16eb97c7cc9cf0a6a34cc6c0ce61701"
  "dashbitco/broadway 0d09c6eceffe849a78383e6ad5ebdad205ba14cc"
  "elixir-plug/plug f6cb9a9d8d001ed3a5e011312e7bd4726d7f124e"
  "absinthe-graphql/absinthe 0de969a8ed6054d79c39aff83f34e494d0a5593b"
  "elixir-mint/mint e4ccc06f9a4aeeed774a3d83c38cf50d5fdbe94e"
  "livebook-dev/livebook 4eb46846a135f905850e87c28b8071050e6f3a0b"
  "nerves-project/nerves 65724556b56f8a7dcbdf128adc0bdc13e266ccb8"
  "swoosh/swoosh 9f74fb4d5704cf3ecb9643b596f59edb6d04727f"
  "elixir-lang/elixir e420b099a498e850bc45ae49657794df562d912c"
  "elixir-lsp/elixir-ls c299a430b413fd4d740e6ef1c03db16c8587d3ec"
  "hexpm/hex 7947c1b7c619472256676f2b961383fd2a802727"
  "elixir-ecto/ecto_sql db2401bdebc05ee493d952345cf8953b35487897"
  "sneako/finch 459d7debbe2f007a49bb2920348544a341db4a7e"
  "nccgroup/sobelow b47ad2fbdda03894dfc4e72d635c52e9a6540832"
  "elixir-lang/gen_stage 6591314f2f9c20bb237fda9b784442a8976bd34c"
  "dashbitco/nimble_options 7e3f8737e80cc7c76c36c3e9932c63dbce2e8229"
)

pin_for() {
  local r="$1" p
  for p in "${PINS[@]}"; do
    case "$p" in
      "$r "*) printf '%s' "${p##* }"; return 0 ;;
    esac
  done
}

refs() {
  local r sha
  for r in "${REPOS[@]}"; do
    sha=$(pin_for "$r")
    printf '%s %s\n' "$r" "${sha:-unpinned}"
  done
}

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
  --refs) refs; exit 0 ;;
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
  fetched=""
  sha=$(pin_for "$r")
  if [ -n "$sha" ]; then
    mkdir -p "$DEST/$r"
    if (cd "$DEST/$r" && git init --quiet && git remote add origin "https://github.com/$r.git" && git fetch --depth 1 origin "$sha" && git checkout --detach FETCH_HEAD) >/dev/null 2>&1; then
      fetched=1
    fi
  elif git clone --depth 1 --quiet "https://github.com/$r.git" "$DEST/$r" 2>/dev/null; then
    fetched=1
  fi
  if [ -n "$fetched" ]; then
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
