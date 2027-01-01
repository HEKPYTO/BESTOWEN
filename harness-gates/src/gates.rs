use crate::lsp::{loc_parts, path_uri, result_object, Lsp};
use crate::text::*;
use crate::{
    cli_bin, collect_elixir_files, make_tempdir, read_lossy, require_binary, resolve_path,
    run_capture, self_exe, server_bin,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

type ReferencesCache = HashMap<String, (Vec<String>, Vec<char>, Vec<usize>)>;

fn legal_arity(target: &Target, got: i64) -> bool {
    (target.min_arity..=target.arity).contains(&got)
}

pub fn parse_defmodule_line(line: &str) -> Option<(String, usize)> {
    let b = line.as_bytes();
    let i = skip_ws_bytes(b, 0);
    if !b[i..].starts_with(b"defmodule") {
        return None;
    }
    let after = i + 9;
    if after >= b.len() || !(b[after] == b' ' || b[after] == b'\t') {
        return None;
    }
    parse_module_name(b, skip_ws_bytes(b, after))
}

pub fn parse_module_decl_line(line: &str) -> Option<String> {
    let b = line.as_bytes();
    let i = skip_ws_bytes(b, 0);
    for kw in ["defmodule", "defprotocol", "defimpl"] {
        if b[i..].starts_with(kw.as_bytes()) {
            let after = i + kw.len();
            if after < b.len() && (b[after] == b' ' || b[after] == b'\t') {
                let (name, _e) = parse_module_name(b, skip_ws_bytes(b, after))?;
                return Some(name);
            }
        }
    }
    None
}

pub fn lsp_query(root: &Path, probes: &[Value], method: &str) -> Vec<Option<Value>> {
    let Some(mut client) = Lsp::spawn(&server_bin()) else {
        return Vec::new();
    };
    client.initialize(root);
    let mut asked: Vec<i64> = Vec::new();
    for (i, probe) in probes.iter().enumerate() {
        let rel = probe.get("file").and_then(|v| v.as_str()).unwrap_or("");
        let target = root.join(rel);
        if !target.is_file() {
            continue;
        }
        client.did_open(&target);
        let ident = 100 + i as i64;
        asked.push(ident);
        let params = serde_json::json!({
            "textDocument": {"uri": path_uri(&target)},
            "position": {"line": probe.get("line").and_then(|v| v.as_i64()).unwrap_or(0),
                         "character": probe.get("char").and_then(|v| v.as_i64()).unwrap_or(0)}
        });
        let mut obj =
            serde_json::json!({"jsonrpc": "2.0", "id": ident, "method": method, "params": params});
        if method == "textDocument/references" {
            obj["params"]["context"] = serde_json::json!({"includeDeclaration": true});
        }
        client.send(&obj);
    }
    let want = asked.len() + 1;
    client.wait_until(120, |replies, _d| replies.len() >= want);
    client.pump_for(std::time::Duration::from_millis(300));
    client.kill();
    asked
        .iter()
        .map(|id| client.replies.get(id).cloned())
        .collect()
}

fn spellings_by_line(text: &str, module: &str) -> Vec<HashSet<String>> {
    let mut rows: Vec<HashSet<String>> = Vec::new();
    let mut owner: Option<String> = None;
    let mut top_indent: Option<usize> = None;
    let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
    for line in text.split('\n') {
        let indent = indent_chars(line);
        if let Some((name, _e)) = parse_defmodule_line(line) {
            if top_indent.map(|t| indent <= t).unwrap_or(true) {
                owner = Some(name.clone());
                top_indent = Some(indent);
                seen.entry(name)
                    .or_insert_with(|| HashSet::from([module.to_string()]));
            }
        } else if trimmed_start(line).trim_end() == "end"
            && owner.is_some()
            && top_indent.map(|t| indent == t).unwrap_or(false)
        {
            owner = None;
            top_indent = None;
        }
        let Some(owner_name) = &owner else {
            rows.push(HashSet::new());
            continue;
        };
        if let Some((full, short)) = parse_alias_line(line, true) {
            if full == module {
                let alias =
                    short.unwrap_or_else(|| full.rsplit('.').next().unwrap_or(&full).to_string());
                seen.entry(owner_name.clone())
                    .or_insert_with(|| HashSet::from([module.to_string()]))
                    .insert(alias);
            }
        }
        rows.push(
            seen.get(owner_name)
                .cloned()
                .unwrap_or_else(|| HashSet::from([module.to_string()])),
        );
    }
    rows
}

fn recall_selftest() -> i32 {
    let mut failed = 0i32;
    let root = make_tempdir("recall-").join("p");
    let _ = std::fs::create_dir_all(root.join("lib"));
    let _ = std::fs::write(
        root.join("lib/tool.ex"),
        "defmodule Tool do\n  def run(a, b), do: a\nend\n",
    );
    let caller = "defmodule First do\n  alias Tool, as: T\n  def go(v), do: T.run(v, v)\nend\ndefmodule Second do\n  def go(v), do: T.run(v, v)\nend\n";
    let _ = std::fs::write(root.join("lib/caller.ex"), caller);
    let rows: Vec<&str> = caller.split('\n').collect();
    let col = rows[2].find("T.run(").map(|p| p + 2).unwrap_or(0);
    let sites = root.join("sites.json");
    let _ = std::fs::write(&sites, serde_json::json!({"probes": [{"id": "p", "file": "lib/caller.ex", "line": 2, "char": col, "target": "Tool.run/2"}]}).to_string());
    let run = |root_arg: &Path, sites_arg: &Path| {
        run_capture(
            &self_exe(),
            &[
                "recall_check".to_string(),
                root_arg.to_string_lossy().into_owned(),
                sites_arg.to_string_lossy().into_owned(),
            ],
            None,
            &[],
        )
    };
    if let Some((_rc, out, _err)) = run(&root, &sites) {
        let got = out.trim();
        println!("{got}");
        if !got.contains("found in source: 1") {
            eprintln!("selftest: the alias leaked across modules");
            failed += 1;
        }
    } else {
        failed += 1;
    }
    let nc_root = make_tempdir("recall-nc-").join("nc");
    let _ = std::fs::create_dir_all(nc_root.join("lib"));
    let _ = std::fs::write(
        nc_root.join("lib/tool.ex"),
        "defmodule Tool do\n  def run(a, b), do: a\nend\n",
    );
    let nc = "defmodule Caller do\n  alias Tool, as: T\n  @doc \"\"\"\n  iex> T.run(v, v)\n  \"\"\"\n  def go(v) do\n    # T.run(v, v)\n    x = \"T.run(v, v)\"\n    T.run(v, v)\n  end\nend\n";
    let _ = std::fs::write(nc_root.join("lib/caller.ex"), nc);
    let nc_col = nc
        .split('\n')
        .nth(8)
        .and_then(|l| l.find("T.run("))
        .map(|p| p + 2)
        .unwrap_or(0);
    let nc_sites = root.join("nc_sites.json");
    let _ = std::fs::write(&nc_sites, serde_json::json!({"probes": [{"id": "p", "file": "lib/caller.ex", "line": 8, "char": nc_col, "target": "Tool.run/2"}]}).to_string());
    if let Some((_rc, out, _err)) = run(&nc_root, &nc_sites) {
        let got = out.trim().to_string();
        println!("{got}");
        if !got.contains("found in source: 1") || !got.contains("not reported: 0") {
            eprintln!("selftest: a comment or string call was counted");
            failed += 1;
        }
    } else {
        failed += 1;
    }
    let str_root = make_tempdir("recall-str-").join("p");
    let _ = std::fs::create_dir_all(str_root.join("lib"));
    let _ = std::fs::write(
        str_root.join("lib/tool.ex"),
        "defmodule Tool do\n  def run(a), do: a\nend\n",
    );
    let str_caller = "defmodule Caller do\n  alias Tool, as: T\n  def go do\n    T.run(\"hello, world\")\n    T.run(\"hello\")\n  end\nend\n";
    let _ = std::fs::write(str_root.join("lib/caller.ex"), str_caller);
    let _ = std::fs::write(
        str_root.join("lib/other.ex"),
        "defmodule Other do\n  def gone(a), do: a\nend\n",
    );
    let str_col = str_caller
        .split('\n')
        .nth(3)
        .and_then(|l| l.find("T.run("))
        .map(|p| p + 2)
        .unwrap_or(0);
    let str_sites = str_root.join("str_sites.json");
    let _ = std::fs::write(&str_sites, serde_json::json!({"probes": [{"id": "p", "file": "lib/caller.ex", "line": 3, "char": str_col, "target": "Tool.run/1"}]}).to_string());
    if let Some((rc, out, _err)) = run(&str_root, &str_sites) {
        let got = out.trim().to_string();
        println!("{got}");
        if rc != 0 || !got.contains("found in source: 2") || !got.contains("not reported: 0") {
            eprintln!("selftest: a string argument was not counted as one argument");
            failed += 1;
        }
    } else {
        failed += 1;
    }
    let gone_sites = str_root.join("gone_sites.json");
    let _ = std::fs::write(&gone_sites, serde_json::json!({"probes": [{"id": "p", "file": "lib/other.ex", "line": 1, "char": 6, "target": "Tool.run/1"}]}).to_string());
    if let Some((rc, out, _err)) = run(&str_root, &gone_sites) {
        let got = out.trim().to_string();
        println!("{got}");
        if rc != 1 || !got.contains("found in source: 2") || !got.contains("not reported: 2") {
            eprintln!("selftest: an unreported string call was not counted as missed");
            failed += 1;
        }
    } else {
        failed += 1;
    }
    let kw_root = make_tempdir("recall-kw-").join("p");
    let _ = std::fs::create_dir_all(kw_root.join("lib"));
    let _ = std::fs::write(
        kw_root.join("lib/tool.ex"),
        "defmodule Tool do\n  def run(a, b), do: a\nend\n",
    );
    let kw_caller = "defmodule Caller do\n  alias Tool, as: T\n  def go(v) do\n    T.run(v, k: 1, j: 2)\n    T.run(v > v, v)\n    T.run(\n      v,\n      v)\n  end\nend\n";
    let _ = std::fs::write(kw_root.join("lib/caller.ex"), kw_caller);
    let kw_col = kw_caller
        .split('\n')
        .nth(3)
        .and_then(|l| l.find("T.run("))
        .map(|p| p + 2)
        .unwrap_or(0);
    let kw_sites = kw_root.join("kw_sites.json");
    let _ = std::fs::write(&kw_sites, serde_json::json!({"probes": [{"id": "p", "file": "lib/caller.ex", "line": 3, "char": kw_col, "target": "Tool.run/2"}]}).to_string());
    if let Some((rc, out, _err)) = run(&kw_root, &kw_sites) {
        let got = out.trim().to_string();
        println!("{got}");
        if rc != 0
            || !got.contains("found in source: 3")
            || !got.contains("not reported: 0")
            || !got.contains("unchecked: 0")
        {
            eprintln!(
                "selftest: a keyword, greater-than, or multiline call was not counted as checked"
            );
            failed += 1;
        }
    } else {
        failed += 1;
    }
    let _ = std::fs::remove_dir_all(&kw_root);
    let un_root = make_tempdir("recall-un-").join("p");
    let _ = std::fs::create_dir_all(un_root.join("lib"));
    let _ = std::fs::write(
        un_root.join("lib/tool.ex"),
        "defmodule Tool do\n  def run(a, b), do: a\nend\n",
    );
    let un_caller = "defmodule Caller do\n  alias Tool, as: T\n  def go(v) do\n    T.run(v, v)\n    T.run(v, # nope\n  end\nend\n";
    let _ = std::fs::write(un_root.join("lib/caller.ex"), un_caller);
    let un_col = un_caller
        .split('\n')
        .nth(3)
        .and_then(|l| l.find("T.run("))
        .map(|p| p + 2)
        .unwrap_or(0);
    let un_sites = un_root.join("un_sites.json");
    let _ = std::fs::write(&un_sites, serde_json::json!({"probes": [{"id": "p", "file": "lib/caller.ex", "line": 3, "char": un_col, "target": "Tool.run/2"}]}).to_string());
    if let Some((rc, out, _err)) = run(&un_root, &un_sites) {
        let got = out.trim().to_string();
        println!("{got}");
        if rc != 1 || !got.contains("found in source: 1") || !got.contains("unchecked: 1") {
            eprintln!("selftest: an unreadable qualified call was counted as checked or passed");
            failed += 1;
        }
    } else {
        failed += 1;
    }
    let _ = std::fs::remove_dir_all(&un_root);
    let _ = std::fs::remove_dir_all(&str_root);
    let empty = root.join("empty.json");
    let _ = std::fs::write(&empty, serde_json::json!({"probes": []}).to_string());
    if let Some((rc, _out, err)) = run(&root, &empty) {
        if rc != 2 || !err.contains("found nothing") {
            eprintln!("selftest: an empty corpus exited {rc}, expected 2");
            failed += 1;
        }
    } else {
        failed += 1;
    }
    if failed != 0 {
        eprintln!("selftest: {failed} check(s) failed");
    }
    let _ = std::fs::remove_dir_all(root.parent().unwrap_or(&root));
    let _ = std::fs::remove_dir_all(&nc_root);
    if failed != 0 {
        1
    } else {
        0
    }
}

pub fn recall_main(args: &[String]) -> i32 {
    if args.first().map(|s| s == "--selftest").unwrap_or(false) {
        return recall_selftest();
    }
    if args.len() != 2 {
        eprintln!("usage: recall_check root sites.json");
        return 2;
    }
    let root = resolve_path(Path::new(&args[0]));
    let sites_text = read_lossy(Path::new(&args[1])).unwrap_or_default();
    let sites: Value = serde_json::from_str(&sites_text).unwrap_or(Value::Null);
    let probes: Vec<Value> = sites
        .get("probes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut sources: Vec<(String, String)> = Vec::new();
    for path in collect_elixir_files(&root) {
        let rel = path
            .strip_prefix(&root)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.to_string_lossy().into_owned());
        if let Ok(text) = read_lossy(&path) {
            sources.push((rel, text));
        }
    }
    let mut checked: i64 = 0;
    let mut missed: i64 = 0;
    let mut unchecked: i64 = 0;
    for probe in &probes {
        let Some(target_str) = probe.get("target").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(target) = parse_target(target_str) else {
            continue;
        };
        let module = target.module.as_deref().unwrap_or("");
        let name = target.name.trim_end_matches('?');
        let at = format!(
            "{}:{}:{}",
            probe.get("file").and_then(|v| v.as_str()).unwrap_or(""),
            probe.get("line").and_then(|v| v.as_i64()).unwrap_or(0),
            probe.get("char").and_then(|v| v.as_i64()).unwrap_or(0)
        );
        let Some((rc, stdout, _stderr)) = run_capture(
            &cli_bin(),
            &[
                "references".to_string(),
                root.to_string_lossy().into_owned(),
                at,
                "--json".to_string(),
            ],
            None,
            &[],
        ) else {
            continue;
        };
        if rc != 0 {
            continue;
        }
        let hits: Vec<Value> = serde_json::from_str(&stdout)
            .unwrap_or(Value::Null)
            .as_array()
            .cloned()
            .unwrap_or_default();
        let reported: HashSet<(String, i64)> = hits
            .iter()
            .map(|h| {
                (
                    h.get("file")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    h.get("line").and_then(|v| v.as_i64()).unwrap_or(0),
                )
            })
            .collect();
        for (rel, text) in &sources {
            let clean = strip_typespecs(&code_only(text));
            let rows = spellings_by_line(&clean, module);
            let original: Vec<&str> = text.split('\n').collect();
            let full_chars: Vec<char> = text.chars().collect();
            let mut line_starts: Vec<usize> = Vec::with_capacity(original.len());
            let mut start = 0usize;
            for l in &original {
                line_starts.push(start);
                start += l.chars().count() + 1;
            }
            for (row, line) in clean.split('\n').enumerate() {
                let mut quals: Vec<String> = rows
                    .get(row)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                quals.sort_by_key(|q| std::cmp::Reverse(q.len()));
                if quals.is_empty() {
                    continue;
                }
                let bytes = line.as_bytes();
                let positions: Vec<usize> = line.char_indices().map(|(i, _c)| i).collect();
                let mut pi = 0usize;
                while pi < positions.len() {
                    let pos = positions[pi];
                    pi += 1;
                    let prev_ok = pos == 0 || {
                        let prev = bytes[pos - 1];
                        !(prev.is_ascii_alphanumeric()
                            || prev == b'_'
                            || prev == b'.'
                            || prev == b':')
                    };
                    if !prev_ok {
                        continue;
                    }
                    let mut matched: Option<usize> = None;
                    for qual in &quals {
                        let suffix = format!(".{name}(");
                        if line[pos..].starts_with(qual)
                            && line[pos + qual.len()..].starts_with(&suffix)
                        {
                            matched = Some(pos + qual.len() + name.len() + 1);
                            break;
                        }
                    }
                    let Some(open_at) = matched else { continue };
                    let open_char = line[..open_at].chars().count();
                    let global = line_starts.get(row).copied().unwrap_or(0) + open_char;
                    let got_arity = if global < full_chars.len() {
                        call_arity_chars(&full_chars[global..])
                    } else {
                        None
                    };
                    let Some(got_arity) = got_arity else {
                        unchecked += 1;
                        let shown: String = original
                            .get(row)
                            .map(|l| l.trim().chars().take(64).collect())
                            .unwrap_or_default();
                        println!("  unchecked: {rel}:{row}: {shown}");
                        while pi < positions.len() && positions[pi] <= open_at {
                            pi += 1;
                        }
                        continue;
                    };
                    if !legal_arity(&target, got_arity) {
                        continue;
                    }
                    checked += 1;
                    if !reported.contains(&(rel.clone(), row as i64)) {
                        missed += 1;
                        let shown: String = original
                            .get(row)
                            .map(|l| l.trim().chars().take(64).collect())
                            .unwrap_or_default();
                        println!("  missed: {rel}:{row}: {shown}");
                    }
                    while pi < positions.len() && positions[pi] <= open_at {
                        pi += 1;
                    }
                }
            }
        }
    }
    println!("qualified references found in source: {checked}   not reported: {missed}   unchecked: {unchecked}");
    if checked == 0 {
        eprintln!("found nothing to check; that is not a pass");
        return 2;
    }
    if missed != 0 || unchecked != 0 {
        1
    } else {
        0
    }
}

fn vr_selftest() -> i32 {
    let mut failed = 0i32;
    let qualified = "    assert :ok = Peer.Limits.set(100_000, 50_000)";
    if !contains_call(qualified, "set") {
        eprintln!("selftest: a qualified call is not recognised");
        failed += 1;
    }
    let bang = "    mix_run!(~w(a b), root)";
    let bang_chars: Vec<_> = bang.chars().collect();
    let at = name_offset_chars(&bang_chars, 4);
    if at != 4 || call_arity_chars(&bang_chars[at..]) != Some(2) {
        eprintln!("selftest: a bang name was not read as its own call");
        failed += 1;
    }
    let bits = "frame(6, <<index::32, begin::32, len::32>>)";
    let bits_chars: Vec<_> = bits.chars().collect();
    let frame_at = bits.find("frame").unwrap_or(0) + 5;
    let got = call_arity_chars(&bits_chars[frame_at..]);
    if got != Some(2) {
        eprintln!(
            "selftest: arity of a bitstring argument read as {}, expected 2",
            got.map(|v| v.to_string())
                .unwrap_or_else(|| "None".to_string())
        );
        failed += 1;
    }
    let root = make_tempdir("vr-").join("p");
    let _ = std::fs::create_dir_all(root.join("lib"));
    let _ = std::fs::write(
        root.join("lib/a.ex"),
        "defmodule A do\n  def f(x), do: x\nend\n",
    );
    let sites = root.join("sites.json");
    let _ = std::fs::write(
        &sites,
        serde_json::json!({"probes": [{"id": "p", "file": "lib/a.ex", "line": 1, "char": 2}]})
            .to_string(),
    );
    match run_capture(
        &self_exe(),
        &[
            "verify_references".to_string(),
            root.to_string_lossy().into_owned(),
            sites.to_string_lossy().into_owned(),
        ],
        None,
        &[],
    ) {
        Some((rc, _out, err)) => {
            if rc != 2 || !err.contains("checked nothing") {
                eprintln!("selftest: a vacuous run exited {rc}, expected 2");
                failed += 1;
            }
        }
        None => failed += 1,
    }
    for (text, want) in [
        ("start_link(a, b, c, notify: self(), idle_ms: 20)", 4i64),
        ("run(a, k: 1, j: 2)", 2),
        ("run(k: 1, j: 2)", 1),
        ("connect(host, port, info_hash: hash)", 3),
    ] {
        let chars: Vec<_> = text.chars().collect();
        let got = call_arity_chars(&chars);
        if got != Some(want) {
            eprintln!(
                "selftest: arity of {text} read as {}, expected {want}",
                got.map(|v| v.to_string())
                    .unwrap_or_else(|| "None".to_string())
            );
            failed += 1;
        }
    }
    let target = parse_target("Mod.f/1..2").expect("a defaulted target");
    for got in [0, 1, 2, 3] {
        if legal_arity(&target, got) != (1..=2).contains(&got) {
            eprintln!(
                "selftest: arity {got} was judged wrongly against {}/{}",
                target.min_arity, target.arity
            );
            failed += 1;
        }
    }
    if failed != 0 {
        eprintln!("selftest: {failed} check(s) failed");
    }
    println!("selftest: qualified calls, bitstring and keyword arity, the vacuous guard");
    let _ = std::fs::remove_dir_all(root.parent().unwrap_or(&root));
    if failed != 0 {
        1
    } else {
        0
    }
}

fn lsp_references(root: &Path, probes: &[Value]) -> Vec<Option<Vec<Value>>> {
    let mut out: Vec<Option<Vec<Value>>> = vec![None; probes.len()];
    let Some(mut client) = Lsp::spawn(&server_bin()) else {
        return out;
    };
    client.initialize(root);
    let mut asked: Vec<usize> = Vec::new();
    for (i, probe) in probes.iter().enumerate() {
        let rel = probe.get("file").and_then(|v| v.as_str()).unwrap_or("");
        let target = root.join(rel);
        if !target.is_file() {
            continue;
        }
        client.did_open(&target);
        asked.push(i);
        client.send(&serde_json::json!({
            "jsonrpc": "2.0", "id": 100 + i as i64, "method": "textDocument/references",
            "params": {"textDocument": {"uri": path_uri(&target)},
                       "position": {"line": probe.get("line").and_then(|v| v.as_i64()).unwrap_or(0),
                                    "character": probe.get("char").and_then(|v| v.as_i64()).unwrap_or(0)},
                       "context": {"includeDeclaration": true}}
        }));
    }
    let want = asked.len();
    client.wait_until(120, |replies, _d| {
        replies.keys().filter(|id| **id != 1).count() >= want
    });
    client.pump_for(std::time::Duration::from_millis(300));
    client.kill();
    let root_uri = path_uri(root);
    let prefix_len = root_uri.chars().count() + 1;
    for &i in &asked {
        let Some(reply) = client.replies.get(&(100 + i as i64)) else {
            continue;
        };
        let mut hits = Vec::new();
        if let Some(items) = reply.get("result").and_then(|v| v.as_array()) {
            for loc in items {
                let (uri, line, character) = loc_parts(loc);
                let file = if uri.starts_with(&root_uri) {
                    uri.chars().skip(prefix_len).collect::<String>()
                } else {
                    uri.clone()
                };
                hits.push(serde_json::json!({"file": file, "line": line.unwrap_or(0), "character": character.unwrap_or(0)}));
            }
        }
        out[i] = Some(hits);
    }
    out
}

pub fn verify_references_main(args: &[String]) -> i32 {
    let use_lsp = args.iter().any(|a| a == "--lsp");
    let argv: Vec<String> = args.iter().filter(|a| *a != "--lsp").cloned().collect();
    if argv.first().map(|s| s == "--selftest").unwrap_or(false) {
        return vr_selftest();
    }
    if argv.len() != 2 {
        eprintln!("usage: verify_references root sites.json [--lsp]");
        return 2;
    }
    let root = resolve_path(Path::new(&argv[0]));
    let sites_text = read_lossy(Path::new(&argv[1])).unwrap_or_default();
    let sites: Value = serde_json::from_str(&sites_text).unwrap_or(Value::Null);
    let probes: Vec<Value> = sites
        .get("probes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let lsp_hits = if use_lsp {
        lsp_references(&root, &probes)
    } else {
        Vec::new()
    };
    let mut cache: ReferencesCache = HashMap::new();
    let mut probes_checked: i64 = 0;
    let mut unprobed: i64 = 0;
    let mut bad: i64 = 0;
    let mut skipped: i64 = 0;
    let mut verified: i64 = 0;
    let mut unreadable: i64 = 0;
    for (idx, probe) in probes.iter().enumerate() {
        let hits_opt: Option<Vec<Value>> = if use_lsp {
            lsp_hits.get(idx).cloned().flatten()
        } else {
            let at = format!(
                "{}:{}:{}",
                probe.get("file").and_then(|v| v.as_str()).unwrap_or(""),
                probe.get("line").and_then(|v| v.as_i64()).unwrap_or(0),
                probe.get("char").and_then(|v| v.as_i64()).unwrap_or(0)
            );
            match run_capture(
                &cli_bin(),
                &[
                    "references".to_string(),
                    root.to_string_lossy().into_owned(),
                    at,
                    "--json".to_string(),
                ],
                None,
                &[],
            ) {
                Some((0, stdout, _e)) => Some(
                    serde_json::from_str::<Value>(&stdout)
                        .ok()
                        .and_then(|v| v.as_array().cloned())
                        .unwrap_or_default(),
                ),
                _ => None,
            }
        };
        let Some(hits) = hits_opt else {
            unprobed += 1;
            continue;
        };
        let Some(target_str) = probe.get("target").and_then(|v| v.as_str()) else {
            skipped += 1;
            continue;
        };
        let Some(target) = parse_target(target_str) else {
            bad += 1;
            println!("  unreadable target: {target_str}");
            continue;
        };
        probes_checked += 1;
        let name = target.name.trim_end_matches('?');
        for hit in &hits {
            let file = hit
                .get("file")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let line = hit.get("line").and_then(|v| v.as_i64()).unwrap_or(0);
            let character = hit
                .get("char")
                .or_else(|| hit.get("character"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let (source, full_chars, line_starts) =
                cache.entry(file.clone()).or_insert_with(|| {
                    let p = root.join(&file);
                    let text = if p.is_file() {
                        read_lossy(&p).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let lines: Vec<String> = text.split('\n').map(|s| s.to_string()).collect();
                    let chars: Vec<char> = text.chars().collect();
                    let mut starts: Vec<usize> = Vec::with_capacity(lines.len());
                    let mut start = 0usize;
                    for l in &lines {
                        starts.push(start);
                        start += l.chars().count() + 1;
                    }
                    (lines, chars, starts)
                });
            let text = if line >= 0 && (line as usize) < source.len() {
                source[line as usize].clone()
            } else {
                String::new()
            };
            let char_at = if character > 0 { character as usize } else { 0 };
            let global = line_starts.get(line.max(0) as usize).copied().unwrap_or(0) + char_at;
            let got = if global < full_chars.len() {
                hit_call_arity_chars(full_chars, global, name)
            } else {
                None
            };
            if got.is_none() && !contains_call(&text, name) {
                bad += 1;
                println!(
                    "  not a call to {name}: {file}:{line}:{character}  {}",
                    text.trim().chars().take(60).collect::<String>()
                );
                continue;
            }
            match got {
                Some(g) if !legal_arity(&target, g) => {
                    bad += 1;
                    println!(
                        "  arity {g} outside {}-{}: {file}:{line}:{character}  {}",
                        target.min_arity,
                        target.arity,
                        text.trim().chars().take(60).collect::<String>()
                    );
                }
                None => {
                    unreadable += 1;
                    println!(
                        "  arity unreadable: {file}:{line}:{character}  {}",
                        text.trim().chars().take(60).collect::<String>()
                    );
                }
                Some(_) => verified += 1,
            }
        }
    }
    print!("probes checked: {probes_checked}   unresolved: {unprobed}   no target: {skipped}   unjustified positions: {bad}   references verified: {verified}");
    if unreadable != 0 {
        print!("   arity unreadable: {unreadable}");
    }
    println!();
    if probes_checked == 0 {
        eprintln!("checked nothing: the sites file has no resolvable probes");
        return 2;
    }
    if bad != 0 || unreadable != 0 {
        1
    } else {
        0
    }
}

pub fn enclosing_module(source: &str, at: usize) -> Option<String> {
    let mut stack: Vec<(usize, String)> = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        if idx == at {
            return stack.last().map(|(_i, n)| n.clone());
        }
        if line.trim().is_empty() {
            continue;
        }
        let indent = indent_chars(line);
        while stack
            .last()
            .map(|(ind, _n)| indent <= *ind)
            .unwrap_or(false)
        {
            stack.pop();
        }
        if let Some(name) = parse_module_decl_line(line) {
            let parent = stack.last().map(|(_i, n)| n.clone()).unwrap_or_default();
            let qualified = if parent.is_empty() {
                name
            } else {
                format!("{parent}.{name}")
            };
            stack.push((indent, qualified));
        }
    }
    None
}

const TWO_MODULES: &str = "defmodule First.Mod do\n  def shared(a), do: a\nend\n\ndefmodule Second.Mod do\n  def shared(a), do: a\nend\n";
const CALLER_SRC: &str = "defmodule Caller do\n  def go, do: Second.Mod.shared(1)\nend\n";

fn vd_selftest() -> i32 {
    if !server_bin().exists() {
        eprintln!(
            "{} is missing; build it with cargo build --release",
            server_bin().display()
        );
        return 2;
    }
    let mut failures = 0i32;
    let root = make_tempdir("vd-");
    let _ = std::fs::create_dir_all(root.join("lib"));
    let _ = std::fs::write(root.join("lib/two.ex"), TWO_MODULES);
    let _ = std::fs::write(root.join("lib/call.ex"), CALLER_SRC);
    let col = CALLER_SRC
        .lines()
        .nth(1)
        .and_then(|l| l.find("shared"))
        .unwrap_or(0);
    for (label, target, want_rc) in [
        (
            "the module that actually answered",
            "Second.Mod.shared/1",
            0i32,
        ),
        (
            "a module that shares the file and the signature",
            "First.Mod.shared/1",
            1,
        ),
    ] {
        let sites = root.join("sites.json");
        let _ = std::fs::write(&sites, serde_json::json!({"probes": [{"file": "lib/call.ex", "line": 1, "char": col, "target": target, "id": "p1"}]}).to_string());
        match run_capture(
            &self_exe(),
            &[
                "verify_definition".to_string(),
                root.to_string_lossy().into_owned(),
                sites.to_string_lossy().into_owned(),
            ],
            None,
            &[],
        ) {
            Some((rc, out, _err)) => {
                if rc != want_rc {
                    eprintln!("selftest: {label} exited {rc}, expected {want_rc}\n{out}");
                    failures += 1;
                }
            }
            None => failures += 1,
        }
    }
    println!("selftest: the enclosing-module gate, on a same-file shared signature");
    let _ = std::fs::remove_dir_all(&root);
    if failures != 0 {
        1
    } else {
        0
    }
}

pub fn verify_definition_main(args: &[String]) -> i32 {
    if args.first().map(|s| s == "--selftest").unwrap_or(false) {
        return vd_selftest();
    }
    if args.len() != 2 {
        eprintln!("usage: verify_definition root sites.json");
        return 2;
    }
    let given: Vec<&str> = args[0].split(':').filter(|p| !p.is_empty()).collect();
    if given.is_empty() || !Path::new(&args[1]).is_file() {
        println!("no corpus and probe file; skipping the definition check");
        return 0;
    }
    let root = resolve_path(Path::new(given[0]));
    let sites_text = read_lossy(Path::new(&args[1])).unwrap_or_default();
    let sites: Value = serde_json::from_str(&sites_text).unwrap_or(Value::Null);
    let probes: Vec<Value> = sites
        .get("probes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if !root.exists() || probes.is_empty() {
        eprintln!("no probes to check; the sites file is empty or missing");
        return 2;
    }
    let answers = lsp_query(&root, &probes, "textDocument/definition");
    if answers.len() != probes.len() {
        eprintln!("asked {} probes and got {}", probes.len(), answers.len());
    }
    let mut checked: i64 = 0;
    let mut unresolved: i64 = 0;
    let mut wrong: i64 = 0;
    for (probe, reply) in probes.iter().zip(answers.iter()) {
        let result_val = reply
            .as_ref()
            .and_then(|r| r.get("result"))
            .and_then(|r| result_object(r).cloned());
        let Some(result) = result_val else {
            unresolved += 1;
            continue;
        };
        checked += 1;
        let (where_uri, line_opt, _ch) = loc_parts(&result);
        let Some(line) = line_opt else {
            wrong += 1;
            eprintln!("  answer has no location: {result}");
            continue;
        };
        if where_uri.is_empty() {
            wrong += 1;
            eprintln!("  answer has no location: {result}");
            continue;
        }
        let path_str = crate::lsp::uri_to_path_str(&where_uri);
        let path = PathBuf::from(&path_str);
        if !path.is_file() {
            wrong += 1;
            println!(
                "  {}: definition points at a missing file {where_uri}",
                probe.get("file").and_then(|v| v.as_str()).unwrap_or("")
            );
            continue;
        }
        let source = read_lossy(&path).unwrap_or_default();
        let src_lines: Vec<&str> = source.lines().collect();
        if line < 0 || (line as usize) >= src_lines.len() {
            wrong += 1;
            println!(
                "  {}: definition line {line} is past the end",
                probe.get("file").and_then(|v| v.as_str()).unwrap_or("")
            );
            continue;
        }
        let def_line = src_lines[line as usize];
        let found = def_line_name(def_line, false, false);
        let Some(found_name) = found else {
            wrong += 1;
            println!(
                "  {}: resolved to {}:{} which is not a definition: {:?}",
                probe.get("file").and_then(|v| v.as_str()).unwrap_or(""),
                path.file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                line + 1,
                def_line.trim().chars().take(60).collect::<String>()
            );
            continue;
        };
        let target_str = probe.get("target").and_then(|v| v.as_str()).unwrap_or("");
        let Some(target) = parse_target(target_str) else {
            continue;
        };
        let name = target.name.as_str();
        let arity = target.arity;
        if found_name != name {
            wrong += 1;
            println!(
                "  {}: asked for {name} and got {found_name} at {}:{}",
                probe.get("file").and_then(|v| v.as_str()).unwrap_or(""),
                path.file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                line + 1
            );
        } else if let Some(module_name) = &target.module {
            let enclosing = enclosing_module(&source, line as usize);
            if enclosing.as_ref() != Some(module_name) {
                wrong += 1;
                println!(
                    "  {}: asked for {module_name}.{name}/{arity} and got {}:{}, inside {}",
                    probe.get("file").and_then(|v| v.as_str()).unwrap_or(""),
                    path.file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    line + 1,
                    enclosing.unwrap_or_else(|| "None".to_string())
                );
            }
        }
    }
    println!("probes: {}   resolved: {checked}   unresolved: {unresolved}   pointing at a non-definition: {wrong}", probes.len());
    if checked == 0 {
        eprintln!("nothing resolved, so nothing was checked");
        return 2;
    }
    if unresolved != 0 {
        eprintln!("{unresolved} probe(s) did not resolve; every one of them resolved when the probe list was generated");
        return 1;
    }
    if wrong != 0 {
        1
    } else {
        0
    }
}

pub fn verify_hover_main(args: &[String]) -> i32 {
    if !require_binary(&server_bin()) {
        return 2;
    }
    if args.len() != 2 {
        eprintln!("usage: verify_hover root sites.json");
        return 2;
    }
    let given: Vec<&str> = args[0].split(':').filter(|p| !p.is_empty()).collect();
    if given.is_empty() || !Path::new(&args[1]).is_file() {
        println!("no corpus and probe file; skipping the hover check");
        return 0;
    }
    let root = resolve_path(Path::new(given[0]));
    let sites_text = read_lossy(Path::new(&args[1])).unwrap_or_default();
    let sites: Value = serde_json::from_str(&sites_text).unwrap_or(Value::Null);
    let probes: Vec<Value> = sites
        .get("probes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if probes.is_empty() {
        println!("the probe file has no probes; skipping");
        return 0;
    }
    let answers = lsp_query(&root, &probes, "textDocument/hover");
    let mut checked: i64 = 0;
    let mut unanswered: i64 = 0;
    let mut wrong: i64 = 0;
    for (probe, reply) in probes.iter().zip(answers.iter()) {
        let mut text = String::new();
        if let Some(result) = reply.as_ref().and_then(|r| r.get("result")) {
            if let Some(contents) = result.get("contents") {
                if let Some(v) = contents.as_str() {
                    text = v.to_string();
                } else if let Some(v) = contents.get("value").and_then(|x| x.as_str()) {
                    text = v.to_string();
                }
            }
        }
        if text.is_empty() {
            unanswered += 1;
            continue;
        }
        checked += 1;
        let target_str = probe.get("target").and_then(|v| v.as_str()).unwrap_or("");
        let Some(target) = parse_target(target_str) else {
            continue;
        };
        let first = text.lines().next().unwrap_or("");
        let got = parse_target(first);
        match got {
            None => {
                wrong += 1;
                println!(
                    "  {}: hover card has no signature: {:?}",
                    probe.get("file").and_then(|v| v.as_str()).unwrap_or(""),
                    first.chars().take(60).collect::<String>()
                );
            }
            Some(got) => {
                if got.name != target.name || got.arity != target.arity {
                    wrong += 1;
                    println!(
                        "  {}: asked for {}/{}, hover says {}/{}",
                        probe.get("file").and_then(|v| v.as_str()).unwrap_or(""),
                        target.name,
                        target.arity,
                        got.name,
                        got.arity
                    );
                } else if let Some(module_name) = &target.module {
                    if got.module.as_ref() != Some(module_name) {
                        wrong += 1;
                        println!(
                            "  {}: asked for {}.{}/{} , hover card names {}",
                            probe.get("file").and_then(|v| v.as_str()).unwrap_or(""),
                            module_name,
                            target.name,
                            target.arity,
                            got.module.unwrap_or_else(|| "None".to_string())
                        );
                    }
                }
            }
        }
    }
    println!("probes: {}   with a card: {checked}   no card: {unanswered}   naming the wrong function: {wrong}", probes.len());
    if checked == 0 {
        eprintln!("nothing produced a card, so nothing was checked");
        return 2;
    }
    if unanswered != 0 {
        eprintln!("{unanswered} probe(s) produced no card; every one of them resolved when the probe list was generated");
        return 1;
    }
    if wrong != 0 {
        1
    } else {
        0
    }
}
