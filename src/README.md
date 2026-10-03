# `src`

The library. Four files, and the order they depend on:

| File | Lines | What it holds |
|---|---:|---|
| `lib.rs` | small | Crate root and re-exports. Nothing else belongs here |
| `db.rs` | small | The salsa database and the one tracked input, `SourceFile::text` |
| `syntax/` | 4,858 | Lexer, parser, syntax kinds. See `syntax/README.md` |
| `semantics.rs` | 1,765 | `ModuleIndex`, `StructIndex`, `AliasTable`, `ImportGraph`, `Workspace` |
| `features.rs` | 2,278 | What a consumer asks for: `references`, `definition_target`, `hover`, `document_symbols`, `diagnostics` |

## The one rule the layering exists to enforce

`syntax` knows nothing about meaning. `semantics` builds indexes from trees and
never reparses. `features` answers questions and never builds an index of its
own that is not already cached by the caller.

That last clause is not a style preference. It was violated repeatedly and each
time it cost a factor of ten or more on a real project:

- `references()` walked every file and every token per query — 98-185 ms, against
  a 50 ms bar. It is now `ReferenceIndex`, built once per edit.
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

## What is asserted, and where

Every performance claim in the README has a test beside it, not a comment:

| Claim | Test |
|---|---|
| A restricted diagnostics pass equals the whole workspace | `a_restricted_pass_agrees_with_the_whole_workspace` |
| The reference index answers what the scan answers | `the_index_agrees_with_the_scan_on_every_definition` |
| The edit fast path cannot go stale | `the_fingerprint_moves_only_when_the_workspace_moves`, `a_renamed_definition_reaches_the_caller_that_uses_it` |