use super::is_predictive_ttft_cut;

#[test]
fn streaming_ttft_cuts_are_recognized() {
    // `map_upstream_stream_error` renames Headers → "ttft".
    assert!(is_predictive_ttft_cut("ttft"));
}

#[test]
fn unary_headers_cuts_are_recognized() {
    assert!(is_predictive_ttft_cut("headers"));
}

#[test]
fn other_phases_are_not_ttft_cuts() {
    // The idle-chunk phase has its own budget path; dns/dial/tls/write
    // and the total ceiling are global timeouts, never relaxed.
    for phase in [
        "dns",
        "dial",
        "tls",
        "write",
        "body",
        "total",
        "idle_chunk",
        "",
    ] {
        assert!(!is_predictive_ttft_cut(phase), "{phase}");
    }
}
