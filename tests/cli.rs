use std::process::Command;

const FIXTURE: &str = "\
defmodule Helper do
  def run(x), do: x
end

defmodule Other do
  def present(x), do: x
end

defmodule Caller do
  def go do
    # line 12
    Helper.run(1)
    # line 14
    Other.missing(2)
  end
end
";

const UNICODE_FIXTURE: &str = "\
defmodule Other do
  def present(x), do: x
end

defmodule Caller do
  def go(x), do: \"héllo\" <> Other.missing(x)
end
";

fn fixture() -> (std::path::PathBuf, std::path::PathBuf) {
    fixture_with(FIXTURE)
}

fn fixture_with(source: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "bestowen-cli-position-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("lib")).expect("create the fixture root");
    let file = root.join("lib/x.ex");
    std::fs::write(&file, source).expect("write the fixture");
    (root, file)
}

#[test]
fn a_finding_is_published_on_the_line_the_call_is_on() {
    let (root, file) = fixture();
    let out = Command::new(env!("CARGO_BIN_EXE_bestowen-cli"))
        .arg("check")
        .arg(&root)
        .arg("--format")
        .arg("json")
        .output()
        .expect("run bestowen-cli check");

    let text = String::from_utf8_lossy(&out.stdout);
    let findings: Vec<serde_json::Value> = serde_json::from_str(text.trim()).unwrap_or_else(|e| {
        panic!("check --format json did not emit JSON: {e}\n{text}");
    });

    let missing: Vec<_> = findings
        .iter()
        .filter(|f| {
            f["message"]
                .as_str()
                .unwrap_or_default()
                .contains("missing/1")
        })
        .collect();
    assert_eq!(missing.len(), 1, "expected exactly one finding: {text}");

    let line = missing[0]["line"].as_u64().expect("a line number");
    let source = std::fs::read_to_string(&file).expect("read the fixture back");
    let reported = source.lines().nth(line as usize - 1).unwrap_or("");
    assert!(
        reported.contains("Other.missing(2)"),
        "the finding claims line {line}, which reads {reported:?}; \
         `LineIndex::line_col` is 1-based and so is this output, so adding one \
         here points at the line below the call"
    );
}

#[test]
fn the_text_form_agrees_with_the_json_form() {
    let (root, _) = fixture();
    let run = |format: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_bestowen-cli"))
            .arg("check")
            .arg(&root)
            .arg("--format")
            .arg(format)
            .output()
            .expect("run bestowen-cli check");
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    let text = run("text");
    assert!(
        text.contains(":14:11:"),
        "the text form should carry line 14 column 11, got {text}"
    );
    let json = run("json");
    assert!(
        json.contains("\"line\": 14"),
        "the two forms should agree, json says {json}"
    );
}

#[test]
fn a_finding_publishes_a_character_column() {
    let (root, file) = fixture_with(UNICODE_FIXTURE);
    let out = Command::new(env!("CARGO_BIN_EXE_bestowen-cli"))
        .arg("check")
        .arg(&root)
        .arg("--format")
        .arg("json")
        .output()
        .expect("run bestowen-cli check");

    let text = String::from_utf8_lossy(&out.stdout);
    let findings: Vec<serde_json::Value> = serde_json::from_str(text.trim()).unwrap_or_else(|e| {
        panic!("check --format json did not emit JSON: {e}\n{text}");
    });
    let missing: Vec<_> = findings
        .iter()
        .filter(|f| {
            f["message"]
                .as_str()
                .unwrap_or_default()
                .contains("missing/1")
        })
        .collect();
    assert_eq!(missing.len(), 1, "expected exactly one finding: {text}");

    let source = std::fs::read_to_string(&file).expect("read the fixture back");
    let line = missing[0]["line"].as_u64().expect("a line number") as usize;
    let reported = source.lines().nth(line - 1).expect("the reported line");
    let at = reported
        .find("missing")
        .expect("the call the finding names");
    let characters = reported[..at].chars().count() as u64 + 1;
    let bytes = at as u64 + 1;
    assert_ne!(
        characters, bytes,
        "the fixture must separate the two units: {reported:?}"
    );
    assert_eq!(
        missing[0]["column"].as_u64(),
        Some(characters),
        "the column counts characters, not bytes: {text}"
    );
}

#[test]
fn a_file_that_does_not_parse_is_reported() {
    let (root, _) = fixture();
    let broken = root.join("lib/broken.ex");
    std::fs::write(&broken, "defmodule Broken do\n  def f(\n").expect("write the broken file");

    let run = |format: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_bestowen-cli"))
            .arg("check")
            .arg(&root)
            .arg("--format")
            .arg(format)
            .output()
            .expect("run bestowen-cli check");
        String::from_utf8_lossy(&out.stdout).to_string()
    };

    let json = run("json");
    let findings: Vec<serde_json::Value> = serde_json::from_str(json.trim())
        .unwrap_or_else(|e| panic!("check --format json did not emit JSON: {e}\n{json}"));
    let for_broken: Vec<_> = findings
        .iter()
        .filter(|f| {
            f["file"]
                .as_str()
                .unwrap_or_default()
                .ends_with("broken.ex")
        })
        .collect();
    assert!(
        !for_broken.is_empty(),
        "the parse error is a finding for the file that has it: {findings:?}"
    );

    let sarif = run("sarif");
    let log: serde_json::Value = serde_json::from_str(sarif.trim())
        .unwrap_or_else(|e| panic!("check --format sarif did not emit JSON: {e}\n{sarif}"));
    let results = log["runs"][0]["results"].as_array().expect("sarif results");
    assert!(
        results.iter().any(|r| {
            r["locations"][0]["physicalLocation"]["artifactLocation"]["uri"]
                .as_str()
                .unwrap_or_default()
                .ends_with("broken.ex")
        }),
        "the SARIF log carries a finding for the broken file: {sarif}"
    );
}

#[test]
fn the_index_reports_the_files_that_did_not_parse() {
    let (root, _) = fixture();
    let broken = root.join("lib/broken.ex");
    std::fs::write(&broken, "defmodule Broken do\n  def f(\n").expect("write the broken file");

    let out = Command::new(env!("CARGO_BIN_EXE_bestowen-cli"))
        .arg("index")
        .arg(&root)
        .arg("--json")
        .output()
        .expect("run bestowen-cli index");
    let text = String::from_utf8_lossy(&out.stdout);
    let value: serde_json::Value = serde_json::from_str(text.trim())
        .unwrap_or_else(|e| panic!("index --json did not emit JSON: {e}\n{text}"));
    let errors = value["parse_errors"]
        .as_array()
        .expect("the index names the files it could not parse");
    assert!(
        errors.iter().any(|e| e["file"]
            .as_str()
            .unwrap_or_default()
            .ends_with("broken.ex")),
        "the broken file is named: {errors:?}"
    );

    let out = Command::new(env!("CARGO_BIN_EXE_bestowen-cli"))
        .arg("index")
        .arg(&root)
        .output()
        .expect("run bestowen-cli index");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("broken.ex"),
        "the text form names the broken file: {text}"
    );
}

#[test]
fn references_on_a_definition_name_answer() {
    let (root, _) = fixture();
    let out = Command::new(env!("CARGO_BIN_EXE_bestowen-cli"))
        .arg("references")
        .arg(&root)
        .arg("lib/x.ex:1:6")
        .output()
        .expect("run bestowen-cli references");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("lib/x.ex:11:11"),
        "the one call of `Helper.run/1` is at 11:11, got {text}"
    );
}

#[test]
fn an_oversized_file_is_refused_by_name_and_the_rest_of_the_tree_is_indexed() {
    let (root, _) = fixture();
    let big = root.join("lib/big.ex");
    std::fs::write(&big, vec![b'a'; 4 * 1024 * 1024 + 1]).expect("write the oversized file");
    let out = Command::new(env!("CARGO_BIN_EXE_bestowen-cli"))
        .arg("index")
        .arg(&root)
        .arg("--json")
        .output()
        .expect("run bestowen-cli index");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "index must still succeed: {text} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_str(text.trim())
        .unwrap_or_else(|e| panic!("index --json did not emit JSON: {e}\n{text}"));
    assert_eq!(
        value["files"].as_u64(),
        Some(1),
        "only the normal file is collected: {text}"
    );
    let refused = value["refused"].as_array().expect("refused entries");
    assert!(
        refused.iter().any(
            |r| r["link"].as_str().unwrap_or_default().ends_with("big.ex")
                && r["reason"] == "file too large"
        ),
        "the oversized file is refused by name with its reason: {refused:?}"
    );
    let table = value["table"].as_array().expect("the indexed modules");
    assert!(
        table
            .iter()
            .any(|m| m["file"].as_str().unwrap_or_default().ends_with("x.ex")),
        "the normal file is still indexed: {table:?}"
    );
    assert!(
        !table
            .iter()
            .any(|m| m["file"].as_str().unwrap_or_default().ends_with("big.ex")),
        "the oversized file is not indexed: {table:?}"
    );
}
#[test]
fn help_prints_usage_and_exits_successfully() {
    let long = Command::new(env!("CARGO_BIN_EXE_bestowen"))
        .arg("--help")
        .output()
        .expect("run bestowen --help");
    assert!(
        long.status.success(),
        "bestowen --help must succeed: {}",
        String::from_utf8_lossy(&long.stderr)
    );
    let long_text = String::from_utf8_lossy(&long.stdout);
    assert!(
        long_text.contains("--stdio"),
        "help names --stdio: {long_text}"
    );
    assert!(
        long_text.contains("--version"),
        "help names --version: {long_text}"
    );

    let short = Command::new(env!("CARGO_BIN_EXE_bestowen"))
        .arg("-h")
        .output()
        .expect("run bestowen -h");
    assert!(
        short.status.success(),
        "bestowen -h must succeed: {}",
        String::from_utf8_lossy(&short.stderr)
    );
    let short_text = String::from_utf8_lossy(&short.stdout);
    assert!(
        short_text.contains("--stdio"),
        "help names --stdio: {short_text}"
    );
    assert!(
        short_text.contains("--version"),
        "help names --version: {short_text}"
    );
}
