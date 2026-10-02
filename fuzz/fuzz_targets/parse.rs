//! L1, on bytes nobody wrote on purpose.
//!
//! `parse_str` is the whole of the untrusted surface: it lexes, it parses, and
//! it recovers. Everything above it works on trees this call produced, so a
//! counterexample here is a defect in the layer every other layer stands on.
//!
//! The assertion that earns the run is the round-trip, not the absence of a
//! panic. A panicking parser is loud. A parser that quietly drops a token on a
//! recovery path is silent, and the symptom surfaces later as a wrong hover
//! range or a missed definition in an otherwise healthy file.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // The engine is handed text: the LSP reads files as `str`, so invalid
    // UTF-8 is not an input `parse_str` can ever receive. Skipping it keeps
    // every counterexample a real one.
    let Ok(src) = std::str::from_utf8(data) else {
        return;
    };

    let parse = bestowen::syntax::parse_str(src);

    // The promise: the tree holds every byte -- whitespace, comments and
    // `quote` bodies included. A parser that cannot reproduce the input has
    // no honest tree to hand the semantic layer.
    assert_eq!(
        parse.green.to_string(),
        src,
        "tree lost bytes: the round-trip is not lossless"
    );

    // A tree can be lossless and still lie. An `ErrorNode` with no diagnostic
    // covering it is an error the user is never shown, which the corpus sweep
    // cannot see: real files rarely contain malformed code, and generated
    // garbage always does.
    for node in parse
        .syntax
        .descendants_with_tokens()
        .filter(|n| n.kind() == bestowen::syntax::SyntaxKind::ErrorNode)
    {
        let span = node.text_range();
        let reported = parse
            .diagnostics
            .iter()
            .any(|d| d.range.start() <= span.start() && d.range.end() >= span.end());
        assert!(
            reported,
            "error node at {span:?} has no diagnostic covering it"
        );
    }
});
