# `tests`

Integration tests drive the shipped binaries over real files and protocols.

| File | What it covers |
|---|---|
| `cli.rs` | CLI output surfaces: help output, findings, text and JSON agreement, character columns, parse errors, the file index and `references`. |
| `corpus.rs` | Lossless parsing, error tolerance, cached edits and the parse-failure rate over a corpus. Set `BESTOWEN_CORPUS` to public roots. The sweep needs a corpus to have a denominator. |
| `differential.rs` | Reference parity against the committed oracle and fixture. Set `BESTOWEN_DIFF_ROOT`, `BESTOWEN_DIFF_SITES`, and `BESTOWEN_DIFF_ORACLE` together to retarget the same comparison; missing overrides or files fail instead of skipping. |
| `lsp.rs` | The LSP surface: the four features, UTF-16 positions, multibyte cursors, references on definition names, dependency source navigation, malformed and out-of-range requests, dynamic watched-file registration, ordered watched changes, open-document protection, and exclusion and dependency watch routing. |
| `sarif.rs` | The SARIF 2.1.0 log emitted by `check`, finding locations and `--fail-on` behavior. |
| `editors/` | Real-editor harnesses for VS Code extension host, Neovim, and Emacs Eglot over the committed two-file fixture. |

Run one file at a time:

```sh
cargo test --test cli
cargo test --test corpus
cargo test --test differential -- --nocapture
cargo test --test lsp
cargo test --test sarif
```

Run all integration tests together with `cargo test --tests`, or every target including unit tests and examples with `cargo test --all-targets`.

## Editor harness

`tests/editors` drives real editors against `target/release/bestowen`. The committed fixture is `tests/editors/fixture` with `lib/caller.ex` and `lib/greeter.ex`. Build the server first:

```sh
cargo build --release --locked
```

Every harness reads `BESTOWEN_SERVER`; set it explicitly to the repository's `target/release/bestowen` as the CI commands below do. Each harness writes the path in `EDITORS_RESULT_JSON`. CI sets `EDITORS_RESULT_JSON` to `tests/editors/neovim-result.json`, `tests/editors/emacs-result.json`, or `tests/editors/vscode-result.json` and uploads `tests/editors/*-result.json` as the `editor-results` artifact. Each run must write `"ok": true`, an empty `problems` list, `documentSymbols` containing `Fixture.Caller`, `welcome`, and `again`, a definition at `greeter.ex` line 6 character 2, references `caller.ex:7:12-17` and `greeter.ex:12:7-12`, and hover text `Fixture.Greeter.greet/1` with its doc string. The call position is `caller.ex` line 7 character 12; positions are 0-based.

### Neovim

Run from the repository root with `nvim` on `PATH`:

```sh
EDITOR_HOME=$(mktemp -d)
HOME=$EDITOR_HOME XDG_CONFIG_HOME=$EDITOR_HOME/.config \
XDG_DATA_HOME=$EDITOR_HOME/.local/share XDG_CACHE_HOME=$EDITOR_HOME/.cache \
BESTOWEN_SERVER=$PWD/target/release/bestowen \
EDITORS_RESULT_JSON=$PWD/tests/editors/neovim-result.json \
nvim --headless -u NONE -l tests/editors/neovim.lua
```

Expected `neovim-result.json` fields: `client` `"neovim"`, `ok` `true`, `problems` `[]`, `call_position` `{"line": 7, "character": 12}`, `definition_position` `{"line": 6, "character": 2}`, `documentSymbols` `["Fixture.Caller", "welcome", "again"]`, `reference_summary` `["caller.ex:7:12-17", "greeter.ex:12:7-12"]`, and `hover` starting with `Fixture.Greeter.greet/1`.

### Emacs

Run from the repository root with Emacs Eglot (`emacs` or `emacs-nox`):

```sh
EDITOR_HOME=$(mktemp -d)
EMACS_BIN=$(command -v emacs || command -v emacs-nox)
HOME=$EDITOR_HOME XDG_CONFIG_HOME=$EDITOR_HOME/.config \
XDG_DATA_HOME=$EDITOR_HOME/.local/share XDG_CACHE_HOME=$EDITOR_HOME/.cache \
BESTOWEN_SERVER=$PWD/target/release/bestowen \
EDITORS_RESULT_JSON=$PWD/tests/editors/emacs-result.json \
"$EMACS_BIN" --batch -Q -l tests/editors/emacs.el
```

Expected `emacs-result.json` fields: `client` `"emacs"`, `ok` `true`, `problems` `[]`, `call-position`, `definition-position`, `documentSymbols`, `definition`, `references`, `hover`, `imenu`, `xref-definition-count`, and `xref-error`, with the same fixture positions, symbol names, references, and hover text. Emacs uses kebab-case keys.

### VS Code

The VS Code harness uses `@vscode/test-electron` in `tests/editors/vscode`; on headless Linux run it under `xvfb-run`. CI pins VS Code 1.146.0 unless `VSCODE_EXECUTABLE_PATH` is set.

```sh
REPO_ROOT="$PWD"
cd tests/editors/vscode
npm ci --ignore-scripts --no-audit --no-fund
EDITOR_HOME=$(mktemp -d)
HOME=$EDITOR_HOME \
BESTOWEN_SERVER="$REPO_ROOT/target/release/bestowen" \
EDITORS_RESULT_JSON="$REPO_ROOT/tests/editors/vscode-result.json" \
timeout 240 xvfb-run -a node run-tests.js
```

Expected `vscode-result.json` fields: `client` `"vscode"`, `ok` `true`, `problems` `[]`, `callPosition`, `definitionPosition`, `documentSymbols`, `definition`, `references`, `referenceSummary`, and `hover`, with the same fixture positions, symbol names, references, and hover text. VS Code uses camelCase keys. The CI `editors` job runs all three clients on Ubuntu; local runs skip VS Code when `npm ci` or `xvfb-run` is unavailable.
