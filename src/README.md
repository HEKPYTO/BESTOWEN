# `src`

The library. Five files, and the order they depend on:

| File | Lines | What it holds |
|---|---:|---|
| `lib.rs` | small | Crate root and re-exports. Nothing else belongs here |
| `collector.rs` | 371 | The walk both binaries share: `.ex` and `.exs` under a root, and the links it refused |
| `db.rs` | small | The salsa database and the one tracked input, `SourceFile::text` |
| `syntax/` | 5,371 | Lexer, parser, syntax kinds. See `syntax/README.md` |
| `semantics.rs` | 2,020 | `ModuleIndex`, `StructIndex`, `AliasTable`, `ImportGraph`, `Workspace` |
| `features.rs` | 3,796 | What a consumer asks for: `references_at`, `reference_target`, `hover`, `document_symbols`, `diagnostics` |

## The one rule the layering exists to enforce

`syntax` knows nothing about meaning. `semantics` builds indexes from trees and
never reparses. `features` answers questions and never builds an index of its
own that is not already cached by the caller.

That last clause is not a style preference. It was violated repeatedly and each
time it cost a factor of ten or more on a real project:

- The free scan walked every file and every token per query — 98-185 ms, against
  a 50 ms bar. It is now `ReferenceIndex`, built once per edit, and the scan
  itself is gone: nothing calls it any more.
- `semantic_diagnostics()` rebuilt every file's `ModuleIndex` for every call site
  to answer "does M define name/arity" — one pass over `ecto` took 78 s. Now
  0.39 s.
- The server rebuilt `snapshot()` and `Workspace::from_files` on every request,
  which is why a 0.2 ms library call took 51 ms through the protocol.

## Where the caches live

A `View` in `bin/bestowen.rs` holds the snapshot, the workspace, the per-file
indexes and the reference index. It is built once and dropped when a file opens
or its text changes. `FileIndexes::replace` folds one edited file back in
without re-deriving the project.

## What is derived once per file

Three things are properties of a file, and `FileIndexes` holds one of each per
file: the **module index**, the **import graph** and the **line index**.

They used to be built where they were used, and every one of those places
scaled with the wrong thing:

- The import graph was rebuilt for every call site that had to search it, so
  the cost of resolving a file grew with the number of call sites in it.
- The line index was built for every reference hit and for every location
  reported, so the cost of an answer grew with the size of the answer, which
  is the set of hits.
- The module index was computed twice per file, once for the facts and once
  for the indexes. The two are the same value, and `FileIndexes::from_facts`
  takes the one the facts already hold.

A request now reads them. `references_at` places a hit when the index is built
rather than when it is asked for, so the answer is a lookup and a copy.

`features.rs` counts both builds in a test, and the counts are what hold the
rule: `the_import_graph_is_built_once_per_file` and
`two_requests_on_the_same_file_reuse_one_snapshot`.

## The walk, and the links it refuses

`collector::collect` is the one walk. The server and the CLI both call it,
because two copies of a walk is how the two binaries came to disagree about
which files a project holds.

Its rule is one guard over the canonical path of every entry. A directory is
entered only when its canonical path lies under the canonical root and has not
been entered before. A file is read only when its canonical path has not been
read before. A link back to a parent therefore ends the walk instead of the
process, a link outside the root is not followed, and a link to a file is
followed, once, because a shared file linked into a project is ordinary.

A file reached through a link is reported under its own path and not under the
link's. The editor sends the real file, and a file indexed under the name of a
link is a file the editor never asked about: it has no symbols and no
diagnostics, and nothing says so.

Every link the walk refused is named, with the reason. The CLI carries them
under `refused` in `index --json` and prints them on stderr; the server prints
them on stderr.

## A module's entry is the union of every file that declares it

A module's entry in the index is the union of what **every file that declares
it** defines, and two files can declare the same module. The entry holds the
**files** that declare a definition and not a count, so a file leaving it is
exact: one file's withdrawal does not take another file's with it.

So a replace withdraws the edited file's old definitions from the entries they
are in and declares its new ones, rather than rebuilding the entry from the
edited file alone. Rebuilding from that file alone dropped the other file's
definitions, and a bare call to one of them stopped resolving after an edit to
an unrelated file.

The whole-workspace build declares every file's definitions through the same
two primitives, so the two cannot drift apart.

The entry also answers "which file declares this". A goto used to scan every
file's index in turn, once per candidate module, so its cost grew with the
size of the project; it now names the file from the entry.

## One filter for the two call site scans

`features::call_sites` answers for navigation and `features::all_call_sites`
answers for diagnostics. They are two scans on purpose: one reaches every call,
the other only qualified ones. But they share the rule that decides what sits
inside an attribute, so the same attribute is a call site for neither or for
both. They did not agree before: the navigation scan read every attribute as
not a call, and the diagnostics scan read only the typespecs that way, so a
qualified call inside any other attribute was a call for one and not for the
other.

## What a position resolves to

`features::reference_target` is the one answer to "what is at this position",
and the LSP server for `references` and for `hover`, `bestowen-cli references`
and the differential harness all go through it. They cannot disagree about the
same file.

`references` goes one step further: `features::references_at` is the whole
chain — position to call site, call site to target, target to result set — and
the server and the differential harness both answer through it. The parity
figure the harness prints is therefore measured on the path a client runs, and
not on a scan the product does not ship.

A position reaches that answer as a **byte offset**. The protocol counts a
position in characters, and the CLI counts one the same way, so the conversion
happens once, in `syntax::LineIndex`, and no engine function takes a protocol
position. The two units differ wherever a multi-byte character sits before the
position, which is why the conversion is not optional.

A call site under the cursor is the call site, as it always was. A
**definition's own name** is the fallback: "where is this used" starts by
clicking the function, not a call to it, and that request used to answer
nothing. The name is the identifier written right after a definition keyword,
and the arity is the one **as written** -- a `\\` default makes the function
exist at every arity from the required count up, and the written one is the
largest. A `defdelegate` answers with the delegating module's own function,
which is how the index records it; the delegate target is a different function
in a different module.

Goto-definition is the one path that stays on the call site: a goto asks
where a call is defined, so `features::goto_definition_in` answers nothing on
a definition's own name. That boundary is deliberate.

`src/features.rs` tests pin each resolution rule:
`a_definition_name_resolves_to_its_own_definition`,
`a_call_resolves_to_the_called_function`, `a_second_clause_resolves_to_its_own_arity`,
`a_default_argument_resolves_to_the_arity_as_written`,
`a_delegate_resolves_to_the_delegating_module`,
`an_ordinary_identifier_resolves_to_nothing` and
`a_position_on_whitespace_resolves_to_nothing`. `tests/lsp.rs` and
`tests/cli.rs` pin that the server and the CLI give the same answer.

## What is asserted, and where

Every performance claim in the README has a test beside it, not a comment:

| Claim | Test |
|---|---|
| A restricted diagnostics pass equals the whole workspace | `a_restricted_pass_agrees_with_the_whole_workspace` |
| The harness and the server answer the same at every fixture position | `the_harness_and_the_server_answer_the_same_at_every_position` |
| The free scan is gone and no caller is left | `the_free_scan_has_no_caller_left` |
| The edit fast path cannot go stale | `the_fingerprint_moves_only_when_the_workspace_moves`, `a_renamed_definition_reaches_the_caller_that_uses_it` |
| The import graph is built once per file, not once per call site | `the_import_graph_is_built_once_per_file` |
| Two requests over the same file read one snapshot | `two_requests_on_the_same_file_reuse_one_snapshot` |