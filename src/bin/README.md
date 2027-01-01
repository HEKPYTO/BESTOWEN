# `src/bin`

Two binaries, thin over `bestowen::` and `bestowen::features`. Neither is a library dependency.

## The LSP server

`bestowen` speaks LSP 3.17 over stdio. `bestowen --help` and `bestowen -h` print usage and exit 0.

| Method | Answered by |
|---|---|
| `initialize`, `shutdown` | Capability table with `textDocumentSync`, `definitionProvider`, `referencesProvider`, `hoverProvider` and `documentSymbolProvider`; workspace roots from `workspaceFolders`, then `rootUri`, then `rootPath` |
| `initialized` | `client/registerCapability` request for `workspace/didChangeWatchedFiles` when the client advertises dynamic registration |
| `workspace/didChangeWatchedFiles` | `Server` watched-file handling, then `publishDiagnostics` |
| `textDocument/didOpen`, `didChange`, `didSave`, `didClose` | `Server` state, then `publishDiagnostics` |
| `textDocument/references` | `features::references_at`, then the `ReferenceIndex` in the `View` |
| `textDocument/definition` | `features::goto_definition_in` |
| `textDocument/hover` | `features::reference_target`, then the signature and the first line of `@doc` |
| `textDocument/documentSymbol` | `features::document_symbols` |

`references` and `hover` resolve a position through `features::reference_target`. A call site resolves to its target. A definition's own name resolves to that definition. `definition` stays call-site only.

### Malformed requests

A request the server cannot make sense of after the handshake gets JSON-RPC error `-32600`. An unsupported method gets `-32601`. Neither returns a result, and the session continues. A second `initialize` also gets `-32600` and does not end the session.

A broken handshake ends the session. If `initialize` arrives with params that are not an object, including `null`, the server sends JSON-RPC error `-32600`, drains input for up to 100 ms, and exits 1. If the handshake cannot be read or completed, the server prints the error and exits 1.

### The view

A `View` holds the file snapshot, the `Workspace`, the per-file `ModuleIndex` set, the `ReferenceIndex`, and the source paths of direct Mix dependencies. It is built lazily on the first request after the file set changes. Dependency source under `deps/<name>/lib` is loaded for navigation; diagnostics are not published for those paths.

Opening a file changes the file set, so the view is dropped. Editing a file leaves the set alone, so the server folds the edit into the view and publishes diagnostics during notification handling before the next request is read. Diagnostics are rechecked for the edited file alone, guarded by a fingerprint over definitions and modules reached through `use`. If the fingerprint moves, the whole workspace is rechecked.

A bare call resolves through the enclosing module, explicit imports, and `use` bindings. A `use` target is treated as a binding source for source-defined functions and macros; macro expansion is not performed.

A request reads the view and nothing else. Text, line indexes and import graphs come from the view, so an answer does not rebuild them per symbol or per result.

## The batch CLI

| Command | What it does |
|---|---|
| `bestowen-cli parse <file>` | The tree as indented text, or the diagnostics |
| `bestowen-cli index <dir>` | The module table, with `--json` for the machine form |
| `bestowen-cli check <dir>` | Every finding, SARIF by default; `--format` selects sarif, json, or text, and `--fail-on` sets the exit severity |
| `bestowen-cli references <dir> <file>:<line>:<char>` | Every call site of one function, with `--json` for the machine form |
| `bestowen-cli sites <dir>` | Every call site in the tree, one per line |

Positions are 0-based on line and column, and the column counts UTF-16 code units. Both binaries convert that unit to a byte offset once, at the protocol edge.

`references` accepts a call site or a definition name. Both go through `features::reference_target`, so the two binaries cannot disagree about the same file. `sites` is the call-site oracle for checkers. `index --json` is the population oracle, with hidden directories, `deps`, `_build` and `node_modules` excluded.

## The shared walk

Both binaries call `bestowen::collector::collect`. The walk guards the canonical path of every entry. A directory is entered only when its canonical path lies under the root and has not been entered before. A file is read once. Links outside the root are not followed, and refused links are reported with their reasons. Both binaries read collected files through `bestowen::collector::read_capped`, which stops at `MAX_FILE_BYTES`, and `parse` refuses a file over that cap by name instead of reading it.

## What `check` reports

`check` reports semantic findings and parse errors in one list. A file that does not parse becomes a finding at its own line and column, with the parser's message and severity `error`. SARIF carries the rule `parse-error`. The server publishes the same parse errors for a file the editor opens or edits.
