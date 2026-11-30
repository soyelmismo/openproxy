use super::*;

#[test]
fn test_kiro_deframer_roundtrip() {
    let sample = b"\x00\x00\x00\x92\x00\x00\x00\\\xac9\xb6\xc6\x0b:event-type\x07\x00\x16assistantResponseEvent\r:content-type\x07\x00\x10application/json\r:message-type\x07\x00\x05event{\"content\":\"\xc2\xa1Hola!\",\"modelId\":\"auto\"}!\xbe^\x90";
    let mut deframer = KiroDeframer::new();
    deframer.push(sample);
    let frame = deframer.next_frame().unwrap().unwrap();
    assert_eq!(frame.event_type, KiroEventType::AssistantResponse);
    let json: serde_json::Value = serde_json::from_slice(&frame.payload).unwrap();
    assert_eq!(json["content"], "¡Hola!");
    assert!(deframer.next_frame().unwrap().is_none());
}

#[test]
fn test_kiro_deframer_rejects_invalid_and_oversized_frame_len() {
    for bad_len in [8u32, 15u32, (MAX_FRAME_LEN + 1) as u32] {
        let mut prelude = Vec::with_capacity(12);
        prelude.extend_from_slice(&bad_len.to_be_bytes());
        prelude.extend_from_slice(&0u32.to_be_bytes());
        let crc = crc32fast::hash(&prelude);
        prelude.extend_from_slice(&crc.to_be_bytes());

        let mut deframer = KiroDeframer::new();
        deframer.push(&prelude);
        let err = deframer
            .next_frame()
            .expect_err("invalid frame length must fail immediately");
        assert!(
            matches!(err, CoreError::UpstreamConnection(ref msg) if msg.contains("outside 16..=")),
            "unexpected error for {bad_len}: {err:?}"
        );
    }
}

#[test]
fn test_kiro_deframer_caps_buffered_bytes_on_push() {
    let mut deframer = KiroDeframer::new();
    let chunk = vec![0u8; MAX_FRAME_LEN];
    deframer.push(&chunk);
    deframer.push(&chunk);
    deframer.push(&[1u8]);
    assert!(deframer.is_empty());
    let err = deframer
        .next_frame()
        .expect_err("overflowed buffer must surface error");
    assert!(matches!(err, CoreError::UpstreamConnection(ref msg) if msg.contains("exceeds")));
}

fn build_raw_frame(headers: &[u8], payload: &[u8], header_len_override: Option<u32>) -> Vec<u8> {
    let total_len = (12 + headers.len() + payload.len() + 4) as u32;
    let header_len = header_len_override.unwrap_or(headers.len() as u32);
    let mut frame = Vec::with_capacity(total_len as usize);
    frame.extend_from_slice(&total_len.to_be_bytes());
    frame.extend_from_slice(&header_len.to_be_bytes());
    let prelude_crc = crc32fast::hash(&frame[0..8]);
    frame.extend_from_slice(&prelude_crc.to_be_bytes());
    frame.extend_from_slice(headers);
    frame.extend_from_slice(payload);
    let msg_crc = crc32fast::hash(&frame);
    frame.extend_from_slice(&msg_crc.to_be_bytes());
    frame
}

#[test]
fn test_kiro_deframer_rejects_corrupt_crcs_and_bad_header_len() {
    // Corrupt prelude CRC
    let mut bad_prelude = build_raw_frame(&[], b"{}", None);
    bad_prelude[11] ^= 0xff;
    let mut deframer = KiroDeframer::new();
    deframer.push(&bad_prelude);
    let err = deframer.next_frame().expect_err("bad prelude crc");
    assert!(matches!(err, CoreError::UpstreamConnection(ref m) if m.contains("prelude crc")));

    // Corrupt message CRC
    let mut bad_msg = build_raw_frame(&[], b"{}", None);
    let last = bad_msg.len() - 1;
    bad_msg[last] ^= 0xff;
    let mut deframer = KiroDeframer::new();
    deframer.push(&bad_msg);
    let err = deframer.next_frame().expect_err("bad msg crc");
    assert!(matches!(err, CoreError::UpstreamConnection(ref m) if m.contains("message crc")));

    // 12 + header_len > msg_len must return Err without panicking
    let bad_hdr_len = build_raw_frame(&[], b"{}", Some(999));
    let mut deframer = KiroDeframer::new();
    deframer.push(&bad_hdr_len);
    let err = deframer.next_frame().expect_err("oversized header_len");
    assert!(
        matches!(err, CoreError::UpstreamConnection(ref m) if m.contains("invalid header length"))
    );
}

#[test]
fn test_kiro_deframer_incremental_multi_frame_chunks() {
    let mut headers = Vec::new();
    headers.push(11);
    headers.extend_from_slice(b":event-type");
    headers.push(7);
    headers.extend_from_slice(&(16u16).to_be_bytes());
    headers.extend_from_slice(b"messageStopEvent");

    let f1 = build_raw_frame(&headers, br#"{"seq":1}"#, None);
    let f2 = build_raw_frame(&headers, br#"{"seq":2}"#, None);
    let mut combined = Vec::new();
    combined.extend_from_slice(&f1);
    combined.extend_from_slice(&f2);

    let mut deframer = KiroDeframer::new();
    let mut decoded = Vec::new();
    for chunk in combined.chunks(7) {
        deframer.push(chunk);
        while let Some(ev) = deframer.next_frame().expect("valid incremental frame") {
            decoded.push(ev);
        }
    }
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[0].event_type, KiroEventType::MessageStop);
    assert_eq!(decoded[0].payload.as_ref(), br#"{"seq":1}"#);
    assert_eq!(decoded[1].payload.as_ref(), br#"{"seq":2}"#);
    assert!(deframer.is_empty());
}
