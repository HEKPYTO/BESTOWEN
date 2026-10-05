//! Throwaway: dump the token kinds for an operator reference.
use bestowen::syntax::lexer::lex;

fn main() {
    for src in ["x = == / 2\n", "x = + / 2\n", "f(== / 2)\n"] {
        let lexed = lex(src);
        let kinds: Vec<String> = lexed
            .tokens
            .iter()
            .zip(&lexed.offsets)
            .filter(|(t, _)| !t.is_trivia())
            .map(|(t, o)| {
                let a = usize::from(*o);
                format!("{:?}({:?})", t, &src[a..a + usize::from(t.len())])
            })
            .collect();
        println!("  {src:?} -> {}", kinds.join(" "));
    }
}
