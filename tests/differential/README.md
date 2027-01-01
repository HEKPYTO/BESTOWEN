# Differential harness

Compares Bestowen with a recorded oracle captured from pinned `expert` 0.1.11. Nothing here is a build dependency. The capture needs Elixir and the external server; the committed fixture oracle lets the comparison run offline in CI.

## Layout

| Path | What it is |
|---|---|
| `fixture/` | A committed Mix fixture with real Elixir source |
| `sites.json` | The request sequence: probe positions, definition positions and macro sites |
| `../../scripts/fetch_expert.sh` | Downloads and SHA-256-verifies pinned `expert` 0.1.11 to `/tmp/expert-bin/expert` |
| `harness-bench capture` | Drives both servers over that sequence and records both answers |
| `expert-oracle.json` | The recorded answers. Regenerate it. Do not hand-edit it |
| `../../tests/differential.rs` | The comparison. Fails when the oracle, corpus root, or sites file is absent instead of skipping |

## Producing an oracle

Fetch and SHA-256-verify pinned `expert` 0.1.11 first; `scripts/fetch_expert.sh --check` verifies an existing copy without downloading.

```sh
cargo build --release --locked --bin bestowen
scripts/fetch_expert.sh
cargo run --quiet --manifest-path harness-bench/Cargo.toml -- capture \
    --expert    /tmp/expert-bin/expert \
    --bestowen  target/release/bestowen \
    --fixture   tests/differential/fixture \
    --sites     tests/differential/sites.json \
    --out       tests/differential/expert-oracle.json
```

The external server needs a Mix project root, its dependencies present and a clean Hex home. A directory of loose files gives it no project node, so it never answers. Point `--fixture` at the project root, not at `lib/`.

Then compare:

```sh
cargo test --release --test differential -- --nocapture
```

## Recorded fixture result

On the committed fixture, 26 of 26 probes agree on the full result set and 24 of 24 spec-defined probes agree, measured on the server path. The test asserts both exact fixture counts and both figures clear the 95% bar. This is a fixture result, not a corpus-scale measurement.

## Corpus runs

Use a public Elixir Mix project as the corpus. Generate probes with `examples/sites.rs`, then capture from the pinned external server:

```sh
CORPUS="$HOME/.cache/bestowen-public-corpus/phoenixframework/phoenix"
SITES=/tmp/sites.json
ORACLE=/tmp/oracle.json
cargo run --release --example sites -- "$CORPUS" --probes 400 --out "$SITES"
scripts/fetch_expert.sh
cargo run --quiet --manifest-path harness-bench/Cargo.toml -- capture \
    --expert /tmp/expert-bin/expert \
    --bestowen target/release/bestowen \
    --fixture "$CORPUS" \
    --sites "$SITES" --out "$ORACLE" --tries 60 --timeout 1800
BESTOWEN_DIFF_ROOT="$CORPUS" BESTOWEN_DIFF_SITES="$SITES" \
    BESTOWEN_DIFF_ORACLE="$ORACLE" cargo test --release --test differential -- --nocapture
```

When none of the three `BESTOWEN_DIFF_*` variables is set, the test uses the committed fixture and asserts exact 26/26 full and 24/24 spec-defined agreement. Set all three together for another corpus; the test fails when required overrides or files are missing instead of silently falling back or skipping. `harness-bench capture` checkpoints the oracle after each server so one answer is not lost to a later timeout.

## The metric

One unit of agreement is one probe, asked once. A probe agrees when the two result sets match exactly. The full result set includes every probe. The spec-defined figure omits only probes that cannot be answered without macro expansion, and it prints every omission with its reason. A probe that one side answered stays in both denominators.

Before comparison, both sides move an answer to the name token. Macro-generated references are removed from both sides. `.exs` files count as source. Unclassified reference shapes are printed rather than dropped.

## What it cannot tell you

- No corpus-scale oracle is committed. The fixture result is a smoke test.
- No expanded code is compared. Macro sites are excluded from the spec-defined figure.
- No dynamic dispatch or capture is covered by the fixture.
- The oracle records pinned `expert` 0.1.11. Recapture it when the pin changes.
