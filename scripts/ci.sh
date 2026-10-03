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
# `compare_compiler` is the one command not mirrored there. It needs a compiled
# corpus, and the runner has none, so in CI it would be a green step that
# compared nothing. It runs here, and skips with a printed notice when
# BESTOWEN_CORPUS is unset, so it is checkable before pushing rather than only
# after.
set -uo pipefail

cd "$(dirname "$0")/.." || exit 2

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
step "build (for the checkers)" cargo build --release --bin bestowen-cli
step "recall_check --selftest"   python3 scripts/recall_check.py --selftest
step "verify_references --selftest" python3 scripts/verify_references.py --selftest
step "unclosed_brackets"   python3 scripts/unclosed_brackets.py
# Needs a compiled corpus, so it self-skips when one is not pointed at. Unset
# must resolve to a path that is not a directory: `Path("")` is the current
# one, which would quietly compare the index against this repository.
step "compare_compiler --selftest" python3 scripts/compare_compiler.py --selftest
step "compare_compiler"    python3 scripts/compare_compiler.py \
  "${BESTOWEN_CORPUS:-/nonexistent}" "${BESTOWEN_EBIN:-/nonexistent}"

echo
if [ "$fail" -ne 0 ]; then
  echo "one or more CI steps failed; each wrote /tmp/bestowen-ci-<step>.log"
else
  echo "every CI step passed, locally, in the order CI runs them"
fi
exit "$fail"