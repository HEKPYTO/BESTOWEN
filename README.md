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

**Specification only. No code. No repository.**

initial milestone is a feasibility spike with a declared kill criterion. If error-tolerant parsing of a real code corpus is not demonstrable in three to five days, the front-end choice gets revisited rather than forced.

Estimated 8 to 12 weeks part-time from a standing start to a shippable v0.1. The estimate is long because the parser is written by hand. That is the cost of the fidelity requirement, and the kill gate exists to bound it.

## Using it

Not usable yet. Once built:

```bash
# as a language server, configured in your editor's LSP settings
bestowen

# in CI, emitting SARIF 2.1.0
bestowen-cli check ./lib > findings.sarif
```

## Documentation

| Document | Contents |
|---|---|
| `docs/README.md` | Goal, scope, non-goals, the research that shaped it |
| `docs/roadmap.md` | Phases 0 through 5, fifty-one tasks, an owner gate at each phase |
| `docs/spec/README.md` | Architecture, testing bars, publication |
| `docs/research/README.md` | Handoff state, evidence, and verdicts not to re-litigate |