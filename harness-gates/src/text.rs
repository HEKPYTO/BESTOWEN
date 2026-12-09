pub fn code_only(text: &str) -> String {
    let chars: Vec<_> = text.chars().collect();
    let mut out = chars.clone();
    let blank = |out: &mut Vec<_>, i: usize| {
        if out[i] != '\n' {
            out[i] = ' ';
        }
    };
    let n = chars.len();
    let mut i = 0usize;
    while i != n {
        if chars[i] == '#' {
            while i != n && chars[i] != '\n' {
                blank(&mut out, i);
                i += 1;
            }
            continue;
        }
        let heredoc: Option<Vec<_>> = if starts_with_at(&chars, i, &['"', '"', '"']) {
            Some(vec!['"', '"', '"'])
        } else if starts_with_at(&chars, i, &['\'', '\'', '\'']) {
            Some(vec!['\'', '\'', '\''])
        } else {
            None
        };
        if heredoc.is_some() || chars[i] == '"' || chars[i] == '\'' {
            let quote: Vec<_> = heredoc.unwrap_or_else(|| vec![chars[i]]);
            for _ in 0..quote.len() {
                if i < n {
                    blank(&mut out, i);
                    i += 1;
                }
            }
            while i != n {
                if chars[i] == '\\' {
                    blank(&mut out, i);
                    i += 1;
                    if i != n {
                        blank(&mut out, i);
                        i += 1;
                    }
                    continue;
                }
                if starts_with_at(&chars, i, &quote) {
                    for _ in 0..quote.len() {
                        blank(&mut out, i);
                        i += 1;
                    }
                    break;
                }
                blank(&mut out, i);
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    out.into_iter().collect()
}

fn starts_with_at(chars: &[char], at: usize, pat: &[char]) -> bool {
    if at + pat.len() > chars.len() {
        return false;
    }
    chars[at..at + pat.len()] == *pat
}

pub fn strip_typespecs(text: &str) -> String {
    let keywords = [
        "type",
        "typep",
        "opaque",
        "spec",
        "callback",
        "macrocallback",
    ];
    let mut out: Vec<String> = Vec::new();
    let mut block_indent: Option<usize> = None;
    for line in text.lines() {
        let stripped = line.trim_start();
        if let Some(ind) = block_indent {
            if !stripped.is_empty() && line.len() - line.trim_start().len() <= ind {
                block_indent = None;
            } else {
                out.push(String::new());
                continue;
            }
        }
        if is_typespec_line(line, &keywords) {
            block_indent = Some(line.len() - line.trim_start().len());
            out.push(String::new());
            continue;
        }
        out.push(line.to_string());
    }
    out.join("\n")
}

fn is_typespec_line(line: &str, keywords: &[&str]) -> bool {
    let rest = line.trim_start();
    if !rest.starts_with('@') {
        return false;
    }
    let after = &rest[1..];
    let mut best: Option<&str> = None;
    for kw in keywords {
        if let Some(kw_rest) = after.strip_prefix(kw) {
            let next = kw_rest.chars().next();
            if next
                .map(|c| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(true)
                && best.map(|b| kw.len() > b.len()).unwrap_or(true)
            {
                best = Some(kw);
            }
        }
    }
    best.is_some()
}

#[derive(Clone, Copy)]
enum SigilKind {
    Pair(char),
    Triple(char),
    Single(char),
}

#[derive(Clone, Copy)]
enum Frame {
    Str { quote: char, triple: bool },
    Sigil { kind: SigilKind, interp: bool },
    Interp { depth: i32 },
}

fn pair_for(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '<' => Some('>'),
        _ => None,
    }
}

pub fn strip_strings(src: &str) -> String {
    let chars: Vec<_> = src.chars().collect();
    let n = chars.len();
    let mut out: Vec<char> = Vec::with_capacity(n);
    let mut stack: Vec<Frame> = Vec::new();
    let mut i = 0usize;
    macro_rules! blanks {
        ($k:expr) => {{
            for c in &chars[i..(i + $k).min(n)] {
                out.push(if *c == '\n' { '\n' } else { ' ' });
            }
        }};
    }
    while i < n {
        let ch = chars[i];
        let top: Option<Frame> = stack.last().copied();
        if let Some(Frame::Str { quote, triple }) = top {
            if ch == '\\' {
                blanks!(2);
                i += 2;
                continue;
            }
            if ch == '#' && chars.get(i + 1) == Some(&'{') {
                stack.push(Frame::Interp { depth: 0 });
                blanks!(2);
                i += 2;
                continue;
            }
            if triple
                && chars.get(i) == Some(&quote)
                && chars.get(i + 1) == Some(&quote)
                && chars.get(i + 2) == Some(&quote)
            {
                stack.pop();
                blanks!(3);
                i += 3;
                continue;
            }
            blanks!(1);
            if !triple && ch == quote {
                stack.pop();
            }
            i += 1;
            continue;
        }
        if let Some(Frame::Sigil { kind, interp }) = top {
            if interp && ch == '\\' {
                blanks!(2);
                i += 2;
                continue;
            }
            if interp && ch == '#' && chars.get(i + 1) == Some(&'{') {
                stack.push(Frame::Interp { depth: 0 });
                blanks!(2);
                i += 2;
                continue;
            }
            match kind {
                SigilKind::Pair(delim) => {
                    if ch == pair_for(delim).unwrap_or(delim) {
                        stack.pop();
                    }
                    blanks!(1);
                    i += 1;
                    continue;
                }
                SigilKind::Triple(delim) => {
                    if chars.get(i) == Some(&delim)
                        && chars.get(i + 1) == Some(&delim)
                        && chars.get(i + 2) == Some(&delim)
                    {
                        stack.pop();
                        blanks!(3);
                        i += 3;
                        continue;
                    }
                    blanks!(1);
                    i += 1;
                    continue;
                }
                SigilKind::Single(delim) => {
                    blanks!(1);
                    if ch == delim {
                        stack.pop();
                    }
                    i += 1;
                    continue;
                }
            }
        }
        if ch == '#' {
            let mut j = i;
            while j < n && chars[j] != '\n' {
                j += 1;
            }
            out.extend_from_slice(&chars[i..j]);
            i = j;
            continue;
        }
        if ch == '?' && i + 1 < n && chars[i + 1] != '\n' {
            if top.is_none() {
                out.extend_from_slice(&chars[i..i + 2]);
            } else {
                blanks!(2);
            }
            i += 2;
            continue;
        }
        if ch == '~' {
            let prev = if i == 0 { ' ' } else { chars[i - 1] };
            let mut j = i + 1;
            while j < n && chars[j].is_alphabetic() {
                j += 1;
            }
            let valid = j > i + 1
                && j < n
                && !chars[j].is_alphanumeric()
                && !chars[j].is_whitespace()
                && chars[j] != '_'
                && prev != '='
                && prev != '~'
                && !(prev.is_alphanumeric() || prev == '_');
            if valid {
                let interp = chars[i + 1].is_lowercase();
                let triple = (chars.get(j) == Some(&'"')
                    && chars.get(j + 1) == Some(&'"')
                    && chars.get(j + 2) == Some(&'"'))
                    || (chars.get(j) == Some(&'\'')
                        && chars.get(j + 1) == Some(&'\'')
                        && chars.get(j + 2) == Some(&'\''));
                if triple {
                    stack.push(Frame::Sigil {
                        kind: SigilKind::Triple(chars[j]),
                        interp,
                    });
                    blanks!(j - i + 3);
                    i = j + 3;
                    continue;
                }
                if pair_for(chars[j]).is_some() {
                    stack.push(Frame::Sigil {
                        kind: SigilKind::Pair(chars[j]),
                        interp,
                    });
                } else {
                    stack.push(Frame::Sigil {
                        kind: SigilKind::Single(chars[j]),
                        interp,
                    });
                }
                blanks!(j - i + 1);
                i = j + 1;
                continue;
            }
        }
        if ch == '"' || ch == '\'' {
            if chars.get(i + 1) == Some(&ch) && chars.get(i + 2) == Some(&ch) {
                stack.push(Frame::Str {
                    quote: ch,
                    triple: true,
                });
                blanks!(3);
                i += 3;
            } else {
                stack.push(Frame::Str {
                    quote: ch,
                    triple: false,
                });
                blanks!(1);
                i += 1;
            }
            continue;
        }
        if let Some(Frame::Interp { depth }) = top {
            if ch == '{' {
                if let Some(Frame::Interp { depth: d }) = stack.last_mut() {
                    *d = depth + 1;
                }
            } else if ch == '}' {
                if depth == 0 {
                    stack.pop();
                } else if let Some(Frame::Interp { depth: d }) = stack.last_mut() {
                    *d = depth - 1;
                }
            }
            blanks!(1);
            i += 1;
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out.into_iter().collect()
}

pub fn skip_ws_bytes(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t' || b[i] == b'\r') {
        i += 1;
    }
    i
}

pub fn indent_chars(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ' || *c == '\t').count()
}

pub fn trimmed_start(line: &str) -> &str {
    line.trim_start_matches([' ', '\t', '\r'])
}

fn is_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

pub fn parse_fn_name(b: &[u8], start: usize, lowercase_only: bool) -> Option<(String, usize)> {
    if start >= b.len() {
        return None;
    }
    let first = b[start];
    let ok = if lowercase_only {
        first.is_ascii_lowercase() || first == b'_'
    } else {
        first.is_ascii_alphabetic() || first == b'_'
    };
    if !ok {
        return None;
    }
    let mut i = start + 1;
    while i < b.len() && is_word_byte(b[i]) {
        i += 1;
    }
    if i < b.len() && (b[i] == b'?' || b[i] == b'!') {
        i += 1;
    }
    Some((String::from_utf8_lossy(&b[start..i]).into_owned(), i))
}

pub fn parse_module_name(b: &[u8], start: usize) -> Option<(String, usize)> {
    if start >= b.len() || !b[start].is_ascii_uppercase() {
        return None;
    }
    let mut i = start + 1;
    while i < b.len() && (is_word_byte(b[i]) || b[i] == b'.') {
        i += 1;
    }
    Some((String::from_utf8_lossy(&b[start..i]).into_owned(), i))
}

pub fn parse_word_dots(b: &[u8], start: usize) -> Option<(String, usize)> {
    if start >= b.len() || !(is_word_byte(b[start]) || b[start] == b'.') {
        return None;
    }
    let mut i = start + 1;
    while i < b.len() && (is_word_byte(b[i]) || b[i] == b'.') {
        i += 1;
    }
    Some((String::from_utf8_lossy(&b[start..i]).into_owned(), i))
}

pub fn def_line_name(line: &str, lowercase_only: bool, require_following: bool) -> Option<String> {
    let b = line.as_bytes();
    let mut i = skip_ws_bytes(b, 0);
    if !b[i..].starts_with(b"def") {
        return None;
    }
    i += 3;
    let suffixes: [&[u8]; 6] = [b"macrop", b"macro", b"delegate", b"guardp", b"guard", b"p"];
    let mut consumed = false;
    for suf in suffixes {
        if i + suf.len() <= b.len() && &b[i..i + suf.len()] == suf {
            let after = i + suf.len();
            if after < b.len() && (b[after] == b' ' || b[after] == b'\t') {
                i = after;
                consumed = true;
                break;
            }
        }
    }
    if !consumed && (i >= b.len() || !(b[i] == b' ' || b[i] == b'\t')) {
        return None;
    }
    i = skip_ws_bytes(b, i);
    let (name, end) = parse_fn_name(b, i, lowercase_only)?;
    if require_following {
        let j = skip_ws_bytes(b, end);
        let ok = if j < b.len() && (b[j] == b'(' || b[j] == b',') {
            true
        } else {
            let w = String::from_utf8_lossy(&b[j.min(b.len())..]).into_owned();
            w == "do"
                || (w.starts_with("do")
                    && w.as_bytes()
                        .get(2)
                        .map(|c| !is_word_byte(*c))
                        .unwrap_or(true))
        };
        if !ok {
            return None;
        }
    }
    Some(name)
}

pub fn line_starts_word(line: &str, word: &str) -> bool {
    let rest = trimmed_start(line);
    if !rest.starts_with(word) {
        return false;
    }
    match rest[word.len()..].chars().next() {
        None => true,
        Some(c) => !(c.is_alphanumeric() || c == '_'),
    }
}

pub fn contains_do_word(line: &str) -> bool {
    let b = line.as_bytes();
    let mut i = 0usize;
    while i + 1 < b.len() {
        if b[i] == b'd' && b[i + 1] == b'o' {
            let before_ok = i == 0 || !is_word_byte(b[i - 1]);
            let after_ok = i + 2 >= b.len() || !is_word_byte(b[i + 2]);
            if before_ok && after_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

pub fn ends_with_do_word(line: &str) -> bool {
    let t = line.trim_end();
    if !t.ends_with("do") {
        return false;
    }
    let before = &t[..t.len() - 2];
    match before.chars().last() {
        None => true,
        Some(c) => !(c.is_alphanumeric() || c == '_'),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub module: Option<String>,
    pub name: String,
    pub arity: i64,
    pub min_arity: i64,
}

pub fn parse_target(s: &str) -> Option<Target> {
    let b = s.as_bytes();
    for slash in 0..b.len() {
        if b[slash] != b'/' {
            continue;
        }
        let mut aend = slash + 1;
        while aend < b.len() && b[aend].is_ascii_digit() {
            aend += 1;
        }
        if aend == slash + 1 {
            continue;
        }
        let first: i64 = s[slash + 1..aend].parse().ok()?;
        let (min_arity, arity) = if s[aend..].starts_with("..") {
            let mut mend = aend + 2;
            while mend < b.len() && b[mend].is_ascii_digit() {
                mend += 1;
            }
            if mend == aend + 2 {
                continue;
            }
            (first, s[aend + 2..mend].parse().ok()?)
        } else {
            (first, first)
        };
        if min_arity > arity {
            continue;
        }
        let mut nend = slash;
        if nend > 0 && (b[nend - 1] == b'?' || b[nend - 1] == b'!') {
            nend -= 1;
        }
        let mut nstart = nend;
        while nstart > 0 && is_word_byte(b[nstart - 1]) {
            nstart -= 1;
        }
        if nstart == nend {
            continue;
        }
        let first = b[nstart];
        if !(first.is_ascii_alphabetic() || first == b'_') {
            continue;
        }
        let name = &s[nstart..slash];
        let mut module: Option<String> = None;
        if nstart >= 2 && b[nstart - 1] == b'.' {
            let mend = nstart - 1;
            let mut mstart = mend;
            while mstart > 0 && (is_word_byte(b[mstart - 1]) || b[mstart - 1] == b'.') {
                mstart -= 1;
            }
            if mstart < mend && b[mstart].is_ascii_uppercase() {
                module = Some(s[mstart..mend].to_string());
            }
        }
        return Some(Target {
            module,
            name: name.to_string(),
            arity,
            min_arity,
        });
    }
    None
}

pub fn pair_at(chars: &[char], pos: usize) -> bool {
    let mut i = pos;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    if i >= chars.len() || !(chars[i].is_ascii_alphabetic() || chars[i] == '_') {
        return false;
    }
    i += 1;
    while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
        i += 1;
    }
    if i < chars.len() && (chars[i] == '?' || chars[i] == '!') {
        i += 1;
    }
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    i < chars.len() && chars[i] == ':'
}

pub fn call_arity_chars(text: &[char]) -> Option<i64> {
    let open_at = text.iter().position(|c| *c == '(')?;
    let mut depth: i64 = 0;
    let mut angles: i64 = 0;
    let mut args: i64 = 0;
    let mut seen = false;
    let mut in_pair_run = pair_at(text, open_at + 1);
    let mut i = open_at;
    let mut in_str: Option<char> = None;
    while i < text.len() {
        let c = text[i];
        if let Some(q) = in_str {
            if c == '\\' {
                i += 2;
                continue;
            }
            if c == q {
                in_str = None;
            }
        } else if c == '#' && depth >= 1 {
            while i < text.len() && text[i] != '\n' {
                i += 1;
            }
            continue;
        } else if c == '"' || c == '\'' {
            if depth == 1 {
                seen = true;
            }
            in_str = Some(c);
        } else if matches!(c, '(' | '[' | '{') {
            if depth >= 1 {
                seen = true;
            }
            depth += 1;
        } else if c == '<' {
            if depth >= 1 {
                seen = true;
            }
            angles += 1;
            depth += 1;
        } else if c == '>' && angles > 0 {
            angles -= 1;
            depth -= 1;
            if depth == 0 {
                return Some(if seen { args + 1 } else { 0 });
            }
        } else if matches!(c, ')' | ']' | '}') {
            depth -= 1;
            if depth == 0 {
                return Some(if seen { args + 1 } else { 0 });
            }
        } else if depth == 1 {
            if c == ',' {
                let opens_pair = pair_at(text, i + 1);
                if !(in_pair_run && opens_pair) {
                    args += 1;
                }
                in_pair_run = opens_pair;
            } else if !c.is_whitespace() {
                seen = true;
            }
        }
        i += 1;
    }
    None
}

pub fn hit_call_arity_chars(text: &[char], at: usize, name: &str) -> Option<i64> {
    let name_chars: Vec<char> = name.chars().collect();
    if name_chars.is_empty() || at >= text.len() {
        return None;
    }
    let mut s = at;
    while s + name_chars.len() <= text.len() {
        if text[s] == '\n' {
            return None;
        }
        if text[s..s + name_chars.len()] != name_chars[..] {
            s += 1;
            continue;
        }
        let before_ok = s == 0 || {
            let p = text[s - 1];
            !(p.is_alphanumeric() || p == '_')
        };
        if !before_ok {
            s += 1;
            continue;
        }
        let mut end = s + name_chars.len();
        if end < text.len() && (text[end] == '?' || text[end] == '!') {
            end += 1;
        }
        let after_ok = end >= text.len() || {
            let c = text[end];
            !(c.is_alphanumeric() || c == '_' || c == '?' || c == '!')
        };
        if !after_ok {
            s += 1;
            continue;
        }
        let mut j = end;
        while j < text.len() && text[j].is_whitespace() {
            j += 1;
        }
        let prefix: String = text[..s].iter().collect();
        let piped = piped_into_str(&prefix);
        if j < text.len() && text[j] == '(' {
            let arity = call_arity_chars(&text[s..])?;
            return Some(arity + i64::from(piped));
        }
        if piped {
            return Some(1);
        }
        s = end.max(s + 1);
    }
    None
}

pub fn name_offset_chars(text: &[char], at: usize) -> usize {
    let mut i = at;
    while i < text.len() {
        if text[i].is_ascii_alphabetic() || text[i] == '_' {
            let start = i;
            i += 1;
            while i < text.len() && (text[i].is_alphanumeric() || text[i] == '_') {
                i += 1;
            }
            if i < text.len() && (text[i] == '?' || text[i] == '!') {
                i += 1;
            }
            let mut j = i;
            while j < text.len() && text[j].is_whitespace() {
                j += 1;
            }
            if j < text.len() && text[j] == '(' {
                return start;
            }
        } else {
            i += 1;
        }
    }
    at
}

pub fn piped_into_str(prefix: &str) -> bool {
    let Some(pos) = prefix.rfind("|>") else {
        return false;
    };
    let after = &prefix[pos + 2..];
    let b = after.as_bytes();
    let mut i = skip_ws_bytes(b, 0);
    if i < b.len() && b[i].is_ascii_uppercase() {
        if let Some((_m, end)) = parse_module_name(b, i) {
            if end > i && b[end - 1] == b'.' {
                i = end;
            } else if end < b.len() && b[end] == b'.' {
                i = end + 1;
            } else {
                return false;
            }
        }
    }
    i = skip_ws_bytes(b, i);
    i >= b.len()
}

pub fn contains_call(text: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut from = 0usize;
    while let Some(rel) = text[from..].find(name) {
        let at = from + rel;
        let after = at + name.len();
        let rest = &text[after..];
        let rest = if let Some(stripped) = rest.strip_prefix('?') {
            stripped
        } else {
            rest
        };
        if rest.trim_start().starts_with('(') {
            return true;
        }
        let before_ok = text[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        let bare_rest = rest.strip_prefix('!').unwrap_or(rest);
        let after_ok = bare_rest
            .chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '?' | '!' | '.')));
        if before_ok && after_ok && piped_into_str(&text[..at]) {
            return true;
        }
        from = after;
    }
    false
}

pub fn parse_alias_line(line: &str, uppercase_module: bool) -> Option<(String, Option<String>)> {
    let b = line.as_bytes();
    let mut i = skip_ws_bytes(b, 0);
    if !b[i..].starts_with(b"alias") {
        return None;
    }
    i += 5;
    if i >= b.len() || (b[i] != b' ' && b[i] != b'\t') {
        return None;
    }
    i = skip_ws_bytes(b, i);
    let (full, end) = if uppercase_module {
        parse_module_name(b, i)?
    } else {
        parse_word_dots(b, i)?
    };
    let mut j = skip_ws_bytes(b, end);
    if j < b.len() && b[j] == b',' {
        j = skip_ws_bytes(b, j + 1);
        if b[j..].starts_with(b"as:") {
            j = skip_ws_bytes(b, j + 3);
            let (short, _e) = if uppercase_module {
                parse_module_name(b, j)?
            } else {
                parse_word_dots(b, j)?
            };
            return Some((full, Some(short)));
        }
    }
    Some((full, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_keeps_the_defaulted_arity_range() {
        let target = parse_target("Mod.f/1..2").expect("a range target");
        assert_eq!((target.min_arity, target.arity), (1, 2));
        let exact = parse_target("Mod.f/2").expect("an exact target");
        assert_eq!((exact.min_arity, exact.arity), (2, 2));
    }

    #[test]
    fn a_qualified_call_with_three_arguments_reads_as_three() {
        let line = "    JsonRpc.telemetry(\"eep48\", %{\"k\" => v}, %{})";
        let chars: Vec<_> = line.chars().collect();
        let at = name_offset_chars(&chars, 12);
        assert_eq!(call_arity_chars(&chars[at..]), Some(3));
    }

    #[test]
    fn a_piped_qualified_call_is_recognised() {
        let prefix: String = "      |> SourceFile.".chars().collect();
        assert!(piped_into_str(&prefix));
    }

    #[test]
    fn a_bare_piped_call_is_recognised() {
        assert!(contains_call(
            "  |> validate_content_type",
            "validate_content_type"
        ));
    }

    #[test]
    fn a_multiline_qualified_call_reads_its_arity() {
        let line = "Mod.run(\n  a,\n  b)";
        let chars: Vec<_> = line.chars().collect();
        let at = line.find("run(").unwrap_or(0);
        assert_eq!(hit_call_arity_chars(&chars, at, "run"), Some(2));
    }

    #[test]
    fn a_call_on_the_next_line_is_not_attributed_to_this_hit() {
        let line = "  x\nMod.run(a, b)";
        let chars: Vec<_> = line.chars().collect();
        assert_eq!(hit_call_arity_chars(&chars, 0, "run"), None);
    }
    #[test]
    fn a_bare_identifier_without_a_pipe_is_not_a_call() {
        assert!(!contains_call(
            "    validate_content_type",
            "validate_content_type"
        ));
        assert!(!contains_call(
            "    validate_content_type_other",
            "validate_content_type"
        ));
        assert!(!contains_call(
            "  |> validate_content_type",
            "validate_content_types"
        ));
    }
    #[test]
    fn a_bare_piped_hit_has_arity_one() {
        let line = "  x |> validate |> other(1, 2)";
        let chars: Vec<_> = line.chars().collect();
        let at = line.find("validate").unwrap_or(0);
        assert_eq!(hit_call_arity_chars(&chars, at, "validate"), Some(1));
    }

    #[test]
    fn a_piped_parenthesized_hit_counts_the_pipe() {
        let line = "  x |> validate(a)";
        let chars: Vec<_> = line.chars().collect();
        let at = line.find("validate").unwrap_or(0);
        assert_eq!(hit_call_arity_chars(&chars, at, "validate"), Some(2));
    }

    #[test]
    fn keyword_arguments_count_as_one_arity() {
        let line = "Mod.run(a, k: 1, j: 2)";
        let chars: Vec<_> = line.chars().collect();
        let at = line.find("run(").unwrap_or(0);
        assert_eq!(hit_call_arity_chars(&chars, at, "run"), Some(2));
    }

    #[test]
    fn a_greater_than_inside_an_argument_does_not_close_the_call() {
        let line = "Mod.run(a > b, c)";
        let chars: Vec<_> = line.chars().collect();
        let at = line.find("run(").unwrap_or(0);
        assert_eq!(hit_call_arity_chars(&chars, at, "run"), Some(2));
    }

    #[test]
    fn an_unclosed_qualified_call_is_unreadable() {
        let line = "Mod.run(a, b";
        let chars: Vec<_> = line.chars().collect();
        let at = line.find("run(").unwrap_or(0);
        assert_eq!(hit_call_arity_chars(&chars, at, "run"), None);
    }
}
