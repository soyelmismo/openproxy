use super::*;
use bytes::Bytes;

#[test]
fn complete_frame_reuses_transport_allocation() {
    let wire = Bytes::from_static(b"data: {\"text\":\"hola\"}\n\n");
    let pointer = wire.as_ptr();
    let mut parser = SseParser::new(1024);
    parser.push_bytes(wire.clone()).unwrap();
    let frame = parser.next_openai_frame().unwrap();
    assert_eq!(frame, wire);
    assert_eq!(frame.as_ptr(), pointer);
    assert!(parser.is_empty());
}

#[test]
fn fragmented_utf8_and_crlf_preserve_bytes() {
    let wire = "data: {\"text\":\"🌍ñ\"}\r\n\r\n".as_bytes();
    for split in 1..wire.len() {
        let mut parser = SseParser::new(1024);
        let mut output = Vec::new();
        parser.push(&wire[..split]).unwrap();
        while let Some(frame) = parser.next_openai_frame() {
            output.extend_from_slice(&frame);
        }
        parser.push(&wire[split..]).unwrap();
        while let Some(frame) = parser.next_openai_frame() {
            output.extend_from_slice(&frame);
        }
        assert_eq!(output, wire, "split={split}");
        assert!(parser.is_empty());
    }
}

#[test]
fn fragmented_line_scans_each_byte_once() {
    let mut parser = SseParser::new(4096);
    for _ in 0..2048 {
        parser.push(b"x").unwrap();
        assert!(parser.next_openai_frame().is_none());
        assert_eq!(parser.scanned, parser.buffer.len());
    }
    parser.push(b"\n\ndata: tail\n\n").unwrap();
    assert_eq!(parser.next_openai_frame().unwrap().len(), 2050);
    assert_eq!(parser.scanned, 0);
    assert_eq!(parser.next_line().unwrap().as_ref(), b"data: tail");
    assert!(parser.next_line().unwrap().is_empty());
    assert!(parser.next_line().is_none());
}

#[test]
fn named_events_still_use_line_framing() {
    let mut parser = SseParser::new(1024);
    parser.push(b"event: delta\ndata: {}\n\n").unwrap();
    assert_eq!(parser.next_line().unwrap().as_ref(), b"event: delta");
    assert_eq!(parser.next_line().unwrap().as_ref(), b"data: {}");
    assert!(parser.next_line().unwrap().is_empty());
    assert!(parser.next_line().is_none());
}

#[test]
fn retained_line_survives_next_push_and_limit_rejection() {
    let mut parser = SseParser::new(16);
    parser.push(b"data: a\npartial").unwrap();
    let line = parser.next_line().unwrap();
    parser.push(b" tail\n").unwrap();
    assert_eq!(parser.next_line().unwrap().as_ref(), b"partial tail");
    assert_eq!(line.as_ref(), b"data: a");
    assert!(parser.push(b"01234567890123456").is_err());
    assert!(parser.is_empty());
}
