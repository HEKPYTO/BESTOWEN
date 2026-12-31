# `fuzz`

One `cargo-fuzz` target over the parser, the layer that touches untrusted bytes.

## What it asserts

`fuzz_targets/parse.rs` calls `bestowen::syntax::parse_str` on the fuzzer's input. Lexing, parsing and error recovery all happen inside that call.

| Assertion | The failure it catches |
|---|---|
| `parse.green.to_string() == src` | A recovery path that drops a token without a panic or a diagnostic |
| Every `ErrorNode` is covered by a `Diagnostic` | A broken file with no visible error |

A crash, a hang or a stack overflow fails the run through the fuzzer itself.

## Running it

```sh
cd fuzz
cargo fuzz run parse -- -max_total_time=3600
```

Run from this directory. cargo-fuzz needs nightly, and the toolchain file here selects `nightly-2026-12-01` with `rust-src` for the standard-library rebuild. The root toolchain file pins stable for the library, tests and CI.

The fuzz workflow (`.github/workflows/fuzz.yml`, nightly schedule and manual `workflow_dispatch`) runs two Linux legs, both blocking, with `working-directory: fuzz` and `-timeout=10` per input, `-rss_limit_mb=4096`, and options set to halt on error (`ASAN_OPTIONS=detect_leaks=1:halt_on_error=1:exitcode=1`, `UBSAN_OPTIONS=halt_on_error=1:print_stacktrace=1:exitcode=1`), so a sanitizer report fails the job instead of merely printing:

| Leg | Cargo sanitizer | Fuzz time | Blocking |
|---|---|---|---|
| Linux `address` | `address` | 600s | yes |
| Linux `undefined` | `none` + overflow checks (see below) | 600s | yes |

There is no `undefined` sanitizer in this stack: cargo-fuzz 0.13.2 accepts only `address`, `leak`, `memory`, `thread`, `none`, and the pinned nightly rustc rejects `-Zsanitizer=undefined`. The `undefined` leg therefore builds with `--sanitizer=none` plus `RUSTFLAGS="-C overflow-checks=on -C debug-assertions=on"`. It catches the Rust-visible subset (integer overflow, debug assertions); it is not clang UBSan over Rust code. There is no macOS leg in the workflow. On macOS the address sanitizer does not link, so local runs there use `--sanitizer=none`.

## Corpus

`corpus/parse/` holds hand-written Elixir seeds (`seed_*.ex`, committed). Random bytes rarely assemble a keyword, so the seeds are what exercise declarations, aliases, sigils, anonymous functions and `case`. Everything else the fuzzer generates in that directory is git-ignored (see `corpus/parse/.gitignore`): no generated input is ever committed. Public corpus checkouts also stay ignored.

Persistent-corpus contract. In CI, `fuzz/corpus/parse` is the regression corpus, kept in `actions/cache` per leg:

1. Restored before the run (key `fuzz-parse-LEG-OS-RUNID-ATTEMPT`; restore-keys fall back to that leg's newest entry).
2. Replay: every corpus file is executed once (`cargo fuzz run parse corpus/parse/*` runs each input and exits). A crash fails the leg before fuzzing starts.
3. Fuzzed with `-artifact_prefix=corpus/parse/`, so a crash input is written into the corpus directory itself.
4. Saved back to the cache even on failure (`if: ${{ !cancelled() }}`), so tonight's crash fails tomorrow's replay until the parser is fixed.

Contract: the cache is the regression corpus. Corpus bytes are never uploaded as workflow artifacts. To promote a finding, copy the minimized crash input to a committed `seed_*.ex` file beside the parser fix. To reset a leg's corpus, delete its `fuzz-parse-` cache entries; the committed seeds remain the fallback.

## Findings

A crash is written to `artifacts/` locally (ignored) or into `corpus/parse/` under CI's `-artifact_prefix`, and replays with `cargo fuzz run parse PATH`. Report it with its input and add a regression test beside the parser fix.
