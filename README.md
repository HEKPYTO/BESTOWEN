# Bestowen

![rust](https://img.shields.io/badge/rust-1.98-orange)
![license](https://img.shields.io/badge/license-Apache--2.0-blue)

Bestowen is a semantic engine for Elixir written in Rust. It answers definitions, references, signatures, symbols and diagnostics from a project tree. It keeps answering while a file has syntax errors, because the parser recovers into a lossless tree instead of discarding the file.

## Features

- LSP over stdio: `goto_definition`, `references`, `hover`, `documentSymbol`, and diagnostics on open, change and save.
- Batch CLI with `index`, `parse`, `check` and `references`, with JSON or SARIF 2.1.0 output.
- Incremental per-file reparse and a derived workspace view that folds one edit without rebuilding the project.
- Lossless syntax tree with error recovery, so navigation and diagnostics survive broken code.
- Public-corpus parse sweep, protocol robustness checks and a parser fuzz target.

## Measurements

The figures below passed on the release host. Memory is measured for the 1,004-file LSP load. Corpus reference agreement is 100 of 100 probe sets on the recorded elixir-ls oracle, with declaration and typespec hits filtered because the oracle returns them despite `includeDeclaration: false`.

## Quick start

Install from a Bestowen checkout:

```sh
cargo install --path .
bestowen --version
bestowen-cli --version
```

This installs the `bestowen` and `bestowen-cli` binaries into your Cargo bin directory. From a checkout you can also build without installing:

```sh
cargo build --release
```

Start the server with `./target/release/bestowen --stdio`. It speaks LSP 3.17 over stdio and waits for messages. Any LSP client that can launch a stdio server works; no extension is needed.

Minimal Neovim client, with the absolute path to the built binary:

```lua
vim.lsp.start({
  name = "bestowen",
  cmd = { "/absolute/path/to/target/release/bestowen", "--stdio" },
  root_dir = vim.fn.getcwd(),
})
```

```sh
./target/release/bestowen-cli index ./tests/differential/fixture --json
./target/release/bestowen-cli parse tests/differential/fixture/lib/fixture/mathy.ex
./target/release/bestowen-cli check ./tests/differential/fixture > findings.sarif
```

`check` exits 1 when a finding at or above `--fail-on` appears. The default level is `error`.

## Deployment

The packaged install in Quick start is the smallest deployment path. For a container, build the image and run it as the stdio LSP server:

```sh
docker build -t bestowen .
docker run --rm -i bestowen
```

Keep stdin open with `-i` for the stdio transport. To serve a checkout, mount it and run from the mount path, for example `docker run --rm -i -v "$PWD:/workspace" -w /workspace bestowen`. Verify the image with `docker run --rm bestowen --version`.

## Benchmarks

All figures come from the local release evidence set, which is not part of this repository. The release host has 8 cores, 24 GiB, macOS 27.0.1 and rustc 1.98.1. The LSP runs recorded load 4.10 on 8 cores and did not drop the OS page cache. The sweep, protocol, fuzz and fixture runs did not record load or cache state, so no load or cache claim is made for them.

Publication rule for comparative timings: the dedicated benchmark runner (`.github/workflows/bench.yml`, manual dispatch only, labels `[self-hosted, benchmark]`) runs the four-tool harness on the pinned Phoenix, Livebook, Ecto and Plug corpora. For each corpus and opponent, `benchmark_lsp.py` reports the median paired warm difference (bestowen minus opponent) over the shared probes every tool answered, with a bootstrap 95% CI (2000 resamples by default; `--confidence` and `--bootstrap` set them). Cold starts keep their own per-tool median and CI, stay separate from warm, and never carry a verdict. A win is published only when the CI excludes zero and the median paired difference clears 0.5 ms (`--min-effect-ms`); a loss is the mirror image, and everything else is `not_distinguishable`.

The dedicated runner has executed that workflow on a pre-release commit. It reported 6 wins, 0 losses and 0 not-distinguishable comparisons. The warm shared medians were: Phoenix, bestowen 1.61 ms (95% CI 1.55 to 1.67) against expert 8.85 ms, elixir-ls 21.63 ms and Lexical 5.14 ms; Livebook, bestowen 1.59 ms (95% CI 1.58 to 1.65) against expert 6.82 ms, elixir-ls 10.72 ms and Lexical 4.17 ms. Bestowen answered all 295 Phoenix and all 300 Livebook warm probes; its warm p95 was 8.8 ms and 4.9 ms. Cold-start medians were 71 ms and 144 ms. The corpus sizes were 90 and 332 indexed files with 59 and 60 curated probes. The dedicated run used the pinned Phoenix and Livebook checkouts and the same `benchmark_lsp.py` artifact as the historical rows.
Ecto and Plug are pinned in the workflow but have no dedicated-run result yet. The Ecto and Plug rows below are local bestowen-only smoke measurements on the pinned checkouts, marked pending; they carry no comparative verdict and are not published wins. Public figures are measured on the pinned checkouts with the stated runner.

Rows below the dedicated comparison are historical shared-host observations, with their sample basis and load stated in the row. They are not CI-published wins under the rule above.

| Measurement | Result | Corpus and conditions | Evidence |
|---|---|---|---|
| Dedicated four-tool comparison | 6 wins, 0 losses, 0 not-distinguishable. Warm shared medians: Phoenix, bestowen 1.61 ms, Lexical 5.14 ms, expert 8.85 ms, elixir-ls 21.63 ms. Livebook, bestowen 1.59 ms, Lexical 4.17 ms, expert 6.82 ms, elixir-ls 10.72 ms. | Pinned public Phoenix and Livebook checkouts, 90 and 332 indexed files, 59 and 60 probes, 5 warm repeats, paired bootstrap 95% CI. Self-hosted release host, manual dispatch. | Dedicated benchmark run |
| Local smoke, ecto (pending dedicated run) | Bestowen-only smoke, not a four-tool verdict: warm p50 1.53 ms, warm p95 4.8 ms, shared median 1.55 ms (95% CI 1.43 to 1.68); cold-start median 93 ms (n=3). Answered 171 of 171 warm probes. | Pinned `elixir-ecto/ecto` checkout, 62 indexed `.ex` files, 57 curated probes, 3 warm repeats, 3 cold starts, bootstrap 95% CI (2000 resamples). Local 8-core, 24 GiB, macOS 27.0.1 host, load 2.42. Dedicated self-hosted run pending. | Local smoke run with `benchmark_lsp.py` |
| Local smoke, plug (pending dedicated run) | Bestowen-only smoke, not a four-tool verdict: warm p50 1.45 ms, warm p95 9.0 ms, shared median 1.46 ms (95% CI 1.40 to 1.63); cold-start median 34 ms (n=3). Answered 174 of 174 warm probes. | Pinned `elixir-plug/plug` checkout, 42 indexed `.ex` files, 58 curated probes, 3 warm repeats, 3 cold starts, bootstrap 95% CI (2000 resamples). Local 8-core, 24 GiB, macOS 27.0.1 host, load 2.30. Dedicated self-hosted run pending. | Local smoke run with `benchmark_lsp.py` |
| Parse sweep | 19 public open-source repositories. 4,157 collected files. 4,116 indexed after hidden-directory exclusion. 0 library parse errors. 2 intentionally broken fixtures. 0 lost bytes. | Public open-source Elixir repositories. Release host. Load and cache state not recorded. | Public corpus sweep |
| Call-site inventory | 140,030 bare call sites. 107,372 qualified call sites across the same 4,116 indexed files. | Public open-source Elixir repositories. Release host. Load and cache state not recorded. | Public corpus call-site scan |
| LSP scale, elixir-ls | 1,004 files. First answer (references) 151 ms. Warm p95: references 2.30 ms, definition 2.38 ms, hover 2.41 ms, documentSymbol 2.26 ms. Edit plus query 3.10 ms. | Public elixir-ls repository. 8-core release host, load 4.10, OS page cache not dropped. | LSP scale run |
| LSP scale, livebook | 440 files. First answer (references) 123 ms. Warm p95: references 1.55 ms, definition 2.34 ms, hover 2.40 ms, documentSymbol 3.05 ms. Edit plus query 1.63 ms. | Public livebook repository. 8-core release host, load 4.10, OS page cache not dropped. | LSP scale run |
| Cold start comparison | Bestowen 87 ms vs expert 8,015 ms on elixir-ls; 164 ms vs 4,747 ms on livebook. | Same 30 probe positions, process launch to first answered request, every source opened, 3 cold starts per tool, expert engine cache present. Load 5.07 elixir-ls and 4.90 livebook. | Expert comparison |
| Warm expert comparison | Elixir-ls, 97 fair probes: bestowen p50 24.62 ms, p95 29.96 ms; expert p50 24.79 ms, p95 46.04 ms. Livebook, 99 fair probes: bestowen p50 24.19 ms, p95 29.46 ms; expert p50 24.50 ms, p95 44.93 ms. | Fresh sites from the current binary; both tools returned a non-empty list on every probe; 5 repeats per probe; public open-source corpora; load 3.78 to 4.75; page cache not dropped. | Fair latency run |
| Four-tool LSP comparison, phoenix (shared set limited) | Cold median (n=3, spawn plus initialize and didOpen included): bestowen 192 ms, elixir-ls 804 ms, expert 6,121 ms, lexical 12,315 ms. Warm answered of 290 asked (58 curated probes, 5 repeats, every probe file opened): bestowen 290 (p50 1.5 ms, p95 8.8 ms), lexical 290 (p50 3.9 ms, p95 24.5 ms), expert 227 (48 empty, 15 null, p50 7.8 ms), elixir-ls 75 (215 empty, p50 20.2 ms). On the 15 probes every tool answered: bestowen 1.4 ms, lexical 4.5 ms, expert 7.3 ms, elixir-ls 20.3 ms. This shared set is limited and is not the Expert comparison; the 97/99 fair row above is. Warm medians carry an about 1 ms polling floor from the benchmark harness. | Public phoenix corpus, 90 `.ex` files and 128 opened including probe files, curated `/tmp/sites-phoenix.json` positions identical for every tool, 3 cold starts and 5 warm repeats, 900 s cap per tool, process-cold only with caches warm; each cold round is killed before the warm pass and the last cold server becomes the warm server, killed in finally. Load before spawn 3.30 to 3.77. ElixirLS cold is its first non-empty answer while async indexing continues. Exact commands and limitations in `scripts/README.md`. | Four-tool benchmark run |
| Four-tool LSP comparison, livebook (shared set limited to 1 probe) | Cold median (n=3, spawn plus initialize and didOpen included): bestowen 360 ms, expert 6,808 ms, elixir-ls 8,764 ms (range 7,173 to 12,007 ms), lexical 11,719 ms. Warm answered of 300 asked (60 curated probes, 5 repeats, every probe file opened): bestowen 300 (p50 1.4 ms), lexical 300 (p50 4.6 ms), elixir-ls 300 (p50 234.8 ms, p95 2,755.6 ms), expert 5 (295 empty, p50 2.6 ms over 5 samples). Expert collapses the same way alone, so this is a livebook `.exs`-opened limitation, not leaked-process contention; the 97/99 fair row above is the Expert comparison, not this 1-probe shared set. Warm medians carry an about 1 ms polling floor from the benchmark harness. | Public livebook corpus, 332 `.ex` files and 354 opened including probe files, curated `/tmp/sites-livebook.json` positions identical for every tool, 3 cold starts and 5 warm repeats, 900 s cap per tool, process-cold only with caches warm; each cold round is killed before the warm pass and the last cold server becomes the warm server, killed in finally. Load before spawn 2.86 to 4.00. Exact commands and limitations in `scripts/README.md`. | Four-tool benchmark run |
| Broken project | 1,004 of 1,004 files answered after one module was corrupted. First answer 149 ms; warm p95 1.28 to 1.93 ms by feature; edit plus query 3.21 ms. | Copy of the public elixir-ls repository. Load 3.39. Page cache warm. | Broken-project check |
| Protocol robustness | 19 malformed inputs across the CLI and the server. 0 failures. | Synthetic inputs on the release host. Load and cache state not recorded. | Protocol robustness run |
| Parser fuzz | 2,000 runs. 0 crashes. | Committed parser seeds on the release host. Load and cache state not recorded. | Parser fuzz run |
| Fixture differential | 26 of 26 probes agree on the server path. | Committed fixture with a recorded oracle. Load 3.75. Oracle cache present. | Fixture differential run |
| Corpus reference recall | 2,259 of 2,259 expert references found. 100 of 100 probe sets exact. 0 missed, 0 extra. | Public elixir-ls repository, 1,004 files, 100 probes. Load 6.97. Page cache warm. Declaration and typespec hits are excluded because the oracle returns them despite `includeDeclaration: false`. | Corpus differential run |
| Memory | LSP server peak RSS 59.4 MiB after opening 1,004 files. | Public elixir-ls repository. 19 samples every 20 ms. Load not recorded. Page cache warm. | Server RSS sample |
| LSP with dependencies | 1,319 files indexed: 1,004 project files plus source from 16 Mix dependencies. First answer 364 ms; warm p95 references 1.29 ms, definition 1.92 ms, hover 1.98 ms, documentSymbol 1.95 ms; edit plus query 3.90 ms; RSS after the first request 96.5 MiB. | Public elixir-ls clone with its `deps/` tree. Load not recorded. Page cache warm. | Dependency indexing measurement |

The expert comparison uses 97 fair elixir-ls probes and 99 fair livebook probes. p50 is within shared-box noise, so no speedup is claimed; bestowen p95 is lower on both corpora. That p95 ordering is a historical observation from those shared-host runs, not a CI-published win under the rule above.

## Packaging

- `cargo package` builds and verifies a standalone tarball: 24 files, 415.7 KiB (88.8 KiB compressed). Release host. Load and cache state not recorded. Evidence from the package build.

- 

## Scope

- The engine reports syntax and resolution diagnostics. It is not a type checker; Dialyzer or set-theoretic type inference is a separate analyzer.
- Mix dependency source under `deps/` is indexed for navigation. Modules generated only at compile time, or available only as compiled artifacts, remain outside the source model.
- Full macro expansion is a separate analyzer and is not part of this engine; compile-time macro expansion is not performed here.

## Development

```sh
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
scripts/ci.sh
```

`scripts/ci.sh` runs the local gate in the same order as CI. The pre-commit hook runs format and clippy only. Set it once per checkout with `git config core.hooksPath scripts/hooks`.

## Documentation

| Document | Contents | In crate package |
|---|---|---|
| `src/README.md` | Library layers, derived indexes and resolution rules | yes |
| `src/bin/README.md` | The language server and the batch CLI | yes |
| `src/syntax/README.md` | Lexer, parser, losslessness and positions | yes |
| `scripts/README.md` | Verification scripts and their gates | no, repo only |
| `tests/README.md` | Integration tests | no, repo only |
| `tests/differential/README.md` | Recorded fixture oracle and comparison | no, repo only |
| `examples/README.md` | Probe generation for published figures | yes |
| `fuzz/README.md` | Parser fuzz target and corpus | no, repo only |
| `LICENSE` | Apache-2.0 license text | yes |

Design notes, release notes and the evidence set are local only. They are not part of this repository.

## License

Apache-2.0. See [LICENSE](LICENSE).
