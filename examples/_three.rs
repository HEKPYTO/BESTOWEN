//! Throwaway: the three constructs left in Elixir's own suite.
use bestowen::syntax::{parse_str, SyntaxKind};

const CASES: &[(&str, &str)] = &[
    // 1. operator reference, no `&`
    ("op ref in call", "h(== / 2)\n"),
    ("op ref alone", "x = == / 2\n"),
    ("op ref nested", "f(g(+/2), == / 2)\n"),
    ("capture form still ok", "f(&+/2)\n"),
    // 2. guard on a no-argument fn
    (
        "no-arg fn with guard",
        "fun = fn () when node() == :a -> true end\n",
    ),
    ("no-arg fn no guard", "fun = fn () -> true end\n"),
    (
        "arg fn with guard",
        "fun = fn x when is_integer(x) -> x end\n",
    ),
    // 3. atoms named after punctuation, map literal as a key
    ("atom named percent", "x = :%\n"),
    ("atom named percent-braces", "x = :%{}\n"),
    ("map literal as keyword key", "x = [%{}: 1]\n"),
    ("the map_test line", "assert [%{}: :%] == [{:%{}, :%}]\n"),
];

fn main() {
    for (name, src) in CASES {
        let parse = parse_str(src);
        let errs = parse
            .syntax
            .descendants_with_tokens()
            .filter(|n| n.kind() == SyntaxKind::ErrorNode)
            .count();
        let d = parse
            .diagnostics
            .first()
            .map(|d| d.message.clone())
            .unwrap_or_default();
        println!(
            "  {} {name}{}",
            if errs == 0 { "ok   " } else { "FAIL " },
            if errs == 0 {
                String::new()
            } else {
                format!(": {errs} -- {d}")
            }
        );
    }
}
