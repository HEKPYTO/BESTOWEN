# Differential harness

`spec/testing.md` Part 4. The oracle is `expert`, the official Elixir
language server. Nothing in this directory is a build dependency: `expert`
needs Elixir, and CI has neither, so the comparison skips there.

## Layout

| Path | What it is |
|---|---|
| `fixture/` | A seven-module Mix project. Real Elixir, no deps, ~130 lines. |
| `sites.json` | The request sequence: probe positions, definition positions, macro sites. |
| `capture.py` | Drives `expert` **and** `bestowen` over that sequence and records both. |
| `expert-oracle.json` | The recorded answers. Regenerate; do not hand-edit. |
| `../../tests/differential.rs` | The comparison. Skips when the oracle is absent. |

## Producing the oracle

```sh
cargo build --bins
python3 tests/differential/capture.py \
    --expert    /path/to/expert \
    --bestowen  target/debug/bestowen \
    --sites     tests/differential/sites.json \
    --out       tests/differential/expert-oracle.json
```

`expert` is the official Burrito release, e.g.
`https://github.com/expert-lsp/expert/releases/download/v0.1.11/expert_darwin_arm64`.
First run builds its ElixirSense engine and takes a couple of minutes; later runs
reuse `~/Library/Caches/expert`.

If the build log says `Unchecked dependencies`, Hex could not authenticate.
`expert` runs its engine build through `Mix.install`, which reads `HEX_HOME`,
and an expired OAuth token in `~/.hex/hex.config` fails the whole fetch. Point
it somewhere clean:

```sh
mkdir -p /tmp/expert-hex && HEX_HOME=/tmp/expert-hex python3 tests/differential/capture.py ...
```

Then compare:

```sh
cargo test --test differential -- --nocapture
```

## The recorded result

Against `expert` 0.1.11 on Elixir 1.20.4 / OTP 29: **20 of 26 probes agree,
76.9%**. The bar in `roadmap.md` 3.9 is 95%, so `cargo test --test differential`
fails on that assertion, by design. Re-run it after any change to
`features::references` and read the category table, not just the headline: the
six disagreements are three distinct causes, listed in `docs/spec/testing.md`
Part 4.

## The metric

One unit of agreement is one **probe** — a position, asked once. A probe agrees
when our result set equals `expert`'s, exactly. The headline is
`agree / probes`.

Three things are normalised first, and each one is a convention rather than a
semantic difference:

* **Anchoring.** `expert` anchors `Fixture.Mathy.add` at the `F`; we anchor at
  the `a`. Both sides are moved to the name token.
* **Macro-generated references** come out of *both* sides. `architecture.md`
  records macro expansion as an accuracy ceiling, so counting them would
  describe an engine we do not ship and excluding them silently would make the
  number too good. They get their own row.
* **Unanswerable positions count as disagreements.** If we return nothing
  where `expert` returns a set, that probe stays in the denominator.

References are then bucketed by how they are written, read off the fixture
source: `local`, `cross-module`, `aliased`, `interpolation`,
`macro-generated`, `macro-definition`, `unclassified`. `unclassified` is
printed rather than dropped, so a new shape cannot hide in it.

The recorded `bestowen` answers are asserted against the library call the test
makes, so the number cannot describe code the server does not run.

## What it cannot tell you

* **Not the owner corpus.** The corpus is private and gitignored; this fixture
  is committed, small and hand-written. A number from 26 probes on one fixture
  is a smoke test with teeth, not a population estimate.
* **Not a macro test.** No probe checks that expanded code resolves; macro
  sites are excluded from the headline precisely because we do not expand.
* **Not captures or pipes.** The fixture has no `&mod.fun/1`, no `apply`, no
  dynamic dispatch. Those are unmeasured, not passing.
* **One expert version.** The oracle records which one; re-capture when it
  changes or the comparison silently ages.