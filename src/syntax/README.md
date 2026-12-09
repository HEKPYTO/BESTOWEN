# `src/syntax`

Lexer, parser and syntax kinds. Nothing in here knows what a module is.

| File | What it holds |
|---|---|
| `kind.rs` | `SyntaxKind` and the precedence table |
| `lexer.rs` | Bytes to tokens, including trivia |
| `token.rs` | Token payloads and `LineIndex` |
| `parser.rs` | Tokens to a green tree, with error recovery |
| `attrs.rs` | `@moduledoc`, `@doc`, `@behaviour`, `@type` and friends |
| `mod.rs` | Re-exports |

## `LineIndex` is the unit boundary

The engine works in byte offsets. The protocol and the CLI speak characters counted in UTF-16 code units. `LineIndex::line_col` turns a byte offset into a line and a character column. `LineIndex::offset_of` turns the pair back into a byte offset. A column inside a character stops at that character.

## Losslessness

`SOURCE_FILE` holds every byte, and the green tree rebuilds it exactly. The public corpus sweep records zero lost bytes. The root README carries the corpus and run conditions.

## `quote` bodies are opaque

`quote do: def helper(x), do: x` is not a definition. Quoted and unquoted bodies are walked but not indexed, so documentation examples do not become phantom definitions.

## Parser invariants

A literal stays one token. `:"a#{b}"` is one atom, including the interpolation hole and its text.

A module needs a body. `defmodule Foo` with no `do` block and no keyword body is a parse error, not an empty module.

A parenthesis decides three different things. `at_module_def`, `at_def` and `parse_def_head` each answer one of declare, name and call. The corpus tests pin each answer separately.

`parse_expr` is precedence climbing. `parse_unary` handles prefix operators. `parse_primary` dispatches on token kind. `parse_postfix_tail` handles fields, arguments and `do`. Every loop carries a `pos` guard, because recovery can return without consuming a token. Without the guard, an unexpected token spins forever.

Recursion is capped. `parse_expr` and `parse_item` count active entries. Past the cap the parser emits an `ErrorNode` with a diagnostic, consumes the remaining input into it and keeps the tree lossless, so deeply nested input cannot overflow the stack.
