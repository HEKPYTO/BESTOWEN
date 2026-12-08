# Differential harness

Compares Bestowen with a recorded oracle captured from an Elixir language server. Nothing here is a build dependency. The capture needs Elixir, and CI skips it when that tool is absent.

## Layout

| Path | What it is |
|---|---|
| `fixture/` | A committed Mix fixture with real Elixir source |
| `sites.json` | The request sequence: probe positions, definition positions and macro sites |
| `harness-bench capture` | Drives both servers over that sequence and records both answers |
| `expert-oracle.json` | The recorded answers. Regenerate it. Do not hand-edit it |
| `../../tests/differential.rs` | The comparison. It skips when the oracle is absent |

## Producing an oracle

```sh
cargo build --bins
cargo run --quiet --manifest-path harness-bench/Cargo.toml -- capture \
    --expert    /path/to/language-server \
    --bestowen  target/debug/bestowen \
    --sites     tests/differential/sites.json \
    --out       tests/differential/expert-oracle.json
```

The external server needs a Mix project root, its dependencies present and a clean Hex home. A directory of loose files gives it no project node, so it never answers. Point `--fixture` at the project root, not at `lib/`.

Then compare:

```sh
cargo test --test differential -- --nocapture
```

## Recorded fixture result

On the committed fixture, 26 of 26 probes agree on the full result set, measured on the server path. The root README carries the load and cache conditions. This is a fixture result, not a corpus-scale measurement.

## Corpus runs

Use a public Elixir Mix project as the corpus. Generate probes with `examples/sites.rs`, set `BESTOWEN_CORPUS` to a colon-separated list of public roots, and pass them to the harness.

```sh
cargo run --release --example sites -- /path/to/public/project --probes 400 --out /tmp/sites.json
cargo run --quiet --manifest-path harness-bench/Cargo.toml -- capture \
    --expert /path/to/language-server \
    --bestowen target/release/bestowen \
    --fixture /path/to/public/project \
    --sites /tmp/sites.json --out /tmp/oracle.json --tries 60 --timeout 1800
BESTOWEN_DIFF_ROOT=/path/to/public/project BESTOWEN_DIFF_SITES=/tmp/sites.json \
    BESTOWEN_DIFF_ORACLE=/tmp/oracle.json cargo test --test differential -- --nocapture
```

The `BESTOWEN_DIFF_*` variables default to the committed fixture. `harness-bench capture` checkpoints the oracle after each server so one answer is not lost to a later timeout.

## The metric

One unit of agreement is one probe, asked once. A probe agrees when the two result sets match exactly. The full result set includes every probe. The spec-defined figure omits only probes that cannot be answered without macro expansion, and it prints every omission with its reason. A probe that one side answered stays in both denominators.

Before comparison, both sides move an answer to the name token. Macro-generated references are removed from both sides. `.exs` files count as source. Unclassified reference shapes are printed rather than dropped.

## What it cannot tell you

- No corpus-scale oracle is committed. The fixture result is a smoke test.
- No expanded code is compared. Macro sites are excluded from the spec-defined figure.
- No dynamic dispatch or capture is covered by the fixture.
- The oracle records one external server version. Recapture it when that version changes.
