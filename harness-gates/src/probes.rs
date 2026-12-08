use crate::lsp::{loc_parts, path_uri, result_object, uri_to_path_str, Lsp};
use crate::probe_scope::{
    classify_bare, classify_qualified, is_test_path, library_only_from_args, scan,
};
use crate::text::*;
use crate::{
    category_of, cli_bin, collect_elixir_files, exception_match, load_exceptions, read_lossy,
    rel_slash, resolve_path, run_capture, server_bin,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Clone)]
struct BareSite {
    path: PathBuf,
    line: usize,
    col: i64,
    name: String,
    arity: i64,
}

#[derive(Clone)]
struct QualSite {
    path: PathBuf,
    line: usize,
    col: i64,
    name: String,
    qualifier: String,
    arity: i64,
}

fn listing_rows(root: &Path) -> Vec<String> {
    run_capture(
        &cli_bin(),
        &["sites".to_string(), root.to_string_lossy().into_owned()],
        None,
        &[],
    )
    .map(|(_rc, out, _e)| out.lines().map(|s| s.to_string()).collect())
    .unwrap_or_default()
}

fn bare_sites(root: &Path, limit: usize, library_only: bool) -> (Vec<BareSite>, i64, i64) {
    let mut found: Vec<BareSite> = Vec::new();
    let mut skipped: i64 = 0;
    let mut qualified: i64 = 0;
    for row in listing_rows(root) {
        let parts: Vec<&str> = row.split('\t').collect();
        if parts.len() != 3 {
            continue;
        }
        let rel = parts[0];
        if library_only && is_test_path(Path::new(rel), None) {
            skipped += 1;
            continue;
        }
        let called = parts[2];
        let (name, arity) = match called.rsplit_once('/') {
            Some(pair) => pair,
            None => continue,
        };
        if name.contains('.') {
            qualified += 1;
            continue;
        }
        let mut pos = parts[1].split(':');
        let (Some(line_s), Some(col_s)) = (pos.next(), pos.next()) else {
            continue;
        };
        if limit != 0 && found.len() >= limit {
            continue;
        }
        found.push(BareSite {
            path: root.join(rel),
            line: line_s.parse().unwrap_or(0),
            col: col_s.parse().unwrap_or(0),
            name: name.to_string(),
            arity: arity.parse().unwrap_or(0),
        });
    }
    (found, qualified, skipped)
}

fn qualified_sites(root: &Path, limit: usize, library_only: bool) -> (Vec<QualSite>, i64) {
    let mut found: Vec<QualSite> = Vec::new();
    let mut skipped: i64 = 0;
    for row in listing_rows(root) {
        let parts: Vec<&str> = row.split('\t').collect();
        if parts.len() != 3 {
            continue;
        }
        let rel = parts[0];
        let called = parts[2];
        let Some((name_full, arity)) = called.rsplit_once('/') else {
            continue;
        };
        if !name_full.contains('.') {
            continue;
        }
        let Some((qualifier, name)) = name_full.rsplit_once('.') else {
            continue;
        };
        if library_only && is_test_path(Path::new(rel), None) {
            skipped += 1;
            continue;
        }
        let mut pos = parts[1].split(':');
        let (Some(line_s), Some(col_s)) = (pos.next(), pos.next()) else {
            continue;
        };
        found.push(QualSite {
            path: root.join(rel),
            line: line_s.parse().unwrap_or(0),
            col: col_s.parse().unwrap_or(0),
            name: name.to_string(),
            qualifier: qualifier.to_string(),
            arity: arity.parse().unwrap_or(0),
        });
        if limit != 0 && found.len() >= limit {
            break;
        }
    }
    (found, skipped)
}

fn macro_modules(root: &Path, defined: &HashSet<String>, library_only: bool) -> HashSet<String> {
    let mut out: HashSet<String> = HashSet::new();
    for path in collect_elixir_files(root) {
        if library_only && is_test_path(&path, Some(root)) {
            continue;
        }
        let Ok(text) = read_lossy(&path) else {
            continue;
        };
        let clean = code_only(&text);
        let mut stack: Vec<(usize, String)> = Vec::new();
        for line in clean.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let indent = indent_chars(line);
            let lead = trimmed_start(line);
            if lead.starts_with("end")
                && lead[3..]
                    .chars()
                    .next()
                    .map(|c| !(c.is_alphanumeric() || c == '_'))
                    .unwrap_or(true)
            {
                while stack
                    .last()
                    .map(|(ind, _n)| indent <= *ind)
                    .unwrap_or(false)
                {
                    stack.pop();
                }
                continue;
            }
            if let Some((name, _e)) = crate::gates::parse_defmodule_line(line) {
                let parent = stack.last().map(|(_i, n)| n.clone()).unwrap_or_default();
                let qualified = if !name.contains('.') && !parent.is_empty() {
                    format!("{parent}.{name}")
                } else {
                    name
                };
                stack.push((indent, qualified));
                continue;
            }
            if let Some((top_indent, top_name)) = stack.last().cloned() {
                let rest = lead.trim_start();
                if line_starts_word(line, "use") {
                    let after = rest[3..].trim_start();
                    if after.starts_with(|c: char| c.is_ascii_uppercase())
                        && indent <= top_indent + 2
                    {
                        out.insert(top_name);
                    }
                }
            }
        }
    }
    out.intersection(defined).cloned().collect()
}

fn alias_map_for(
    path: &Path,
    cache: &mut HashMap<PathBuf, HashMap<String, String>>,
) -> HashMap<String, String> {
    if let Some(found) = cache.get(path) {
        return found.clone();
    }
    let text = read_lossy(path).unwrap_or_default();
    let mut out: HashMap<String, String> = HashMap::new();
    for line in text.lines() {
        if let Some((full, short)) = parse_alias_line(line, false) {
            let key = short.unwrap_or_else(|| full.rsplit('.').next().unwrap_or(&full).to_string());
            out.insert(key, full);
        }
    }
    for line in text.lines() {
        if !line_starts_word(line, "alias") {
            continue;
        }
        if let Some(brace) = line.find(".{") {
            if let Some(close_rel) = line[brace + 2..].find('}') {
                let group = &line[brace + 2..brace + 2 + close_rel];
                let base = line[..brace].trim();
                let base = base.strip_prefix("alias").unwrap_or(base).trim();
                for part in group.split(',') {
                    let name = part.trim();
                    if !name.is_empty() {
                        out.insert(name.to_string(), format!("{base}.{name}"));
                    }
                }
            }
        }
    }
    cache.insert(path.to_path_buf(), out.clone());
    out
}

fn file_basename(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

pub fn bare_main(args: &[String]) -> i32 {
    let (library_only, argv) = library_only_from_args(args);
    if argv.first().map(|s| s == "--selftest").unwrap_or(false) {
        return crate::probe_scope::bare_selftest();
    }
    if argv.is_empty() {
        eprintln!("usage: bare_call_probe [--library-only] root [limit]");
        return 2;
    }
    let root = resolve_path(Path::new(&argv[0]));
    let limit: usize = argv
        .get(1)
        .and_then(|s| s.parse::<i64>().ok())
        .map(|v| v.max(0) as usize)
        .unwrap_or(0);
    if !root.is_dir() {
        eprintln!("{} is not a directory", root.display());
        return 2;
    }
    println!(
        "  probe scope: {}",
        if library_only {
            "library-only (test/, tests/, test_fixtures/ skipped)"
        } else {
            "all files"
        }
    );
    let (wanted, n_qualified, skipped_sites) = bare_sites(&root, limit, library_only);
    if wanted.is_empty() {
        eprintln!("no bare call sites found; nothing to probe");
        return 2;
    }
    let span = if limit == 0 {
        "every site in the tree".to_string()
    } else {
        format!("capped at {limit}")
    };
    let total = wanted.len() as i64 + n_qualified;
    println!("  call sites: {} in this listing ({} bare probed, {n_qualified} qualified) -- {span}, from the engine's own call-site scan", total, wanted.len());
    if library_only {
        println!("  library-only: skipped {skipped_sites} site(s) under test paths");
    }
    if limit != 0 {
        println!("  the split is PARTIAL: {} bare sites were probed out of a listing holding {n_qualified} qualified ones, so no share is reported -- a cap describes the files it reached, not the tree", wanted.len());
    } else {
        println!(
            "  bare calls are {:.1}% of them",
            100.0 * wanted.len() as f64 / total as f64
        );
    }
    let Some(mut client) = Lsp::spawn(&server_bin()) else {
        eprintln!(
            "{} is missing; run `cargo build --release` first",
            server_bin().display()
        );
        return 2;
    };
    client.initialize(&root);
    let mut opened: HashSet<PathBuf> = HashSet::new();
    for site in &wanted {
        if opened.insert(site.path.clone()) {
            client.did_open(&site.path);
        }
    }
    for (n, site) in wanted.iter().enumerate() {
        client.send(&serde_json::json!({
            "jsonrpc": "2.0", "id": 100 + n as i64, "method": "textDocument/definition",
            "params": {"textDocument": {"uri": path_uri(&site.path)},
                       "position": {"line": site.line, "character": site.col}}
        }));
    }
    let want_count = wanted.len() + 1;
    client.wait_until(600, |replies, _d| replies.len() >= want_count);
    client.pump_for(std::time::Duration::from_millis(300));
    let scope = scan(&root, library_only);
    let exceptions = load_exceptions();
    let mut resolved: i64 = 0;
    let mut unresolved: i64 = 0;
    let mut wrong: i64 = 0;
    let mut absent: i64 = 0;
    let mut present: i64 = 0;
    let mut external: i64 = 0;
    let mut macro_count: i64 = 0;
    let mut present_names: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut classified: BTreeMap<String, i64> = BTreeMap::new();
    for (n, site) in wanted.iter().enumerate() {
        let result = client
            .replies
            .get(&(100 + n as i64))
            .and_then(|r| r.get("result"))
            .and_then(|r| result_object(r).cloned());
        let Some(result) = result else {
            unresolved += 1;
            let verdict = classify_bare(&scope, &site.path, site.line, &site.name, site.arity);
            match verdict {
                "real" => {
                    let entry = exception_match(
                        &exceptions,
                        "bare_probe",
                        &root,
                        &site.path,
                        site.line + 1,
                        Some(site.col),
                        Some(&site.name),
                        Some(site.arity),
                        None,
                    );
                    match entry {
                        Some(entry_value) => {
                            *classified.entry(category_of(entry_value)).or_insert(0) += 1;
                        }
                        None => {
                            present += 1;
                            present_names
                                .entry(site.name.clone())
                                .or_default()
                                .push(format!(
                                    "{}:{}:{}/{}",
                                    rel_slash(&root, &site.path),
                                    site.line + 1,
                                    site.col,
                                    site.arity
                                ));
                        }
                    }
                }
                "external" => external += 1,
                "macro" => macro_count += 1,
                _ => absent += 1,
            }
            continue;
        };
        let (where_uri, line_opt, _ch) = loc_parts(&result);
        let target = PathBuf::from(uri_to_path_str(&where_uri));
        let mut checked_ok = false;
        let mut wrong_extra = false;
        let mut shown_line: Option<String> = None;
        if target.is_file() {
            if let Some(line) = line_opt {
                if line >= 0 {
                    let src = read_lossy(&target).unwrap_or_default();
                    let src_lines: Vec<&str> = src.lines().collect();
                    if (line as usize) < src_lines.len() {
                        let def_text = src_lines[line as usize].to_string();
                        shown_line = Some(def_text.clone());
                        match def_line_name(&def_text, true, true) {
                            Some(found) if found == site.name => checked_ok = true,
                            Some(_) => wrong_extra = true,
                            None => {}
                        }
                    }
                }
            }
        }
        if checked_ok {
            resolved += 1;
        } else {
            wrong += 1 + if wrong_extra { 1 } else { 0 };
            let shown_trim: String = shown_line
                .as_ref()
                .map(|s| s.trim().chars().take(60).collect())
                .unwrap_or_else(|| "?".to_string());
            let got = def_line_name(&shown_trim, true, true)
                .unwrap_or_else(|| "not a definition".to_string());
            let line_display = line_opt
                .map(|l| (l + 1).to_string())
                .unwrap_or_else(|| "?".to_string());
            println!(
                "      WRONG '{}' called at {}:{} -> {}:{} declares '{}'",
                site.name,
                rel_slash(&root, &site.path),
                site.line + 1,
                rel_slash(&root, &target),
                line_display,
                got
            );
        }
    }
    let pct = 100.0 * resolved as f64 / wanted.len() as f64;
    println!("  resolved to a definition of that name at that call site: {resolved} ({pct:.1}%)");
    println!("  answered with the wrong definition: {wrong}");
    println!("  no answer: {unresolved}  -- name absent from this workspace (guards, Kernel, stdlib): {absent}; provided by an external import: {external}; macro-generated (quote block or use): {macro_count}; name DEFINED in the caller's own module but unresolved: {present}");
    let n_classified: i64 = classified.values().sum();
    if n_classified != 0 {
        let by: Vec<String> = classified
            .iter()
            .map(|(c, n)| format!("{c} x{n}"))
            .collect();
        println!(
            "  classified candidate false negatives: {n_classified} (gate_exceptions.json: {})",
            by.join(", ")
        );
    }
    for (nm, where_list) in &present_names {
        println!(
            "      UNCLASSIFIED false negative '{nm}' x{} at {}",
            where_list.len(),
            where_list.join(", ")
        );
    }
    struct Group {
        uri: String,
        line: Option<i64>,
        name: String,
        arity: i64,
        members: Vec<(usize, PathBuf, usize, i64, i64)>,
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut group_index: HashMap<(String, Option<i64>, String, i64), usize> = HashMap::new();
    for (n, site) in wanted.iter().enumerate() {
        let Some(reply) = client.replies.get(&(100 + n as i64)) else {
            continue;
        };
        let Some(result) = reply.get("result").and_then(|r| result_object(r)) else {
            continue;
        };
        if result.is_null() {
            continue;
        }
        let (uri, line, _ch) = loc_parts(result);
        let key = (uri.clone(), line, site.name.clone(), site.arity);
        let idx = match group_index.get(&key) {
            Some(idx) => *idx,
            None => {
                group_index.insert(key, groups.len());
                groups.push(Group {
                    uri,
                    line,
                    name: site.name.clone(),
                    arity: site.arity,
                    members: Vec::new(),
                });
                groups.len() - 1
            }
        };
        groups[idx]
            .members
            .push((n, site.path.clone(), site.line, site.col, site.arity));
    }
    for path in collect_elixir_files(&root) {
        if library_only && is_test_path(&path, Some(&root)) {
            continue;
        }
        if opened.insert(path.clone()) {
            client.did_open(&path);
        }
    }
    client.wait_until(120, |replies, _d| replies.len() >= want_count);
    println!(
        "  workspace opened for the references phase: {} files",
        opened.len()
    );
    let multi: Vec<usize> = groups
        .iter()
        .enumerate()
        .filter(|(_i, g)| g.members.len() > 1)
        .map(|(i, _g)| i)
        .collect();
    if multi.is_empty() {
        println!("  closed loop: no function has two bare call sites in the sample, so it has no power to fail -- skipped");
        println!("  Not a parity figure: without `expert` there is nothing to compare against.");
        return if wrong != 0 || present != 0 { 1 } else { 0 };
    }
    let ref_base = 100 + wanted.len() as i64;
    let mut probe_n: Vec<(usize, usize)> = Vec::new();
    for &gi in &multi {
        let first = &groups[gi].members[0];
        probe_n.push((first.0, gi));
        client.send(&serde_json::json!({
            "jsonrpc": "2.0", "id": ref_base + first.0 as i64, "method": "textDocument/references",
            "params": {"textDocument": {"uri": path_uri(&first.1)},
                       "position": {"line": first.2, "character": first.3},
                       "context": {"includeDeclaration": false}}
        }));
    }
    let expected = probe_n.len() + wanted.len() + 1;
    let started = Instant::now();
    client.wait_until(600, |replies, _d| replies.len() >= expected);
    let waited = started.elapsed().as_secs_f64();
    let short = expected.saturating_sub(client.replies.len());
    if short > 0 {
        println!("  TIMED OUT after {waited:.0}s of a 600s deadline: {} of {expected} replies arrived, {short} missing", client.replies.len());
    }
    client.pump_for(std::time::Duration::from_millis(300));
    client.kill();
    let mut cross: i64 = 0;
    let mut singles: i64 = 0;
    let mut unanswered: i64 = 0;
    let mut members_total: i64 = 0;
    for (n, gi) in &probe_n {
        let group = &groups[*gi];
        let here = (
            wanted[*n].path.to_string_lossy().into_owned(),
            wanted[*n].line,
            wanted[*n].col,
        );
        let others: HashSet<(String, usize, i64)> = group
            .members
            .iter()
            .map(|(_n2, q, i, c, _a)| (q.to_string_lossy().into_owned(), *i, *c))
            .filter(|item| item != &here)
            .collect();
        let mut seen: HashSet<(String, Option<i64>, Option<i64>)> = HashSet::new();
        if let Some(reply) = client.replies.get(&(ref_base + *n as i64)) {
            if let Some(items) = reply.get("result").and_then(|v| v.as_array()) {
                for item in items {
                    let (uri, line, character) = loc_parts(item);
                    seen.insert((uri_to_path_str(&uri), line, character));
                }
            }
        }
        if !client.replies.contains_key(&(ref_base + *n as i64)) {
            unanswered += 1;
            continue;
        }
        members_total += others.len() as i64;
        let got_count = others
            .iter()
            .filter(|o| seen.contains(&(o.0.clone(), Some(o.1 as i64), Some(o.2))))
            .count() as i64;
        cross += got_count;
        singles += others.len() as i64 - got_count;
        let missing: HashSet<(String, usize, i64)> = others
            .iter()
            .filter(|o| !seen.contains(&(o.0.clone(), Some(o.1 as i64), Some(o.2))))
            .cloned()
            .collect();
        if !missing.is_empty() {
            let key_line = group.line.map(|l| l + 1).unwrap_or(0);
            println!(
                "      MISS {}/{} @ {}:{} -- group of {}, {} of {} siblings returned",
                group.name,
                group.arity,
                file_basename(&PathBuf::from(uri_to_path_str(&group.uri))),
                key_line,
                group.members.len(),
                got_count,
                others.len()
            );
            let mut missing_sorted: Vec<(String, usize, i64)> = missing.into_iter().collect();
            missing_sorted.sort();
            let missing_display: Vec<(String, usize, i64)> = missing_sorted
                .iter()
                .map(|(q, i, c)| (file_basename(&PathBuf::from(q)), *i, *c))
                .collect();
            println!("        wanted but absent: {missing_display:?}");
            let mut seen_sorted: Vec<(String, Option<i64>, Option<i64>)> =
                seen.into_iter().collect();
            seen_sorted.sort();
            let seen_display: Vec<(String, Option<i64>, Option<i64>)> = seen_sorted
                .iter()
                .map(|(u, l, c)| (file_basename(&PathBuf::from(u)), *l, *c))
                .collect();
            println!("        engine returned: {seen_display:?}");
        }
    }
    let mut same_line_checked: i64 = 0;
    let mut same_line_distinct: i64 = 0;
    for (n, gi) in &probe_n {
        let group = &groups[*gi];
        let mut by_line: HashMap<(String, usize), Vec<i64>> = HashMap::new();
        for (_n2, q, i, c, _a) in &group.members {
            by_line
                .entry((q.to_string_lossy().into_owned(), *i))
                .or_default()
                .push(*c);
        }
        let shared: Vec<(String, Vec<i64>)> = by_line
            .into_iter()
            .filter(|(_k, cols)| cols.len() > 1)
            .map(|((file, _line), cols)| (file, cols))
            .collect();
        if shared.is_empty() {
            continue;
        }
        same_line_checked += 1;
        let mut distinct = false;
        if let Some(reply) = client.replies.get(&(ref_base + *n as i64)) {
            if let Some(items) = reply.get("result").and_then(|v| v.as_array()) {
                for (file, cols) in &shared {
                    let seen_cols: HashSet<Option<i64>> = items
                        .iter()
                        .filter(|r| {
                            let (uri, _l, _c) = loc_parts(r);
                            uri_to_path_str(&uri) == *file
                        })
                        .map(|r| loc_parts(r).2)
                        .collect();
                    let hit_count = cols
                        .iter()
                        .filter(|c| seen_cols.contains(&Some(**c)))
                        .count();
                    if hit_count > 1 {
                        distinct = true;
                        break;
                    }
                }
            }
        }
        if distinct {
            same_line_distinct += 1;
        }
    }
    if same_line_checked != 0 && same_line_distinct < same_line_checked {
        println!("  control FAILED: a group sharing one line returned a single merged range ({same_line_distinct}/{same_line_checked}) -- the match cannot separate two sites on one line");
        return 1;
    }
    if same_line_checked != 0 {
        println!("  control: {same_line_checked} group(s) share a line; {same_line_distinct} returned distinct columns, so the match can separate two calls on one line");
    }
    let pct3 = if members_total != 0 {
        100.0 * cross as f64 / members_total as f64
    } else {
        0.0
    };
    println!("  closed loop: functions with 2+ bare sites: {}; of their {members_total} sibling sites, `references` returned {cross} ({pct3:.1}%), missed {singles}", multi.len());
    if unanswered != 0 {
        println!("  {unanswered} of {} probes never answered and are excluded from the figure above, not counted as misses", probe_n.len());
    }
    println!("  Not a parity figure: without `expert` there is nothing to compare against.");
    if wrong != 0 || singles != 0 || unanswered != 0 || present != 0 {
        1
    } else {
        0
    }
}

pub fn qualified_main(args: &[String]) -> i32 {
    let (library_only, argv) = library_only_from_args(args);
    if argv.first().map(|s| s == "--selftest").unwrap_or(false) {
        return crate::probe_scope::qualified_selftest();
    }
    if argv.is_empty() {
        eprintln!("usage: qualified_call_probe [--library-only] root [limit]");
        return 2;
    }
    let root = resolve_path(Path::new(&argv[0]));
    let limit: usize = argv
        .get(1)
        .and_then(|s| s.parse::<i64>().ok())
        .map(|v| v.max(0) as usize)
        .unwrap_or(0);
    if !root.is_dir() {
        eprintln!("{} is not a directory", root.display());
        return 2;
    }
    println!(
        "  probe scope: {}",
        if library_only {
            "library-only (test/, tests/, test_fixtures/ skipped)"
        } else {
            "all files"
        }
    );
    let (wanted, skipped_sites) = qualified_sites(&root, limit, library_only);
    if wanted.is_empty() {
        eprintln!("no qualified call sites found; nothing to probe");
        return 2;
    }
    let span = if limit == 0 {
        "every site in the tree".to_string()
    } else {
        format!("capped at {limit}")
    };
    println!(
        "  qualified call sites: {} ({span}, from the engine's own call-site scan)",
        wanted.len()
    );
    if library_only {
        println!("  library-only: skipped {skipped_sites} site(s) under test paths");
    }
    let Some(mut client) = Lsp::spawn(&server_bin()) else {
        eprintln!(
            "{} is missing; run `cargo build --release` first",
            server_bin().display()
        );
        return 2;
    };
    client.initialize(&root);
    let mut opened: HashSet<PathBuf> = HashSet::new();
    for site in &wanted {
        if opened.insert(site.path.clone()) {
            client.did_open(&site.path);
        }
    }
    for (n, site) in wanted.iter().enumerate() {
        client.send(&serde_json::json!({
            "jsonrpc": "2.0", "id": 100 + n as i64, "method": "textDocument/definition",
            "params": {"textDocument": {"uri": path_uri(&site.path)},
                       "position": {"line": site.line, "character": site.col}}
        }));
    }
    let expected = wanted.len() + 1;
    client.wait_until(600, |replies, _d| replies.len() >= expected);
    let short = expected.saturating_sub(client.replies.len());
    if short > 0 {
        println!(
            "  TIMED OUT: {} of {expected} replies arrived, {short} missing",
            client.replies.len()
        );
    }
    client.pump_for(std::time::Duration::from_millis(300));
    let scope = scan(&root, library_only);
    let defined: HashSet<String> = scope.modules.keys().cloned().collect();
    let injected_modules = macro_modules(&root, &defined, library_only);
    let mut alias_cache: HashMap<PathBuf, HashMap<String, String>> = HashMap::new();
    let exceptions = load_exceptions();
    let mut resolved: i64 = 0;
    let mut unresolved: i64 = 0;
    let mut wrong: i64 = 0;
    let mut unanswered: i64 = 0;
    let mut here: i64 = 0;
    let mut absent: i64 = 0;
    let mut injected_here: i64 = 0;
    let mut compiler_here: i64 = 0;
    let mut type_here: i64 = 0;
    let mut here_names: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut classified: BTreeMap<String, i64> = BTreeMap::new();
    for (n, site) in wanted.iter().enumerate() {
        if !client.replies.contains_key(&(100 + n as i64)) {
            unanswered += 1;
            continue;
        }
        let result = client
            .replies
            .get(&(100 + n as i64))
            .and_then(|r| r.get("result"))
            .and_then(|r| result_object(r).cloned());
        let Some(result) = result else {
            unresolved += 1;
            let aliases = alias_map_for(&site.path, &mut alias_cache);
            let verdict = classify_qualified(
                &scope,
                &site.path,
                site.line,
                &site.name,
                &site.qualifier,
                site.arity,
                &aliases,
                &injected_modules,
            );
            match verdict {
                "real" => {
                    let symbol = format!("{}.{}", site.qualifier, site.name);
                    let entry = exception_match(
                        &exceptions,
                        "qualified_probe",
                        &root,
                        &site.path,
                        site.line + 1,
                        Some(site.col),
                        Some(&symbol),
                        Some(site.arity),
                        None,
                    );
                    match entry {
                        Some(entry_value) => {
                            *classified.entry(category_of(entry_value)).or_insert(0) += 1;
                        }
                        None => {
                            here += 1;
                            here_names.entry(symbol).or_default().push(format!(
                                "{}:{}:{}/{}",
                                rel_slash(&root, &site.path),
                                site.line + 1,
                                site.col,
                                site.arity
                            ));
                        }
                    }
                }
                "macro" => injected_here += 1,
                "compiler" => compiler_here += 1,
                "type" => type_here += 1,
                _ => absent += 1,
            }
            continue;
        };
        let (where_uri, line_opt, _ch) = loc_parts(&result);
        let target = PathBuf::from(uri_to_path_str(&where_uri));
        let mut ok = false;
        let mut shown = "?".to_string();
        if target.is_file() {
            if let Some(line) = line_opt {
                if line >= 0 {
                    let src = read_lossy(&target).unwrap_or_default();
                    let src_lines: Vec<&str> = src.lines().collect();
                    if (line as usize) < src_lines.len() {
                        shown = src_lines[line as usize].trim().chars().take(56).collect();
                        ok = def_line_name(src_lines[line as usize], true, true)
                            .map(|found| found == site.name)
                            .unwrap_or(false);
                    }
                }
            }
        }
        if ok {
            resolved += 1;
        } else {
            wrong += 1;
            if wrong <= 8 {
                println!(
                    "      WRONG {}.{} at {}:{} -> {:?}",
                    site.qualifier,
                    site.name,
                    rel_slash(&root, &site.path),
                    site.line + 1,
                    shown
                );
            }
        }
    }
    struct QGroup {
        members: Vec<(usize, PathBuf, usize, String, i64)>,
    }
    let mut groups: Vec<QGroup> = Vec::new();
    let mut group_index: HashMap<(String, Option<i64>, String, i64), usize> = HashMap::new();
    for (n, site) in wanted.iter().enumerate() {
        let Some(reply) = client.replies.get(&(100 + n as i64)) else {
            continue;
        };
        let Some(result) = reply.get("result").and_then(|r| result_object(r)) else {
            continue;
        };
        if result.is_null() {
            continue;
        }
        let (uri, line, _ch) = loc_parts(result);
        let key = (uri.clone(), line, site.name.clone(), site.arity);
        let idx = match group_index.get(&key) {
            Some(idx) => *idx,
            None => {
                group_index.insert(key, groups.len());
                groups.push(QGroup {
                    members: Vec::new(),
                });
                groups.len() - 1
            }
        };
        groups[idx].members.push((
            n,
            site.path.clone(),
            site.line,
            site.qualifier.clone(),
            site.col,
        ));
    }
    let multi: Vec<usize> = groups
        .iter()
        .enumerate()
        .filter(|(_i, g)| g.members.len() > 1)
        .map(|(i, _g)| i)
        .collect();
    let ref_base = 100 + wanted.len() as i64;
    let mut probes_list: Vec<(usize, usize)> = Vec::new();
    for &gi in &multi {
        let first = &groups[gi].members[0];
        probes_list.push((first.0, gi));
        client.send(&serde_json::json!({
            "jsonrpc": "2.0", "id": ref_base + first.0 as i64, "method": "textDocument/references",
            "params": {"textDocument": {"uri": path_uri(&first.1)},
                       "position": {"line": first.2, "character": first.4},
                       "context": {"includeDeclaration": false}}
        }));
    }
    if !probes_list.is_empty() {
        let want = probes_list.len() + wanted.len() + 1;
        client.wait_until(600, |replies, _d| replies.len() >= want);
        client.pump_for(std::time::Duration::from_millis(300));
    }
    client.kill();
    let mut siblings: i64 = 0;
    let mut returned: i64 = 0;
    let mut missed: i64 = 0;
    for (n, gi) in &probes_list {
        if !client.replies.contains_key(&(ref_base + *n as i64)) {
            continue;
        }
        let group = &groups[*gi];
        let mut seen: HashSet<(String, Option<i64>, Option<i64>)> = HashSet::new();
        if let Some(reply) = client.replies.get(&(ref_base + *n as i64)) {
            if let Some(items) = reply.get("result").and_then(|v| v.as_array()) {
                for item in items {
                    let uri = item
                        .get("uri")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let (span_uri, line, character) = loc_parts(item);
                    let _ = span_uri;
                    seen.insert((uri_to_path_str(&uri), line, character));
                }
            }
        }
        let probe_site = &group.members[0];
        let here_pos = (
            probe_site.1.to_string_lossy().into_owned(),
            probe_site.2,
            probe_site.4,
        );
        let others: HashSet<(String, usize, i64)> = group
            .members
            .iter()
            .map(|m| (m.1.to_string_lossy().into_owned(), m.2, m.4))
            .filter(|item| item != &here_pos)
            .collect();
        siblings += others.len() as i64;
        let got = others
            .iter()
            .filter(|o| seen.contains(&(o.0.clone(), Some(o.1 as i64), Some(o.2))))
            .count() as i64;
        returned += got;
        missed += others.len() as i64 - got;
    }
    let pct = 100.0 * resolved as f64 / wanted.len() as f64;
    println!("  resolved to a definition of that name: {resolved} ({pct:.1}%)");
    println!("  answered with the wrong definition: {wrong}");
    println!("  no answer: {unresolved}  -- qualifier not a module this corpus defines (external, mostly): {absent}; qualifier IS defined here and the function is macro-generated, needing expansion: {injected_here}; compiler-generated (__info__/module_info/__struct__): {compiler_here}; a type reference, not a call: {type_here}; qualifier defined here and still unresolved (no written def, no generation evidence): {here}");
    let n_classified: i64 = classified.values().sum();
    if n_classified != 0 {
        let by: Vec<String> = classified
            .iter()
            .map(|(c, n)| format!("{c} x{n}"))
            .collect();
        println!(
            "  classified candidate false negatives: {n_classified} (gate_exceptions.json: {})",
            by.join(", ")
        );
    }
    for (k, where_list) in &here_names {
        println!(
            "      UNCLASSIFIED CANDIDATE FALSE NEGATIVE {k} at {}",
            where_list.join(", ")
        );
    }
    if unanswered != 0 {
        println!("  no reply before the deadline, excluded: {unanswered}");
    }
    if !probes_list.is_empty() {
        let pct_sib = if siblings != 0 {
            100.0 * returned as f64 / siblings as f64
        } else {
            0.0
        };
        println!("  closed loop: functions called qualified from 2+ sites: {}; of their {siblings} sibling sites, `references` returned {returned} ({pct_sib:.1}%), missed {missed}", multi.len());
    }
    println!("  The returned definition's *module* is not checked; `compare_compiler` owns that, against Elixir's own compiler.");
    if wrong != 0 || unanswered != 0 || here != 0 || missed != 0 {
        1
    } else {
        0
    }
}
