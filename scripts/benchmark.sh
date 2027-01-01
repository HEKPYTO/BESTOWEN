#!/usr/bin/env bash
# Bestowen against expert, on this machine, today.
#
# The release bar and the publication rules. The script is the artifact:
# the numbers in the README came out of it, and anyone can re-run it and get
# their own.
#
#   scripts/benchmark.sh                       # the default corpus list
#   BESTOWEN_CORPUS=/path/to/a:/path/to/b scripts/benchmark.sh
#
# What it prints, and why each part is there:
#
#   * the machine and the load average, before and after. This box is shared
#     and often saturated; a timing taken on a loaded machine is only
#     meaningful next to the load it was taken under.
#   * every corpus it was asked to measure, including the ones it could not
#     read. A benchmark that quietly drops the corpus it loses on is the
#     marketing kind the publication rules forbid.
#   * cold and warm, separately and labelled. Cold is a fresh process; warm
#     is the same server answering again. Averaging the two is how a
#     cold-start number becomes a warm one.
#   * the references parity figure from tests/differential.rs. Fast and wrong
#     is not a result, so the headline is the agreement rate, not the
#     milliseconds.
#
# It exits non-zero rather than printing an empty comparison when expert
# cannot be run: a benchmark with no baseline measures nothing.
set -uo pipefail

cd "$(dirname "$0")/.." || exit 2

EXPERT=${EXPERT:-/tmp/expert-bin/expert}
BESTOWEN=${BESTOWEN:-target/release/bestowen}
CLI=${CLI:-target/release/bestowen-cli}
ADVERSARIAL=${ADVERSARIAL:-/tmp/expert}
ORACLE=tests/differential/expert-oracle.json
PROBES=${PROBES:-30}
REPEATS=${REPEATS:-15}
COLD_N=${COLD_N:-3}
CONC_CLIENTS=${CONC_CLIENTS:-4}
CONC_REPEATS=${CONC_REPEATS:-5}
# `expert`'s server start shells out to `mix deps.converge`, which reaches the
# Hex registry. With no route to hex.pm that call times out after 60 s *per
# dependency*, so on any real corpus the script printed the corpus header and
# then stalled without printing a row for either tool -- which reads as a broken
# benchmark and is not one. `HEX_OFFLINE=1` makes Hex converge from the
# project's local `deps/`. Measured: index 0K after 24 minutes becomes 94,822K
# in 20 s.
export HEX_OFFLINE="${HEX_OFFLINE:-1}"

RUN_PARITY=yes
ARTIFACTS=${ARTIFACTS:-/tmp/bestowen-benchmark}
TIMEOUT=${TIMEOUT:-600}
CORES=$(sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo '?')

CORPORA=("tests/differential/fixture")
USABLE=()

usage() { sed -n '2,25p' "$0"; }

while [ $# -gt 0 ]; do
    case $1 in
        --expert) EXPERT=$2; shift 2 ;;
        --bestowen) BESTOWEN=$2; shift 2 ;;
        --cli) CLI=$2; shift 2 ;;
        --corpus) CORPORA=("${CORPORA[@]}" "$2"); shift 2 ;;
        --probes) PROBES=$2; shift 2 ;;
        -n|--repeats) REPEATS=$2; shift 2 ;;
        --cold-n) COLD_N=$2; shift 2 ;;
        --concurrent-clients) CONC_CLIENTS=$2; shift 2 ;;
        --concurrent-repeats) CONC_REPEATS=$2; shift 2 ;;
        --timeout) TIMEOUT=$2; shift 2 ;;
        --skip-parity) RUN_PARITY=no; shift ;;
        --help|-h) usage; exit 0 ;;
        *) echo "benchmark.sh: unknown option $1" >&2; usage >&2; exit 2 ;;
    esac
done

load1() {
    if [ -r /proc/loadavg ]; then
        awk '{print $1}' /proc/loadavg
    else
        sysctl -n vm.loadavg 2>/dev/null | tr -d '{}' | awk '{print $1}'
    fi
}
now_ms() { perl -MTime::HiRes=gettimeofday -e 'printf "%d\n", gettimeofday()*1000' 2>/dev/null || echo $(( $(date +%s) * 1000 )); }
ex_files() { find "$1" -name '*.ex' -not -path '*/_build/*' -not -path '*/deps/*' \
                 -not -path '*/.git/*' 2>/dev/null | wc -l | tr -d ' '; }

die() { echo "benchmark.sh: $*" >&2; exit 2; }

# ---------------------------------------------------------------- preflight

for binary in "$EXPERT" "$BESTOWEN" "$CLI"; do
    [ -x "$binary" ] || die "$binary is missing or not executable.
  A comparison against expert cannot be published without a baseline
  (the publication rules). Install it as tests/differential/README.md
  describes, or pass --expert PATH."
done

EXPERT_VERSION=$("$EXPERT" --version 2>&1 | tail -1)
case "$EXPERT_VERSION" in
    [0-9]*) ;;
    *) die "$EXPERT --version printed '$EXPERT_VERSION', not a version. It is not
  a working expert build, so anything measured against it would be fiction." ;;
esac
RUSTC=$(rustc --version 2>&1)
ELIXIR=$(elixir --version 2>&1 | tail -1)

# The corpora. The committed fixture is always in: it is the one with a
# recorded parity figure. BESTOWEN_CORPUS is the private project list, the
# same variable tests/corpus.rs reads; it is never committed, so it is not
# written here either. ADVERSARIAL is the expert source tree, macro-heavy
# real-world Elixir, and it is included on purpose: it is the corpus most
# likely to beat us.
if [ -n "${BESTOWEN_CORPUS:-}" ]; then
    OLDIFS=$IFS; IFS=:
    for entry in $BESTOWEN_CORPUS; do CORPORA+=("$entry"); done
    IFS=$OLDIFS
fi
if [ -r "$ADVERSARIAL" ]; then CORPORA+=("$ADVERSARIAL"); fi

ELIXIR_LS=""
ELIXIR_LS_SITES=""
if [ -n "${BESTOWEN_PUBLIC_CORPUS:-}" ]; then
    ELIXIR_LS="$BESTOWEN_PUBLIC_CORPUS/elixir-lsp/elixir-ls"
    [ -d "$ELIXIR_LS" ] || die "scale corpus missing at $ELIXIR_LS; fetch it with: BESTOWEN_PUBLIC_CORPUS=$BESTOWEN_PUBLIC_CORPUS scripts/fetch_public_corpus.sh"
    want=$(bash scripts/fetch_public_corpus.sh --refs | awk '$1 == "elixir-lsp/elixir-ls" {print $2}')
    got=$(git -C "$ELIXIR_LS" rev-parse HEAD 2>/dev/null || echo MISSING)
    [ "$got" = "$want" ] || die "elixir-ls corpus $ELIXIR_LS is at $got, pinned $want. Refetch with scripts/fetch_public_corpus.sh."
    found=no
    for c in "${CORPORA[@]}"; do [ "$c" = "$ELIXIR_LS" ] && found=yes; done
    [ "$found" = yes ] || CORPORA+=("$ELIXIR_LS")
    echo "  elixir-ls scale corpus $ELIXIR_LS at pinned $want"
fi

echo "=============================================================="
echo "bestowen vs expert"
echo "  date        $(date '+%Y-%m-%d %H:%M:%S %Z')"
echo "  repo        $(git rev-parse --short HEAD 2>/dev/null || echo 'not a git checkout') \
($(git status --porcelain 2>/dev/null | wc -l | tr -d ' ') uncommitted change(s))"
echo "  cpu         $(sysctl -n hw.model 2>/dev/null || uname -m) x$CORES"
echo "  memory      $(( $(sysctl -n hw.memsize 2>/dev/null || awk '/MemTotal/{print $2 * 1024}' /proc/meminfo 2>/dev/null || echo 0) / 1073741824 )) GiB"
echo "  os          $(sw_vers -productName 2>/dev/null || uname -s) $(sw_vers -productVersion 2>/dev/null || uname -r)"
echo "  rustc       $RUSTC"
echo "  elixir      $ELIXIR"
echo "  expert      $EXPERT_VERSION  ($EXPERT)"
echo "  bestowen    $BESTOWEN"
echo "  cli         $CLI"
echo "  engine cache $( { [ -d "$HOME/Library/Caches/expert" ] || [ -d "${XDG_CACHE_HOME:-$HOME/.cache}/expert" ]; } && echo present || echo ABSENT ) \
(an absent cache means expert's first run also builds its ElixirSense engine)"
LOAD=$(load1)
echo "  repeats     $COLD_N cold starts per tool per corpus, $REPEATS warm"
echo "              passes of the probe sequence, $PROBES probe positions"
echo "  deadline    $TIMEOUT s per tool per corpus"
echo "  concurrent  $CONC_CLIENTS clients, $CONC_REPEATS probe-sequence passes per client, identical probes, after warm"
echo "  load 1min   $LOAD on $CORES CPUs"
awk -v load_avg="$LOAD" -v cores="$CORES" 'BEGIN {
    if (cores != "?" && load_avg + 0 > 2 * cores + 0)
        printf "  WARNING     load average %s exceeds 2x %s cores. This box is shared and\n             saturated; absolute milliseconds below are contaminated by other\n             work. Both tools ran under the same load, so compare rows to rows.\n", load_avg, cores
}'
echo "=============================================================="

# ----------------------------------------------------------------- corpora

echo
echo "corpora"
MISSING=0
for corpus in "${CORPORA[@]}"; do
    if [ ! -d "$corpus" ]; then
        printf '  %-60s MISSING (not a directory)\n' "$corpus"
        MISSING=$((MISSING + 1))
        continue
    fi
    count=$(ex_files "$corpus")
    if [ "$count" -eq 0 ]; then
        printf '  %-60s MISSING (no .ex files)\n' "$corpus"
        MISSING=$((MISSING + 1))
        continue
    fi
    printf '  %-60s %5s .ex files\n' "$corpus" "$count"
    USABLE+=("$corpus")
done
echo "  corpora requested $(( ${#CORPORA[@]} )), unreadable $MISSING"
[ ${#USABLE[@]} -gt 0 ] || die "no readable corpus; nothing to measure."

index_stats() {
    # One sample per line on stdin. A median with the spread behind it, which
    # is the only shape a number on this box can honestly be printed in.
    sort -n | awk 'NF {v[++k]=$1} END {
        if (k == 0) { print "n/a"; exit }
        mid = (k % 2) ? v[(k+1)/2] : (v[k/2] + v[k/2+1]) / 2
        printf "median %.0f ms (min %.0f max %.0f, n=%d)", mid, v[1], v[k], k
    }'
}


# ------------------------------------------- bestowen-cli index (no expert)

# The <500 ms release bar is a bestowen-cli bar and has no expert
# counterpart: expert ships no batch indexer. Printed so it cannot be mistaken
# for part of the comparison.
echo "bestowen-cli index -- bestowen only, expert has no such command"
for corpus in "${USABLE[@]}"; do
    start=$(now_ms); "$CLI" index "$corpus" --json >/dev/null 2>&1; stop=$(now_ms)
    cold_stat=$(echo "$((stop - start))" | index_stats)
    values=""
    for _ in $(seq "$REPEATS"); do
        start=$(now_ms); "$CLI" index "$corpus" --json >/dev/null 2>&1
        stop=$(now_ms); values="$values$((stop - start))"$'\n'
    done
    printf '  %-46s cold %-34s warm %-34s load %s\n' \
        "$corpus" "$cold_stat" "$(printf '%s\n' "$values" | index_stats)" "$(load1)"
done
echo "  cold = the first run of this script, so it is a single sample by"
echo "         definition (n=1), and the OS page cache is whatever the machine"
echo "         left behind; macOS gives us no way to drop it without root."
echo "  warm = the next $REPEATS runs, file cache hot, repeated because one"
echo "         sample on a shared box is not a measurement."

# ------------------------------------------------------------------ the LSP

echo
echo "both servers, same corpus, same probe positions"
echo "  cold = process launch to first answered request, every source opened;"
echo "         $COLD_N cold starts per tool, a fresh process each time, so"
echo "         each sample is a real cold start rather than a warm server"
echo "  warm = per-request latency once answering, the probe sequence asked"
echo "         $REPEATS times; the median is over the requests that tool"
echo "         actually answered, so declining to answer cannot make it look fast"
echo "  every figure is a median with the min and max it spans, because one"
echo "  sample on this box is not a measurement"
echo "  a tool that stops answering is killed and reported TIMEOUT after"
echo "  $TIMEOUT s, because an unanswered corpus is a missing measurement,"
echo "  not a fast one"
LSP_ARGS=()
for corpus in "${USABLE[@]}"; do LSP_ARGS+=(--corpus "$corpus"); done
if [ -n "$ELIXIR_LS" ]; then
    [ -x target/release/examples/sites ] || die "scale sites example missing at target/release/examples/sites; build it with: cargo build --release --example sites"
    mkdir -p "$ARTIFACTS"
    target/release/examples/sites "$ELIXIR_LS" --probes 60 --out "$ARTIFACTS/sites-elixir-ls.json" >/dev/null 2>&1 || die "scale sites generation failed for $ELIXIR_LS; expected $ARTIFACTS/sites-elixir-ls.json from: target/release/examples/sites $ELIXIR_LS --probes 60 --out $ARTIFACTS/sites-elixir-ls.json"
    [ -s "$ARTIFACTS/sites-elixir-ls.json" ] || die "scale sites file missing or empty at $ARTIFACTS/sites-elixir-ls.json; generate it with: target/release/examples/sites $ELIXIR_LS --probes 60 --out $ARTIFACTS/sites-elixir-ls.json"
    ELIXIR_LS_SITES="$ARTIFACTS/sites-elixir-ls.json"
    echo "  elixir-ls probe positions: $ELIXIR_LS_SITES (60 curated, pinned corpus)"
fi
[ -n "$ELIXIR_LS_SITES" ] && LSP_ARGS+=(--sites "elixir-ls=$ELIXIR_LS_SITES")
cargo run --quiet --manifest-path harness-bench/Cargo.toml -- benchmark --tool "bestowen=$BESTOWEN --stdio" --tool "expert=$EXPERT --stdio" \
    "${LSP_ARGS[@]}" --probes "$PROBES" --cold-rounds "$COLD_N" \
    --warm-repeats "$REPEATS" --timeout "$TIMEOUT" \
    --concurrent-clients "$CONC_CLIENTS" --concurrent-repeats "$CONC_REPEATS" \
    --logs "$ARTIFACTS" --out "$ARTIFACTS/lsp.json"
LSP_STATUS=$?
echo "  load 1min after the LSP phase: $(load1) on $CORES CPUs"

# ------------------------------------------------------------------- parity

echo
echo "references parity -- the harness number, not a timing"
if [ "$RUN_PARITY" = no ]; then
    echo "  SKIPPED by --skip-parity; the result below is missing, not good news"
    LSP_STATUS=2
elif [ ! -f "$ORACLE" ]; then
    echo "  NOT MEASURED: $ORACLE is absent, so no comparison with expert exists."
    echo "  Produce it with the harness-bench capture subcommand as"
    echo "  tests/differential/README.md describes."
    LSP_STATUS=2
else
    ORACLE_VERSION=$(jq -r '.expert_version // "unknown"' "$ORACLE" 2>/dev/null \
        || sed -n 's/.*"expert_version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$ORACLE" | head -1)
    ORACLE_WHEN=$(date -r "$ORACLE" '+%Y-%m-%d %H:%M')
    echo "  oracle $ORACLE recorded against expert $ORACLE_VERSION on $ORACLE_WHEN"
    if [ "$ORACLE_VERSION" != "$EXPERT_VERSION" ]; then
        echo "  WARNING: the oracle was recorded against expert $ORACLE_VERSION but the"
        echo "  binary measured above is $EXPERT_VERSION. Re-capture before quoting"
        echo "  this parity figure."
    fi
    # The parity figure is the harness's, not this script's: one definition of
    # a probe, one set of normalisations, in one place. It is known-red by
    # design (the release bar), so a non-zero exit here is expected, not a failure
    # of this run; the exit status of the benchmark does not depend on it.
    # The path the figure was measured on is printed with it, so a published
    # number says where it came from.
    # Matched on the numbers rather than on the sentence around them: this
    # test is expected to fail its own bar, so both the printout and the
    # assertion message carry the figure.
    # No `--ignored`: this test carries a plain `#[test]`, so filtering on
    # ignored tests ran zero of them and the step always reported
    # "NOT MEASURED". It was un-ignored when the fixture reached its bar.
    PARITY=$(cargo test --test differential -- --nocapture 2>&1 \
        | rg 'full result set:|spec-defined:|expert answered|measured path:')
    echo "$PARITY" | sed 's/^/  /'
    [ -n "$PARITY" ] || { echo "  NOT MEASURED: the differential test printed no parity line"; LSP_STATUS=2; }
fi

echo
echo "load 1min at the end: $(load1) on $CORES CPUs"
echo "raw numbers: $ARTIFACTS/lsp.json"
if [ "$LSP_STATUS" -ne 0 ]; then
    echo "RESULT: incomplete. $MISSING corpus/corpora unreadable, and one or more"
    echo "        tool/corpus comparisons are missing. See TIMEOUT/FAILED above."
else
    echo "RESULT: both tools measured on all $(( ${#USABLE[@]} )) corpus/corpora."
    echo "        Read the parity line before the timings."
fi
exit "$LSP_STATUS"