use crate::benchmark::benchmark_main;
use crate::capture::capture_main;
use crate::client::{IdMode, Server};
use crate::proc;
use crate::stats::{bootstrap_ci, median};
use serde_json::Value;
use std::path::PathBuf;

fn check(condition: bool, message: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message.to_string())
    }
}

pub(crate) fn selftest_main() -> Result<i32, String> {
    let base = std::env::temp_dir().join(format!("bestowen-bench-selftest-{}", std::process::id()));
    if base.exists() {
        let _ = std::fs::remove_dir_all(&base);
    }
    let corpus = base.join("corpus");
    let lib = corpus.join("lib");
    std::fs::create_dir_all(&lib).map_err(|e| format!("cannot create {}: {e}", lib.display()))?;
    let content =
        "defmodule Mathy do\n  def add(a, b), do: a + b\n  def run(x) do\n    add(x, 1)\n  end\nend\n";
    let mathy = lib.join("mathy.ex");
    std::fs::write(&mathy, content).map_err(|e| e.to_string())?;
    let lines: Vec<&str> = content.split('\n').collect();
    let call_char = lines[3].find("add(").ok_or("fixture call missing")? as u64;
    let def_char = lines[1].find("add").ok_or("fixture definition missing")? as u64;
    let sites_path = base.join("sites.json");
    let sites_json = serde_json::json!({
        "probes": [
            {"id": "local/add", "file": "lib/mathy.ex", "line": 3, "char": call_char},
        ],
        "definitions": [
            {"id": "def/add", "file": "lib/mathy.ex", "line": 1, "char": def_char},
        ],
    });
    std::fs::write(
        &sites_path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&sites_json).map_err(|e| e.to_string())?
        ),
    )
    .map_err(|e| e.to_string())?;
    let exe: PathBuf = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_text = exe.display().to_string();
    let server = Server::spawn(
        &[exe_text.clone(), "fake-lsp".to_string()],
        &base.join("fake.log"),
        1,
        IdMode::IntOffset,
    )?;
    let client_run = (|| -> Result<(), String> {
        let initialized = server.initialize(&corpus, std::slice::from_ref(&mathy))?;
        check(
            initialized.pointer("/result/capabilities/referencesProvider")
                == Some(&Value::Bool(true)),
            "fake initialize missing referencesProvider",
        )?;
        let definition = server.definition(&corpus, "lib/mathy.ex", 3, call_char, 10.0)?;
        check(
            definition
                .pointer("/0/uri")
                .and_then(Value::as_str)
                .is_some_and(|uri| uri.contains("mathy.ex")),
            "fake definition missing location",
        )?;
        let hover = server.hover(&corpus, "lib/mathy.ex", 3, call_char, 10.0)?;
        check(
            hover.pointer("/contents/value").and_then(Value::as_str) == Some("fake hover"),
            "fake hover missing contents",
        )?;
        let symbols = server.document_symbol(&corpus, "lib/mathy.ex", 10.0)?;
        check(
            symbols.pointer("/0/name").and_then(Value::as_str) == Some("Fake"),
            "fake documentSymbol missing Fake",
        )?;
        let references = server.references(&corpus, "lib/mathy.ex", 3, call_char, 10.0)?;
        check(
            references.as_ref().is_some_and(|hits| hits.len() == 1),
            "fake references missing hit",
        )?;
        let rss = proc::rss_kb(server.pid());
        check(
            rss.is_some_and(|value| value > 0),
            "fake server RSS missing",
        )?;
        Ok(())
    })();
    server.kill();
    client_run?;
    println!("selftest client ok");
    let ci_first = bootstrap_ci(&[1.0, 2.0, 3.0, 10.0], 0.95, 2000, 1729);
    let ci_second = bootstrap_ci(&[1.0, 2.0, 3.0, 10.0], 0.95, 2000, 1729);
    check(
        ci_first == Some((1.0, 10.0)),
        "bootstrap CI differs from reference",
    )?;
    check(
        ci_first.is_some() && ci_first == ci_second,
        "bootstrap CI not deterministic",
    )?;
    check(median(&[3.0, 1.0, 2.0]) == Some(2.0), "median wrong")?;
    if let Some((lower, upper)) = ci_first {
        println!("selftest bootstrap ok: [{lower}, {upper}]");
    }
    let bench_out = base.join("lsp.json");
    let bench_logs = base.join("logs");
    let bench_code = benchmark_main(&[
        "--tool".to_string(),
        format!("fake=\"{exe_text}\" fake-lsp"),
        "--corpus".to_string(),
        corpus.display().to_string(),
        "--probes".to_string(),
        "30".to_string(),
        "--cold-rounds".to_string(),
        "2".to_string(),
        "--warm-repeats".to_string(),
        "2".to_string(),
        "--timeout".to_string(),
        "60".to_string(),
        "--logs".to_string(),
        bench_logs.display().to_string(),
        "--out".to_string(),
        bench_out.display().to_string(),
        "--bootstrap".to_string(),
        "200".to_string(),
        "--confidence".to_string(),
        "0.95".to_string(),
        "--concurrent-clients".to_string(),
        "4".to_string(),
        "--concurrent-repeats".to_string(),
        "2".to_string(),
    ])?;
    check(bench_code == 0, "benchmark selftest exit nonzero")?;
    let report_text = std::fs::read_to_string(&bench_out).map_err(|e| e.to_string())?;
    let report: Value = serde_json::from_str(&report_text).map_err(|e| e.to_string())?;
    let fake = report
        .pointer("/corpora/0/tools/fake")
        .ok_or("benchmark report missing fake tool")?;
    check(
        fake.get("asked").and_then(Value::as_u64) == Some(2),
        "benchmark asked count wrong",
    )?;
    check(
        fake.get("answered").and_then(Value::as_u64) == Some(2),
        "benchmark answered count wrong",
    )?;
    check(
        fake.get("cold_ms")
            .and_then(Value::as_array)
            .is_some_and(|items| items.len() == 2),
        "benchmark cold count wrong",
    )?;
    check(
        fake.get("warm_p95_ms").and_then(Value::as_f64).is_some(),
        "benchmark warm_p95_ms missing",
    )?;
    check(
        fake.get("peak_rss_kb")
            .and_then(Value::as_u64)
            .is_some_and(|value| value > 0),
        "benchmark peak_rss_kb missing",
    )?;
    check(
        fake.get("cpu_time_s").and_then(Value::as_f64).is_some(),
        "benchmark cpu_time_s missing",
    )?;
    let concurrent = fake
        .get("concurrent")
        .ok_or("benchmark concurrent missing")?;
    check(
        concurrent.get("clients").and_then(Value::as_u64) == Some(4),
        "benchmark concurrent client count wrong",
    )?;
    check(
        concurrent.get("errors").and_then(Value::as_u64) == Some(0),
        "benchmark concurrent errors wrong",
    )?;
    let per_client = concurrent
        .get("per_client")
        .and_then(Value::as_array)
        .ok_or("benchmark concurrent per_client missing")?;
    check(
        per_client.len() == 4,
        "benchmark concurrent per_client count wrong",
    )?;
    for client in per_client {
        check(
            client.get("errors").and_then(Value::as_u64) == Some(0),
            "benchmark concurrent client errors wrong",
        )?;
        check(
            client.get("p95_ms").and_then(Value::as_f64).is_some(),
            "benchmark concurrent client p95 missing",
        )?;
        check(
            client.get("answered").and_then(Value::as_u64) == Some(2),
            "benchmark concurrent client answered count wrong",
        )?;
    }
    println!("selftest concurrent ok");
    check(
        report.get("wins").and_then(Value::as_u64) == Some(0),
        "benchmark wins wrong",
    )?;
    println!("selftest benchmark ok");
    for (mode, strict, expect_code, field, expect_value) in [
        ("empty", false, 0, "empty", 2u64),
        ("null", false, 0, "null", 2u64),
        ("null", true, 1, "null", 2u64),
        ("error", false, 1, "errors", 1u64),
        ("empty", true, 1, "empty", 2u64),
        ("error", true, 1, "errors", 1u64),
    ] {
        std::env::set_var("FAKE_REFS_MODE", mode);
        let out = base.join(format!("{mode}-{strict}.json"));
        let mut args = vec![
            "--tool".to_string(),
            format!("fake=\"{exe_text}\" fake-lsp"),
            "--corpus".to_string(),
            corpus.display().to_string(),
            "--cold-rounds".to_string(),
            "1".to_string(),
            "--warm-repeats".to_string(),
            "2".to_string(),
            "--timeout".to_string(),
            "60".to_string(),
            "--logs".to_string(),
            base.join(format!("{mode}-{strict}-logs"))
                .display()
                .to_string(),
            "--out".to_string(),
            out.display().to_string(),
            "--bootstrap".to_string(),
            "10".to_string(),
        ];
        if strict {
            args.push("--strict-answers".to_string());
        }
        let code = benchmark_main(&args)?;
        std::env::remove_var("FAKE_REFS_MODE");
        check(
            code == expect_code,
            &format!("benchmark {mode} strict={strict} exit wrong"),
        )?;
        let text = std::fs::read_to_string(&out).map_err(|e| e.to_string())?;
        let counter_report: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let counter_fake = counter_report
            .pointer("/corpora/0/tools/fake")
            .ok_or("counter benchmark report missing fake tool")?;
        check(
            counter_fake.get(field).and_then(Value::as_u64) == Some(expect_value),
            &format!("benchmark {mode} {field} counter wrong"),
        )?;
        println!("selftest {mode} strict={strict} ok");
    }
    std::env::set_var("FAKE_REFS_MODE", "die-after-first");
    let fail_state = base.join("fail-state.txt");
    std::env::set_var("FAKE_FAIL_STATE", &fail_state);
    let die_out = base.join("die-lsp.json");
    let die_code = benchmark_main(&[
        "--tool".to_string(),
        format!("fake=\"{exe_text}\" fake-lsp"),
        "--corpus".to_string(),
        corpus.display().to_string(),
        "--cold-rounds".to_string(),
        "2".to_string(),
        "--warm-repeats".to_string(),
        "2".to_string(),
        "--timeout".to_string(),
        "60".to_string(),
        "--logs".to_string(),
        base.join("die-logs").display().to_string(),
        "--out".to_string(),
        die_out.display().to_string(),
        "--bootstrap".to_string(),
        "10".to_string(),
    ])?;
    std::env::remove_var("FAKE_REFS_MODE");
    std::env::remove_var("FAKE_FAIL_STATE");
    check(
        die_code == 1,
        "benchmark die-after-first run must exit nonzero",
    )?;
    let die_text = std::fs::read_to_string(&die_out).map_err(|e| e.to_string())?;
    let die_report: Value = serde_json::from_str(&die_text).map_err(|e| e.to_string())?;
    let die_fake = die_report
        .pointer("/corpora/0/tools/fake")
        .ok_or("die benchmark report missing fake tool")?;
    check(
        die_fake.get("errors").and_then(Value::as_u64) == Some(0),
        "benchmark die-after-first counted errors must stay zero",
    )?;
    check(
        die_fake
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty()),
        "benchmark die-after-first record.error missing",
    )?;
    println!("selftest die-after-first ok");
    let oracle_path = base.join("oracle.json");
    let capture_code = capture_main(&[
        "--expert".to_string(),
        exe_text.clone(),
        "--bestowen".to_string(),
        exe_text.clone(),
        "--fixture".to_string(),
        corpus.display().to_string(),
        "--sites".to_string(),
        sites_path.display().to_string(),
        "--out".to_string(),
        oracle_path.display().to_string(),
        "--tries".to_string(),
        "5".to_string(),
        "--timeout".to_string(),
        "15".to_string(),
    ])?;
    check(capture_code == 0, "capture selftest exit nonzero")?;
    let oracle_text = std::fs::read_to_string(&oracle_path).map_err(|e| e.to_string())?;
    let oracle: Value = serde_json::from_str(&oracle_text).map_err(|e| e.to_string())?;
    check(
        oracle.get("expert_version").and_then(Value::as_str) == Some("bestowen-bench 0.1.0"),
        "capture oracle version wrong",
    )?;
    let results = oracle
        .get("results")
        .and_then(Value::as_array)
        .ok_or("capture oracle missing results")?;
    check(results.len() == 2, "capture oracle result count wrong")?;
    check(
        results[0].get("expert") == results[0].get("bestowen"),
        "capture oracle sides disagree",
    )?;
    check(
        results[0]
            .get("expert")
            .and_then(Value::as_array)
            .is_some_and(|items| items.len() == 1),
        "capture oracle probe missing hit",
    )?;
    println!("selftest capture ok");
    let _ = std::fs::remove_dir_all(&base);
    println!("selftest ok");
    Ok(0)
}
