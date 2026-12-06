# scripts

Verification tooling. Nothing here is a project dependency and nothing is
shipped in the crate.

| Script | What it does |
|---|---|
| `ci.sh` | Runs what `.github/workflows/ci.yml` runs, in the same order: toolchain, format, clippy `-D warnings`, `cargo test --locked`, then the three checker scripts. It adds the collector walk over every corpus root, which prints each root's file count beside its name, and the corpus steps the workflow has no corpus for. The population of record -- the eight roots the published figures describe -- is the `CORPUS_ROOTS` assignment in this script, and `check_readme_claims.py` reads it from here, so the gate and the claim checker cannot measure two different populations. There is a PR gate and no local runner for it, which makes "CI is green" a claim nobody can check without pushing -- and nothing has been pushed |
| `check_readme_claims.py` | Re-derives the README's derived figures -- the corpus file count, the bare and qualified call site counts and their shares, the package file count -- from the tool that owns each one, and fails when the README no longer quotes what the engine reports. It knows the population of record: when a root of it is not on the machine, it names the root and refuses to compare, because a figure measured over part of a population is a different figure, not a smaller version of the published one. `--selftest` runs in CI and covers the table shapes, the documentation index, the figure comparison and the population cases: a root missing with the figures matching, and the population whole with the figures differing. |
| `validate-sarif.sh` | Runs `bestowen-cli check` over a project and validates the emitted log against the published SARIF 2.1.0 schema with `ajv`. |
| `hooks/pre-commit` | The pre-commit gate. `cargo fmt --check`, then `cargo clippy -D warnings`. No tests. |
| `benchmark.sh` | Measures Bestowen against `expert` on this machine, today: cold and warm separately, every figure a median with its spread, the load average printed, and the references parity figure printed next to the timings. |
| `refresh_oracle_answers.py` | Re-records **only** the `bestowen` answers in `tests/differential/expert-oracle.json`, by driving the release server over the committed probe list. It never touches an `expert` answer and refuses to write if one would change. Run it after any parser or resolution change, or the differential test fails on its own stale recording rather than on the code. |
| `benchmark_lsp.py` | The LSP half of `benchmark.sh`. Imports `Server` from `tests/differential/capture.py` rather than driving a second protocol of its own. |
| `unclosed_brackets.py` | Probes the other direction from the corpus sweep: not "does every `ErrorNode` carry a diagnostic" but "does broken input *produce* one". Exits 0 with a pointer to the known gap rather than failing, so it is a gate once the parser is taught the case |
| `broken_project_check.py` | Breaks one real file and opens the whole project, checking that the files it did not break still receive diagnostics. The parser-level tests cannot see a recovery that desynchronised the tree and left every later file empty |
| `recall_check.py` | `--selftest` checks the per-module alias scoping on a fixture built to break a file-wide map; it runs in CI because it needs no corpus. The other half. For each probe target, every `Module.fun(` in the source is a reference the engine is obliged to report, because a qualified call names its own target. Exact for qualified calls; bare ones are counted nowhere rather than counted wrong. Exits non-zero when it finds qualified references and misses any, and returns 2 when it finds none -- a vacuous pass is not a pass |
| `verify_references.py` | `--selftest` covers the three bugs this checker had -- a regex that excluded qualified calls, an arity counter blind to `<<...>>`, and a vacuous run that read as a pass. Runs in CI. Checks `references` answers against the source text without consulting the engine's own index: every reported position is read out of the corpus and must be a real call to that name at that arity. Exits non-zero on any unjustified position. This is the half of roadmap 3.9 that does not need `expert` -- a wrong oracle hides a false positive, the corpus does not |
| `elixir_parse_oracle.py` | Compares this parser's accept/reject set against `Code.string_to_quoted!` over the same corpus. One-directional by design: it fails when this parser rejects a file Elixir accepts, which is a defect, and only prints when Elixir rejects one this parser accepts, which is error tolerance doing its job. Prints both populations and fails unless they are equal. |
| `extract_beam_defs.exs` | Reads the `Dbgi` chunk of every compiled `.beam` and prints one `Module<TAB>name/arity` line per function the compiler saw, `defp` included. No dependencies, so it runs under `mix run --no-compile`. |
| `verify_document_symbol.py` | Compares documentSymbol against the declarations the file itself writes -- a `def` inside a `@doc` heredoc is documentation, a nested `defmodule` declares the *qualified* name, and a blank line must not close a module scope. No oracle needed: the source is the oracle. Uses the engine's own directory exclusions, because a walk that disagrees with the engine about the population blames it for files it never indexed (this one found 2,680 where the engine indexes 120). Every file is asked and a file the server answers with an empty tree fails |
| `verify_hover.py` | Checks that the hover card names the function **and arity** the probe asked about, read out of the response and compared with the probe own target. The fourth feature to get a corpus-level check and the last that had none: references had precision and recall, definition had neither, and nothing checked what hover *said*. A probe with no card fails, because every probe in the file was emitted only because it resolved when the list was generated |
| `verify_definition.py` | Checks that goto-definition lands on a definition of the name asked about: every answer is read out of the source at the returned position and must be a `def`/`defp`/`defmacro`/... naming that function. Nothing had covered this -- references had a precision checker and a recall checker, and definition had neither. Exits 1 on any answer that is not a definition, on any answer that is the *wrong* definition, and on any probe that stops resolving -- every probe in the file was emitted by `examples/sites.rs` only because it resolved when the list was generated. Exits 2 when the file is empty or nothing resolved |
| `fetch_expert.sh` | Downloads `expert` v0.1.11 and builds its ElixirSense engine, so `tests/differential/` has an independent oracle for roadmap 3.9. It is the six steps in `tests/differential/README.md` saved as one command, with `HEX_HOME` already pointed somewhere clean because an expired token in `~/.hex/hex.config` fails the fetch outright. **It performs a network download**, which is why it is a script and not a build step: running it is a decision, and not running it costs nothing but the one measurement. `--check` reports whether the binary is usable and changes nothing. Verifies the pinned SHA-256 **before** `chmod +x`, and fails closed on a platform it has no digest for. |
| `zero_findings.py` | `--selftest` asks `measure` for a root that is genuinely dirty and requires it to find something: "0 findings across 296 files" was otherwise unfalsifiable, because a checker that had lost the ability to report anything would print the same row of zeros beside a real file count. Runs in CI. `bestowen-cli check` per root, with that root's **file count printed beside its finding count**. `check` prints findings and nothing else, so a root the walk skipped -- a wrong path, an excluded directory -- comes back as a clean zero, indistinguishable from a root that is clean. That is the empty-versus-dead ambiguity one level up, and a row of seven zeros with no denominator is not a claim. Exits 1 on any finding, 2 if a root cannot be read, and skips with a notice when no corpus is given. Splits `BESTOWEN_CORPUS` on `:` itself rather than relying on the shell |
| `compare_compiler.py` | `--selftest` builds a module holding a `defmacro`, a `defmacrop`, a `defguardp` and a `def`, compiles it with `elixirc`, and checks both directions. That is where the `MACRO-` false miss was caught: a public macro arrives named `MACRO-<name>` at one extra argument, and the private workspace has no public macros at all. It also diffs the index against that, per definition, on both sides of `mix compile`. This is roadmap 3.9's oracle reached a different way: the compiler's own record of what it built is already on disk. Names `use` injects are excluded from both sides; `defguardp` shows as index-only because a private macro compiles to no function. Exits non-zero on any compiler-only entry, and 2 when either side is empty rather than reporting agreement between two empty sets |
PUT 27.=27:
| `bare_call_probe.py` | Asks goto-definition at every bare call site the engine reports and reads each answer back from the source, so a wrong definition is named rather than counted as a hit. |
| `fetch_public_corpus.sh` | Clones the public Elixir repositories used by the second ratchet. `--check` reports what is present and `--list` prints the list and stops. |
| `oracle_def_counts.exs` | Reads a source file with Elixir's own parser and prints the definitions it sees, so an index can be compared with the compiler's view. |
| `protocol_robustness.py` | `--selftest` sends malformed input to the server and the CLI and fails on a crash or hang. |
| `public_corpus_check.sh` | Runs a separate parse-failure ratchet over the public repositories without changing the default population. |
| `qualified_call_probe.py` | Asks goto-definition at every qualified call site the engine reports and reads each answer back from the source. Refuses an empty population rather than reporting a clean sweep over nothing. |
| `measure_lsp.py` | Load and warm-query latency over the LSP protocol on one project, with no `expert` involved. Prints the file count it opened, so the timing can be checked against `bestowen-cli index --json \| jq .files` rather than trusted. This exists because every latency in the README was first taken with a throwaway script, and the ones that mattered became unreproducible when temporary files were cleared. |
| `edit_profile.py` | Measures an edit that moves the workspace against one that does not, so the fast path and the full recheck are both timed. Exits non-zero when either path is missing from the output. |

## Known gap: scripts with no `--selftest`

Seven carry a `--selftest` that runs in CI, because their logic can be
exercised without a real corpus: `recall_check`, `verify_references`,
`verify_definition`, `compare_compiler`, `check_readme_claims`,
`zero_findings` and `broken_project_check`. Ten do not:

`bare_call_probe`, `benchmark_lsp`, `edit_profile`, `elixir_parse_oracle`,
`measure_lsp`, `qualified_call_probe`, `refresh_oracle_answers`,
`unclosed_brackets`, `verify_document_symbol` and `verify_hover`.

`elixir_parse_oracle` cannot run in CI: it needs `elixir` on `PATH`, and a step
that compares nothing because a tool is missing is the failure it exists to
catch. It is in `NOT_STEPS` for that reason.

**Prove it can still fail.** A check that has never failed is not evidence.
Revert the parser to its pre-`defmodule` state and run it:

```bash
PRE=$(git log --format='%H^' --grep='defmodule takes an evaluated' | head -1)
git checkout "$PRE" -- src/syntax/parser.rs
python3 scripts/elixir_parse_oracle.py    # exits 1, names kernel_test.exs
git checkout HEAD -- src/syntax/parser.rs && cargo build --release
```

**Resolve the commit by subject, never by count.** Two separate versions of
this control restored the *fixed* parser and reported a pass, because
`HEAD~1`, `HEAD~2` and `HEAD~3` were all docs or test commits sitting on top of
the fix. A control that passes for the wrong reason is worse than no control: it
looks like evidence. `qualified_call_probe` is the
newest of these and the least covered: it does refuse an empty population
rather than reporting a clean sweep over nothing, but nothing proves it can
still fail.

Most need a corpus to test against, which is why they are listed rather than
fixed. `broken_project_check`'s own docstring records what its selftest does
*not* cover: the two guards that make a run a verdict need a corpus that trips
them, and disabling either leaves the selftest green. `zero_findings` was done
first because it guards the largest published claim, and a checker that cannot
fail is worse than no checker: it prints a real file count beside a row of zeros
and the gate goes green.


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
