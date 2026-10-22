#!/usr/bin/env bash
# Run the pull-request gate locally, then the checks that need a corpus.
#
#   scripts/ci.sh
#
# There is a PR gate and no local runner for it, which means "CI is green" is a
# claim nobody can check without pushing -- and this project has pushed nothing.
# This is that runner.
#
# The *commands* here are the ones `.github/workflows/ci.yml` runs, and a
# command added to one and not the other is a bug in one of them. The step
# boundaries deliberately do not match: the workflow bundles the three checker
# scripts under one named step, and this splits them so a failure names itself.
#
# One step here is local only: the collector walk over every corpus root, which
# prints each root's file count beside its name. It needs a corpus and CI has
# none, so mirroring it there would add a step that compares nothing.
#
# Thirteen checkers are NOT mirrored there: compare_compiler, zero_findings,
# verify_definition, verify_hover, verify_document_symbol, recall_check,
# verify_references, unclosed_brackets, bare_call_probe,
  # qualified_call_probe,
# protocol_robustness, check_readme_claims and broken_project_check. All thirteen
# need a
# corpus, and the runner has none -- they would skip, and a skip is a green step
# that compared nothing. They run here and print a notice when BESTOWEN_CORPUS is
# unset, so they are checkable before pushing rather than only after.
#
# This header has now been wrong twice: it once said `compare_compiler` was "the
# one", and then said five when there were nine. A comment about which commands
# are mirrored is itself a claim that needs re-checking when steps are added,
# so `README.md` carries the same list and the two should be changed together.
set -uo pipefail

cd "$(dirname "$0")/.." || exit 2

# Defaulted once, here, rather than per step. Under `set -u` every later
# reference to an unset corpus variable aborts the whole gate, and that has now
# happened on two different steps; a third would have been a red gate for
# everyone running without a corpus. The scripts themselves skip with a notice.
# The root set is committed here rather than left to whatever the caller typed
# this session. It drifted: a gate sweeping 296 of the 357 files the inventory
# of record lists produced output identical to one sweeping all of them, so a
# missing root was invisible. Roots absent from disk are dropped with a message
# instead of being passed as paths that do not exist -- `example_optimized_backup`
# (33 files in the inventory) is one of them here, and the gate says so rather
# than letting the total silently stand in for the eight-root population.
PROJ="${HOME}/<projects>"
# The population of record: the eight roots the published figures describe.
# `check_readme_claims.py` reads this same assignment, so the gate and the
# claim checker cannot drift into measuring two different populations. A copy
# in either place would be a second list, and a second list is the drift this
# line exists to stop.
CORPUS_ROOTS="<example_project>/apps/engine example example_optimized_backup EXAMPLE_SOLVER example_server_ping EXAMPLE_CLOUDS/controller example/pheonix EXAMPLE-ENGINE"
_roots=""
for _r in $CORPUS_ROOTS; do
  if [ -d "$PROJ/$_r" ]; then
    _roots="${_roots:+$_roots:}$PROJ/$_r"
  else
    echo "  (population root not on disk, not counted: $_r)"
  fi
done
# Counts `$BESTOWEN_CORPUS`, not `$_roots`, and prints the roots themselves.
# Counting the default would repeat the defect this block exists to remove: a
# caller pointing the gate at three roots would still be told "8 of 9".
BESTOWEN_CORPUS="${BESTOWEN_CORPUS:-$_roots}"
echo "  corpus: $(printf '%s' "$BESTOWEN_CORPUS" | tr ':' '\n' | grep -c .) roots ->" \
  "$(printf '%s' "$BESTOWEN_CORPUS" | tr ':' '\n' | xargs -n1 basename 2>/dev/null | paste -sd, -)"
[ -n "${BESTOWEN_EBIN:-}" ] || echo "  (BESTOWEN_EBIN unset: the parse sweep and the four sites steps will skip)"
[ -n "${BESTOWEN_SITES:-}" ] || echo "  (BESTOWEN_SITES unset: references, definition and hover will skip)"
BESTOWEN_EBIN="${BESTOWEN_EBIN:-}"
BESTOWEN_SITES="${BESTOWEN_SITES:-}"

fail=0
step() {
  local name=$1
  shift
  local log="/tmp/bestowen-ci-${name// /_}.log"
  printf '%-34s ' "$name"
  if "$@" > "$log" 2>&1; then
    echo "ok"
  else
    echo "FAILED"
    tail -20 "$log"
    fail=1
  fi
}

step "toolchain"           rustup show active-toolchain
step "format"              cargo fmt --all -- --check
step "clippy"              cargo clippy --all-targets --locked -- -D warnings
step "test"                cargo test --locked
# Both binaries, deliberately. Four of the checkers drive the *server* over
# stdio and would otherwise rely on `cargo test` having built it as a side
# effect -- and a checker that skips when its binary is missing would then be a
# green step comparing nothing.
step "build (for the checkers)" cargo build --release --bin bestowen-cli --bin bestowen

# The collector walk over every root, with each root's file count printed
# beside its name. The walk is the one rule both binaries carry, so a root
# that ended early on a link shows a smaller count there, and a root whose
# link was refused says which link it was.
collector_walk() {
  local root count
  for root in "$@"; do
    # The whole JSON is read, not the first matching line: a reader that stops
    # early closes the pipe, and the CLI panics on the broken pipe it leaves.
    count=$(target/release/bestowen-cli index "$root" --json \
      | python3 -c 'import json,sys; print(json.load(sys.stdin)["files"])') || return 1
    printf "  %-72s %5s files\n" "$root" "$count"
  done
}
walk_roots=()
[ -d "$PROJ/<example_project>" ] && walk_roots+=("$PROJ/<example_project>")
IFS=':' read -r -a _walk_roots <<< "$BESTOWEN_CORPUS"
for _root in "${_walk_roots[@]}"; do
  [ -d "$_root" ] && walk_roots+=("$_root")
done
if [ "${#walk_roots[@]}" -gt 0 ]; then
  step "collector walk" collector_walk "${walk_roots[@]}"
else
  echo "  (collector walk: no corpus root on this machine -- skipped)"
fi

# The two binaries are the whole surface an editor touches, and a crash in either
# takes the session down rather than a test. Nothing else sends broken bytes.
step "protocol_robustness"      python3 scripts/protocol_robustness.py
step "recall_check --selftest"   python3 scripts/recall_check.py --selftest
step "zero_findings --selftest" python3 scripts/zero_findings.py --selftest
# The other half of references: how many real calls did it *miss*. Both scripts
# take ONE root -- the paths in the sites file are relative to the umbrella, so
# handing them the colon-separated multi-root list resolves nothing and they
# return 2 on a vacuous run. That is why the probes name `apps/engine/...`.
# Roadmap task 0.9: inject a syntax error into real corpus files and re-parse.
# The test is `#[ignore]`d because the checked-in fixture is too small to
# exercise error recovery, so it only means anything against a real corpus --
# which means it never ran in the gate, and roadmap 0.9 was never evidenced by
# anything but a hand invocation. With a corpus set it takes under a second.
if [ -n "${BESTOWEN_CORPUS:-}" ] && [ -n "${BESTOWEN_EBIN:-}" ]; then
  # --nocapture so the file counts the test prints land in this step's log. Without
  # it the log is identical whether the step swept 324 corpus files or the
  # nine-file checked-in fixture, and this is the one exit-bar item whose evidence
  # was previously just the word "ok".
  step "corpus --ignored (roadmap 0.9)" \
    env BESTOWEN_CORPUS="$BESTOWEN_CORPUS" BESTOWEN_EBIN="$BESTOWEN_EBIN" \
    cargo test --release --test corpus -- --ignored --nocapture
else
  echo "  (roadmap 0.9 injected-error test: BESTOWEN_EBIN unset, skipping -- the corpus IS set, so this is the compiled-beam, not the corpus)"
fi

# A sites file generated against a different root makes every check that reads it
# fail on a probe set the corpus does not contain -- FAILED lines that read like a
# regression and are nothing of the kind. It has happened twice. The generator
# records the corpus name, so the mismatch is checkable for free.
#
# This deliberately sits ABOVE every sites-reading step rather than inside the
# block below. `verify_definition` and `verify_hover` also take the sites file,
# and when this check lived inside that block they failed with no explanation --
# two of the four steps the guard was written for went unchecked.
if [ -n "${BESTOWEN_SITES:-}" ] && [ -n "${BESTOWEN_CORPUS:-}" ]; then
  refs_root="${BESTOWEN_CORPUS%%:*}"
  sites_corpus=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("corpus",""))' \
    "$BESTOWEN_SITES")
  refs_name=$(basename "$refs_root")
  if [ -n "$sites_corpus" ] && [ "$sites_corpus" != "$refs_name" ]; then
    echo "  FAIL sites file was generated for corpus '$sites_corpus'," \
      "but the gate roots these checks at '$refs_name'." \
      "Regenerate: cargo run --release --example sites -- $refs_root" \
      "--probes 60 --out $BESTOWEN_SITES" >&2
    exit 1
  fi
fi

if [ -n "${BESTOWEN_SITES:-}" ] && [ -n "${BESTOWEN_CORPUS:-}" ]; then
  refs_root="${BESTOWEN_CORPUS%%:*}"
  step "recall_check (corpus)"   python3 scripts/recall_check.py \
    "$refs_root" "$BESTOWEN_SITES"
  step "verify_references (corpus)" python3 scripts/verify_references.py \
    "$refs_root" "$BESTOWEN_SITES"
else
  echo "  (references corpus recall: no sites file, skipping)"
fi
step "verify_references --selftest" python3 scripts/verify_references.py --selftest
# `references` over the wire, not over the CLI. An editor speaks LSP to
# `bestowen --stdio`; the step above asks `bestowen-cli references`. Both run the
# one correctness rule in `verify_references.py` over their own transport, so
# they cannot drift into disagreeing about what "correct" means. This is the only
# check of the *precision* property over LSP -- `bare_call_probe` and
# `qualified_call_probe` ask `references` over stdio but require every sibling
# back, which a wrong extra entry would not fail.
if [ -n "${BESTOWEN_SITES:-}" ] && [ -n "${BESTOWEN_CORPUS:-}" ]; then
  step "verify_references (corpus, over LSP)" python3 scripts/verify_references.py \
    "${BESTOWEN_CORPUS%%:*}" "$BESTOWEN_SITES" --lsp
else
  echo "  (references over LSP: no sites file, skipping -- not checked)"
fi
step "unclosed_brackets"   python3 scripts/unclosed_brackets.py
# Needs a compiled corpus, so it self-skips when one is not pointed at. Unset
# must resolve to a path that is not a directory: `Path("")` is the current
# one, which would quietly compare the index against this repository.
step "compare_compiler --selftest" python3 scripts/compare_compiler.py --selftest
# Only the first root is compared against a compiler: `BESTOWEN_CORPUS` is a
# colon-separated list and `${VAR%%:*}` takes one. Passing the whole string
# gave the script a path that is not a directory, so it skipped -- and a skip is
# a green step, which is how a gate ends up comparing nothing.
step "compare_compiler"    python3 scripts/compare_compiler.py \
  "$BESTOWEN_CORPUS" "$BESTOWEN_EBIN"

# Per-root diagnostics with the file count beside every number, for the same
# reason `compare_compiler` is here rather than in CI: a root the walk skipped
# comes back as a clean zero, and a row of zeros needs its denominator.
step "zero_findings"       python3 scripts/zero_findings.py \
  "$BESTOWEN_CORPUS"

# Goto-definition, verified against the source text at the position the engine
# returns: a definition must really declare the name that was asked about.
step "verify_definition --selftest" python3 scripts/verify_definition.py --selftest
# Guarded here as well as inside the scripts. The scripts' own `is_file()` checks
# make them skip cleanly, which is right when called directly but wrong here: the
# gate would print "verify_definition   ok" for a run that checked nothing, which
# is the vacuous-green hazard this script keeps warning about. A skip must read
# as a skip in the gate's own output.
if [ -n "${BESTOWEN_SITES:-}" ]; then
  step "verify_definition"   python3 scripts/verify_definition.py \
    "$BESTOWEN_CORPUS" "$BESTOWEN_SITES"
  step "verify_hover"        python3 scripts/verify_hover.py \
    "$BESTOWEN_CORPUS" "$BESTOWEN_SITES"
else
  echo "  (verify_definition, verify_hover: no sites file, skipped -- not checked)"
fi

# Bare-call navigation over every root, and then the README's own figures checked
# against the engine. Fails if a bare call answers with a definition of some other
# name, and fails if a figure the README quotes no longer matches what the engine
# reports. Skips when unset.
PROJ="${HOME}/<projects>"
ROOTS=()
IFS=':' read -r -a _probe_roots <<< "$BESTOWEN_CORPUS"
for bare_probe in "${_probe_roots[@]}"; do
  [ -d "$bare_probe" ] || continue
  ROOTS+=("$bare_probe")
  step "bare_call_probe ${bare_probe##*/}" \
    python3 scripts/bare_call_probe.py "$bare_probe"
  step "qualified_call_probe ${bare_probe##*/}" \
    python3 scripts/qualified_call_probe.py "$bare_probe"
done
# A second measurement over public, production Elixir -- deliberately not the
# default root list, which is the owner's corpus and the denominator every
# published figure rests on. Ratchets at the baseline it was measured at;
# skips with a notice when public_corpus/ has not been fetched.
step "public_corpus_check"    ./scripts/public_corpus_check.sh
step "check_readme_claims --selftest" \
  python3 scripts/check_readme_claims.py --selftest
if [ "${#ROOTS[@]}" -gt 0 ]; then
  step "check_readme_claims" \
    python3 scripts/check_readme_claims.py "$(IFS=:; echo "${ROOTS[*]}")" \
      "$PROJ/<example_project>"
else
  echo "  (README claims: no corpus roots on this machine, so no prose was compared -- skipping)"
fi

# documentSymbol against the file's own text: the source declares exactly which
# symbols exist, so no oracle is needed. Every file is asked, and the walk uses
# the engine's exclusions so the two agree on the population.
# The product promise: one broken file must not blank out the rest of the
# project. Nothing else covers this -- the corpus sweep counts parse failures,
# not missing diagnostics -- and it sat ungated while the README called the claim
# "verified end to end".
if [ -d "$PROJ/<example_project>" ]; then
  step "broken_project_check --selftest" \
    python3 scripts/broken_project_check.py --selftest
  step "broken_project_check" python3 scripts/broken_project_check.py \
    "$PROJ/<example_project>"
else
  echo "  (broken-project check: <example_project> not present, skipping)"
fi

step "verify_document_symbol" python3 scripts/verify_document_symbol.py \
  "$BESTOWEN_CORPUS"

echo
if [ "$fail" -ne 0 ]; then
  echo "one or more CI steps failed; each wrote /tmp/bestowen-ci-<step>.log"
else
  echo "every CI step passed, locally, in the order CI runs them"
fi
exit "$fail"