#!/usr/bin/env bash
# Run exactly what CI runs, in the same order.
#
#   scripts/ci.sh
#
# There is a pull request gate and no local runner for it, which means "CI is
# green" is a claim nobody can check without pushing -- and this project has
# pushed nothing. This is that runner: the steps below are copied from
# `.github/workflows/ci.yml`, so a change to one that is not mirrored in the
# other is a bug in one of them.
#
# Exits non-zero on the first failure, naming the step.
set -uo pipefail

cd "$(dirname "$0")/.." || exit 2

fail=0
step() {
  local name=$1
  shift
  printf '%-34s ' "$name"
  if "$@" > /tmp/bestowen-ci.log 2>&1; then
    echo "ok"
  else
    echo "FAILED"
    tail -20 /tmp/bestowen-ci.log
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

echo
if [ "$fail" -ne 0 ]; then
  echo "one or more CI steps failed; see /tmp/bestowen-ci.log"
else
  echo "every CI step passed, locally, in the order CI runs them"
fi
exit "$fail"