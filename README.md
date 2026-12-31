# Bestowen

[![CI](https://img.shields.io/github/actions/workflow/status/HEKPYTO/BESTOWEN/ci.yml?branch=main)](https://github.com/HEKPYTO/BESTOWEN/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/HEKPYTO/BESTOWEN)](https://github.com/HEKPYTO/BESTOWEN/releases/latest)
[![crates.io](https://img.shields.io/crates/v/bestowen)](https://crates.io/crates/bestowen)
[![License](https://img.shields.io/badge/License-Apache_2.0-blue)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.98-orange)](rust-toolchain.toml)

Bestowen is a semantic engine for Elixir written in Rust. It answers definitions, references, hover signatures, document symbols, and diagnostics from a project tree over LSP or a batch CLI, and it keeps answering while a file has syntax errors because its parser recovers into a lossless tree instead of discarding the file.

## Features

- LSP 3.17 over stdio, with `definition`, `references`, `hover`, `documentSymbol`, and diagnostics on open, change, and save.
- Batch CLI with `index`, `parse`, `check`, `references`, and `sites`, with JSON, text, and SARIF 2.1.0 output.
- Incremental per-file reparse and a derived workspace view that folds one edit without rebuilding the project.
- Lossless syntax tree with error recovery, so navigation and diagnostics survive broken code.
- Dependency source under `deps` is indexed for navigation, with diagnostics suppressed for dependency paths.

## Prerequisites

- Rust 1.98 with Cargo. The pinned toolchain in `rust-toolchain.toml` selects channel `1.98` with `rustfmt` and `clippy`.
- Optional: Docker, to run the published image or build the server image from `Dockerfile`.

No Elixir runtime is needed to build or run the server or the CLI.

## Quick start

Install from crates.io:

```sh
cargo install bestowen
```

Or install from a repository checkout:

```sh
cargo install --path .
```

From the repository root:

```sh
bestowen --help
bestowen-cli --help
bestowen --version
bestowen-cli --version
bestowen-cli index ./tests/differential/fixture --json
bestowen-cli parse tests/differential/fixture/lib/fixture/mathy.ex
bestowen-cli check ./tests/differential/fixture > findings.sarif
bestowen --stdio
```

The server waits for LSP messages on stdin. Any LSP client that launches a stdio server can use it.

GitHub release `v0.1.0` includes prebuilt tarballs for Linux x86_64 and macOS arm64, the crate tarball `bestowen-0.1.0.crate`, and `.sha256` checksum files. Extract the platform tarball and put `bestowen` and `bestowen-cli` on `PATH`.

With Docker, run the published image with the project mounted:

```sh
docker run --rm -i -v "$PWD:/work" -w /work ghcr.io/hekpyto/bestowen:0.1.0
```

Keep stdin open with `-i` for the stdio transport. The image entrypoint runs `bestowen --stdio`. The container sees only the mounted directory, so the client must send `rootUri` as `file:///work` or another path inside the mount; a host path outside `/work` is not readable in the container. Run the batch CLI from the same image with `--entrypoint bestowen-cli`:

```sh
docker run --rm -v "$PWD:/work" -w /work --entrypoint bestowen-cli ghcr.io/hekpyto/bestowen:0.1.0 check /work
docker run --rm --entrypoint bestowen-cli ghcr.io/hekpyto/bestowen:0.1.0 --help
```

To build the image from source and run it with the same mount:

```sh
docker build -t bestowen .
docker run --rm -i -v "$PWD:/work" -w /work bestowen
```

## Results

Warm shared-probe medians over five corpora: the four-tool comparison over Phoenix, Livebook, Ecto, and Plug (90, 332, 62, and 42 indexed files; 59, 60, 57, and 58 probes; 5 warm repeats), plus the elixir-ls scale row (872 indexed `.ex` files, 892 opened, 1,004 files collected under the corpus root; 60 probes; 15 warm repeats), which carries the 1000+ file scale claim and was measured against expert alone. Bestowen answered 1,170 of 1,170 warm probes in the four-tool comparison, with 12 wins, 0 losses, and 0 not-distinguishable comparisons under a paired bootstrap 95% CI and a 0.5 ms minimum effect.

| Corpus | Files | Probes | Warm p50 (95% CI) | Warm p95 | Cold median (range) |
|---|---|---|---|---|---|
| Phoenix | 90 | 59 | **1.36 ms (1.36 to 1.40)** | 8.5 ms | 69 ms (69 to 449) |
| Livebook | 332 | 60 | 1.61 ms (1.59 to 1.69) | **5.1 ms** | 138 ms (137 to 183) |
| Ecto | 62 | 57 | 1.63 ms (1.59 to 1.76) | 5.8 ms | 92 ms (92 to 105) |
| Plug | 42 | 58 | 1.63 ms (1.60 to 1.66) | 8.6 ms | **34 ms (33 to 39)** |
| elixir-ls | 872 | 60 | **1.62 ms (1.60 to 1.78)** | **4.5 ms** | **223 ms (222 to 229)** |

The LSP runs recorded load 4.10 on 8 cores and did not drop the OS page cache. The sweep, protocol, fuzz and fixture runs did not record load or cache state, so no load or cache claim is made for them.

A fifth row was measured on 2026-12-09 against expert alone, on the pinned elixir-ls corpus (`c299a430b413fd4d740e6ef1c03db16c8587d3ec`, 872 indexed `.ex` files and 892 opened including probe files; the sites example collected 1,004 files under the corpus root): 60 probes, 15 warm repeats, 3 cold starts, load 5.11 to 6.05 on 8 cores, page cache not dropped. Reproduce with `scripts/benchmark.sh` with `BESTOWEN_PUBLIC_CORPUS` set to the public corpus root; raw JSON lands in the artifacts directory (`lsp.json`). Published corpora run with `--strict-answers`, so empty or null answers also fail the run there; the default fixture run does not set it, and error answers fail either way.

- Parse sweep: 19 public open-source repositories. 4,157 collected files. 4,116 indexed after hidden-directory exclusion. 0 library parse errors. 2 intentionally broken fixtures. 0 lost bytes.
- Call-site inventory: 140,030 bare call sites. 107,372 qualified call sites across the same 4,116 indexed files.
- Fixture differential: 26 of 26 probes agree on the server path.
- Corpus reference recall: 2,259 of 2,259 references found, 100 of 100 probe sets exact, 0 missed and 0 extra.
- Warm expert comparison: Elixir-ls, 97 fair probes: bestowen p50 24.62 ms, p95 29.96 ms; expert p50 24.79 ms, p95 46.04 ms. Livebook, 99 fair probes: bestowen p50 24.19 ms, p95 29.46 ms; expert p50 24.50 ms, p95 44.93 ms. Both tools returned a non-empty list on every probe over 5 repeats per probe, at load 3.78 to 4.75 with page cache not dropped.
- Scale run, elixir-ls vs expert 0.1.11: bestowen cold median 223 ms (222 to 229, n=3), warm p50 1.62 ms, warm p95 4.5 ms, peak RSS 59.3 MiB, CPU time 1.19 s. Expert cold median 6,434 ms (6,111 to 22,053, n=3), warm p50 6.08 ms, warm p95 26.6 ms, peak RSS 252.1 MiB, CPU time 10.3 s. Four concurrent clients issuing identical probes (1,200 asked per tool, 0 errors for either): bestowen aggregate p95 3.4 ms (per-client 3.4 to 3.5 ms), expert aggregate p95 30.4 ms (per-client 29.7 to 32.8 ms). CPU time is the final warmed server process (`ps` time).
- Memory: LSP server peak RSS 59.3 MiB after opening 892 files on the pinned elixir-ls corpus.
- Packaging: 25 files, 477.4 KiB (98.8 KiB compressed).

## Service level objectives

These are targets for Bestowen, not measured claims. The measurements below come from the 2026-12-09 elixir-ls run on 1,004 collected files, with 872 indexed `.ex` files and 892 opened. That run recorded load 5.11 to 6.05 on 8 cores and did not drop the OS page cache.

| Objective | Target | Measured | Evidence |
|---|---|---|---|
| Cold index | <= 2 s | 222.6 ms (222 to 229 ms) | 2026-12-09 elixir-ls run, `lsp.json` |
| Warm p95 | <= 50 ms | 4.5 ms | 2026-12-09 elixir-ls run, `lsp.json` |
| Peak RSS | <= 256 MiB | 59.3 MiB | 2026-12-09 elixir-ls run, `lsp.json` |
| Concurrent requests | 0 errors and p95 <= 50 ms | 4 clients, 1,200 requests, 0 errors, p95 3.4 ms | 2026-12-09 elixir-ls run, `lsp.json` |
| 3-hour, 8-client soak | 0 crashes and p95 <= 50 ms | Not measured locally. The manual soak workflow enforces this target. | `.github/workflows/soak.yml` |

The 3-hour soak is a manual `workflow_dispatch` gate in `.github/workflows/soak.yml`. No local soak run measures that target.

## Development

```sh
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
scripts/ci.sh
```

Run one integration suite at a time with `cargo test --test cli`, `cargo test --test corpus`, `cargo test --test differential -- --nocapture`, `cargo test --test lsp`, or `cargo test --test sarif`.

## Reliability gates

These checks cover the failure modes we treat as release blockers:

- `cargo test` covers a bad initialize, disconnect without shutdown, kill and restart, and the oversized-file cap.
- Parser fuzz runs in `.github/workflows/fuzz.yml` on a nightly schedule and manual `workflow_dispatch`.
- The 3-hour soak is a manual `workflow_dispatch` gate in `.github/workflows/soak.yml`; a short soak and conformance check run in the `soak` job in `.github/workflows/ci.yml`.
- The benchmark is a manual `workflow_dispatch` workflow in `.github/workflows/bench.yml` on a self-hosted `benchmark` runner.
- Editor integration runs as the `editors` job in `.github/workflows/ci.yml`.
- The Windows LSP stdio check runs as a step in the `windows` job in `.github/workflows/ci.yml`.

## Packaging

Version 0.1.0 is released. The crate is published on crates.io as `bestowen`, so `cargo install bestowen` works. GitHub release `v0.1.0` includes Linux x86_64 and macOS arm64 tarballs, the crate tarball `bestowen-0.1.0.crate`, and `.sha256` checksum files. The container image is published at `ghcr.io/hekpyto/bestowen:0.1.0`.

The `.github/workflows/release.yml` workflow runs on release publication, or via `workflow_dispatch` with the `tag` input, and builds and uploads the Linux and macOS tarballs, the crate tarball, and their `.sha256` checksum files to that release, and publishes the container image `ghcr.io/hekpyto/bestowen:<version>`. `cargo package` creates the crate tarball from the tracked files. `scripts/package-release.sh` builds both binaries and stages them with `README.md` and `LICENSE` in a local tarball. `Dockerfile` builds an image that runs the stdio server.

## Documentation

| Document | Contents |
|---|---|
| [`src/README.md`](src/README.md) | Library layers, derived indexes, and resolution rules |
| [`src/bin/README.md`](src/bin/README.md) | The language server and the batch CLI |
| [`src/syntax/README.md`](src/syntax/README.md) | Lexer, parser, losslessness, and positions |
| [`examples/README.md`](examples/README.md) | Probe generation for published figures |
| [`tests/README.md`](tests/README.md) | Integration tests |
| [`tests/differential/README.md`](tests/differential/README.md) | Recorded fixture oracle and comparison |
| [`scripts/README.md`](scripts/README.md) | Verification scripts and their gates |
| [`fuzz/README.md`](fuzz/README.md) | Parser fuzz target and corpus |

## Support and compatibility

- Build requires Rust 1.98. `rust-toolchain.toml` pins channel `1.98`.
- CI runs the test suite on Ubuntu and macOS. In `ci.yml`, the Windows job builds, packages, and runs the stdio LSP check on the built binaries.
- Editor tests run in CI on Ubuntu in the `editors` job of `ci.yml` and drive VS Code, Neovim, and Emacs Eglot against the server. The server speaks LSP 3.17 over stdio.
- You do not need Elixir or OTP to build or run Bestowen. The supported compiler-oracle pairs are Elixir 1.20 with OTP 28 and Elixir 1.20 with OTP 29. The `oracle` job in `ci.yml` installs each pair, compiles the pinned elixir-ls corpus with it, and runs `compare_compiler` and the injected-error corpus gate against that build. The `semantic` and `semantic-full` jobs install Elixir 1.20 with OTP 29. Other Elixir or OTP versions are not verified by CI and are not claimed.

## Versioning and upgrading

Bestowen follows Semantic Versioning 2.0.0. The public surface is the CLI commands and flags, the LSP methods and response shapes, and the JSON and SARIF output.

While the version is 0.x, a minor release may carry a breaking change to that surface. The release announcement documents the change. A patch release does not break that surface. Version 1.0 freezes that surface under SemVer rules.

Deprecation is announced before removal. The announcement names the replacement.

To upgrade, install over the current binary. Run `cargo install --force bestowen`, `cargo install --force --path .`, or install a new package tarball. Bestowen keeps no persisted state and no config file to migrate.

## Reporting bugs and privacy

Report bugs in this repository issue tracker. Include the Bestowen version, your OS, and a minimal `.ex` fixture that reproduces the problem.

### Telemetry

Bestowen collects no telemetry, no analytics, and no crash reports. It makes no network calls.

## License

Apache-2.0. See [LICENSE](LICENSE).