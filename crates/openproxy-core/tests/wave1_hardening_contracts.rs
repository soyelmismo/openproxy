//! Dedicated Wave 3 regression contracts for Wave 1 hardening in `openproxy-core`.

use std::collections::BTreeMap;

use openproxy_core::audio_duration::probe_duration_ms;
use openproxy_core::backup::introspection::restore_extra_tables;
use openproxy_core::images::png_mask::extract_png_alpha_mask;
use serde_json::json;

#[test]
fn mp4_probe_duration_caps_box_nesting_depth_without_panic() {
    // 25 nested `moov` boxes (> depth limit 16).
    let mut buf = Vec::new();
    let depth = 25usize;
    for i in 0..depth {
        let remaining = (depth - i) * 8;
        let size = u32::try_from(remaining).unwrap_or(8);
        buf.extend_from_slice(&size.to_be_bytes());
        buf.extend_from_slice(b"moov");
    }
    assert_eq!(probe_duration_ms(&buf), None);
}

#[test]
fn mp4_probe_duration_handles_extended_64bit_box_header() {
    // Top-level `ftyp` with size == 1 (64-bit extended size = 24 bytes) followed by truncated `moov`.
    let mut buf = Vec::new();
    buf.extend_from_slice(&1u32.to_be_bytes());
    buf.extend_from_slice(b"ftyp");
    buf.extend_from_slice(&24u64.to_be_bytes());
    buf.extend_from_slice(&[0u8; 8]);
    buf.extend_from_slice(&8u32.to_be_bytes());
    buf.extend_from_slice(b"moov");
    assert_eq!(probe_duration_ms(&buf), None);
}

#[test]
fn png_alpha_mask_rejects_zlib_bomb_over_limit() {
    // Build a valid-header RGBA PNG whose IDAT inflates to > 64 MiB of zeroes (tiny compressed size).
    fn write_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
        let len = u32::try_from(data.len()).unwrap_or(0);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&kind);
        out.extend_from_slice(data);
        // CRC is not checked by parse_png_chunks, zero placeholder is fine.
        out.extend_from_slice(&0u32.to_be_bytes());
    }

    let raw_zeros = vec![0u8; 66 * 1024 * 1024];
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&raw_zeros, 1);

    let mut png = Vec::new();
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&1u32.to_be_bytes()); // width
    ihdr.extend_from_slice(&1u32.to_be_bytes()); // height
    ihdr.push(8); // bit depth
    ihdr.push(6); // color type RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    write_chunk(&mut png, *b"IHDR", &ihdr);
    write_chunk(&mut png, *b"IDAT", &compressed);
    write_chunk(&mut png, *b"IEND", &[]);

    assert_eq!(extract_png_alpha_mask(&png), None);
}

#[test]
fn backup_restore_extra_tables_skips_case_variant_blacklisted_tables() {
    let mut conn = match rusqlite::Connection::open_in_memory() {
        Ok(c) => c,
        Err(e) => panic!("open_in_memory failed: {e}"),
    };
    if let Err(e) = conn.execute_batch(
        "CREATE TABLE usage (id INTEGER PRIMARY KEY, note TEXT);
         CREATE TABLE oauth_device_tickets (id INTEGER PRIMARY KEY, code TEXT);",
    ) {
        panic!("schema init failed: {e}");
    }

    let mut extra = BTreeMap::new();
    extra.insert(
        "USAGE".to_string(),
        vec![json!({"id": 1, "note": "forged"})],
    );
    extra.insert(
        "Oauth_Device_Tickets".to_string(),
        vec![json!({"id": 1, "code": "forged"})],
    );
    extra.insert(
        "SQLITE_SEQUENCE".to_string(),
        vec![json!({"name": "x", "seq": 99})],
    );

    let tx = match conn.transaction() {
        Ok(t) => t,
        Err(e) => panic!("tx failed: {e}"),
    };
    if let Err(e) = restore_extra_tables(&tx, &extra) {
        panic!("restore_extra_tables failed: {e}");
    }
    if let Err(e) = tx.commit() {
        panic!("commit failed: {e}");
    }

    let usage_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))
        .unwrap_or(-1);
    let ticket_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM oauth_device_tickets", [], |r| {
            r.get(0)
        })
        .unwrap_or(-1);
    assert_eq!(
        usage_count, 0,
        "uppercase blacklisted table must be skipped"
    );
    assert_eq!(
        ticket_count, 0,
        "mixed-case blacklisted table must be skipped"
    );
}
