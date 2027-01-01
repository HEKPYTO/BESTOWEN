# Bestowen

[![CI](https://img.shields.io/github/actions/workflow/status/HEKPYTO/BESTOWEN/ci.yml?branch=main)](https://github.com/HEKPYTO/BESTOWEN/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/bestowen)](https://crates.io/crates/bestowen)
[![License](https://img.shields.io/badge/License-Apache_2.0-blue)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.98-orange)](rust-toolchain.toml)

Bestowen is a semantic engine for Elixir written in Rust. It answers definitions, references, hover signatures, document symbols, and diagnostics from a project tree over LSP or a batch CLI, and it keeps answering while a file has syntax errors because its parser recovers into a lossless tree instead of discarding the file.

## Features

- LSP 3.17 over stdio, with `definition`, `references`, `hover`, `documentSymbol`, and diagnostics on open, change, and save. Workspace folders, `rootPath`, and dynamic `workspace/didChangeWatchedFiles` registration are supported.
- Watched-file handling: when the client advertises `workspace.didChangeWatchedFiles.dynamicRegistration`, the server sends `client/registerCapability` for `**/*.ex` and `**/*.exs` watchers on the `initialized` notification, applies watched changes in order with the last event winning, protects open buffers, ignores excluded and outside paths, and indexes `deps` source without publishing its diagnostics.
- Malformed, missing-URI, or out-of-range position requests return JSON-RPC `-32600` invalid request instead of a null answer, and the server keeps serving.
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

A published GitHub release includes prebuilt tarballs for Linux x86_64 and macOS arm64, the crate tarball `bestowen-<version>.crate`, and `.sha256` checksum files. Extract the platform tarball and put `bestowen` and `bestowen-cli` on `PATH`. Published images use `ghcr.io/hekpyto/bestowen:<version>`. The current GitHub release is `v0.2.0`. The current crates.io release is `v0.1.0`.

With Docker, build and run from this checkout with the project mounted:

```sh
docker build -t bestowen .
docker run --rm -i -v "$PWD:/work" -w /work bestowen
```

Keep stdin open with `-i` for the stdio transport. The image entrypoint runs `bestowen --stdio`. The container sees only the mounted directory, so the client must send `rootUri` as `file:///work` or another path inside the mount; a host path outside `/work` is not readable in the container. Run the batch CLI from the same image with `--entrypoint bestowen-cli`:

```sh
docker run --rm -v "$PWD:/work" -w /work --entrypoint bestowen-cli bestowen check /work
docker run --rm --entrypoint bestowen-cli bestowen --help
```

## Results

Only reproducible figures are published here. The parse sweep and call-site counts are rebuilt by `check_readme_claims` from the public corpus in `scripts/ci.sh` and the `semantic` and `semantic-full` CI jobs.

- Parse sweep: 19 public open-source repositories. 4,157 collected files. 4,116 indexed after hidden-directory exclusion. 0 library parse errors. 2 intentionally broken fixtures. 0 lost bytes.
- Call-site inventory: 140,030 bare call sites. 107,372 qualified call sites across the same 4,116 indexed files.
- Fixture differential: 26 of 26 probes agree on the server path.
- Packaging: 42 files.

Timing, memory, concurrency, and expert-comparison measurements are not published here. The benchmark and soak workflows run the measurement harnesses and upload raw JSON and logs as workflow artifacts; those raw outputs are not committed, so no such figure is independently reproducible from this repository.

## Service level objectives

The verification plan carries normative targets for cold index, warm response, server memory, concurrency and 3-hour soak, and parser fuzz duration. CI enforces the bounded fixture soak and conformance bounds, while the manual benchmark and soak workflows enforce the full measurement gates. This README publishes no numeric performance measurements because the raw benchmark outputs are not committed.

## Development

```sh
cargo test --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
scripts/package-smoke.sh
scripts/ci.sh
```

Run one integration suite at a time with `cargo test --test cli`, `cargo test --test corpus`, `cargo test --test differential -- --nocapture`, `cargo test --test lsp`, or `cargo test --test sarif`.

## Pre-commit

The local hooks run `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings`. Tests are not part of pre-commit; run `scripts/ci.sh` for tests and corpus gates. Install the hooks once per checkout:

```sh
pre-commit install
```

## Reliability gates

These checks cover the failure modes we treat as release blockers:

- `cargo test` covers a bad initialize, disconnect without shutdown, kill and restart, and the oversized-file cap.
- `cargo audit` runs against the root and fuzz lockfiles in the `audit` job of `.github/workflows/ci.yml`, and the fuzz audit step fails if `fuzz/Cargo.lock` is missing.
- Parser fuzz runs two 600-second legs in `.github/workflows/fuzz.yml` on a nightly schedule and manual `workflow_dispatch`.
- The 3-hour soak is a manual `workflow_dispatch` gate in `.github/workflows/soak.yml`; a short soak and conformance check run in the `soak` job in `.github/workflows/ci.yml`.
- The benchmark is a manual `workflow_dispatch` workflow in `.github/workflows/bench.yml` on a self-hosted `benchmark` runner.
- Editor integration runs as the `editors` job in `.github/workflows/ci.yml`.
- The Windows LSP stdio check runs as a step in the `windows` job in `.github/workflows/ci.yml`.

## Packaging

Version 0.2.0 is published in the GitHub release `v0.2.0` at commit `09c3a75`. The release includes Linux x86_64 and macOS arm64 tarballs, the crate tarball `bestowen-0.2.0.crate`, `.sha256` checksum files, and the container image `ghcr.io/hekpyto/bestowen:0.2.0`. The current crates.io release remains `v0.1.0`; publishing `v0.2.0` to crates.io is a separate manual step.

The `.github/workflows/release.yml` workflow runs on release publication, or via `workflow_dispatch` with the `tag` input. Its validation job audits the root and fuzz lockfiles (failing if `fuzz/Cargo.lock` is missing), runs formatting, workspace clippy, workspace tests, attribution verification, and the package smoke check, verifies that the tag matches `Cargo.toml`, and builds and smoke-checks the container image without pushing it, labeled `org.opencontainers.image.revision` with the tag commit. The build jobs produce the Linux and macOS tarballs, the crate tarball, and their `.sha256` checksum files. The publish job resumes safely: it compares SHA-256 digests for already published assets, skips matches, refuses digest mismatches and unexpected assets, and uploads missing assets. The container job runs after publish, fails closed when the existing image manifest cannot be inspected, and is resumable only when an existing image tag has the matching tag-commit revision label; a different revision is refused. `cargo package` creates the crate tarball from the tracked files. `scripts/package-release.sh` builds both binaries and stages them with `README.md`, `LICENSE`, and `NOTICE` in a local tarball. `Dockerfile` builds an image that runs the stdio server and ships `LICENSE` and `NOTICE`.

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