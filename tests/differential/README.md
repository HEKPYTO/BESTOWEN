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

Against `expert` 0.1.11 on Elixir 1.20.4 / OTP 29, on the committed fixture:
**All 26 probes agree on the full result set**, and **all 24** once the spec's
own exclusion for quote/unquote and macro-expansion probes is applied. The
fixture is no longer red, so the test runs in the ordinary suite instead of
behind `--ignored`.

### Getting `expert` to answer on a corpus

Three things bite, in order, and each cost a failed run:

1. **The root must be a Mix project.** A directory of loose `.ex` files parses
   for this engine but gives `expert` no project node, so it never answers and
   the capture reports "the project build did not finish". Point `--fixture` at
   the project root, not at its `lib/`.
2. **Deps must be present.** A fresh clone has `mix.exs` and `mix.lock` but no
   `deps/` or `_build/`, and the build cannot finish without them.
3. **Hex needs a clean `HEX_HOME`.** A stale OAuth token in `~/.hex/hex.config`
   fails the whole fetch with "Failed to exchange API key for OAuth token".

```sh
git clone --depth 1 https://github.com/elixir-ecto/ecto /tmp/ecto
mkdir -p /tmp/hex
cd /tmp/ecto && HEX_HOME=/tmp/hex mix deps.get && HEX_HOME=/tmp/hex mix compile
```

The first `expert` run on a machine also builds its ElixirSense engine into
`~/Library/Caches/expert`; that is minutes, and it is why the log line says the
build did not finish when it is only slow.

**This is the committed fixture, not a corpus.** Roadmap 3.9's bar is stated for
the owner corpus. No corpus-level oracle is checked in -- `expert`'s answers for
one were captured to `/tmp` and did not survive -- so the corpus figure is
currently unmeasured rather than met. The bar in `roadmap.md` 3.9 is 95%, and
`cargo test --test
differential` fails on that assertion, by design.

Twenty-six probes on a hand-written fixture is a smoke test with teeth, not a
population estimate. The measurement below runs the same comparison over a real
corpus.

## The corpus run

The corpus is `expert`'s own source, `apps/forge` from the official release: a
real Mix project of **300 `.ex`/`.exs` files, ~29,000 lines**, including its
tests. It is adversarial by construction -- it is the code our oracle is built
from, written by people who had no reason to make it easy to analyse.

Probes are not hand-picked. `examples/sites.rs` walks the trees Bestowen already
builds, takes every identifier that `features::site_under` reads as a call site,
resolves each through `features::Resolver`, sorts by
`(file, line, column)`, and samples every `ceil(candidates / requested)`-th
one. Same corpus, same list, every run on every machine. On this corpus that is
**2,090 candidate call sites over 120 files, of which 198 were sampled.**
`--per-file N` caps candidates at N per file (default 20); the cap biases
probes toward the first N call sites of each file, so a corpus figure
carries that caveat. Agent worktrees under `.muse` are skipped — they are
byte-identical copies, and including them made Bestowen report references
in trees `expert` never opens.
Calls with no target inside the corpus are counted and printed rather than
dropped silently; `--unresolved N` samples them too, so the cost of that filter
is measurable instead of assumed.

```sh
cargo run --release --example sites -- /path/to/corpus --probes 400 --out /tmp/sites.json
python3 tests/differential/capture.py --expert /path/to/expert \
    --bestowen target/debug/bestowen --fixture /path/to/corpus \
    --sites /tmp/sites.json --out /tmp/oracle.json --tries 60 --timeout 1800
BESTOWEN_DIFF_ROOT=/path/to/corpus BESTOWEN_DIFF_SITES=/tmp/sites.json \
    BESTOWEN_DIFF_ORACLE=/tmp/oracle.json cargo test --test differential -- --ignored --nocapture
```

The three `BESTOWEN_DIFF_*` variables default to the committed fixture, so an
ordinary `cargo test` still measures what it always did. `capture.py` walks the
whole corpus rather than `lib/`, and checkpoints the oracle after each server:
one corpus run is an hour of `expert`'s time, and that should not be lost to a
later timeout. `--timeout` defaults to 1800 s because a corpus build runs for
minutes and 300 s is not enough to answer the first probe.

## The metric

One unit of agreement is one **probe** -- a position, asked once. A probe agrees
when our result set equals `expert`'s, exactly.

**Two figures are reported, and both must clear the bar.**

| Figure | Definition |
|---|---|
| full result set | agree / every probe, nothing excluded |
| spec-defined | agree / probes that do not need macro expansion |

The spec-defined figure is the one `spec/testing.md` Part 4 words: agreement
"outside `quote`/`unquote` bodies; macro bodies counted separately, never as
failures". Only probes that **cannot be answered at all** without macro
expansion leave that denominator:

* the probe sits inside a `quote`/`unquote` body;
* the call is inside a `#{}` hole, which the parser keeps opaque;
* the call names a macro we could not resolve.

A probe we *do* answer stays in the denominator even when we disagree about it.
Excluding a probe we answered would be shaping the harness to pass. Every
exclusion is printed with its cause and the probe ids, so the denominator can be
audited rather than trusted.

Four things are normalised before anything is compared, and each is a convention
rather than a semantic difference:

* **Anchoring.** `expert` anchors `Fixture.Mathy.add` at the `F`; we anchor at
  the `a`. Both sides are moved to the name token.
* **Macro-generated references** come out of *both* sides. `architecture.md`
  records macro expansion as an accuracy ceiling, so counting them would
  describe an engine we do not ship and excluding them silently would make the
  number too good. They get their own row.
* **Unanswerable positions count as disagreements.** If we return nothing where
  `expert` returns a set, that probe stays in the full denominator.
* **`.exs` counts as source.** Half the references to a function in a real
  project live in its tests; a harness that reads only `lib` measures a project
  nobody ships.

References are then bucketed by how they are written, read off the corpus source:
`local`, `cross-module`, `aliased`, `interpolation`, `macro-generated`,
`definition-site`, `unclassified`. `unclassified` is printed rather than
dropped, so a new shape cannot hide in it.

The recorded `bestowen` answers are asserted against the library call the test
makes, so the number cannot describe code the server does not run.

## What it cannot tell you

* **Not the owner corpus.** The owner corpus is private and gitignored. The
  fixture is committed and small; the corpus run uses public third-party source
  that is not vendored here, so the oracle for it lives outside the repository.
* **Not a macro test.** No probe checks that expanded code resolves; macro sites
  are excluded from the spec-defined figure precisely because we do not expand.
* **Not captures or pipes.** The fixture has no `&mod.fun/1`, no `apply`, no
  dynamic dispatch. Those are unmeasured, not passing.
* **One expert version.** The oracle records which one; re-capture when it
  changes or the comparison silently ages.
* **Corpus parity is not yet measured.** See the recorded result above: the
  corpus run is wired end to end, and its numbers are not in this file until a
  full capture completes on the machine doing the measuring.
