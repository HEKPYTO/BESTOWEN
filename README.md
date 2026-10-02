# Bestowen

An IDE-grade semantic engine for Elixir, written from ground up in Rust. It answers *what is under here* in under 50ms, on code that does not compile.

## What it does

| Feature | Meaning |
|---|---|
| `goto_definition` | Local and cross-file, following the import graph |
| `references` | Every call site, matched on name and arity |
| `hover` | Signature plus the first line of `@doc` |
| `documentSymbol` | Module to definition nesting |
| `diagnostics` | Unresolved alias, import, module. Unknown function. Duplicate definition. |

Two properties define it. It keeps working while the file has syntax errors. And it is incremental, so a one-character edit re-parses one file instead of the project.

## Why it exists

Two languages were screened for a tsgo-style project. Both were killed by an existing funder.

- **JVM.** CodeQL's query engine is already Rust and already does whole-program analysis over Java and Kotlin.
- **The BEAM.** WhatsApp's `erlang-language-platform` describes itself as *"the Rust Analyzer for the Erlang compiler."*

Neither supports Elixir. ELP's own FAQ documents the gap and invites a pull request. The gap has sat open since 2023-01-24.

Type checking is deliberately out of scope. Two attempts at a Rust Dialyzer exist; one died at 3 percent of OTP's core, and the other abandoned the approach in writing. See `docs/README.md`.

## Status

**In progress.** The front end, the query layer, the semantic layer and the
language server are built and measured against 357 files of real,
third-party Elixir, and the server is exercised end to end by a test that
speaks the real protocol to the real binary. SARIF output, the differential
harness against `expert`, and the publication work are not built yet.

Measured on that corpus, in release:

| | |
|---|---:|
| Files parsed with an error | **0 of 357** |
| Bytes lost in the tree | **0** |
| Diagnostics on valid code | **0** |
| Cold parse, whole corpus (1.26 MiB) | ~33-40 ms |
| After a one-character edit | ~22 µs |

Those are upper bounds, not baselines: the machine is often loaded and
frequently building during a run. See `docs/roadmap.md` for what is done and
what is not.

## Using it

Not usable yet. Once built:

As a language server, pointed at a project root:

```bash
bestowen
```

It indexes every `.ex` and `.exs` under the root on startup, answers
`documentSymbol`, `definition`, `references` and `hover`, and publishes
diagnostics. It keeps answering while a file does not compile; a truncated
`def` produces a squiggle and every other feature keeps working.

From the command line:

```bash
# the module table for a project
bestowen-cli index ./lib

# the syntax tree of one file, human-readable
bestowen-cli parse lib/my_app/worker.ex

# the same tree, machine-readable
bestowen-cli parse lib/my_app/worker.ex --json
```

`bestowen-cli check ./lib > findings.sarif` is roadmap task 3.8 and is not
built yet.

## Documentation

| Document | Contents |
|---|---|
| `docs/README.md` | Goal, scope, non-goals, the research that shaped it |
| `docs/roadmap.md` | Phases 0 through 5, fifty-one tasks, an owner gate at each phase |
| `docs/spec/README.md` | Architecture, testing bars, publication |
| `docs/research/README.md` | Handoff state, evidence, and verdicts not to re-litigate |