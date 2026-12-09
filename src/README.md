# `src`

The library is split by concern. Each layer has one job.

| File | What it holds |
|---|---|
| `lib.rs` | Crate root and re-exports |
| `collector.rs` | The walk both binaries share, the direct Mix dependency sources it selects, and the links it refuses |
| `db.rs` | The salsa database and the tracked input `SourceFile::text` |
| `semantics.rs` | `ModuleIndex`, `StructIndex`, `AliasTable`, `ImportGraph` and `Workspace` |
| `features.rs` | The consumer API: `references_at`, `reference_target`, `hover`, `document_symbols`, `goto_definition_in` and `diagnostics` |
| `syntax/` | Lexer, parser, syntax kinds and `LineIndex` |

## The layering rule

`syntax` knows nothing about meaning. `semantics` builds indexes from trees and never reparses. `features` answers questions from indexes built by the caller.

The server holds one `View` in `bin/bestowen.rs`. It owns the file snapshot, the workspace, the per-file indexes and the reference index. An edit is folded into that view instead of rebuilding the project. Opening a file drops the view, because the file set changed.

`FileIndexes` builds three facts once per file: the module index, the import graph and the line index. A request reads them. `references_at` places a hit when the index is built, so an answer is a lookup rather than a scan.

## The walk

`collector::collect` is the only tree walk. Both binaries call it. A directory is entered only when its canonical path lies under the root and has not been entered before. A file is read once. Links outside the root are not followed. Both binaries report the links they refuse. A `.ex` or `.exs` file larger than `collector::MAX_FILE_BYTES` (4 MiB) is refused by name and skipped, and the walk stops with one `collector::MAX_COLLECTED_FILES` (10,000) refusal record when the collected file count reaches that cap. The dependency walk applies the same caps. Both binaries read collected files through `collector::read_capped`, which stops at the same byte cap instead of reading a file that grew after the walk.

## Resolution

`features::reference_target` is the answer to what sits at a position. A call site resolves to its target. A definition's own name resolves to that definition. `goto_definition_in` stays call-site only. `LineIndex` converts between protocol characters and byte offsets at one boundary.

A module entry is the union of every file that declares that module. Replacing a file withdraws its old declarations and adds its new ones, so the other declaring files keep theirs.

`call_sites` answers navigation. `all_call_sites` answers diagnostics. Both use the same rule for attributes, so a qualified call inside an attribute is treated the same by both.

A bare call resolves through the enclosing module, explicit imports, and `use` bindings. A `use` target is treated as a binding source for source-defined functions and macros; it is not macro-expanded. Macro-generated functions, and source available only as compiled artifacts, remain outside the source model.

## Dependencies

`collector::collect_dependencies` reads direct `deps/<name>/lib/**/*.ex{,s}` source with the same hidden-directory, `_build`, `node_modules`, nested-`deps`, symlink-cycle, and outside-root rules as the project walk. The server loads those files for navigation and suppresses diagnostics for dependency paths. Dependency files outside `deps/<name>/lib`, and dependencies generated only during compilation, are not collected.

## Tests

| Claim | Test |
|---|---|
| A restricted diagnostics pass equals the whole workspace | `a_restricted_pass_agrees_with_the_whole_workspace` |
| The comparison and the server agree at every fixture position | `the_harness_and_the_server_answer_the_same_at_every_position` |
| No caller remains for the removed free scan | `the_free_scan_has_no_caller_left` |
| The edit fast path cannot go stale | `the_fingerprint_moves_only_when_the_workspace_moves`, `a_renamed_definition_reaches_the_caller_that_uses_it` |
| The import graph is built once per file | `the_import_graph_is_built_once_per_file` |
| Two requests over one file read one snapshot | `two_requests_on_the_same_file_reuse_one_snapshot` |
