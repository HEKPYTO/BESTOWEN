# Bestowen

A semantic engine for Elixir, written from scratch in Rust. It answers *what
is under here* — definitions, references, signatures, symbols, diagnostics —
and it keeps answering while a file has syntax errors, because a broken file
is recovered into a tree rather than thrown away.

## What it does

| Feature | Meaning |
|---|---|
| `goto_definition` | Local and cross-file, following the import graph |
| `references` | Every call site, matched on name and arity |
| `hover` | Signature plus the first line of `@doc` |
| `documentSymbol` | Module to definition nesting |
| `diagnostics` | Unknown function. Duplicate definition. |

Two properties define it. It keeps working while the file has syntax errors. And it is incremental, so a one-character edit re-parses one file instead of the project.

Unresolved `alias`, `import` and module references are **not** reported, and
that is a decision rather than a gap: dependencies are not in the workspace, so
every third-party import would come back as an error. A linter that cries wolf
gets switched off. The two checks that survive name something the workspace
genuinely knows about — a function an indexed module does not declare, and a
name defined twice in one module.

## Why it exists

Two languages were screened for a tsgo-style project. Both were killed by an existing funder.

- **JVM.** CodeQL's query engine is already Rust and already does whole-program analysis over Java and Kotlin.
- **The BEAM.** WhatsApp's `erlang-language-platform` describes itself as *"the Rust Analyzer for the Erlang compiler."*

Neither supports Elixir. ELP's own FAQ documents the gap and invites a pull request. The gap has sat open since 2023-01-24.

Type checking is deliberately out of scope. Two attempts at a Rust Dialyzer exist; one died at 3 percent of OTP's core, and the other abandoned the approach in writing. See `docs/README.md`.

## Status

**Pre-release, and not finished.** The syntax layer, the salsa query layer,
the semantic layer, the language server and the CLI are built and in the tree.
The test suite drives the real server binary over the real protocol, sweeps a
real Elixir corpus for parse failures and byte loss (skipped unless
`BESTOWEN_CORPUS` is set, so a green run never passes vacuously), and checks
the SARIF output against what the schema requires; `scripts/validate-sarif.sh`
runs `ajv` against the published draft-07 schema for the rest.

Built since: a `cargo-fuzz` target for the parser (4.1) and a differential
harness against `expert` (3.9). **The fixture agrees completely; the bar is
still not met.**

| Corpus | Probes agreeing | Rule |
|---|---:|---|
| committed fixture, 10 modules | **26 of 26 (100%)** | `cargo test --release --test differential`, which compares against the **recorded** oracle in `tests/differential/expert-oracle.json` -- so it runs with `expert` absent, which is how this row is still checkable |
| `EXAMPLE_CLOUDS/controller` | 48 of 48 (100%) | full result set, measured before three parser fixes |
| `ecto/lib/ecto` | 33 of 40 (82.5%) | full result set, measured before three parser fixes |

Roadmap 3.9's bar is 95% **on the owner corpus**, and that figure is currently
unmeasured rather than met. The two corpus rows are the last measurements taken
before three parser defects were fixed -- `...` in a typespec, a zero-arity
arrow type, and `quote` with options -- each of which silently dropped
definitions from the index. Those defects were found by a def-count oracle
cross-checked against `Code.string_to_quoted`, and each one passed every corpus
assertion that existed at the time, so those figures are stale in the direction
that matters and are not quoted here as current. A corpus oracle has to be
re-captured against a real `expert` before 3.9 can be judged.

**No comparison against any other tool has been run at corpus scale**, so this
README makes no parity, ranking or speed claim about one, and `expert` may well
handle macros better than this does — it runs inside the Elixir compiler, and
this does not.

## Benchmarks

Measured 2026-10-02 on the development machine, release profile (`lto = "fat"`,
`codegen-units = 1`), rustc 1.98.1. Corpus: **1,249 `.ex`/`.exs` files,
5.67 MiB** — a public Phoenix application, the `expert` server's own source, and
the 357-file owner corpus the test suite uses. The owner corpus is real private
code; it is read from an absolute path and never committed.

| Measurement | Result | How it was measured |
|---|---:|---|
| Cold index of `<example_project>`, roadmap 4.2 | **50-80 ms** over 7 runs | `bestowen-cli index ~/.../<example_project>` run from the shell: process launch through the module table, so the time covers reading, lexing, parsing and indexing every file. The counts it prints are not reproduced here on purpose -- a quoted snapshot in prose goes stale silently, because nothing re-runs the quote. Run the command and read them. **Taken at load 89**, so an upper bound; an earlier run at a quieter moment measured 34 ms. The bar is 500 ms |
| Cold index of the corpus on this machine | **117 ms median** (90 / 98 / 105 / 113 / 121 / 130 / 132 / 151 over 8 runs) for **324 files, 1.21 MiB** -- the population the gate now walks, **warm cache**, at **load 64-90 on 8 cores**, so still an upper bound. A **cold** first read of the same files is **404 / 468 / 473 ms**; the gap between the two is page cache, not parsing, and both are quoted because a single number without its cache state is not a measurement. The earlier 131 / 132 / 148 ms was over 299 files and is retired rather than restated: a timing over a population that no longer exists is not a current figure. The retired figure is consistent with the warm number here -- parsing did not regress| `BESTOWEN_CORPUS=<roots> cargo test --release --test corpus -- --nocapture`. Read, lex, parse, index and cross-check every file, timed around the whole loop; cold, one run, no warm repeat. **Taken at load 89.5**, so an upper bound. An earlier row here said 127.5 ms and 2.40% over a 1,646-file population that this machine later cleared: those are not reproducible today and are replaced rather than restated |
| Files parsed with an error | **0 of 324 (0.00%)** | The same sweep, counting files that contain an `ErrorNode`. The bar is <= 5% of files and `tests/corpus.rs` asserts it. Also verified lossless: 2,790 Def nodes against 2,790 source lines, 0 lost bytes, 0 empty trees, 0 shape mismatches. The 2.40% this row used to carry was over the cleared population above |
| Warm query, edit and load, the owner's `<example_project>`, over LSP | **120 files, 71-89 ms** to load and answer; **0.81-1.85 ms** median for `references`, `definition`, `hover` and `documentSymbol` alike; **1.12-1.47 ms** for a one-character edit plus the query it triggers | `scripts/measure_lsp.py ~/.../<example_project> --sites /tmp/sites.json --phases`, with probe positions from `examples/sites.rs`. One committed script produces all three; any can be re-run. **Taken at load 63-66 on 8 cores, and it is an upper bound that includes the client**: the harness spends 47.7 ms of its own just reading and serialising the 120 files into 521 KiB of `didOpen`. The server's share is ~48 ms -- ~24 ms opening 120 files, ~24 ms building the view -- pipelined against it. The box never sits still, so runs at different loads are not comparable to one another; each figure states the load it was taken at. The cold path went **281 ms -> 71-89 ms**: `module_index` was running four times per file; `publish_all` rebuilt the whole view only to drop it; diagnostics were published *before* the reply, so every navigation waited on a workspace pass it never asked for; each `didOpen` read its file twice and built a line index to position diagnostics it did not have (`didOpen x120`, 120 files: **~25 ms**). Then the three per-file passes went across the cores, taking the view build from **85.8 ms to ~25 ms**. That is an **8-core** figure and depends on them: the work splits into `ceil(files / cores)` chunks, so on a 2-core machine the win shrinks toward serial rather than holding. `BESTOWEN_TIMING=1` prints the split, including per-message totals |
| Warm query on a **public** 1,007-file application | **1,007 files opened, first answer in 207 ms**; median `definition` **1.54 ms**, `hover` **1.56 ms**, `documentSymbol` **0.82 ms**, `references` **7.44 ms**; a one-character edit plus the query it triggers, median **14.33 ms** | `scripts/measure_lsp.py ~/.../public_corpus/elixir-lsp/elixir-ls --sites /tmp/sites_ls.json --phases`, 33 probes per method, probe positions from `examples/sites.rs`. The row above is the owner's 120-file workspace; this one is `elixir-ls`, a deployed language server, so the population is eight times larger and is not one person's house style. **Taken at load 12.6 on 8 cores**, a quieter machine than the row above at load 63-66, so the two are not directly comparable and this one is the more favourable. p95 is 2.36 / 3.10 / 2.35 / 15.71 ms respectively. `references` has a **160 ms max** on one probe, which is above the 50 ms bar and is stated rather than averaged away -- it is the slowest of the four because it is the only one whose cost grows with the size of the answer rather than the size of the index |
| Keeps working while the code does not compile | **verified end to end on both populations.** On the owner's `<example_project>`: one real module corrupted, **all 120 files still answer**, the broken one alone carrying a diagnostic. On **`elixir-ls`, a public 1,007-file application**: one real module corrupted, **all 1,007 files still answer**, the broken one alone carrying a diagnostic | `scripts/broken_project_check.py <root>`, which asks `documentSymbol` for **every** file rather than one and exits non-zero unless all of them reply. Asking a single file gave the promise an empty denominator: the broken one answered while the rest could all have gone blank and the run would still have passed. The second run takes `--leaf`, breaking the *smallest* module rather than the first alphabetically, so the result is about error tolerance and not about what the broken module happened to be wired to. **The 1,007-file figure is on a public project at eight times the owner's workspace size**, so it is not one person's house style. Two files in that run do report diagnostics and are **deliberately broken fixtures** -- `token_missing_error/lib/has_error.ex` and `project_with_tests/test/error_test.exs` exist to contain syntax errors, and reporting them is correct |
| Cold index and diagnostics on the same corpus | **50-80 ms** to index 120 files; **90-120 ms** for `check`, which produces **no findings at all** | `bestowen-cli index ~/.../<example_project>` and `bestowen-cli check ~/.../<example_project>`, 7 and 3 runs. At load 89. **An empty result needs its control beside it**, so: a deliberate `Helper.missing(1)` in a two-file workspace is still reported by the same command, and the per-root sweep prints each root's file count next to its finding count so a root the walk skipped cannot read as a clean zero |
| Alias resolution | two alias forms the table did not understand, both fixed. `alias Foo.{A, B}` dropped the braced group, and `alias __MODULE__.Tracker` recorded an **empty** target because `__MODULE__.Tracker` lexes as one `Identifier` rather than a dotted `Alias` | Verified on the owner's code: `Example.Peer.PEX` calls `Tracker.start_link/1` through `alias __MODULE__.Tracker` at `pex.ex:7`, and that call had **no goto-definition and no hover card** before the fix. The grouped form cost 25 false "does not define" findings, and was the only way the broken resolution surfaced rather than staying silent. **No published figure moves**: the probe picker drops `start_link/0` as a name shared across many modules, so this fix is outside what the reference row measures |
| documentSymbol | on the owner's `<example_project>`: **120 files, 117 with declarations, 0 disagreeing with the source** | `scripts/verify_document_symbol.py`. No oracle is needed -- a file's symbols are what its own text declares, so the source *is* the oracle. Three things the check had to learn: a `def` inside a `@doc` heredoc is documentation and not a declaration; a nested `defmodule` declares the **qualified** name (`Codec.Packet`); and a blank line has indent 0, so it must not close a module scope. It uses the engine's own directory exclusions, because a walk that disagrees about the population blames it for files it never indexed. Proven by mutation: dropping one name from the comparison set exits 1. **Covers every root in the list**, one server each: the server indexes from `rootUri` and does not walk outside it, so asking one server about three roots failed 45 of 176 files. Three roots report **176 files, 162 with declarations, 0 disagreeing**; an empty root is skipped and counted rather than aborting the sweep, and a path that is not a directory is reported and skipped. **Multi-root needs `BESTOWEN_CORPUS` to name several roots**, and that is a local run: like the other twelve corpus checkers this one is deliberately **not** in `.github/workflows/ci.yml`, which leaves `BESTOWEN_CORPUS` unset because it has no corpus to point at. The pull-request gate is toolchain, format, clippy, test and the `--selftest` forms; `scripts/ci.sh` is the wider local gate |
| Hover | on the owner's `<example_project>`: **17 probes, 17 cards, 0 naming the wrong function or arity** | `scripts/verify_hover.py`, which reads each card out of the response and requires its signature to name the function and arity the probe asked about. Nothing had checked what hover *says*. Controlled: a call to `Helper.absent/1` produces no card and fails, and a probe whose target name is altered is caught (`asked for never_defined/2, hover says call/2`) |
| Goto-definition | on the owner's `<example_project>`: **17 probes, 17 resolved, 0 pointing at a definition of the wrong function** | `scripts/verify_definition.py`, which reads each answer out of the source at the position the engine returned and requires a `def`/`defp`/`defmacro`/... naming the function asked about. References had a precision checker and a recall checker; definition had **neither**, which is why the README listed it first and measured it not at all. Controlled: a call to `Helper.absent/1` comes back **unresolved**, a probe whose target name is altered is caught, and 17 probes pair with 17 answers. An **unresolved** probe fails too: `examples/sites.rs` only emits probes that resolved when the list was generated, so one that stops resolving is a regression or a stale list rather than a pass |
| Bare calls, 43% of all call sites | **2,852 of 5,211 bare call sites across the 8 corpus projects resolved to the correct definition. 0 wrong answers, 0 false negatives, and `references` returned **2,076 of 2,076** sibling sites (100%)** | `scripts/bare_call_probe.py` takes the population from `bestowen-cli sites`, so what counts as a call site is the engine's own definition rather than a text match for `name(`, which cannot tell a call from `attr :name, :boolean` or a bare call from `Mod.name(`. It asks `textDocument/definition` at each one and reads every answer back out of the source to confirm the returned line really declares that name, then asks `references` at one site of each function and requires *every* sibling site of the same name and arity to come back. Two weaker tests were tried first and both were wrong: asking whether `references` returns the site it was handed only measures self-inclusion, and requiring "at least one other sibling" passes a function whose remaining sites were all dropped. Across all 8 projects a text scan finds **2,872 bare against 277 qualified** calls, but that scan skips every line beginning `def`/`defp`; the engine's own count, which does not, puts bare at 43% of 12,162. This gate **found four real defects**, all now fixed: a list cons `[n \| f(n - 1)]` lexed its `\|` as the same token as `\|>`, so the piped-value rule added one to the call's arity; trailing keyword arguments were counted one per pair, so `defp reply(state, ack: a, window: w)` was indexed as `reply/3` and no call to it resolved; a module attribute `@castling_masks (for sq <- 0..63 do ... end)` was indexed as a call to `castling_masks/1`; and a type in a `@spec` was indexed as a call, which removed 647 sites from both populations. A **control** keeps the figures honest: 12 probed functions are called several times on a *single line*, and all 12 returned distinct per-call columns rather than one merged range. **What this does not show**: not parity, and without `expert` there is no oracle to compare against. The returned definition's *module* is not checked, only its name, file and arity |

| Qualified calls, 57% of all call sites | **3,005 of 6,951 qualified call sites across the 8 corpus projects resolved to a definition of that name. 0 answered with the wrong definition, 0 left unresolved into a module this corpus defines, and `references` returned **2,440 of 2,440** sibling sites across the 417 functions called qualified from 2+ places (100%)** | `scripts/qualified_call_probe.py` takes the population from `bestowen-cli sites`, asks `textDocument/definition` at every `Mod.fun(...)`, and reads each answer back out of the source to confirm the returned line declares that name. It then asks `references` at one site of each function and requires *every* sibling of the same name and arity to come back -- asking whether it returns the site it was handed measures only self-inclusion, and requiring "at least one other" passes a function whose remaining sites were all dropped. It also splits the calls with no answer by whether the qualifier names a module the corpus defines, and that split found a defect: `@spec open_v2(V2.t(), String.t())` was indexed as two calls, so the index held callers that do not exist -- **362 of 11,136 call sites sat inside an attribute** in the seven-root population where the defect was found, nearly all spec types, and none is a call. Of the **3,946** with no answer over the eight-root population -- 6,951 minus the 3,005 that resolved -- the split was measured over the seven-root population, where 3,273 of 3,273 were accounted for: **3,263 name a module no root defines** (`Enum`, `Integer`, `Map`) and **10 are macro-injected** (`use Ecto.Repo` gives `Repo.get/2`; `use Phoenix.Endpoint` gives `Endpoint.config_change/3`) and need expansion this project does not do. The eight-root split is not measured here. **What it does not check**: whether the answer landed in the right *module* -- `compare_compiler` owns that, against Elixir's own compiler |


| Reference precision and recall | on the owner's `<example_project>`: **17 probes, 0 unjustified positions**, and **40 qualified references found in source, 0 missed**. On the fixture, `ecto` and `phoenix`: 39 probes, 34 targets, 162 references, 0 missed, 0 extra | `scripts/verify_references.py` and `scripts/recall_check.py`, which read the source as text and never consult the engine's own index. **Regenerated**, because the list is picked from call sites that resolve and an earlier one was produced under an engine that could not resolve a grouped alias. Dropping the probe picker's shared-name exclusion -- written for `expert`, which is gone -- took it from 12 probes and 16 references to 17 and 40; ambiguity is now reported rather than dropped. That is only safe because every checker now compares the **module** as well as the name and arity: a probe asking `Example.call/2` that resolved to `Other.call/2` lands on a file that genuinely defines `call/2` and would otherwise pass. `recall_check` matches `Module.fun(` in the source; `verify_hover` reads the module off the card's signature; `verify_definition` gates on the module **enclosing the returned line**, not merely the file that contains it -- one file can declare several, and `mapper_test.exs` catching `MapperTestOther.dual_stub/3` against an answer inside `MapperTest` is the case a file-level check would pass. Proven twice: six probe modules rewritten to `Wrong.Nested.*`, and a same-file one: `codec.ex` declares both `Codec` and the nested `Codec.Packet`, so asking for `Codec.Packet.decode/1` while the answer lands inside `Codec` is caught. Proven discriminating by mutation: a fixture declaring `First.Mod` and `Second.Mod` in one file, both with `shared/1`, probed for `First.Mod.shared/1` while the answer lands in `Second.Mod`. The enclosing gate exits 1 naming the scope; mutating it back to a file-level check exits 0 and misses it. Neither corpus control discriminated -- `codec.ex` writes the nested module unqualified, so a text match cannot see it either. **Still a smoke test, not the 95% bar**, and the width is the corpus, not the
request: `<example_project>` has 35 qualified call sites resolving to 15 distinct targets,
and asking the picker for 30, 60 or 200 returns the same 17. Run across every
project on this machine the total is **18 probes against 44 qualified references
found in source** -- `<example_project>` (17/40) and `example` (1/4). Both halves come from
two scripts and neither is the other's number, so they are named rather than
summarised as "verified references": after
`cargo run --release --example sites -- "$<example_project>" --out /tmp/s.json`,
`scripts/recall_check.py "$<example_project>" /tmp/s.json` reports 40 qualified references
in source and 0 not reported, and `scripts/verify_references.py` on the same pair
reports 0 unjustified positions.

`recall_check` is the recall half -- what the *source* holds for the probed
target, every occurrence of which the engine is obliged to return.
`verify_references` is the precision half -- every position the engine returned,
each read back out of the source. It counts positions rather than source
occurrences, so its own total is larger and is deliberately not quoted here:
no committed command re-derives it on demand, and an ungated number is the thing
this row exists to avoid. Run it for the count. The other five projects have no qualified
call site at all, and `recall_check` answers "found nothing to check; that is not
a pass" rather than claiming a clean sweep on an empty set. Widening this needs a
corpus with more qualified calls, not a larger `--probes`. The bar over bare calls
needs `expert`, which this project does not vendor: `scripts/fetch_expert.sh`
downloads and warms it in one command, and `--check` reports whether it is usable
without fetching anything. It performs a network download, which is why it is a
script and not a build step — running it is a decision, and not running it costs
only this one measurement |
| Warm query, LSP end to end (corpora no longer on disk) | **0.25-0.78 ms** median | `textDocument/references` written to the release `bestowen` binary over stdio, whole corpus open first, 9-51 positions x 3 repeats per corpus: `ecto` 0.26 ms (n=9), `credo` 0.25 ms (n=51), `phoenix` 0.78 ms (n=30). Every one under the 50 ms bar |
| Warm edit, LSP end to end (corpora no longer on disk) | **1.3-1.9 ms** median | `didChange` plus the `references` that follows it, over the same three corpora: `ecto` 1.3 ms, `phoenix` 1.3 ms, `credo` 1.9 ms. The edit is folded into the derived view and revalidates one file, because a fingerprint proves the workspace it is judged against has not moved. It was 136-207 ms before either half of that was true |
| Phoenix, an independent corpus | **206 files, 1 (0.49%)** with a parse error; lossless | **Not reproducible today** -- that checkout is gone from this machine, along with `ecto` and `credo`. The figure is kept because it is the record of what a second, larger and harder corpus found: six parser defects this owner's code alone never exercised. `BESTOWEN_CORPUS=/path/to/phoenix cargo test --release --test corpus` re-runs it where a Phoenix checkout exists |
| Semantic findings on valid code | **183 -> 77 -> 0**, across 324 files in eight projects; **0 on every one of the eight roots individually** | `reports_semantic_diagnostics` in `tests/corpus.rs`, and `bestowen-cli check` per root. **What it counts, checked directly:** an undefined-function finding fires only when the module called on is one the corpus indexes -- `D.absent_two(1)` reports, a bare `absent_one(1)` does not, and neither does a call to a module that is not here at all. That is deliberate, because a bare call can be an import or macro-injected, and the conservative rule is why 0 across 324 files is a clean sweep rather than a detector that cannot fire -- the row means **no qualified call names a function the workspace lacks**, and it says nothing about bare calls to undefined functions, which the engine does not report at all. These are `note`-severity, so `bestowen-cli check` needs `--fail-on note` to fail on them. It counts functions the engine reports as undefined and does **not** check that the definition exists, so a finding is a *candidate* false positive and the CLI sweep is what makes the claim checkable. Four defects took it to zero: a parameter list counted as non-empty only on a token at bracket depth exactly 1, on both the definition and the call side; a trailing `k: 1, j: 2` keyword list counting its commas as separators; `alias Foo.{A, B}` dropping the braced group, so calls through it resolved to nothing or to a same-named module elsewhere; and `@type`/`@spec` lines naming types being read as calls. **0 is a claim about a check, so it carries a control**: a deliberate `Helper.missing(1)` is still reported and removing it drops the finding, and the guard was checked against both its over- and under-reach |
| Definitions agree with Elixir's own compiler | **0 definitions the compiler holds that the index does not**, over the 54 modules both sides see in `<example_project>`. The other direction leaves 3, all `defguardp` in one module | `scripts/compare_compiler.py`, which diffs the index against the `Dbgi` chunk of the compiled `.beam` files — the record Elixir's compiler keeps of every function it built, `defp` included. `expert` is gone from this machine; that record is the same ground truth from a different implementation, and it is already on disk after `mix compile`. The 3 are index-only because `defguardp` is a private macro and a private macro compiles to no function at all — checked on a forced rebuild and on a controlled `defguardp` module, not inferred. This found a real defect: `def f([h \| t])`, `def f({a, b})` and `def f(<<x::8>>)` each read as arity 0, which made every one of them unreachable from its own call sites |

Machine: Apple M2, 8 cores, 24 GiB, macOS 26.5.1. The host is shared and was
never quiet. Read every number as an upper bound, not a floor, and do not compare
runs taken at different loads — the box has swung between load 8 and 89 today. **Each
row states the load it was taken at**; a row that does not was measured before
this convention existed and is not comparable to one that does.

Most figures above come from a committed test or script:

```sh
# the LSP end-to-end round trip, and the warm edit at the query layer
cargo test --release --test lsp -- --nocapture

# the corpus sweep: cold index, error rate, byte loss, index agreement
BESTOWEN_CORPUS=/path/to/corpus cargo test --release --test corpus -- --nocapture

# load and warm query over the protocol, on a real project
scripts/measure_lsp.py /path/to/project --sites /tmp/sites.json

# reference precision and recall, on any corpus. The probe list is generated,
# never committed, so the two checkers are meaningless without this first step
cargo run --release --example sites -- /path/to/project --probes 60 --out /tmp/sites.json
scripts/verify_references.py /path/to/project /tmp/sites.json
scripts/recall_check.py     /path/to/project /tmp/sites.json

# the oracle the bare-call bar needs. Downloads, so it is not part of any gate;
# --check reports whether it is already usable without fetching anything.
scripts/fetch_expert.sh --check
scripts/fetch_expert.sh
```

Three rows are **not** re-runnable as written: the `ecto`, `credo` and `phoenix`
latencies, and the Phoenix corpus sweep. Those checkouts are gone from this
machine. Each row is marked rather than quietly restated, because a number nobody
can reproduce is a rumour. The two corpus rows that describe a *cleared*
population were replaced with fresh measurements over what is on disk today,
rather than left standing next to figures that can no longer be checked.

That is why `scripts/measure_lsp.py` is committed: those figures were each taken
with a throwaway script, and each became unreproducible when this box cleared
`/tmp`. The `<example_project>` and corpus rows use committed tooling and can be re-run.

**What runs where, because it changes what a green result means.** The
pull-request gate is toolchain, format, clippy, `cargo test --locked` and the
`--selftest` forms of the checkers. The 13 corpus-driven checkers --
`compare_compiler`, `zero_findings`, `verify_definition`, `verify_hover`,
`verify_document_symbol`, `recall_check`, `verify_references`, `unclosed_brackets`,
`bare_call_probe`, `qualified_call_probe`, `protocol_robustness`,
`check_readme_claims` and `broken_project_check` -- are **not**
in `.github/workflows/ci.yml` and do not run on a push: the runner has no
`BESTOWEN_CORPUS`, so each would skip, and a skip is a green step that
compared nothing. They run through `scripts/ci.sh`,
which is the wider local gate and the only place the corpus figures come from.
Every figure in the table above was produced by that script or by a committed
test, and none of them was produced by the pull-request gate.

The corpus figures come from the population of record -- the eight roots
`scripts/ci.sh` names, **324 of the 357 files** the inventory lists, because
`<example_project>/apps/engine` is 117 of the umbrella's 120 and `example_test` is not
one of the roots -- and the file count for
each one is readable from `bestowen-cli index --json <root> | jq .files`.
The LSP round trip runs against a small fixture, so it proves the loop has no
O(project) blow-up rather than proving the bar at scale; the corpus row covers
scale and the LSP row covers the transport. Neither alone is the roadmap's
50 ms bar, which is a target for every feature on every file.

Every figure is a **median with its observed spread**, never a single run. That
is not decoration: on one fixture the same test measured 594.5 µs on a heavily
loaded run and 19 µs on a quiet one, a 30x swing with no code change. A single
sample from a shared machine is not a measurement, it is a rumour. Run each
figure several times and publish the range alongside the median, and record the
load average with it — on a box shared with other users the number without the
load is not comparable to anything.

The raw samples are reproducible. `scripts/benchmark.sh` (roadmap 5.5) is the
committed script that does the repeating, the medians, the load recording and
the `expert` comparison, so nobody has to remember to:

```sh
BESTOWEN_CORPUS=/path/to/a:/path/to/b scripts/benchmark.sh
```

It prints every corpus it was asked to measure **including the ones it could not
read**, cold and warm separately, and the parity figure alongside the timings,
because a benchmark that quietly drops the corpus it loses on is the marketing
kind `docs/spec/publication.md` forbids. It exits non-zero rather than printing
an empty comparison when `expert` cannot be run.

**The batch CLI answers the same thing, at a different cost.** Switching it
onto the server's indexed path changed no answer: on 80 qualified call sites the
two paths returned identical reference counts, and both now run the same code,
so there is one implementation left rather than two. The cost did **not** move,
and the reason is worth naming because it is not the one it looks like. Building
the index once and reusing it only pays when one process answers many
questions -- the server, which holds it across requests. `bestowen-cli
references` answers one question and exits, so it pays the full build every time
regardless of which path it takes: **7.8 ms at 33 files, 13.9 ms at 36, 37.8 ms
at 117, 35.3 ms at 120**, roughly 240-390 microseconds per file, plus an 8 ms
process spawn. Those are post-switch figures; the free-function path measured 5.6
/ 14.5 / 32.6 / 34.2 ms over the same corpora, so the switch bought coherence,
not speed. That is under the 50 ms bar on every corpus here and grows with the
project while the server's does not. The fix is a batch mode that answers many
positions in one process, not a faster path.

Two things these numbers are not. They are not a comparison: `expert` was not
measured on the same corpus, on the same day, by the same script, so nothing
here says how this compares to it. And they are not a substitute for the
roadmap's 50 ms warm-path bar, which is a target for every feature on every
file, not the two operations timed above.

## Packaging

Verified locally, without publishing anything:

- `cargo package` builds and **compiles the packaged tarball standalone**:
  94 files, 1.3 MiB (396 KiB compressed). A crate that cannot build from its
  own tarball is the commonest release failure, and it does not happen here.
- The package carries no owner corpus. Every path is inside this repository,
  and the 9 fixture files in it are the committed 10-module differential
  fixture, which is meant to ship.
- `Cargo.toml` declares name, version, description and `Apache-2.0`.

Two things are **not** decided, and both are the owner's:

1. **`repository` / `homepage` are unset.** A published crate without them is
   worse than an unpublished one. It needs the URL the project will live at,
   which does not exist yet -- there is no git remote. `documentation` is set
   to the docs.rs URL, which Cargo derives from the crate name.
2. **Nothing is tagged or published.** That is the 5.6 gate and it is not
   taken here.

## Using it

Nothing is published yet — no release, no package, no registry entry. From a
clone:

```bash
cargo build --release
```

Two binaries land in `target/release`:

- `bestowen`, the language server. It speaks LSP over stdio, indexes every
  `.ex` and `.exs` under the `rootUri` on `initialize`, answers
  `documentSymbol`, `definition`, `references` and `hover`, and publishes
  diagnostics on open, change and save. Put it on the editor's `PATH` and point
  the editor at it; there is no editor extension to install.
- `bestowen-cli`, the batch and debug entry point.

```bash
# the module table for a project
bestowen-cli index ./lib

# the syntax tree of one file, human-readable
bestowen-cli parse lib/my_app/worker.ex

# the same tree, machine-readable
bestowen-cli parse lib/my_app/worker.ex --json

# every finding across a project, as SARIF 2.1.0
bestowen-cli check ./lib > findings.sarif
```

`check` exits 1 when anything is reported at or above `--fail-on` (default
`error`), so it works as a CI step as it stands. **What that default covers,**
because it is narrower than it looks: `error` is used for parse errors and
duplicate definitions, while an undefined function is a **`note`** -- it can be
macro-generated, so the engine will not call it an error. At the default level
`check` therefore exits 0 on a file full of undefined functions; pass
`--fail-on note` to make those count.

## Documentation

| Document | Contents |
|---|---|
| `docs/README.md` | Goal, scope, non-goals, the research that shaped it |
| `docs/roadmap.md` | Phases 0 through 5, fifty-three tasks, an owner gate at each phase |
| `docs/spec/README.md` | Architecture, testing bars, publication |
| `docs/research/README.md` | Handoff state, evidence, and verdicts not to re-litigate |
| `CONTRIBUTING.md` | Running the corpus tests locally, and why the corpus stays uncommitted |
| `CHANGELOG.md` | User-visible changes, per release |
| `LICENSE`, `NOTICE` | Apache-2.0, and the third-party attribution behind it |
