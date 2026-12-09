use super::{CHUNK_OVERHEAD_BYTES, MAX_TOOL_CALL_ARGS_BYTES, ToolCallAccumulator};

#[test]
fn micro_chunk_attack_trips_limit_well_before_raw_byte_cap() {
    let mut acc = ToolCallAccumulator::new();
    let max_one_byte_chunks = MAX_TOOL_CALL_ARGS_BYTES / (1 + CHUNK_OVERHEAD_BYTES);

    let mut accepted = 0usize;
    for i in 0..(max_one_byte_chunks + 1_000) {
        // Alternate distinct 1-byte fragments so `extract_argument_fragment`
        // treats every call as incremental rather than a duplicate cumulative prefix.
        let frag = if i % 2 == 0 { "a" } else { "b" };
        if !acc.process(0, frag).is_empty() {
            accepted += 1;
        }
    }

    assert_eq!(accepted, max_one_byte_chunks);
    assert!(
        accepted < MAX_TOOL_CALL_ARGS_BYTES / 32,
        "1-byte micro-chunks must hit cap far below 1 MiB of raw text (accepted={accepted})"
    );
    // Further fragments remain safely rejected without panicking or corrupting state.
    assert_eq!(acc.process(0, "c"), "");
    let accumulated = acc.take(0).expect("entry must remain intact");
    assert_eq!(accumulated.len(), accepted);
}

#[test]
fn large_normal_fragments_succeed_and_reset_on_take_clear_zeroize() {
    let mut acc = ToolCallAccumulator::new();
    let chunks = [
        "a".repeat(256 * 1024),
        "b".repeat(256 * 1024),
        "c".repeat(256 * 1024),
        "d".repeat(256 * 1024),
    ];

    for chunk in &chunks[..3] {
        assert_eq!(acc.process(0, chunk).len(), chunk.len());
    }
    // A 4th 256 KiB chunk exceeds 1 MiB once per-fragment overhead is included.
    assert_eq!(acc.process(0, &chunks[3]), "");

    // `take` resets both accumulated text and global accounted bytes for that index.
    let taken = acc.take(0).expect("entry present before take");
    assert_eq!(taken.len(), 3 * chunks[0].len());
    assert_eq!(acc.process(0, &chunks[0]).len(), chunks[0].len());

    // `clear` resets state cleanly.
    acc.clear();
    assert!(acc.take(0).is_none());
    assert_eq!(acc.process(0, &chunks[0]).len(), chunks[0].len());

    // `zeroize_buffers` wipes and resets state cleanly.
    acc.zeroize_buffers();
    assert!(acc.take(0).is_none());
    assert_eq!(acc.process(0, &chunks[0]).len(), chunks[0].len());
}

#[test]
fn multi_index_global_cap_prevents_256x_bypass() {
    let mut acc = ToolCallAccumulator::new();
    let max_one_byte_chunks = MAX_TOOL_CALL_ARGS_BYTES / (1 + CHUNK_OVERHEAD_BYTES);

    let mut accepted = 0usize;
    for i in 0..(max_one_byte_chunks + 2_000) {
        let index = (i % 256) as u64;
        let frag = if (i / 256) % 2 == 0 { "a" } else { "b" };
        if !acc.process(index, frag).is_empty() {
            accepted += 1;
        }
    }

    assert_eq!(
        accepted, max_one_byte_chunks,
        "global accounted cap must bound all indices combined"
    );
    assert_eq!(acc.process(0, "z"), "");

    // Releasing one index via `take` returns its accounted budget to the global pool.
    let freed = acc.take(0).expect("index 0 must have accumulated data");
    assert!(!freed.is_empty());
    assert_eq!(acc.process(0, "z"), "z");
}

#[test]
fn empty_and_duplicate_fragments_do_not_consume_overhead_or_create_entries() {
    let mut acc = ToolCallAccumulator::new();
    let probe_count = (MAX_TOOL_CALL_ARGS_BYTES / CHUNK_OVERHEAD_BYTES) + 500;

    // Empty arguments must not create map entries or consume overhead.
    for _ in 0..probe_count {
        assert_eq!(acc.process(0, ""), "");
    }
    assert!(acc.take(0).is_none());

    // Duplicate cumulative prefixes must not consume overhead.
    assert_eq!(acc.process(0, r#"{"k":"#), r#"{"k":"#);
    for _ in 0..probe_count {
        assert_eq!(acc.process(0, r#"{"k":"#), "");
    }
    assert_eq!(acc.process(0, r#""v"}"#), r#""v"}"#);
    assert_eq!(acc.take(0).as_deref(), Some(r#"{"k":"v"}"#));
}
