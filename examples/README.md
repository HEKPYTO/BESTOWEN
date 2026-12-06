# `examples`

Run with `cargo run --release --example <name>`. Each example exists to make a published figure reproducible.

## `sites`

Pick `references` probe positions out of a corpus.

```sh
cargo run --release --example sites -- <root> --probes 20 --out sites.json
cargo run --release --example sites -- <root> --probes 20 --unresolved 5
```

The list is generated, not hand-picked. The example walks the trees Bestowen builds, takes call sites that resolve to a definition inside the corpus, sorts them by file, line and column, and samples at a fixed step. The same corpus and probe count give the same list.

Calls that resolve outside the corpus are counted and printed. They are not silently treated as misses.

### Filters

| Filter | What it removes | Why |
|---|---|---|
| No parenthesis | Calls without a parenthesis after the name | The recorded oracle accepts only a call whose parenthesis follows the name |
| Macro targets | Calls to `defmacro` or `defguard` | A macro call site has no runtime reference |
| Shared `name/arity` | Probes whose target is defined in more than one module | Name and arity alone cannot identify the target |

Each filter prints what it dropped. The filters run before any answer is seen.

### Output

```json
{ "corpus": "...", "probes": [ { "id": "probe/0", "file": "...", "line": 6,
                                 "char": 12, "target": "Mod.fun/2" } ],
  "macro_sites": [ { "file": "...", "line": 3, "char": 20 } ] }
```

Positions are 0-based. `macro_sites` keeps macro-generated hits out of the comparison.

## Consumers

| Consumer | Uses |
|---|---|
| `tests/differential.rs` | The committed `sites.json` or a captured corpus list |
| `tests/differential/capture.py` | Drives the release server over those positions |
| `scripts/measure_lsp.py` | `--sites` for warm-query latency |
