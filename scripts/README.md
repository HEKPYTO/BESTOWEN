# scripts

Verification tooling. Nothing here is a project dependency and nothing is
shipped in the crate.

| Script | What it does |
|---|---|
| `validate-sarif.sh` | Runs `bestowen-cli check` over a project and validates the emitted log against the published SARIF 2.1.0 schema with `ajv`. |
| `hooks/pre-commit` | The pre-commit gate. `cargo fmt --check`, then `cargo clippy -D warnings`. No tests. |
| `benchmark.sh` | Measures Bestowen against `expert` on this machine, today: cold and warm separately, every figure a median with its spread, the load average printed, and the references parity figure printed next to the timings. |
| `refresh_oracle_answers.py` | Re-records **only** the `bestowen` answers in `tests/differential/expert-oracle.json`, by driving the release server over the committed probe list. It never touches an `expert` answer and refuses to write if one would change. Run it after any parser or resolution change, or the differential test fails on its own stale recording rather than on the code. |
| `benchmark_lsp.py` | The LSP half of `benchmark.sh`. Imports `Server` from `tests/differential/capture.py` rather than driving a second protocol of its own. |

`hooks/` is not on `PATH` and git does not read it until you point it there,
which is the whole install:

```sh
git config core.hooksPath scripts/hooks
```

See `CONTRIBUTING.md`.

## Prerequisites

```sh
npm i -g ajv-cli     # or: npx ajv-cli
```

`ajv` is not vendored. The schema is fetched from
`https://json.schemastore.org/sarif-2.1.0.json` on each run, so the script
needs network access. The invariants that matter offline are pinned in
`tests/sarif.rs`, which needs no tooling.

`benchmark.sh` needs `python3`, the `expert` binary and Elixir. Point it at a
corpus the way `tests/corpus.rs` does:

```sh
scripts/benchmark.sh                                   # the default list
BESTOWEN_CORPUS=/path/to/a:/path/to/b scripts/benchmark.sh
scripts/benchmark.sh -n 30 --cold-n 5 --timeout 900     # a careful run
```

The default list is the committed differential fixture, whatever
`BESTOWEN_CORPUS` names, and `/tmp/expert` when it is readable. The last one is
the adversarial corpus: the `expert` source tree, macro-heavy real-world
Elixir, on the list because it is the corpus most likely to beat us.

Every figure it prints is a median with the min and max behind it, over
repeated samples. On this box that is not decoration: the same committed test
has measured 594 us and 19 us minutes apart with no code change.

| Flag | Default | What it repeats |
|---|---|---|
| `-n`, `--repeats` | 15 | passes of the probe sequence, and runs of `bestowen-cli index` |
| `--cold-n` | 3 | cold starts, a fresh process each |
| `--probes` | 30 | probe positions drawn from the corpus |
| `--timeout` | 600 | seconds per tool per corpus before it is killed and reported `TIMEOUT` |

Cold starts get fewer repeats than warm passes on purpose: one cold sample is
a whole server launch, and `expert` spends tens of seconds on one over a real
project. Raise it with `--cold-n` when there is time; the count is printed in
the header with everything else, so a reader always knows what n was.

Cold and warm are never averaged together, and never into one figure.

It exits non-zero when a corpus is unreadable or a tool could not be run. A
comparison with no `expert` in it measures nothing, and a benchmark that
quietly drops the corpus it loses on is the marketing kind
`docs/spec/publication.md` Part 4 rules out. Raw numbers and each tool's
stderr land in `/tmp/bestowen-benchmark/`.

## Why an external validator

Roadmap task 3.8's bar is that the log *validates against the SARIF 2.1.0
schema*, not that it serialises to JSON with the right keys. `tests/sarif.rs`
checks the structural invariants so a regression names itself without any
validator installed; this script is the stronger check, running a real JSON
Schema validator over a real corpus.

## `measure_lsp.py`

Load and warm-query latency over the LSP protocol on a real project:

```sh
scripts/measure_lsp.py /path/to/project --sites /tmp/sites.json
```

Two numbers, because they are different operations: **load** is every file
opened through to the first answered request, and **warm query** is
`textDocument/references` at each probe position afterwards.

It prints the number of files it opened, and that printout is the point. A
timing means nothing without its population, and this project published three
load figures whose file counts turned out to be wrong -- one of them because the
walk counted `.muse` agent worktrees, which `bestowen-cli index` excludes. To
check a run against the population the CLI used:

```sh
bestowen-cli index --json /path/to/project | jq .files
```

Probe positions come from `examples/sites.rs`, so they are the ones the
differential harness picks rather than a hand-picked set.
