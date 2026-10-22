# `src/syntax`

Lexer, parser and syntax kinds. Nothing in here knows what a module is.

| File | Lines | What it holds |
|---|---:|---|
| `kind.rs` | 558 | `SyntaxKind` and the precedence table |
| `lexer.rs` | 2,059 | Bytes to tokens. The only place that looks at characters |
| `token.rs` | 265 | Token payloads, trivia, and `LineIndex` |
| `parser.rs` | 2,259 | Tokens to a green tree. Precedence climbing, error recovery |
| `attrs.rs` | 217 | `@moduledoc`, `@doc`, `@behaviour`, `@type` and friends |
| `mod.rs` | 13 | Re-exports |

## `LineIndex` is the one place the two units meet

The engine works in byte offsets. The protocol and the CLI speak characters,
counted in UTF-16 code units, and a multi-byte character before a position is
one character and two bytes. `LineIndex::line_col` turns a byte offset into a
line and a character column, and `LineIndex::offset_of` turns a line and a
character column back into a byte offset.

Both directions live here so no other module has to know which unit a
position is in. A column that lands inside a character stops at that
character, because no byte offset names half of one.

## Losslessness is a hard requirement, not a goal

`SOURCE_FILE` holds every byte; the green tree rebuilds it exactly. The corpus
sweep asserts `lost bytes: 0` over 1,646 files including the Elixir standard
library, and that number is why `lexer.rs` tracks trivia at all.

## `quote` bodies are opaque

`quote do: def helper(x), do: x` is not a definition. Every standard-library
corpus before this was in the test set reported hundreds of phantom defs
because quoted bodies were being indexed as code. `quote` and `unquote` bodies
are walked but not indexed.

## A literal is one token, and a module has a body

`:"a#{b}"` is one atom in Elixir, and the kind the language gives it is
`Atom`. The lexer used to stop the atom at the hole and resume the tail as a
string, so one atom was reported as two kinds at once. The hole in a quoted
atom is stepped over now: the atom is one token, and the code inside the hole
is part of its text.

`defmodule Foo` with no body declares nothing. Elixir refuses it, so the parser
does too: a module takes a `do` block or the keyword body the macro takes
instead, and a file that holds neither is a file with a parse error rather
than a file that held a module.

## Six shapes that shipped broken

Each was found by putting the **Elixir standard library** into
`tests/corpus.rs` — 559 files written to break parsers — and reading which
positions failed. None was reachable from the owner's own corpus — **266 files**
at the time, **324** in the population of record today — or from Phoenix, and
each now has a test beside the code that broke.

| Shape | What went wrong |
|---|---|
| `defmodule(Foo, do: …)` | A macro call read as a declaration. 4 phantom modules in `guard_test.exs` |
| `"\0"` | `scan_escape` consumed three octal digits unconditionally, ate the closing quote, and dropped **every definition after it** in the file |
| `def +value do` | An operator as a name. 9 definitions dropped in `Kernel` |
| `def not value do`, `defmacro @expr` | A keyword and an attribute as names |
| `()` | The empty tuple, and a nullary `fn` pattern. `quote_test.exs` would not parse past it |
| `defguard(args, caller)` vs `defmacro (..) do` | One is a call, the other declares `Kernel../2`; a parenthesis does not decide which |

`defmacro (..) do` is the one that took longest. `at_def` let it through
because the parenthesis wraps an operator rather than a name, and `parse_def_head`
then read `(..)` as an expression, which a range operator with no operands is
not. It has its own branch.

## A parenthesis decides three different things

The parser asks, in order: does a keyword declare something, name something,
or call something? `at_module_def`, `at_def` and `parse_def_head` each answer
one of those, and a token can be the start of any of them. The corpus tests are
written to pin each answer separately, because getting two of them backwards is
silent.

## Reading the parser

`parse_expr` is precedence climbing; `parse_unary` handles prefix operators;
`parse_primary` dispatches on token kind; `parse_postfix_tail` is the `.field`,
`(args)` and `do` loop. Every loop added to it carries a `pos` guard, and the
reason is in the code: `parse_expr` on an unexpected token recovers *without
consuming*, so a loop that does not check spins forever. A 17-second corpus
sweep became one that did not finish in 1,800 seconds.