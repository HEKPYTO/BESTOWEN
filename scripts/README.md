# `scripts`

Verification tooling. Nothing here is a project dependency and nothing is shipped in the crate.

| Entry | What it does |
|---|---|
| `ci.sh` | Runs the pull-request gate, then the corpus steps that need `BESTOWEN_CORPUS`. The claim checker gets the full root set under `BESTOWEN_PUBLIC_CORPUS`, not the single feature-probe root. Both skip when no roots are given. |
| `package-release.sh` | Builds both release binaries, checks their `--version` answers, stages them with `README.md` and `LICENSE` under `dist`, and prints the tarball path with its SHA-256. Nothing is published. |
| `apply-branch-protection.sh` | Applies the exact `main` protection payload: strict status checks for every pull-request CI context, admin enforcement, conversation resolution, and no force pushes or deletions. Package and 3-hour soak remain main-push gates, not required PR contexts. Requires a plan that supports branch protection. |
| `../harness-gates` | The Rust gate checkers (binary `bestowen-gates`, package `bestowen-gates`, `serde_json` only). Each checker runs from the repository root as `cargo run --quiet --manifest-path harness-gates/Cargo.toml -- NAME` where NAME is one of `recall_check`, `verify_references`, `verify_definition`, `verify_hover`, `verify_document_symbol`, `zero_findings`, `bare_call_probe`, `qualified_call_probe`, `broken_project_check`, `unclosed_brackets`, `compare_compiler` or `check_readme_claims`, with the same flags the former scripts took (`--selftest`, `--library-only`, `--lsp`). The reviewed exception manifests stay at `scripts/gate_exceptions.json` and `scripts/compiler_exceptions.json`. |
| `check_readme_claims` | Derives the public corpus figures from the full root set given: repository count, collected and indexed files, broken-file split, lost bytes, and bare and qualified call sites. Compares them with the README, then checks documentation links against tracked files, table shapes, package file count and the no-em-dash rule. `--selftest` proves each check can fail. |
| `public_corpus_check.sh` | Runs the parse-failure ratchet over the public repositories. |
| `validate-sarif.sh` | Validates `bestowen-cli check` output against the SARIF 2.1.0 schema with `ajv`. |
| `hooks/pre-commit` | Format and lint gate. No tests. |
| `benchmark.sh` | Measures cold and warm index and protocol latency, with load and result counts on one machine. Uses the external Elixir language server when available. |
| `../harness-bench` | The Rust LSP comparison harness (binary `bestowen-bench`, package `bestowen-bench`). `benchmark` drives a repeatable `--tool NAME=COMMAND` list at identical positions: curated `--sites NAME=PATH` probe files per corpus when named, otherwise generated first-call positions. It reports cold starts, warm repeats, answered/empty/null counts, shared-probe comparisons, cold and warm medians with bootstrap CIs, and per-opponent win/loss verdicts. `capture` records the differential oracle from expert and bestowen. `selftest` runs the fake-server proof. |
| `fetch_competitors.sh` | Downloads and SHA-256-verifies the pinned elixir-ls v0.31.1 release, pre-installs it under `--dest`, and builds the pinned Lexical v0.7.3 source tarball with the current toolchain. `--check` verifies pins and built tools and changes nothing. Performs network downloads when invoked without `--check`. |
| `lexical-version-gate.patch` | Applied by `fetch_competitors.sh` to the Lexical v0.7.3 source before building. Extends the runtime version gate in `Lexical.Server.Boot` to Elixir 1.19/1.20 and OTP 28/29. |
| `../harness` | The Rust LSP harness (binary `bestowen-lsp`, package `bestowen-harness`). Subcommands are `soak`, `conformance`, `protocol`, `windows-check` and `measure`. Each runs from the repository root as `cargo run --quiet --manifest-path harness/Cargo.toml --bin bestowen-lsp -- SUBCOMMAND ...`. |
| `bestowen-lsp soak` | Soaks one server over a corpus: repeated didChange edits plus references, definition, hover and documentSymbol queries at a known probe, a corpus-wide rename by didChange, a restart, server RSS growth against a printed bound, and per-feature p50/p95 latency against an optional `--max-p95-ms` ceiling (50 ms in the CI soak). `--selftest` drives a fake server at the process boundary over a tiny fixture. |
| `bestowen-lsp conformance` | Runs vscode, neovim, emacs and minimal client profiles through the full lifecycle with response-shape and error-code checks, a malformed-input matrix, kill-and-restart recovery, and a bounded-file RSS case. Defaults to Phoenix in the public corpus. `--selftest` drives a good, bad-shape and panicking fake server at the process boundary. |
| `bestowen-lsp protocol` | Sends malformed input to the CLI and the server and fails on a crash or hang. |
| `bestowen-lsp windows-check` | Windows-compatible stdio smoke check: initialize/initialized over framed stdio on a self-contained temp fixture, then definition, references, hover and documentSymbol shape checks. |
| `bestowen-lsp measure` | Load and warm-query latency over LSP on one project, with no comparison tool involved. |
| `recall_check` | For each probe target, requires every qualified call in the source to appear in `references`. |
| `verify_references` | Reads every reported reference position out of the corpus source and rejects unjustified positions. |
| `verify_definition` | Reads every answer out of the source and requires a definition of the requested name. |
| `verify_hover` | Requires the hover card to name the requested function and arity. |
| `verify_document_symbol` | Compares `documentSymbol` with the declarations in the file itself. |
| `compare_compiler` | Diffs the index against the compiler's own record of the functions it built. Prints every one-sided entry; compiler-generated definitions pass only via an exact reviewed entry in `scripts/compiler_exceptions.json`, and any other compiler-only entry fails. |
| `oracle_def_counts.exs` | Prints the definitions Elixir's own parser sees in one file. |
| `extract_beam_defs.exs` | Prints the compiler's function record from a compiled `.beam` file. |
| `bare_call_probe` | Asks `definition` at each bare call site and reads the answer back from the source. Default is all files; candidate false negatives fail unless they exactly match a reviewed entry in `gate_exceptions.json` (counted by category). `--library-only` (or `BESTOWEN_LIBRARY_ONLY=1`) drops sites under `test`/`tests`/`test_fixtures` before scanning and probing. |
| `qualified_call_probe` | Asks `definition` at each qualified call site and reads the answer back from the source. Default is all files; candidate false negatives fail unless they exactly match a reviewed entry in `gate_exceptions.json` (counted by category). `--library-only` (or `BESTOWEN_LIBRARY_ONLY=1`) drops sites under `test`/`tests`/`test_fixtures` before scanning and probing. |
| `zero_findings` | Runs `check` per root, with the root's file count beside its finding count. Default scope is every file: a finding passes only via an exact reviewed entry in `gate_exceptions.json` (classified and counted by category); anything unclassified fails. `--library-only` ignores findings under `test`, `tests` and `test_fixtures` segments, counted and labelled separately. `scripts/ci.sh` always runs the all-files classified scope. |
| `gate_exceptions.json` | The reviewed exception manifest for the all-files gate. Each entry names its kind (`zero_findings`, `bare_probe`, or `qualified_probe`), corpus root (last two path components, e.g. `elixir-lang/elixir`), relative file, line, column when relevant, symbol/arity or exact message, category, and a human reason. Matching is exact per site, so a new finding fails until a human inspects it and adds an entry. |
| `compiler_exceptions.json` | The reviewed exception manifest for compiler-generated definitions. Each entry names the corpus, module, exact signature pattern, category, expiry date and source evidence file:line. An expired or stale entry fails the comparison. |
| `unclosed_brackets` | Checks that broken input produces a diagnostic. |
| `fetch_expert.sh` | Downloads and verifies the external Elixir language server used to produce an oracle. Performs a network download when invoked without `--check`. |

## Packaging

Build the local release tarball from the repository root:

```sh
scripts/package-release.sh
```

The script reads the package version from `Cargo.toml`, uses the host target triple, builds with the locked dependency graph, and stages the files under `dist/bestowen-<version>-<target>/`. A failed build or a failed `--version` check stops the script before archiving. The tarball name and SHA-256 are printed on success.

## Corpus runs

Set `BESTOWEN_CORPUS` to a colon-separated list of public Elixir repository roots. Use public source for every corpus check. A checker that finds no work returns a refusal rather than a pass.

```sh
BESTOWEN_CORPUS=/path/to/public/a:/path/to/public/b scripts/ci.sh
BESTOWEN_PUBLIC_CORPUS=/path/to/public_corpus scripts/fetch_public_corpus.sh --check
cargo run --quiet --manifest-path harness-gates/Cargo.toml -- check_readme_claims /path/to/public/a
```

## Selftests

Run a checker with `--selftest` where it has one. The selftest needs no corpus and proves the check can still fail. Scripts that need Elixir, a network download or a real corpus stay explicit about that instead of running in the pull-request gate.

```sh
cargo run --quiet --manifest-path harness-gates/Cargo.toml -- recall_check --selftest
cargo run --quiet --manifest-path harness-gates/Cargo.toml -- zero_findings --selftest
cargo run --quiet --manifest-path harness-gates/Cargo.toml -- bare_call_probe --selftest
cargo run --quiet --manifest-path harness-gates/Cargo.toml -- qualified_call_probe --selftest
cargo run --quiet --manifest-path harness-gates/Cargo.toml -- verify_references --selftest
cargo run --quiet --manifest-path harness-gates/Cargo.toml -- verify_definition --selftest
cargo run --quiet --manifest-path harness-gates/Cargo.toml -- verify_document_symbol --selftest
cargo run --quiet --manifest-path harness-gates/Cargo.toml -- compare_compiler --selftest
cargo run --quiet --manifest-path harness-gates/Cargo.toml -- check_readme_claims --selftest
cargo run --quiet --manifest-path harness-gates/Cargo.toml -- broken_project_check --selftest
cargo run --quiet --manifest-path harness/Cargo.toml --bin bestowen-lsp -- soak --selftest
cargo run --quiet --manifest-path harness/Cargo.toml --bin bestowen-lsp -- conformance --selftest
cargo run --quiet --manifest-path harness-bench/Cargo.toml -- selftest
```

## Hooks

The hook path is set once per checkout.

```sh
git config core.hooksPath scripts/hooks
```

## Competitor comparison

Fetch the pinned competitors, build bestowen, generate or reuse one curated probe file per corpus, then drive all four servers through one harness at those identical positions (same order for every tool). Regenerate a missing probe file with the sites example from the current binary (60 requested; phoenix yields 58 resolving probes, livebook 60):

```sh
cargo build --release --bin bestowen
cargo run --release --example sites -- /path/to/phoenix --probes 60 --out /tmp/sites-phoenix.json
cargo run --release --example sites -- /path/to/livebook --probes 60 --out /tmp/sites-livebook.json
scripts/fetch_expert.sh
scripts/fetch_competitors.sh --dest /tmp/bestowen-competitors
scripts/fetch_competitors.sh --dest /tmp/bestowen-competitors --check
cargo run --quiet --manifest-path harness-bench/Cargo.toml -- benchmark \
    --tool 'bestowen=target/release/bestowen --stdio' \
    --tool 'expert=/tmp/expert-bin/expert --stdio' \
    --tool 'elixir-ls=env -u HEX_OFFLINE ELS_MODE=language_server MIX_INSTALL_DIR=/tmp/bestowen-competitors/elixir-ls/caches/mix-installs HEX_HOME=/tmp/bestowen-competitors/elixir-ls/caches/hex MIX_HOME=/tmp/bestowen-competitors/elixir-ls/caches/mix elixir /tmp/bestowen-competitors/elixir-ls/launch.exs' \
    --tool 'lexical=/tmp/bestowen-competitors/lexical/bin/start_lexical.sh' \
    --sites phoenix=/tmp/sites-phoenix.json --sites livebook=/tmp/sites-livebook.json \
    --corpus /path/to/phoenix --corpus /path/to/livebook \
    --cold-rounds 3 --warm-repeats 5 --timeout 900 \
    --bootstrap 2000 --confidence 0.95 --min-effect-ms 0.5 \
    --logs /tmp/bestowen-benchmark --out /tmp/bestowen-benchmark/lsp.json
```

To record a differential oracle:

```sh
cargo run --quiet --manifest-path harness-bench/Cargo.toml -- capture \
    --expert /tmp/expert-bin/expert --bestowen target/release/bestowen \
    --fixture tests/differential/fixture --sites tests/differential/sites.json \
    --out tests/differential/expert-oracle.json
```

Pins verified by the fetch scripts: elixir-ls v0.31.1 zip sha256 `bac08322ea3698157eb2373bb5b65e38c15df9dd41e1c06f142f874367fa472f`, Lexical v0.7.3 source tarball sha256 `2b6d02cd98d63d9d7263ba159601b2a948a5a7821cefa49123bdfe981ed3a7dc`, expert 0.1.11 through `fetch_expert.sh`.

Verified caveats on the machine used for the recorded run (Elixir 1.20.5, OTP 29.1.3, macOS arm64):

- The elixir-ls release zip is an installer wrapper, not a built server. `fetch_competitors.sh` pre-runs `quiet_install.exs` with `MIX_INSTALL_DIR`, `HEX_HOME` and `MIX_HOME` redirected under the destination caches. The benchmark command unsets `HEX_OFFLINE` for elixir-ls (the harness sets it for expert, and it breaks the ElixirLS Mix.install) and passes the same caches, so launch reuses the pre-install instead of paying for it inside cold start. The direct `launch.exs` form bypasses `launch.sh` shell and version-manager activation.
- elixir-ls terminates on string JSON-RPC ids (observed `CaseClauseError` with `expected an integer`). The harness sends integer ids offset by 1000000 for every tool; the offset keeps ids clear of expert's own server-to-client id space. Its poll interval lowers the response floor to about 1 ms, so measured warm latency is true latency rounded up to the next poll tick and sub-2 ms medians are floor-adjacent. All four tools were smoke-tested through the harness before the recorded run.
- Lexical v0.7.3 release beams are built for Elixir 1.13.4 and OTP 24 and fail to load on OTP 29 (`LXical.Server.Boot` not available). `fetch_competitors.sh` therefore builds the pinned v0.7.3 source tarball (upstream HEAD is the v0.7.3 commit) with the current toolchain: it applies `lexical-version-gate.patch`, then runs `MIX_ENV=prod mix package`. Prod env is required because the dev-only credo dependency does not compile on Elixir 1.20.5. The built package records Elixir 1.20.5 and OTP 29.1.3 in `priv/.elixir` and `priv/.erlang`. Compatibility beyond the patched gate is measured only by the probe answers below.
- Answered means a non-empty references list. Empty and null answers are counted in the JSON and never enter a latency figure. Cold is process launch (spawn, initialize and didOpen included) to the first non-empty answer, process-cold only: corpus `_build` caches and the page cache were warm from prior runs, and servers write their own caches inside the corpus they open. Every probe file is opened with didOpen before measuring, including `.exs` probe files that are not part of the `.ex` sources list.
- A cold-start references request that times out after 60 s is skipped and the next probe is tried, and the per-tool deadline also bounds initialize, didOpen and the warm pass. Every spawned server is tracked and killed together with its descendants: each cold round is killed before the warm pass; the last cold server becomes the warm server and is killed at the end, together with any survivor. The watchdog is only a deadline backstop, not cleanup. Opening every probe file fixed Lexical: an earlier run that opened only `.ex` sources left 38 of 58 phoenix and 22 of 60 livebook `.exs` probe files unopened and Lexical timed out at 900 s on both corpora; with every probe file opened it answers 290/290 and 300/300 warm.
- Expert warm collapse on livebook is not leaked-process contention. An expert-only livebook run (1 cold start, 5 warm repeats, no other benchmark servers) still answered 5/300 with 295 empty, while an expert-only phoenix run answered 240/290. Livebook expert therefore has a real limitation returning empty references for almost every probe when `.exs` probe files are opened. The 97/99 fair expert-vs-bestowen row in `README.md` remains the Expert comparison; the four-tool shared sets in this run are limited and are not presented as the Expert comparison.

Recorded run, with the command above (curated sites files with 58 phoenix probes and 60 livebook probes, recorded as `probe_file` per corpus and `sites_files` at top level in the JSON; 3 cold starts, 5 warm repeats, 900 s cap per tool per corpus; JSON and per-tool logs not committed):

- Phoenix (90 `.ex` files, 128 opened including every probe file). Cold median (spawn, initialize and didOpen included, n=3): bestowen 192 ms, elixir-ls 804 ms, expert 6,121 ms, lexical 12,315 ms. Warm answered of 290 asked (58 probes, 5 repeats): bestowen 290 (p50 1.5 ms, p95 8.8 ms), lexical 290 (p50 3.9 ms, p95 24.5 ms), expert 227 (48 empty, 15 null, p50 7.8 ms, p95 34.6 ms), elixir-ls 75 (215 empty, p50 20.2 ms, p95 1,779.9 ms). On the 15 probes every tool answered, warm p50: bestowen 1.4 ms, lexical 4.5 ms, expert 7.3 ms, elixir-ls 20.3 ms. Load before spawn 3.30 to 3.77. Warm medians are floored at about 1 ms by the poll interval, so bestowen sub-2 ms values are floor-adjacent; the shared-probe line is the comparison. ElixirLS cold is its first non-empty answer while async indexing continues.
- Livebook (332 `.ex` files, 354 opened including every probe file). Cold median (n=3): bestowen 360 ms, expert 6,808 ms, elixir-ls 8,764 ms (range 7,173 to 12,007 ms), lexical 11,719 ms. Warm answered of 300 asked (60 probes, 5 repeats): bestowen 300 (p50 1.4 ms, p95 4.6 ms), lexical 300 (p50 4.6 ms, p95 28.7 ms), elixir-ls 300 (p50 234.8 ms, p95 2,755.6 ms), expert 5 (295 empty, p50 2.6 ms over only 5 samples). Only 1 probe was answered by every tool, so the shared livebook set is that single probe and not a breadth comparison. Load before spawn 2.86 to 4.00.

Verdicts since the CI change: for bestowen against each other tool the harness stores the median paired warm difference over the shared probes with a bootstrap CI (`paired`, per corpus, in the JSON) and counts `win`/`loss`/`not_distinguishable` verdicts in `wins`/`losses`/`not_distinguishable` at corpus and top level. A win needs the CI to exclude zero, a median paired difference clearing `--min-effect-ms` (default 0.5 ms), and at least two shared probes; cold starts get their own per-tool `cold` median and CI and never a verdict.

## Prerequisites

`validate-sarif.sh` needs `cargo`, `curl`, `jq`, `sha256sum` or `shasum` and `npx` on `PATH`. It fetches `ajv-cli@5.0.0` through `npx` (no global install) and the SARIF 2.1.0 schema over the network with `curl`, checks the fetched schema against a pinned SHA-256, then validates. A failed fetch or a digest mismatch exits non-zero with the cause named; validation never runs against an unfetched or changed schema. The same script runs in CI against the repository root. The offline invariants live in `tests/sarif.rs`.

The full claims check is a release step, not a pull-request gate step. Run it on a host with the public corpus, or set the `BESTOWEN_PUBLIC_CORPUS` repository variable to the colon-separated root list: that enables the claims step in `.github/workflows/ci.yml`. Without the variable the step is skipped and CI stays green on a runner with no corpus; the `--selftest` form runs in the gate either way.

`fuzz/README.md` needs the pinned nightly in `fuzz/rust-toolchain.toml` (`nightly-2026-12-01`, with the `rust-src` component for the standard-library rebuild) and `cargo-fuzz`. Bump the pin in that file and in `.github/workflows/fuzz.yml` together; Dependabot updates the fuzz Cargo dependencies but not the toolchain pin. Linux is the fuzzing platform because macOS cannot link the address sanitizer; use `--sanitizer none` on macOS. The nightly fuzz job runs on a schedule, not per push.

`benchmark.sh` needs `rg`, `jq`, `perl`, `pgrep`, Elixir and the external language server binary when a comparison is requested. Every figure it prints carries its repeats, load and result counts. A missing corpus or tool fails the run rather than being dropped from the result.

`.github/workflows/bench.yml` is manual-dispatch only (`workflow_dispatch`, never a push or schedule) and runs on a dedicated self-hosted runner labelled `benchmark`. It builds the pinned toolchain, fetches and verifies the pinned corpus and competitor tools, runs the four-tool harness on Phoenix and Livebook, and uploads only the JSON and log as artifacts; it never publishes, tags or comments. Only wins measured that way may be published as wins.

Runner provisioning requirements:

- Labels `self-hosted` and `benchmark`, on one known machine that carries no other workload while a run measures (load is recorded per tool in the JSON and around the run in the log; a loaded run is evidence about that load, not a comparable figure). Same host across runs, or the numbers are not comparable.
- Toolchain on `PATH` or installable by the workflow steps: Rust via rustup (the repo pin in `rust-toolchain.toml` decides the version), Elixir 1.20 with Erlang/OTP 29 (`erlef/setup-beam`), `rg`, `jq`, `perl`, `pgrep`, `curl`, `unzip`, `patch`, and `git`. Network access on first provisioning for the pinned fetches; repeat runs reuse the caches below.
- Pre-seedable caches, all verified by digest or pinned SHA before use: the pinned expert at `/tmp/expert-bin/expert` (`fetch_expert.sh --check`), the pinned competitors under `/tmp/bestowen-competitors` (`fetch_competitors.sh --check`), and the pinned corpus under `$HOME/.cache/bestowen-public-corpus` (`fetch_public_corpus.sh`; the workflow re-verifies the Phoenix and Livebook HEADs against the pins and fails the run on a mismatch, so a stale cache cannot silently measure the wrong code). Delete a cache dir to refetch it at its pin.
- Unverified until the first dispatch: that a runner with exactly these labels and tools exists, that `setup-beam` and rustup behave the same on a self-hosted host as on a hosted one, and the wall-clock cost of the first full fetch. The workflow has not executed yet; no dedicated-runner figure exists to cite.

`fetch_competitors.sh` needs `curl`, `unzip`, `patch`, and network access. Its elixir-ls pre-install and Lexical build additionally need Elixir and git on `PATH`; without Elixir the pre-install is skipped with a warning and the first benchmark launch installs on demand (inside elixir-ls cold start). `harness-bench` needs `pgrep` (used to find each server's descendants when killing it; without it, descendant processes are not killed), and whatever runtime each named tool needs.
