//! End-to-end tests of the batch binary.
//!
//! `bestowen-cli check` publishes SARIF 2.1.0 and a JSON form that CI consumes.
//! Both were emitting `line_col`'s already-1-based line plus one more, so every
//! published finding sat on the line *below* the call it named -- an editor
//! squiggle under `end`, a PR annotation on the wrong row. Nothing else caught
//! it: the counts were right and the messages named the right function, and the
//! corpus test asserts against the semantic layer, which was always right.
//!
//! So this drives the binary. The check has to be here, at the emission.

use std::process::Command;

/// A call on line 14 naming a function that does not exist.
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

/// A finding on a line that holds a multi-byte character before it.
///
/// The column the CLI publishes is the unit an editor reads, which is a
/// character count. A byte count puts the squiggle on the wrong character of
/// the line, and the line before the call here is one byte longer than it is
/// characters wide.
const UNICODE_FIXTURE: &str = "\
defmodule Other do
  def present(x), do: x
end

defmodule Caller do
  def go(x), do: \"héllo\" <> Other.missing(x)
end
";

/// Write the fixture to a temp directory of its own, and hand back the file
/// and the root.
///
/// One directory per call. A shared fixed path made this race: `cargo test`
/// runs the two tests in parallel, and one test's `remove_dir_all` landed
/// between the other's `create_dir_all` and `write`, so the suite failed
/// intermittently with "create the fixture root: No such file or directory".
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

/// A finding is published on the character the user sees.
///
/// The published column counts characters. The line below holds a multi-byte
/// character before the call, so the byte count and the character count of
/// the call differ by one, and only one of them is the character the finding
/// names.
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

/// A file that does not parse is a finding, not a file with no findings.
///
/// The CLI counted the parse errors it found and then threw the count away.
/// The log carried no result for the broken file and only the exit code said
/// anything, so a file that does not parse looked exactly like a file with
/// nothing wrong, and nothing named the file that was broken.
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

/// The index names the files it could not read.
///
/// The index counted the files that did not parse and threw the count away,
/// so a file that does not parse looked exactly like a file with nothing
/// wrong in it -- while the modules it holds were missing from the table the
/// same command printed. `check` reports the same defect, so the index has to
/// answer the same question about the same file.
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

    // The text form says it too.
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

/// A cursor on a definition's own name answers.
///
/// `references` read the cursor as a call, and a `def` name is not one, so the
/// CLI answered nothing there. It now resolves the definition the cursor names
/// and prints the call sites of that function.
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
