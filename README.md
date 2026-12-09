# Bestowen

![License](https://img.shields.io/badge/License-Apache_2.0-blue)
![Rust](https://img.shields.io/badge/Rust-1.98-orange)

Bestowen is a semantic engine for Elixir written in Rust. It answers definitions, references, hover signatures, document symbols, and diagnostics from a project tree over LSP or a batch CLI, and it keeps answering while a file has syntax errors because its parser recovers into a lossless tree instead of discarding the file.

## Features

- LSP 3.17 over stdio, with `definition`, `references`, `hover`, `documentSymbol`, and diagnostics on open, change, and save.
- Batch CLI with `index`, `parse`, `check`, `references`, and `sites`, with JSON, text, and SARIF 2.1.0 output.
- Incremental per-file reparse and a derived workspace view that folds one edit without rebuilding the project.
- Lossless syntax tree with error recovery, so navigation and diagnostics survive broken code.
- Dependency source under `deps` is indexed for navigation, with diagnostics suppressed for dependency paths.

## Prerequisites

- Rust 1.98 with Cargo. The pinned toolchain in `rust-toolchain.toml` selects channel `1.98` with `rustfmt` and `clippy`.
- Optional: Docker, to build the server image from `Dockerfile`.

No Elixir runtime is needed to build or run the server or the CLI.

## Quick start

From the repository root:
```sh
cargo install --path .
bestowen --version
bestowen-cli --version
bestowen-cli index ./tests/differential/fixture --json
bestowen-cli parse tests/differential/fixture/lib/fixture/mathy.ex
bestowen-cli check ./tests/differential/fixture > findings.sarif
bestowen --stdio
```

The server waits for LSP messages on stdin. Any LSP client that launches a stdio server can use it.

With Docker:

```sh
docker build -t bestowen .
docker run --rm -i bestowen
```

Keep stdin open with `-i` for the stdio transport.

## Results

Warm shared-probe medians from the four-tool comparison over the Phoenix, Livebook, Ecto, and Plug corpora (90, 332, 62, and 42 indexed files; 59, 60, 57, and 58 probes; 5 warm repeats). Bestowen answered 1,170 of 1,170 warm probes, with 12 wins, 0 losses, and 0 not-distinguishable comparisons under a paired bootstrap 95% CI and a 0.5 ms minimum effect.

| Corpus | Files | Probes | Warm p50 (95% CI) | Warm p95 | Cold median (range) |
|---|---|---|---|---|---|
| Phoenix | 90 | 59 | **1.36 ms (1.36 to 1.40)** | 8.5 ms | 69 ms (69 to 449) |
| Livebook | 332 | 60 | 1.61 ms (1.59 to 1.69) | **5.1 ms** | 138 ms (137 to 183) |
| Ecto | 62 | 57 | 1.63 ms (1.59 to 1.76) | 5.8 ms | 92 ms (92 to 105) |
| Plug | 42 | 58 | 1.63 ms (1.60 to 1.66) | 8.6 ms | **34 ms (33 to 39)** |

The LSP runs recorded load 4.10 on 8 cores and did not drop the OS page cache. The sweep, protocol, fuzz and fixture runs did not record load or cache state, so no load or cache claim is made for them.

- Parse sweep: 19 public open-source repositories. 4,157 collected files. 4,116 indexed after hidden-directory exclusion. 0 library parse errors. 2 intentionally broken fixtures. 0 lost bytes.
- Call-site inventory: 140,030 bare call sites. 107,372 qualified call sites across the same 4,116 indexed files.
- Fixture differential: 26 of 26 probes agree on the server path.
- Corpus reference recall: 2,259 of 2,259 references found, 100 of 100 probe sets exact, 0 missed and 0 extra.
- Warm expert comparison: Elixir-ls, 97 fair probes: bestowen p50 24.62 ms, p95 29.96 ms; expert p50 24.79 ms, p95 46.04 ms. Livebook, 99 fair probes: bestowen p50 24.19 ms, p95 29.46 ms; expert p50 24.50 ms, p95 44.93 ms. Both tools returned a non-empty list on every probe over 5 repeats per probe, at load 3.78 to 4.75 with page cache not dropped.
- Memory: LSP server peak RSS 59.4 MiB after opening 1,004 files.
- Packaging: 24 files, 459.0 KiB (94.3 KiB compressed).

## Development

```sh
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
scripts/ci.sh
```

Run one integration suite at a time with `cargo test --test cli`, `cargo test --test corpus`, `cargo test --test differential -- --nocapture`, `cargo test --test lsp`, or `cargo test --test sarif`.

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
- CI runs the test suite on Ubuntu and macOS. Windows runs build and package steps in `ci.yml`, plus a stdio LSP check in the `windows-lsp` workflow.
- Editor tests run in CI on Ubuntu and drive VS Code, Neovim, and Emacs Eglot against the server. The server speaks LSP 3.17 over stdio.
- You do not need Elixir or OTP to build or run Bestowen. The supported compiler-oracle pairs are Elixir 1.20 with OTP 28 and Elixir 1.20 with OTP 29. The `oracle` job in `ci.yml` installs each pair, compiles the pinned elixir-ls corpus with it, and runs `compare_compiler` and the injected-error corpus gate against that build. The `semantic` and `semantic-full` jobs install Elixir 1.20 with OTP 29. Other Elixir or OTP versions are not verified by CI and are not claimed.

## Versioning and upgrading

Bestowen follows Semantic Versioning 2.0.0. The public surface is the CLI commands and flags, the LSP methods and response shapes, and the JSON and SARIF output.

While the version is 0.x, a minor release may carry a breaking change to that surface. The release announcement documents the change. A patch release does not break that surface. Version 1.0 freezes that surface under SemVer rules.

Deprecation is announced before removal. The announcement names the replacement.

To upgrade, install over the current binary. Run `cargo install --force --path .` or install a new package tarball. Bestowen keeps no persisted state and no config file to migrate.

## Reporting bugs and privacy

Report bugs in this repository issue tracker. Include the Bestowen version, your OS, and a minimal `.ex` fixture that reproduces the problem.

Bestowen collects no telemetry, no analytics, and no crash reports. It makes no network calls.

## License

Apache-2.0. See [LICENSE](LICENSE).