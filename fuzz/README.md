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

Run from this directory. cargo-fuzz needs nightly, and the toolchain file here selects it. The root toolchain file pins stable for the library, tests and CI.

On macOS, the address sanitizer does not link. Use `--sanitizer none` there. Linux CI keeps the address sanitizer.

## Corpus

`corpus/parse/` holds hand-written Elixir seeds. Random bytes rarely assemble a keyword, so the seeds are what exercise declarations, aliases, sigils, anonymous functions and `case`. The fuzzer's generated corpus stays ignored. Public corpus checkouts also stay ignored.

## Findings

A crash is written to `artifacts/`, which is ignored, and replays with `cargo fuzz run parse <path>`. Report it with its input and add a regression test beside the parser fix.
