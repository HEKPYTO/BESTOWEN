//! Throwaway: which single token, cut from the *real bytes*, clears a file's
//! errors -- and is that the construct or the edit? Always answers the control
//! question too, because a bare "cut this token" result has burned me twice.
use std::path::Path;

use bestowen::syntax::lexer::lex;
use bestowen::syntax::{parse_str, SyntaxKind};

fn errors(src: &str) -> usize {
    parse_str(src)
        .syntax
        .descendants_with_tokens()
        .filter(|n| n.kind() == SyntaxKind::ErrorNode)
        .count()
}

fn main() {
    let path = std::env::args().nth(1).expect("usage: _local <file>");
    let text = std::fs::read_to_string(Path::new(&path)).expect("read");
    let base = errors(&text);
    println!(
        "  {} -- {base} error node(s)",
        path.rsplit('/').next().unwrap()
    );
    if base == 0 {
        return;
    }

    let lexed = lex(&text);
    let sig: Vec<(usize, usize)> = lexed
        .tokens
        .iter()
        .zip(&lexed.offsets)
        .filter(|(t, _)| !t.is_trivia())
        .map(|(t, o)| {
            let a = usize::from(*o);
            (a, (a + usize::from(t.len())).min(text.len()))
        })
        .filter(|(a, b)| b > a)
        .collect();

    let mut hits = 0usize;
    for (i, (a, b)) in sig.iter().enumerate() {
        let mut cut = String::with_capacity(text.len());
        cut.push_str(&text[..*a]);
        cut.push_str(&text[*b..]);
        if errors(&cut) == 0 {
            hits += 1;
            let line = text[..*a].matches('\n').count() + 1;
            let mut blank = String::with_capacity(text.len());
            blank.push_str(&text[..*a]);
            blank.push_str(&" ".repeat(b - a));
            blank.push_str(&text[*b..]);
            println!(
                "  CUT #{i} line {line} clears; blanking too: {}  {:?}",
                errors(&blank) == 0,
                &text[*a..*b]
            );
            if hits >= 4 {
                break;
            }
        }
    }
    if hits == 0 {
        println!("  no single token clears it -- cause spans several");
        for e in parse_str(&text)
            .syntax
            .descendants_with_tokens()
            .filter(|n| n.kind() == SyntaxKind::ErrorNode)
            .take(3)
        {
            let r = e.text_range();
            let a = usize::from(r.start()).min(text.len());
            let b = (usize::from(r.end())).min(text.len());
            println!(
                "    line {} swallowed {:?}",
                text[..a].matches('\n').count() + 1,
                &text[a..b]
            );
        }
    }
}
