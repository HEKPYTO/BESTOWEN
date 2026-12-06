//! Roadmap 3.8: `check` emits SARIF 2.1.0.
//!
//! The bar is that the log *validates against the SARIF 2.1.0 schema*, not
//! merely that it is JSON with the right keys. This test pins the invariants
//! the schema requires, so a regression names itself without needing a
//! validator on the machine. Full schema validation is a separate step:
//! `scripts/validate-sarif.sh` runs `ajv` against the published draft-07
//! schema over the output of the same command this test drives.

use std::process::Command;

use serde_json::Value;

/// Drive `bestowen-cli check` over a project and return the parsed SARIF log.
fn check(dir: &str) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_bestowen-cli"))
        .args(["check", dir])
        .output()
        .expect("bestowen-cli runs");
    assert!(
        out.status.success(),
        "check exited {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("check emits JSON")
}

fn fixture(name: &str) -> String {
    // A tiny project written into the target directory: the test needs a real
    // directory of real files, and committing a corpus to assert on would be
    // worse than writing two modules here.
    //
    // One directory per test. Both used to write `sarif-fixture` and remove it
    // on entry, and cargo runs the tests in parallel threads of one binary --
    // so one deleted the other's files while a CLI process was still reading
    // them. That was an intermittent failure with no message worth having.
    // Unique per *call*, not just per test: a name per test stopped two tests
    // sharing a path, and a counter stops two calls racing inside one binary,
    // which is the same class of failure again.
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{n}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("target.ex"),
        "defmodule Target do\n  def present(a), do: a\nend\n",
    )
    .unwrap();
    // A qualified call to a module that *is* in the workspace but does not
    // define the function. An unqualified call resolves against Kernel and is
    // not reported, which is why a finding needs two modules to fire.
    std::fs::write(
        dir.join("caller.ex"),
        "defmodule Caller do\n  def go(a), do: Target.missing(a)\nend\n",
    )
    .unwrap();
    dir.display().to_string()
}

/// The `references` command, which exists so an answer can be read without the
/// protocol. It is product surface, so it is in the gate rather than trusted
/// because a script happened to use it.
#[test]
fn references_reports_both_a_qualified_and_an_imported_caller() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("references-fixture");
    let lib = dir.join("lib");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&lib).expect("creating the fixture directory");
    std::fs::write(
        lib.join("tool.ex"),
        "defmodule Tool do\n  def run(a), do: a\nend\n",
    )
    .expect("writing tool.ex");

    // Two callers: one qualified through `alias`, one bare through `import`.
    // `alias Tool` names the module; it does not bring `run` into scope, so a
    // bare call needs `import` -- and the bare-through-import case is the one
    // `references` got wrong until it read the import graph.
    let caller_src = "defmodule Caller do\n  alias Tool\n  import Tool, only: [run: 1]\n  def go(v), do: Tool.run(v)\n  def also(v), do: run(v)\nend\n";
    std::fs::write(lib.join("caller.ex"), caller_src).expect("writing caller.ex");

    // Positions derived from the fixture, not hardcoded. Three tests in this
    // file were broken by a hardcoded column while writing it, and a silent
    // column drift reads as an engine failure rather than as this.
    let caller_lines: Vec<&str> = caller_src.split('\n').collect();
    // The column must land on the `run` identifier, not on the parenthesis
    // after it: `site_under` answers for a call site's name token.
    let find = |qualified: bool| -> (u32, u32) {
        let (needle, from): (&str, usize) = if qualified {
            ("Tool.run(", "Tool.".len())
        } else {
            ("also(v), do: run(", "also(v), do: ".len())
        };
        let (row, text) = caller_lines
            .iter()
            .enumerate()
            .find(|(_, t)| t.contains(needle))
            .unwrap_or_else(|| panic!("fixture no longer contains {needle:?}"));
        (
            row as u32,
            text.find(needle).expect("found") as u32 + from as u32,
        )
    };
    let (qualified_line, qualified_char) = find(true);
    let (bare_line, _) = find(false);
    assert_ne!(
        qualified_line, bare_line,
        "fixture collapsed: both callers on one line"
    );

    let out = Command::new(env!("CARGO_BIN_EXE_bestowen-cli"))
        .args([
            "references",
            dir.to_str().unwrap(),
            &format!("lib/caller.ex:{qualified_line}:{qualified_char}"),
            "--json",
        ])
        .output()
        .expect("running bestowen-cli references");
    assert!(
        out.status.success(),
        "references failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let found: Vec<Value> = serde_json::from_slice(&out.stdout).expect("a JSON array of positions");
    assert!(
        found
            .iter()
            .any(|h| h["file"] == "lib/caller.ex" && h["line"] == qualified_line),
        "the qualified caller must be reported: {found:?}"
    );
    assert!(
        found
            .iter()
            .any(|h| h["file"] == "lib/caller.ex" && h["line"] == bare_line),
        "the bare caller, reachable only through `import`, must be reported: {found:?}"
    );
    assert!(
        !found.iter().any(|h| h["file"] == "lib/tool.ex"),
        "the declaration is not a reference: {found:?}"
    );
}

#[test]
fn check_emits_a_sarif_2_1_0_log() {
    let log = check(&fixture("sarif-log"));
    assert_eq!(
        log["version"], "2.1.0",
        "SARIF requires the exact version string"
    );

    let run = &log["runs"][0];
    let driver = &run["tool"]["driver"];
    assert_eq!(driver["name"], "bestowen");

    // Every result must carry a message and a physical location with a URI.
    // A log that validates and points nowhere is the failure mode this test
    // exists to prevent: the URI is what makes a finding actionable in CI.
    let results = run["results"].as_array().expect("results is an array");
    assert!(
        !results.is_empty(),
        "the fixture calls an undefined function"
    );
    for r in results {
        assert!(
            r["message"]["text"].as_str().is_some_and(|t| !t.is_empty()),
            "result has no message text: {r}"
        );
        let loc = &r["locations"][0]["physicalLocation"];
        let uri = loc["artifactLocation"]["uri"].as_str();
        assert!(
            uri.is_some_and(|u| !u.is_empty()),
            "result has no artifact uri, so nothing can open it: {r}"
        );
        // Repo-relative, never absolute. GitHub code scanning drops an absolute
        // uri, so an absolute one yields a log that validates and shows nothing.
        assert!(
            uri.is_some_and(|u| !u.starts_with('/')),
            "artifact uri must be relative to the check root, got {uri:?}"
        );
        // SARIF regions are 1-based. A zero here silently shifts every
        // finding up a line in whatever consumes the log.
        assert!(
            loc["region"]["startLine"].as_u64().is_some_and(|l| l >= 1),
            "startLine must be 1-based: {r}"
        );
        assert!(
            loc["region"]["startColumn"]
                .as_u64()
                .is_some_and(|c| c >= 1),
            "startColumn must be 1-based: {r}"
        );
    }
    // Every ruleId used must be declared by the driver. CI dashboards group by
    // rule, and an undeclared one is dropped on the floor.
    let declared: Vec<&str> = driver["rules"]
        .as_array()
        .expect("rules is an array")
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    for r in results {
        let id = r["ruleId"].as_str().expect("ruleId");
        assert!(declared.contains(&id), "ruleId {id:?} is not declared");
    }
}

#[test]
fn fail_on_error_exits_zero_when_only_notes_are_reported() {
    // The engine reports unresolved calls at Information severity, which SARIF
    // calls "note". A CI job that gates on errors must not fail on them, or
    // the first run turns every project red and nobody reads the log.
    let dir = fixture("sarif-notes");
    let out = Command::new(env!("CARGO_BIN_EXE_bestowen-cli"))
        .args(["check", &dir, "--fail-on", "error"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "notes must not fail an --fail-on error gate"
    );
}

/// A region's end column counts characters, like its start column.
///
/// The range of a call site is its name, and a name may hold a non-ASCII
/// character: `Target.héllo(a)`. The name is five characters and six bytes,
/// so an end column counted in bytes lands one past the name.
#[test]
fn a_region_ends_in_characters_not_bytes() {
    let dir = fixture("sarif-end-column");
    let caller = std::path::Path::new(&dir).join("caller.ex");
    std::fs::write(
        &caller,
        "defmodule Caller do\n  def go(a), do: Target.héllo(a)\nend\n",
    )
    .expect("writing caller.ex");

    let log = check(&dir);
    let results = log["runs"][0]["results"].as_array().expect("results");
    assert_eq!(
        results.len(),
        1,
        "one unknown call, one finding: {results:?}"
    );
    let region = &results[0]["locations"][0]["physicalLocation"]["region"];

    // Derived from the fixture, not hardcoded: a column that drifts with the
    // fixture reads as an engine failure rather than as this.
    let src = std::fs::read_to_string(caller).expect("the fixture");
    let line = src.lines().nth(1).expect("the call line");
    let name = "héllo";
    let at = line.find(name).expect("the call name");
    let start = line[..at].chars().count() + 1;
    let end = start + name.chars().count();

    assert_eq!(
        region["startColumn"], start as u64,
        "the start column counts characters: {region}"
    );
    assert_eq!(
        region["endColumn"], end as u64,
        "the end column counts characters too: {region}"
    );
}
