use std::collections::BTreeMap;
use std::path::PathBuf;
fn walk(d: &std::path::Path, out: &mut Vec<PathBuf>) {
    let Ok(e) = std::fs::read_dir(d) else { return };
    for f in e.flatten() {
        let p = f.path();
        let n = f.file_name();
        let n = n.to_string_lossy();
        if matches!(
            n.as_ref(),
            ".git" | "deps" | "_build" | "node_modules" | ".elixir_ls" | ".muse"
        ) || n.ends_with("worktrees")
        {
            continue;
        }
        if p.is_dir() {
            walk(&p, out)
        } else if p.extension().is_some_and(|x| x == "ex" || x == "exs") {
            out.push(p)
        }
    }
}
fn main() {
    let mut files = Vec::new();
    for a in std::env::args().skip(1) {
        walk(std::path::Path::new(&a), &mut files)
    }
    files.sort();
    let mut by: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for p in &files {
        let Ok(s) = std::fs::read_to_string(p) else {
            continue;
        };
        let parse = bestowen::syntax::parse_str(&s);
        for d in &parse.diagnostics {
            let o = u32::from(d.range.start()) as usize;
            let line = s[..o].matches('\n').count() + 1;
            let ctx = s
                .get(o..(o + 30).min(s.len()))
                .unwrap_or("")
                .replace('\n', "\\n");
            let e = by
                .entry(format!("{} L{line}", d.message))
                .or_insert((0, format!("{} :: {:?}", p.display(), ctx)));
            e.0 += 1;
        }
    }
    let total: usize = by.values().map(|(c, _)| *c).sum();
    println!("TOTAL DIAGNOSTICS: {total}");
    let mut v: Vec<_> = by.into_iter().collect();
    v.sort_by_key(|(_, (c, _))| std::cmp::Reverse(*c));
    for (m, (c, ex)) in v.iter().take(20) {
        println!("{c:>5}  {m}\n           {ex}");
    }
}
