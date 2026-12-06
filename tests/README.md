# tests

Integration tests drive the shipped binaries over real files and protocols.

| File | What it covers |
|---|---|
| `cli.rs` | CLI output surfaces: findings, text and JSON agreement, character columns, parse errors, the file index and `references`. |
| `corpus.rs` | Lossless parsing, error tolerance, cached edits and the parse-failure rate over a corpus. Set `BESTOWEN_CORPUS` to a colon-separated list of roots; the sweep needs a corpus to have a denominator. |
| `differential.rs` | Reference parity against the committed oracle and fixture. `BESTOWEN_DIFF_ROOT`, `BESTOWEN_DIFF_SITES` and `BESTOWEN_DIFF_ORACLE` retarget the same comparison. |
| `lsp.rs` | The LSP surface: the four features, UTF-16 positions, multibyte cursors, references on definition names and malformed requests. |
| `sarif.rs` | The SARIF 2.1.0 log emitted by `check`, finding locations and `--fail-on-error` behavior. |

Run one file at a time:

```sh
cargo test --test cli
cargo test --test corpus
cargo test --test differential -- --nocapture
cargo test --test lsp
cargo test --test sarif
```

Run all integration tests together with `cargo test --tests`, or every target including unit tests, examples and the fuzz-free library with `cargo test --all-targets`.
