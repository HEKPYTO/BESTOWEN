# `src/bin`

The two binaries. Neither is a project dependency and neither is in the crate's
public API; both are thin over `bestowen::` and `bestowen::features`.

## `bestowen` — the LSP server

`bestowen --stdio`, speaking LSP 3.17 over stdin and stdout.

| Method | Answered by |
|---|---|
| `initialize`, `shutdown` | capability table; `referencesProvider`, `hoverProvider`, `documentSymbolProvider` |
| `textDocument/didOpen`, `didChange`, `didSave`, `didClose` | `Server` state, then `publishDiagnostics` |
| `textDocument/references` | `features::references_at`: `features::reference_target`, then the `ReferenceIndex` the `View` holds, not a scan |
| `textDocument/definition` | `features::goto_definition_in` |
| `textDocument/hover` | `features::reference_target`, then the signature plus the first line of `@doc` |
| `textDocument/documentSymbol` | `features::document_symbols` |

`references` and `hover` resolve a position through
`features::reference_target`: a call site when the cursor is on one, a
definition's own name otherwise. `textDocument/definition` stays call-site
only and answers nothing on a definition's own name -- a goto asks where a
call is defined, and a definition's name is not a call. That boundary is
deliberate.

The server answers `references` through `features::references_at`, the whole
chain from a position to a result set. The differential harness answers
through the same function, so the parity figure it prints is measured on the
path a client runs.

### A malformed request gets the protocol's error

A request the server cannot make sense of -- no `textDocument.uri`, a uri
that is not a `file://` one, a `position.character` that is a string, a line
past the end of the file, `params` that is null -- is answered with
JSON-RPC's invalid request error, `-32600`, and carries no result at all.

It used to be answered with `null`. A null result is a *valid* answer, so a
client that sent something broken read "there is nothing there": a wrong
answer, with no error in it. A method the server does not implement keeps
its own error, `-32601`.

The handshake is refused the same way, and the server keeps serving: a broken
client must not take the session down with it.

### The cache, and when it is dropped

A `View` holds the file snapshot, the `Workspace`, the per-file `ModuleIndex`
set and the `ReferenceIndex`. It is built once, lazily, on the first request
after the file set changes, and folded rather than rebuilt on an edit.

Everything derived from it expires together, because the one way to be wrong
here is to keep part of it:

- **Opening a file** adds to the file set, so the view is dropped.
- **Editing a file** leaves the set alone. The edit is recorded and folded in by
  `fold_edit` on the next request.
- **Diagnostics** are revalidated for the edited file alone, guarded by a
  fingerprint over the workspace's definitions and `use`-derived modules. If that
  moved, the whole workspace is re-checked, because then it genuinely might
  have.

Dropping the view on an edit was a 246 ms cost per keystroke. Not dropping it on
an open left the index built from the first file to open for the rest of the
session — a wrong answer delivered faster, which is worse.

### What a request reads

A request reads the view and nothing else. It used to read the database again:
the file's text was copied out to answer a question that did not need it, the
line index was built again for the file, and again for every symbol in the
outline, and again for every location in the answer.

The view holds the file's text, its line index and its import graph, and the
request path reads them. The line index of a file is built once, with the
file, and a reference hit is placed when the index is built rather than when
it is asked for, so the cost of an answer no longer grows with the number of
hits in it.

### One bug worth remembering

`didOpen` once called `view()` and discarded the result. One call per opened
file is quadratic, and a project of 2,680 files did not answer within five
minutes. The dead call is the kind a reader skips past.

## `bestowen-cli` — one-shot commands

| Command | What it does |
|---|---|
| `bestowen-cli parse <file>` | The tree, as indented text, or the diagnostics |
| `bestowen-cli index <dir>` | The module table; `--json` for the machine form |
| `bestowen-cli check <dir>` | Every finding as SARIF 2.1.0, `--fail-on error` for CI |
| `bestowen-cli references <dir> <file>:<line>:<char>` | Every call site of one function; `--json` for the machine form |
| `bestowen-cli sites <dir>` | Every call site in the tree, one per line |

Positions in both are **0-based** on line and column, and the column counts
characters (UTF-16 code units), the unit the protocol speaks. `references` adds
one before calling `LineIndex::offset_of`, so `<line>:<char>` is what `sites`
prints and what either command accepts back.

The server speaks the same unit. A request's `character` arrives as a
character count and is converted to the byte offset the engine works in at one
place, `file_at`; every engine function takes a byte offset. The reply side
counts the same way, so a multi-byte character before a position is counted
once rather than twice.

`references` takes a position, and the position may name a call or a
definition's own name. Both resolve to the function they name, through
`features::reference_target` -- the same answer the server gives, so the two
binaries cannot disagree about the same file.

`sites` is the call-site oracle, the way `index` is the file-count oracle. It
runs the same `features::call_sites` the features run, so a checker that wants
to know what the engine considers a call should ask here rather than scan the
text: `attr :name, :boolean` is not a call, `Mod.name(` is qualified, and a
cons cell is not a pipe. One process covers a whole tree, where spawning
`references` per candidate re-walked the corpus each time -- 91s against 8s over
`<example_project>`'s engine.

`index` is also the project's population oracle: `bestowen-cli index --json
<root> | jq .files` reports how many files its own collector walked, with the
exclusions (`.git`, `deps`, `_build`, `node_modules`, `.elixir_ls`, `.muse`,
`worktrees`) applied. Any latency figure should be checked against it. A
hand-written walk that skipped only `_build` and `deps` counted 2,680 files for
a project whose source is 120, because `.muse` holds agent worktrees with
byte-identical copies.

The files that did not parse are named in the same output, under
`parse_errors`, with the fields `check` publishes: the file, the line and
column, the severity and the parser's message. A file that does not parse
contributes no modules to the table the same command prints, so the count
alone did not say the table was short. `index` used to count those files and
throw the count away, and `check` reported the same defect, so the two
answered different questions about the same file.

## The walk both binaries share

Both binaries walk the same tree, so the walk is one function:
`bestowen::collector::collect`. It used to be a copy in each binary, and each
copy followed symbolic links with no memory of where it had been. A corpus
holding a link back to its own parent was therefore walked over and over, and
the walk only stopped when the path grew past the operating system's own
limit.

The rule now is one guard over the canonical path of every entry. A
directory is entered only when its canonical path lies under the canonical
root and has not been entered before. A file is read only when its canonical
path has not been read before. So a link back to a parent ends the walk
instead of the process, a link outside the root is not followed, and a link to
a file is followed once, because a shared file linked into a project is
ordinary.

The links the walk refused are named. `bestowen-cli index --json` carries
them under `refused`, each with the link and the reason, and both binaries
print them on stderr.

## What `check` reports

`check` reports two kinds of finding in one list, in the same shape to a
consumer: what the semantic layer found, and the **parse errors** it found. A
file that does not parse is a finding for that file, with the parser's own
message, the line and column it was found at, and the severity `error`. In
SARIF it carries the rule `parse-error`; the JSON and text forms carry the same
fields as every other finding.

It used to count the parse errors and throw the count away. The log then
carried nothing for the broken file, and only the exit code said that
something was wrong, so a file that does not parse looked exactly like a file
with nothing wrong in it.

The server reports the same parse errors, in its own shape: a
`textDocument/publishDiagnostics` for the file that was opened or edited. The
two are different instruments over different populations -- the CLI sweeps a
whole tree once, the server publishes per file as the editor touches it -- so
their counts are not compared with each other.
