# fuzz

Roadmap 4.1. One `cargo-fuzz` target over L1, the only layer that touches
untrusted bytes. The bar and the schedule live in `../docs/spec/testing.md`
(Phase 4) and `../docs/roadmap.md` § 4.1.

## What it asserts

`fuzz_targets/parse.rs` calls `bestowen::syntax::parse_str` on the fuzzer's
input. Lexing, parsing and error recovery all happen inside that one call, so
one target covers all three.

| Assertion | The failure it catches |
|---|---|
| `parse.green.to_string() == src` | a recovery path that drops a token. No panic and no diagnostic — just a tree the semantic layer cannot trust. This is the no-byte-loss promise. |
| every `ErrorNode` is covered by a `Diagnostic` | an error the user is never shown. |

Not panicking is the third check, and libFuzzer reports it for free: a crash, a
hang or a stack overflow in the recursive descent fails the run as loudly as an
assertion.

## Running it

```sh
cd fuzz
cargo fuzz run parse -- -max_total_time=3600
```

`cd fuzz` is not a style choice. `libfuzzer-sys` needs nightly while
`../rust-toolchain.toml` pins 1.98 stable, and cargo-fuzz shells out to
`cargo --manifest-path fuzz/Cargo.toml` from whatever directory you invoked it
in. `rust-toolchain.toml` in this directory is what selects nightly, and rustup
only applies it when the working directory is here. Run it from the root and
the build resolves the stable pin and dies on `-Zsanitizer`.

The root pin is untouched: the library, the tests and `ci.yml` stay on 1.98.

On macOS, `-Zsanitizer=address` fails to link — `ld: initializer pointer has no
target` — and `ld64` is the only linker on the box, so run it with
`--sanitizer none`. Linux CI keeps the default AddressSanitizer.

## Corpus

`corpus/parse/` holds three hand-written Elixir seeds, and they are the
difference between a fuzzer that exercises the grammar and one that exercises
the lexer's error branches. Random bytes are valid UTF-8 often enough to reach
`parse_str`, but they never assemble a keyword. Ninety seconds on the same
machine, counting corpus files that contain each marker:

| Marker | No seeds | With seeds |
|---|---:|---:|
| `defmodule` | 0 | 905 |
| `alias ` | 0 | 629 |
| `~r/` | 0 | 458 |
| `fn ` | 18 | 392 |
| `case ` | 0 | 163 |

`.gitignore` in that directory keeps the seeds and discards everything the
fuzzer finds interesting; a corpus is a cache, not an input to review. The
root `.gitignore` anchors `/corpus/` to the repository root so the private Elixir
corpus stays ignored without swallowing these.

## Findings

A crash is written to `artifacts/`, which is gitignored, and replays with
`cargo fuzz run parse <path>`. Report it with the input rather than fixing it in
the same breath: a round-trip counterexample is a parser bug that wants a
regression test of its own.
