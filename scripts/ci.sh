#!/usr/bin/env bash
# Run the pull-request gate locally, then the checks that need a corpus.
#
#   scripts/ci.sh
#
# There is a PR gate and no local runner for it, so "CI is green" otherwise
# needs a push to check. The v0.1.0 release is public and HEAD is one unpushed
# commit. This is that local runner.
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
if ! command -v jq >/dev/null 2>&1; then
  if command -v brew >/dev/null 2>&1; then
    brew install jq || true
  fi
  if ! command -v jq >/dev/null 2>&1 && command -v apt-get >/dev/null 2>&1; then
    sudo apt-get update && sudo apt-get install -y jq || true
  fi
  command -v jq >/dev/null 2>&1 || { echo "jq is required by scripts/ci.sh but is not installed" >&2; exit 2; }
fi
if ! command -v cargo-audit >/dev/null 2>&1; then
  echo "cargo-audit is required by scripts/ci.sh; install with: cargo install cargo-audit --locked --version 0.23.0" >&2
  exit 2
fi

# Defaulted once, here, rather than per step. Under `set -u` every later
# reference to an unset corpus variable aborts the whole gate, and that has now
# happened on two different steps; a third would have been a red gate for
# everyone running without a corpus. The scripts themselves skip with a notice.
PUBLIC_CORPUS="${BESTOWEN_PUBLIC_CORPUS:-}"
PUBLIC_ROOTS=()
_roots=""
if [ -n "$PUBLIC_CORPUS" ]; then
  for _repo in "$PUBLIC_CORPUS"/*/*; do
    [ -d "$_repo" ] || continue
    PUBLIC_ROOTS+=("$_repo")
    _roots="${_roots:+$_roots:}$_repo"
  done
fi
if [ -z "$PUBLIC_CORPUS" ]; then
  echo "  (public corpus: BESTOWEN_PUBLIC_CORPUS unset -- skipping; fetch with BESTOWEN_PUBLIC_CORPUS=/path/to/public_corpus scripts/fetch_public_corpus.sh)"
elif [ -z "$_roots" ]; then
  echo "  (public corpus: no roots under $PUBLIC_CORPUS; fetch with BESTOWEN_PUBLIC_CORPUS=$PUBLIC_CORPUS scripts/fetch_public_corpus.sh -- corpus steps will skip)"
fi
BESTOWEN_CORPUS="${BESTOWEN_CORPUS:-$_roots}"
echo "  corpus roots: $(printf '%s' "$BESTOWEN_CORPUS" | tr ':' '\n' | rg -c . || echo 0) roots"
printf '%s' "$BESTOWEN_CORPUS" | tr ':' '\n' | sed '/^$/d;s|^|    |'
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
step "audit (root)"        cargo audit --file Cargo.lock
step "audit (fuzz)"        bash -c 'test -f fuzz/Cargo.lock && cargo audit --file fuzz/Cargo.lock'
step "format"              cargo fmt --all -- --check
step "clippy"              cargo clippy --workspace --all-targets --locked -- -D warnings
step "test (committed fixture)" env -u BESTOWEN_CORPUS cargo test --workspace --locked
# Both binaries, deliberately. Four of the checkers drive the *server* over
# stdio and would otherwise rely on `cargo test` having built it as a side
# effect -- and a checker that skips when its binary is missing would then be a
# green step comparing nothing.
step "build (for the checkers)" cargo build --release --bin bestowen-cli --bin bestowen
step "build (for the gates)" cargo build --quiet --manifest-path harness-gates/Cargo.toml
step "package smoke"        ./scripts/package-smoke.sh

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
      | jq -r '.files') || return 1
    printf "  %-72s %5s files\n" "$root" "$count"
  done
}
walk_roots=()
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
step "build (for the LSP gates)" cargo build --quiet --manifest-path harness/Cargo.toml --bin bestowen-lsp
step "protocol_robustness"      target/debug/bestowen-lsp protocol
step "recall_check --selftest"   cargo run --quiet --manifest-path harness-gates/Cargo.toml -- recall_check --selftest
step "zero_findings --selftest" cargo run --quiet --manifest-path harness-gates/Cargo.toml -- zero_findings --selftest
step "bare_call_probe --selftest" cargo run --quiet --manifest-path harness-gates/Cargo.toml -- bare_call_probe --selftest
step "qualified_call_probe --selftest" cargo run --quiet --manifest-path harness-gates/Cargo.toml -- qualified_call_probe --selftest
# The other half of references: how many real calls did it *miss*. Both scripts
# take ONE root, because the paths in a sites file are relative to that root;
# handing them a colon-separated multi-root list resolves nothing and they
# return 2 on a vacuous run. The probes name paths inside the chosen root.
# The release bar: inject a syntax error into real corpus files and re-parse.
# The test is `#[ignore]`d because the checked-in fixture is too small to
# exercise error recovery, so it only means anything against a real corpus --
# which means it never ran in the gate, and it was never evidenced by
# anything but a hand invocation. With a corpus set it takes under a second.
if [ -n "${BESTOWEN_CORPUS:-}" ] && [ -n "${BESTOWEN_EBIN:-}" ]; then
  # --nocapture so the file counts the test prints land in this step's log. Without
  # it the log is identical whether the step swept 324 corpus files or the
  # nine-file checked-in fixture, and this is the one exit-bar item whose evidence
  # was previously just the word "ok".
  step "corpus --ignored (injected-error test)" \
    env BESTOWEN_CORPUS="$BESTOWEN_CORPUS" BESTOWEN_EBIN="$BESTOWEN_EBIN" \
    cargo test --release --test corpus -- --ignored --nocapture
else
  echo "  (injected-error test: BESTOWEN_EBIN unset, skipping -- the corpus IS set, so this is the compiled-beam, not the corpus)"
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
  sites_corpus=$(jq -r '.corpus // ""' "$BESTOWEN_SITES")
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
  step "recall_check (corpus)"   cargo run --quiet --manifest-path harness-gates/Cargo.toml -- recall_check \
    "$refs_root" "$BESTOWEN_SITES"
  step "verify_references (corpus)" cargo run --quiet --manifest-path harness-gates/Cargo.toml -- verify_references \
    "$refs_root" "$BESTOWEN_SITES"
else
  echo "  (references corpus recall: no sites file, skipping)"
fi
step "verify_references --selftest" cargo run --quiet --manifest-path harness-gates/Cargo.toml -- verify_references --selftest
# `references` over the wire, not over the CLI. An editor speaks LSP to
# `bestowen --stdio`; the step above asks `bestowen-cli references`. Both run the
# one correctness rule in `verify_references` over their own transport, so
# they cannot drift into disagreeing about what "correct" means. This is the only
# check of the *precision* property over LSP -- `bare_call_probe` and
# `qualified_call_probe` ask `references` over stdio but require every sibling
# back, which a wrong extra entry would not fail.
if [ -n "${BESTOWEN_SITES:-}" ] && [ -n "${BESTOWEN_CORPUS:-}" ]; then
  step "verify_references (corpus, over LSP)" cargo run --quiet --manifest-path harness-gates/Cargo.toml -- verify_references \
    "${BESTOWEN_CORPUS%%:*}" "$BESTOWEN_SITES" --lsp
else
  echo "  (references over LSP: no sites file, skipping -- not checked)"
fi
step "unclosed_brackets"   cargo run --quiet --manifest-path harness-gates/Cargo.toml -- unclosed_brackets
# Needs a compiled corpus, so it self-skips when one is not pointed at. Unset
# must resolve to a path that is not a directory: `Path("")` is the current
# one, which would quietly compare the index against this repository.
step "compare_compiler --selftest" cargo run --quiet --manifest-path harness-gates/Cargo.toml -- compare_compiler --selftest
# Only the first root is compared against a compiler: `BESTOWEN_CORPUS` is a
# colon-separated list and `${VAR%%:*}` takes one. Passing the whole string
# gave the script a path that is not a directory, so it skipped -- and a skip is
# a green step, which is how a gate ends up comparing nothing.
step "compare_compiler"    cargo run --quiet --manifest-path harness-gates/Cargo.toml -- compare_compiler \
  "$BESTOWEN_CORPUS" "$BESTOWEN_EBIN"

# Per-root diagnostics with the file count beside every number, for the same
# reason `compare_compiler` is here rather than in CI: a root the walk skipped
# comes back as a clean zero, and a row of zeros needs its denominator.
# Scope is every file: a finding passes only via an exact reviewed entry in
# scripts/gate_exceptions.json (classified and counted by category), and any
# unclassified finding fails. There is no library-only mode in the gate;
# --library-only remains available when invoking the checker directly.
echo "  zero_findings scope: all files (classified via gate_exceptions.json)"
step "zero_findings"       cargo run --quiet --manifest-path harness-gates/Cargo.toml -- zero_findings \
  "$BESTOWEN_CORPUS"

# Goto-definition, verified against the source text at the position the engine
# returns: a definition must really declare the name that was asked about.
step "verify_definition --selftest" cargo run --quiet --manifest-path harness-gates/Cargo.toml -- verify_definition --selftest
# Guarded here as well as inside the scripts. The scripts' own `is_file()` checks
# make them skip cleanly, which is right when called directly but wrong here: the
# gate would print "verify_definition   ok" for a run that checked nothing, which
# is the vacuous-green hazard this script keeps warning about. A skip must read
# as a skip in the gate's own output.
if [ -n "${BESTOWEN_SITES:-}" ]; then
  step "verify_definition"   cargo run --quiet --manifest-path harness-gates/Cargo.toml -- verify_definition \
    "$BESTOWEN_CORPUS" "$BESTOWEN_SITES"
  step "verify_hover"        cargo run --quiet --manifest-path harness-gates/Cargo.toml -- verify_hover \
    "$BESTOWEN_CORPUS" "$BESTOWEN_SITES"
else
  echo "  (verify_definition, verify_hover: no sites file, skipped -- not checked)"
fi

# Bare-call navigation over every root, and then the README's own figures checked
# against the engine. Fails if a bare call answers with a definition of some other
# name, and fails if a figure the README quotes no longer matches what the engine
# reports. Skips when unset.
ROOTS=()
IFS=':' read -r -a _probe_roots <<< "$BESTOWEN_CORPUS"
# Scope is every file: candidate false negatives pass only via an exact
# reviewed entry in scripts/gate_exceptions.json (classified and counted by
# category); an unlisted candidate fails the probe. --library-only remains
# available when invoking a probe directly, but the gate never uses it.
echo "  bare/qualified probe scope: all files (classified via gate_exceptions.json)"
for bare_probe in "${_probe_roots[@]}"; do
  [ -d "$bare_probe" ] || continue
  ROOTS+=("$bare_probe")
  step "bare_call_probe ${bare_probe##*/}" \
    cargo run --quiet --manifest-path harness-gates/Cargo.toml -- bare_call_probe "$bare_probe"
  step "qualified_call_probe ${bare_probe##*/}" \
    cargo run --quiet --manifest-path harness-gates/Cargo.toml -- qualified_call_probe "$bare_probe"
done
if [ "${#ROOTS[@]}" -eq 0 ]; then
  echo "  (bare/qualified probes: no corpus roots, skipped -- not checked)"
fi
# The public-corpus ratchet owns the parse-failure bar on the fetched
# repositories, with its own baseline. It skips with a notice when the corpus
# has not been fetched.
step "public_corpus_check"    ./scripts/public_corpus_check.sh
step "check_readme_claims --selftest" \
  cargo run --quiet --manifest-path harness-gates/Cargo.toml -- check_readme_claims --selftest
# The claim checker compares the README with the full public corpus, not the
# single feature-probe root that BESTOWEN_CORPUS may name.
if [ "${#PUBLIC_ROOTS[@]}" -gt 0 ]; then
  step "check_readme_claims (public)" \
    cargo run --quiet --manifest-path harness-gates/Cargo.toml -- check_readme_claims "$(IFS=:; echo "${PUBLIC_ROOTS[*]}")"
else
  echo "  (README claims: no roots under BESTOWEN_PUBLIC_CORPUS, so no figures were compared -- skipping)"
fi

# documentSymbol against the file's own text: the source declares exactly which
# symbols exist, so no oracle is needed. Every file is asked, and the walk uses
# the engine's exclusions so the two agree on the population.
# The product promise: one broken file must not blank out the rest of the
# project. Nothing else covers this -- the corpus sweep counts parse failures,
# not missing diagnostics -- and it sat ungated while the README called the claim
# "verified end to end".
if [ "${#ROOTS[@]}" -gt 0 ]; then
  step "broken_project_check --selftest" \
    cargo run --quiet --manifest-path harness-gates/Cargo.toml -- broken_project_check --selftest
  step "broken_project_check (public)" cargo run --quiet --manifest-path harness-gates/Cargo.toml -- broken_project_check \
    "${ROOTS[0]}"
else
  echo "  (broken-project check: no public corpus roots, skipped -- not checked)"
fi

step "verify_document_symbol --selftest" \
  cargo run --quiet --manifest-path harness-gates/Cargo.toml -- verify_document_symbol --selftest

step "verify_document_symbol" cargo run --quiet --manifest-path harness-gates/Cargo.toml -- verify_document_symbol \
  "$BESTOWEN_CORPUS"

echo
if [ "$fail" -ne 0 ]; then
  echo "one or more CI steps failed; each wrote /tmp/bestowen-ci-<step>.log"
else
  echo "every CI step passed, locally, in the order CI runs them"
fi
exit "$fail"