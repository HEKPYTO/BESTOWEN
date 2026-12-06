# `examples`

Run with `cargo run --release --example <name>`. Each one exists because a
number this project publishes depends on it.

## `sites`

Pick `references` probe positions out of a corpus, reproducibly.

```sh
cargo run --release --example sites -- <root> --probes 20 --out sites.json
cargo run --release --example sites -- <root> --probes 20 --unresolved 5
```

The list is not hand-picked, because a hand-picked list measures the picker. It
walks the trees Bestowen already builds, takes every call site that resolves to
a definition inside the corpus, sorts by `(file, line, column)`, and samples
every `step`-th one where `step = ceil(candidates / requested)`. Same corpus,
same list, every run on every machine.

Calls that resolve to nothing in the corpus — `Enum.map`, `Logger.info`,
anything from a dependency — are counted and printed, not silently dropped, so
the number says how much of the corpus the probe set actually covers.

### Three filters, and why each exists

| Filter | What it removes | Why |
|---|---|---|
| no parenthesis | calls written without one after the name | `capture.py`'s `check_position` accepts only a call whose parenthesis follows the name, and a call it rejects aborts the whole capture |
| macro targets | calls to a `defmacro` / `defguard` | A macro call site yields no runtime reference. Probing one measures expansion |
| shared `name/arity` | any probe whose target is defined in more than one module | `expert` attributes a reference by name and arity across *every* module. Probed on `Credo.Code.Module.aliases/1` it returned all 320 `aliases(` calls in the codebase — 307 of them unrelated functions |

The last two are a property of the corpus, decided before any answer is seen,
and both print what they dropped:

```
private-workspace: candidates: 30 call site(s), 0 excluded as macros,
          5 excluded as name/arity shared across modules
example:   candidates: 17 call site(s), 0 excluded as macros,
          0 excluded as name/arity shared across modules
```

On the Elixir standard library and Credo, measured before temporary files were
cleared, the same filters left 3 probes from 34 candidates and 17 from 60. Those
two are recorded in `docs/spec/testing.md` and cannot be re-run here.

### Output

```json
{ "corpus": "...", "probes": [ { "id": "probe/0", "file": "...", "line": 6,
                                 "char": 12, "target": "Mod.fun/2" } ],
  "macro_sites": [ { "file": "...", "line": 3, "char": 20 } ] }
```

Lines and columns are 0-based. `macro_sites` is not decoration: the differential
reads it to keep macro-generated hits out of the parity figure, and a corpus run
that omitted it scored every one of them as a miss.

## What consumes the output

| Consumer | Uses |
|---|---|
| `tests/differential.rs` | The fixture's committed `sites.json`, and any corpus captured against one |
| `tests/differential/capture.py` | Drives the release server over these positions |
| `scripts/measure_lsp.py` | `--sites` for the warm-query latency figure |

## A trap in the position convention

Positions in `sites.json` are 0-based, and so are the ones `expert` returns, so
a direct comparison is valid. Positions *printed* by the tools are 1-based. A
confusion of the two cost an afternoon once, when a lookup landed on a blank
line and looked like a resolution bug that was not there.