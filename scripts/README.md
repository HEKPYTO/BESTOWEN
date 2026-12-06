# `scripts`

Verification tooling. Nothing here is a project dependency and nothing is shipped in the crate.

| Script | What it does |
|---|---|
| `ci.sh` | Runs the pull-request gate, then the corpus steps that need `BESTOWEN_CORPUS`. The claim checker gets the full root set under `BESTOWEN_PUBLIC_CORPUS`, not the single feature-probe root. Both skip when no roots are given. |
| `check_readme_claims.py` | Derives the public corpus figures from the full root set given: repository count, collected and indexed files, broken-file split, lost bytes, and bare and qualified call sites. Compares them with the README, then checks documentation links against tracked files, table shapes, package file count and the no-em-dash rule. `--selftest` proves each check can fail. |
| `public_corpus_check.sh` | Runs the parse-failure ratchet over the public repositories. |
| `validate-sarif.sh` | Validates `bestowen-cli check` output against the SARIF 2.1.0 schema with `ajv`. |
| `hooks/pre-commit` | Format and lint gate. No tests. |
| `benchmark.sh` | Measures cold and warm index and protocol latency, with load and result counts on one machine. Uses the external Elixir language server when available. |
| `benchmark_lsp.py` | The LSP half of `benchmark.sh`. |
| `measure_lsp.py` | Load and warm-query latency over LSP on one project, with no comparison tool involved. |
| `edit_profile.py` | Times an edit that moves the workspace against one that does not. |
| `broken_project_check.py` | Breaks one real file, opens the whole project and checks that the other files still answer. |
| `protocol_robustness.py` | Sends malformed input to the CLI and the server and fails on a crash or hang. |
| `recall_check.py` | For each probe target, requires every qualified call in the source to appear in `references`. |
| `verify_references.py` | Reads every reported reference position out of the corpus source and rejects unjustified positions. |
| `verify_definition.py` | Reads every answer out of the source and requires a definition of the requested name. |
| `verify_hover.py` | Requires the hover card to name the requested function and arity. |
| `verify_document_symbol.py` | Compares `documentSymbol` with the declarations in the file itself. |
| `compare_compiler.py` | Diffs the index against the compiler's own record of the functions it built. |
| `oracle_def_counts.exs` | Prints the definitions Elixir's own parser sees in one file. |
| `extract_beam_defs.exs` | Prints the compiler's function record from a compiled `.beam` file. |
| `elixir_parse_oracle.py` | Compares accept and reject sets against `Code.string_to_quoted!`. Needs Elixir on `PATH`. |
| `bare_call_probe.py` | Asks `definition` at each bare call site and reads the answer back from the source. |
| `qualified_call_probe.py` | Asks `definition` at each qualified call site and reads the answer back from the source. |
| `zero_findings.py` | Runs `check` per root, with the root's file count beside its finding count. |
| `unclosed_brackets.py` | Checks that broken input produces a diagnostic. |
| `refresh_oracle_answers.py` | Re-records only Bestowen's answers in the recorded oracle. Refuses to write if an oracle answer would change. |
| `fetch_expert.sh` | Downloads and verifies the external Elixir language server used to produce an oracle. Performs a network download when invoked without `--check`. |

## Corpus runs

Set `BESTOWEN_CORPUS` to a colon-separated list of public Elixir repository roots. Use public source for every corpus check. A checker that finds no work returns a refusal rather than a pass.

```sh
BESTOWEN_CORPUS=/path/to/public/a:/path/to/public/b scripts/ci.sh
scripts/fetch_public_corpus.sh --check
python3 scripts/check_readme_claims.py /path/to/public/a
```

## Selftests

Run a checker with `--selftest` where it has one. The selftest needs no corpus and proves the check can still fail. Scripts that need Elixir, a network download or a real corpus stay explicit about that instead of running in the pull-request gate.

## Hooks

The hook path is set once per checkout.

```sh
git config core.hooksPath scripts/hooks
```

## Prerequisites

`validate-sarif.sh` needs `ajv` on `PATH` and network access to fetch the published schema. The offline invariants live in `tests/sarif.rs`.

`benchmark.sh` needs `python3`, Elixir and the external language server binary when a comparison is requested. Every figure it prints carries its repeats, load and result counts. A missing corpus or tool fails the run rather than being dropped from the result.
