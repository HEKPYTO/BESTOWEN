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

Release candidate. Nothing is tagged, pushed or published. The figures below passed on the release host. Memory is measured for the 1,004-file LSP load. Corpus-scale reference agreement is measured and does not meet the 95% probe-set bar; the per-reference recall is 97.8%.

## Quick start

From a Bestowen checkout:

```sh
cargo build --release
```

Start the server with `./target/release/bestowen --stdio`. It speaks LSP 3.17 over stdio and waits for messages. Put it on the editor PATH and point the editor at it. No extension is needed.

```sh
./target/release/bestowen-cli index ./tests/differential/fixture --json
./target/release/bestowen-cli parse tests/differential/fixture/lib/fixture/mathy.ex
./target/release/bestowen-cli check ./tests/differential/fixture > findings.sarif
```

`check` exits 1 when a finding at or above `--fail-on` appears. The default level is `error`.

## Benchmarks

All figures come from the local release evidence set, which is not part of this repository. The release host has 8 cores, 24 GiB, macOS 27.0.1 and rustc 1.98.1. The LSP runs recorded load 4.10 on 8 cores and did not drop the OS page cache. The sweep, protocol, fuzz and fixture runs did not record load or cache state, so no load or cache claim is made for them.

| Measurement | Result | Corpus and conditions | Evidence |
|---|---|---|---|
| Parse sweep | 19 public open-source repositories. 4,157 collected files. 4,116 indexed after hidden-directory exclusion. 0 library parse errors. 2 intentionally broken fixtures. 0 lost bytes. | Public open-source Elixir repositories. Release host. Load and cache state not recorded. | Public corpus sweep |
| Call-site inventory | 139,118 bare call sites. 106,285 qualified call sites across the same 4,116 indexed files. | Public open-source Elixir repositories. Release host. Load and cache state not recorded. | Public corpus call-site scan |
| LSP scale, elixir-ls | 1,004 files. First answer (references) 151 ms. Warm p95: references 2.30 ms, definition 2.38 ms, hover 2.41 ms, documentSymbol 2.26 ms. Edit plus query 3.10 ms. | Public elixir-ls repository. 8-core release host, load 4.10, OS page cache not dropped. | LSP scale run |
| LSP scale, livebook | 440 files. First answer (references) 123 ms. Warm p95: references 1.55 ms, definition 2.34 ms, hover 2.40 ms, documentSymbol 3.05 ms. Edit plus query 1.63 ms. | Public livebook repository. 8-core release host, load 4.10, OS page cache not dropped. | LSP scale run |
| Broken project | 1,004 of 1,004 files answered after one module was corrupted. | Copy of the public elixir-ls repository. Load 3.94 before the break and 3.70 after. Cache state not recorded. | Broken-project check |
| Protocol robustness | 19 malformed inputs across the CLI and the server. 0 failures. | Synthetic inputs on the release host. Load and cache state not recorded. | Protocol robustness run |
| Parser fuzz | 2,000 runs. 0 crashes. | Committed parser seeds on the release host. Load and cache state not recorded. | Parser fuzz run |
| Fixture differential | 26 of 26 probes agree on the server path. | Committed fixture with a recorded oracle. Load 3.75. Oracle cache present. | Fixture differential run |
| Corpus reference recall | 2,210 of 2,259 expert references found (97.8%). 54 of 100 probe sets exact. 49 missed, 0 extra. | Public elixir-ls repository, 1,004 files, 100 probes. Load 6.97. Page cache warm. | Corpus differential run |
| Memory | LSP server peak RSS 59.4 MiB after opening 1,004 files. | Public elixir-ls repository. 19 samples every 20 ms. Load not recorded. Page cache warm. | Server RSS sample |

## Packaging

- `cargo package` builds and verifies a standalone tarball: 77 files, 1.1 MiB (299.8 KiB compressed). Release host. Load and cache state not recorded. Evidence from the package build.
- `repository` and `homepage` are unset in `Cargo.toml`. The crate name is taken on crates.io. Both need owner inputs.
- No tag, push or publication has happened.

## Limits

- No type checking.
- Unresolved `alias`, `import` and module references are not reported. Dependencies outside the workspace can be macro-generated, so reporting them would produce false positives.
- The 26 of 26 figure uses a committed fixture with a recorded oracle. It is not a corpus-scale comparison.
- Corpus-scale reference recall is 97.8%; 54 of 100 probe sets match exactly. The 95% probe-set bar is not met. The 49 misses are 46 local, 1 cross-module and 2 aliased; none are extra.
- Memory is measured for the LSP server on 1,004 files. No peak figure for a larger workspace is published.
- No valid latency comparison against another language server was completed on a public corpus; the fair subset had 6 probes.

## Documentation

| Document | Contents |
|---|---|
| `src/README.md` | Library layers, derived indexes and resolution rules |
| `src/bin/README.md` | The language server and the batch CLI |
| `src/syntax/README.md` | Lexer, parser, losslessness and positions |
| `scripts/README.md` | Verification scripts and their gates |
| `tests/README.md` | Integration tests |
| `tests/differential/README.md` | Recorded fixture oracle and comparison |
| `examples/README.md` | Probe generation for published figures |
| `fuzz/README.md` | Parser fuzz target and corpus |
| `LICENSE` | Apache-2.0 license text |

Design notes, release notes and the evidence set are local only. They are not part of this repository.

## License

Apache-2.0. See [LICENSE](LICENSE).
