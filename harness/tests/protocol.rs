use bestowen_harness::protocol::check_server_case;

const BIN: &str = env!("CARGO_BIN_EXE_bestowen-lsp");
const GARBAGE: &[u8] = b"this is not lsp at all\r\n\r\n";

#[test]
fn a_slow_framing_exit_passes_without_a_fixed_sample() {
    let failure = check_server_case(
        BIN,
        &["__fake-protocol"],
        Some(("PROTOCOL_FAKE_MODE", "slow-exit")),
        "slow exit",
        GARBAGE,
        false,
    );
    assert!(failure.is_none(), "slow exit failed: {failure:?}");
}

#[test]
fn a_framing_hang_still_fails() {
    let failure = check_server_case(
        BIN,
        &["__fake-protocol"],
        Some(("PROTOCOL_FAKE_MODE", "hang")),
        "never exit",
        GARBAGE,
        false,
    );
    assert!(failure.is_some(), "a hung server passed");
}
