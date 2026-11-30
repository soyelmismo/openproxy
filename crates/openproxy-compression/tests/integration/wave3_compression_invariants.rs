//! Wave 3 adversarial integration & contract invariants for `openproxy-compression`.
//!
//! Covers end-to-end contracts across `CompressionMode::Lite`, `CompressionMode::Rtk`,
//! and `CompressionMode::LiteRtk` using only public APIs.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use openproxy_compression::{CompressionMode, apply_compression};
use openproxy_types::OpenAIMessage;
use serde_json::{Value, json};
use std::fmt::Write as _;

const ACTIVE_MODES: [CompressionMode; 3] = [
    CompressionMode::Lite,
    CompressionMode::Rtk,
    CompressionMode::LiteRtk,
];

fn make_msg(role: &str, content: impl Into<String>) -> OpenAIMessage {
    OpenAIMessage {
        role: role.to_string(),
        content: Some(Value::String(content.into())),
        name: None,
        tool_call_id: (role == "tool").then(|| "call_1".to_string()),
        tool_calls: None,
        extra: serde_json::Map::default(),
    }
}

fn msg_text(msg: &OpenAIMessage) -> &str {
    msg.content.as_ref().and_then(Value::as_str).unwrap()
}

#[test]
fn preserves_compact_and_multiline_json_with_errors_and_separators() {
    let compact = r#"{"sep":"================","msg":"error: upstream timeout","code":504}"#;

    let mut map = serde_json::Map::new();
    map.insert("banner".into(), Value::String("================".into()));
    map.insert("rule".into(), Value::String("----------------".into()));
    for i in 0..160 {
        let val = if i % 40 == 0 {
            format!("error: item {i} failed")
        } else {
            format!("ok_value_{i}")
        };
        map.insert(format!("field_{i:03}"), Value::String(val));
    }
    let original_multi_val = Value::Object(map);
    let multiline = serde_json::to_string_pretty(&original_multi_val).unwrap();
    assert!(multiline.lines().count() > 150);

    let original_compact_val: Value = serde_json::from_str(compact).unwrap();

    for mode in ACTIVE_MODES {
        for role in ["user", "tool"] {
            let mut msgs = vec![make_msg(role, compact), make_msg(role, multiline.clone())];
            let _stats = apply_compression(&mut msgs, mode);

            let out_compact = msg_text(&msgs[0]);
            let parsed_compact: Value = serde_json::from_str(out_compact)
                .expect("compact JSON must remain valid after compression");
            assert_eq!(
                parsed_compact, original_compact_val,
                "mode={mode:?} role={role}"
            );
            assert!(
                out_compact.contains("================"),
                "separator inside JSON string must not be truncated (mode={mode:?})"
            );

            let out_multi = msg_text(&msgs[1]);
            assert!(
                !out_multi.contains("[rtk:truncated"),
                "multiline JSON must not be truncated by RTK (mode={mode:?}, role={role})"
            );
            let parsed_multi: Value = serde_json::from_str(out_multi)
                .expect("multiline JSON must remain syntactically valid after compression");
            assert_eq!(
                parsed_multi, original_multi_val,
                "mode={mode:?} role={role}"
            );
        }
    }
}

#[test]
fn preserves_fenced_code_blocks_while_compressing_outer_prose() {
    let backtick_and_tilde = concat!(
        "Intro\n",
        "--------------------\n",
        "```rust\n",
        "let sep = \"----------------\";\n",
        "let err = \"error: mismatched types\";\n",
        "```\n",
        "~~~text\n",
        "====================\n",
        "Error: keep this line intact\n",
        "~~~\n",
        "Outro\n",
        "===================="
    );

    // Lite & LiteRtk collapse outer separators while keeping fenced blocks verbatim.
    for mode in [CompressionMode::Lite, CompressionMode::LiteRtk] {
        let mut msgs = vec![make_msg("user", backtick_and_tilde)];
        let stats = apply_compression(&mut msgs, mode);
        let out = msg_text(&msgs[0]);

        assert!(
            stats
                .techniques
                .iter()
                .any(|t| t == "lite::collapse_separators"),
            "expected outer separators to collapse in {mode:?}, got {:?}",
            stats.techniques
        );
        assert!(out.starts_with("Intro\n----------\n"));
        assert!(out.ends_with("Outro\n=========="));
        assert!(out.contains("let sep = \"----------------\";"));
        assert!(out.contains("let err = \"error: mismatched types\";"));
        assert!(out.contains("~~~\nOutro\n=========="));
        assert!(out.contains("~~~text\n====================\nError: keep this line intact\n~~~"));
    }

    // Pure RTK must not strip or truncate a fenced code block containing "error:".
    let mut rtk_msgs = vec![make_msg("user", backtick_and_tilde)];
    let rtk_stats = apply_compression(&mut rtk_msgs, CompressionMode::Rtk);
    assert!(
        rtk_stats.techniques.is_empty(),
        "RTK must skip messages with fenced code blocks, got {:?}",
        rtk_stats.techniques
    );
    assert_eq!(msg_text(&rtk_msgs[0]), backtick_and_tilde);
}

#[test]
fn does_not_reprocess_smart_crusher_or_content_router_markers() {
    let mut array = Vec::with_capacity(160);
    for i in 0..160 {
        let status = if i == 10 || i == 90 {
            "error: backend timeout"
        } else {
            "ok"
        };
        array.push(json!({
            "id": i,
            "name": format!("worker_{i:03}"),
            "status": status,
        }));
    }
    let payload = serde_json::to_string(&array).unwrap();

    for mode in [CompressionMode::Rtk, CompressionMode::LiteRtk] {
        let mut msgs = vec![make_msg("tool", payload.clone())];
        let stats = apply_compression(&mut msgs, mode);

        assert!(
            stats
                .techniques
                .iter()
                .any(|t| t == "lite::smart_crusher_lossless"),
            "expected smart_crusher_lossless in {mode:?}, got {:?}",
            stats.techniques
        );
        assert!(
            !stats
                .techniques
                .iter()
                .any(|t| t.starts_with("generic::") || t.starts_with("generic-error::")),
            "RTK must not reprocess smart_crusher output in {mode:?}, got {:?}",
            stats.techniques
        );

        let out = msg_text(&msgs[0]);
        assert!(out.starts_with("#schema:id,name,status\n"));
        assert_eq!(out.lines().count(), 161);
        assert!(!out.contains("[rtk:truncated"));
    }

    // Pre-compressed markers passed directly into RTK must remain untouched.
    let mut pre_schema = String::from("#schema:id,msg\n");
    for i in 0..155 {
        let _ = writeln!(pre_schema, "{i},error: row_{i}");
    }
    let pre_crushed =
        "[#crushed: kept 15 of 200 items]\n[{\"status\":\"error: fail\"}]\n{\"_dropped\":185}";
    let pre_diff = "[#diff_compressed: was 200 lines]\ndiff --git a/a.rs b/a.rs\n+error: line\n";
    let pre_log = "[#log_compressed: kept 10 of 200 lines]\nerror: build failed\n";

    for marker_text in [pre_schema.as_str(), pre_crushed, pre_diff, pre_log] {
        let mut msgs = vec![make_msg("tool", marker_text)];
        let stats = apply_compression(&mut msgs, CompressionMode::Rtk);
        assert!(
            stats.techniques.is_empty(),
            "RTK must not re-filter content_router marker output, got {:?}",
            stats.techniques
        );
        assert_eq!(msg_text(&msgs[0]), marker_text);
    }
}

#[test]
fn multibyte_utf8_stress_across_all_modes_without_panics() {
    let long_utf8_frame = format!("  at {}", "🦀日本語ñandú🚀".repeat(40));
    let stacktrace_msg = format!(
        "\x1b[31mthread 'main' panicked at src/ñandú.rs:42:\x1b[0m\n{long_utf8_frame}\n  at acción_élèphant.rs:99\n"
    );

    let mut diff_utf8 = String::from(
        "diff --git a/日本語.rs b/日本語.rs\nindex 111..222 100644\n--- a/日本語.rs\n+++ b/日本語.rs\n@@ -1,35 +1,35 @@\n",
    );
    for i in 0..35 {
        let _ = writeln!(diff_utf8, " contexto español ñandú pingüino 🇨🇴 {i}");
    }
    diff_utf8.push_str("+let saludo = \"¡Hola 🌍 日本語 한국어!\";\n");
    diff_utf8.push_str("-let saludo = \"adiós 👨‍👩‍👧‍👦\";\n");

    let mut log_utf8 = String::from("===== test session starts =====\n");
    for i in 0..35 {
        let _ = writeln!(log_utf8, "test_español_日本語_{i} PASSED");
    }
    for i in 0..6 {
        let _ = writeln!(log_utf8, "warning: ñandú_🦀 en línea {i}");
        let _ = writeln!(log_utf8, "test_fallo_acción_{i} FAILED ✖");
    }

    let json_utf8 = serde_json::to_string(
        &(0..10)
            .map(|i| {
                json!({
                    "id": i,
                    "texto": "🦀 ñandú 日本語 中文 한국어 acción",
                    "emoji": "👨‍👩‍👧‍👦🚀",
                })
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();

    for mode in [
        CompressionMode::Off,
        CompressionMode::Lite,
        CompressionMode::Rtk,
        CompressionMode::LiteRtk,
    ] {
        let mut msgs = vec![
            make_msg("user", stacktrace_msg.clone()),
            make_msg("tool", diff_utf8.clone()),
            make_msg("tool", log_utf8.clone()),
            make_msg("tool", json_utf8.clone()),
        ];

        let stats = apply_compression(&mut msgs, mode);
        assert_eq!(msgs.len(), 4);
        for m in &msgs {
            let text = msg_text(m);
            assert!(
                !text.is_empty(),
                "compressed text unexpectedly empty in {mode:?}"
            );
        }
        assert!(msg_text(&msgs[3]).contains("日本語"));
        assert!(msg_text(&msgs[3]).contains("ñandú"));
        if mode == CompressionMode::Off {
            assert!(stats.techniques.is_empty());
        }
    }
}
