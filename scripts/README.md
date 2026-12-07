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
| `benchmark_lsp.py` | The LSP half of `benchmark.sh`. A repeatable `--tool NAME=COMMAND` list drives every named server through `capture.Server` at the same probe positions: cold starts, warm repeats, answered/empty/null counts, and a shared-probe comparison over the positions every measured tool answered non-empty. |
| `fetch_competitors.sh` | Downloads and SHA-256-verifies the pinned elixir-ls v0.31.1 release, pre-installs it under `--dest`, and builds the pinned Lexical v0.7.3 source tarball with the current toolchain. `--check` verifies pins and built tools and changes nothing. Performs network downloads when invoked without `--check`. |
| `lexical-version-gate.patch` | Applied by `fetch_competitors.sh` to the Lexical v0.7.3 source before building. Extends the runtime version gate in `Lexical.Server.Boot` to Elixir 1.19/1.20 and OTP 28/29. |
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

## Competitor comparison

Fetch the pinned competitors, build bestowen, then drive all four servers through one harness at identical probe positions (first call site of each of the first 30 files with one, same order for every tool):

```sh
cargo build --release --bin bestowen
scripts/fetch_expert.sh
scripts/fetch_competitors.sh --dest /tmp/bestowen-competitors
scripts/fetch_competitors.sh --dest /tmp/bestowen-competitors --check
python3 scripts/benchmark_lsp.py \
    --tool 'bestowen=target/release/bestowen --stdio' \
    --tool 'expert=/tmp/expert-bin/expert --stdio' \
    --tool 'elixir-ls=env -u HEX_OFFLINE ELS_MODE=language_server MIX_INSTALL_DIR=/tmp/bestowen-competitors/elixir-ls/caches/mix-installs HEX_HOME=/tmp/bestowen-competitors/elixir-ls/caches/hex MIX_HOME=/tmp/bestowen-competitors/elixir-ls/caches/mix elixir /tmp/bestowen-competitors/elixir-ls/launch.exs' \
    --tool 'lexical=/tmp/bestowen-competitors/lexical/bin/start_lexical.sh' \
    --corpus /path/to/phoenix --corpus /path/to/livebook \
    --probes 30 --cold-rounds 3 --warm-repeats 5 --timeout 900 \
    --logs /tmp/bestowen-benchmark --out /tmp/bestowen-benchmark/lsp.json
```

Pins verified by the fetch scripts: elixir-ls v0.31.1 zip sha256 `bac08322ea3698157eb2373bb5b65e38c15df9dd41e1c06f142f874367fa472f`, Lexical v0.7.3 source tarball sha256 `2b6d02cd98d63d9d7263ba159601b2a948a5a7821cefa49123bdfe981ed3a7dc`, expert 0.1.11 through `fetch_expert.sh`.

Verified caveats on the machine used for the recorded run (Elixir 1.20.5, OTP 29.1.3, macOS arm64):

- The elixir-ls release zip is an installer wrapper, not a built server. `fetch_competitors.sh` pre-runs `quiet_install.exs` with `MIX_INSTALL_DIR`, `HEX_HOME` and `MIX_HOME` redirected under the destination caches. The benchmark command unsets `HEX_OFFLINE` for elixir-ls (capture.py sets it for expert, and it breaks the ElixirLS Mix.install) and passes the same caches, so launch reuses the pre-install instead of paying for it inside cold start. The direct `launch.exs` form bypasses `launch.sh` shell and version-manager activation.
- elixir-ls terminates on the string JSON-RPC ids `capture.Server` sends (observed `CaseClauseError` with `"expected an integer"`). `benchmark_lsp.py` subclasses `capture.Server` with integer ids offset by 1000000 for every tool; the offset keeps ids clear of expert's own server-to-client id space. All four tools were smoke-tested through this subclass before the recorded run.
- Lexical v0.7.3 release beams are built for Elixir 1.13.4 and OTP 24 and fail to load on OTP 29 (`LXical.Server.Boot` not available). `fetch_competitors.sh` therefore builds the pinned v0.7.3 source tarball (upstream HEAD is the v0.7.3 commit) with the current toolchain: it applies `lexical-version-gate.patch`, then runs `MIX_ENV=prod mix package`. Prod env is required because the dev-only credo dependency does not compile on Elixir 1.20.5. The built package records Elixir 1.20.5 and OTP 29.1.3 in `priv/.elixir` and `priv/.erlang`. Compatibility beyond the patched gate is measured only by the probe answers below.
- Answered means a non-empty references list. Empty and null answers are counted in the JSON (`empty` and `null` fields) and never enter a latency figure. Cold is process-cold only: corpus `_build` caches and the page cache were warm from prior runs, and servers write their own caches inside the corpus they open.
- A cold-start references request that times out after 60 s is skipped and the next probe is tried, so one wedged probe does not abort a cold start. This fired on every Lexical livebook cold round in the recorded run (first probe timed out, a later probe answered; cold medians 61,145 to 61,363 ms). The warm pass has no such skip: a request timeout there aborts that tool's warm pass and keeps the samples taken so far. Lexical livebook aborted its warm pass on the second request, so its row is asked 1, answered 1, with the timeout recorded as its error and no complete warm row. There is no shared-probe comparison for livebook: no probe was answered non-empty by bestowen, expert and elixir-ls together.

Recorded run, with the command above (30 probe positions, 3 cold starts, 5 warm repeats, 900 s cap per tool per corpus; JSON and per-tool logs in `/tmp/bestowen-benchmark/` from that run, not committed):

- Phoenix (90 `.ex` files). Cold median: bestowen 279 ms, elixir-ls 236 ms, lexical 1,911 ms, expert 4,738 ms. Warm answered of 150 asked: bestowen 80 (70 null, p50 26.6 ms), expert 81 (60 empty, 9 null, p50 25.8 ms), elixir-ls 78 (72 empty, p50 48.9 ms), lexical 105 (45 empty, p50 26.4 ms). On the 16 probes every tool answered, warm p50: bestowen 26.7 ms, expert 26.7 ms, lexical 27.3 ms, elixir-ls 48.5 ms. Load at completion 2.24 to 3.40. No speedup is claimed among bestowen, expert and lexical: `capture.Server` polls responses every 20 ms, so their warm p50 values sit at the polling floor. ElixirLS cold is its first non-empty answer while async indexing continues, which is why its phoenix cold is far below its livebook cold.
- Livebook (332 `.ex` files). Cold median: bestowen 502 ms, expert 6,163 ms, elixir-ls 18,700 ms, lexical 61,180 ms. Warm answered of 150 asked: bestowen 15 (130 null, 5 empty, p50 26.5 ms), expert 5 (145 empty, p50 22.1 ms over only 5 samples), elixir-ls 40 (110 empty, p50 242.8 ms), lexical 1 of 1 asked before the warm abort above (p50 24.5 ms over 1 sample). Load at completion 3.18 to 3.92. The bestowen and expert warm medians cover small, different answered subsets at the polling floor, so no speedup is claimed there either.

## Prerequisites

`validate-sarif.sh` needs `ajv` on `PATH` and network access to fetch the published schema. The offline invariants live in `tests/sarif.rs`.

`benchmark.sh` needs `python3`, Elixir and the external language server binary when a comparison is requested. Every figure it prints carries its repeats, load and result counts. A missing corpus or tool fails the run rather than being dropped from the result.

`fetch_competitors.sh` needs `curl`, `unzip` or `python3`, `patch`, and network access. Its elixir-ls pre-install and Lexical build additionally need Elixir and git on `PATH`; without Elixir the pre-install is skipped with a warning and the first benchmark launch installs on demand (inside elixir-ls cold start). `benchmark_lsp.py` needs `python3` and whatever runtime each named tool needs.
