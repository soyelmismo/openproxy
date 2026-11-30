use super::*;
use std::time::Instant;

fn question(ty: SystemOneQuestionType, instructions: &str, opts: Vec<String>) -> SystemOneQuestion {
    match ty {
        SystemOneQuestionType::Choice => SystemOneQuestion {
            question_type: ty,
            instructions: instructions.into(),
            criteria: None,
            options: Some(opts),
        },
        SystemOneQuestionType::Score => SystemOneQuestion {
            question_type: ty,
            instructions: instructions.into(),
            criteria: Some(serde_json::json!(opts)),
            options: None,
        },
        SystemOneQuestionType::Noul => SystemOneQuestion {
            question_type: ty,
            instructions: instructions.into(),
            criteria: None,
            options: None,
        },
    }
}

#[test]
#[ignore = "requires local Laya weights + ONNX runtime; profiling harness"]
fn laya_profile_breakdown() {
    let engine = load_engine(None, None, None, None).expect("load engine");
    let state_str = "User request: Can you help me optimize this database query for high throughput?\nCombo routing targets: [coding-expert, general-chat]";

    let mut questions = std::collections::BTreeMap::new();
    questions.insert(
        "route".to_string(),
        question(
            SystemOneQuestionType::Choice,
            "Select the optimal model category for this request",
            vec!["coding-expert".into(), "general-chat".into()],
        ),
    );
    questions.insert(
        "complexity".to_string(),
        question(
            SystemOneQuestionType::Score,
            "Rate the complexity of this request",
            vec!["trivial".into(), "moderate".into(), "highly complex".into()],
        ),
    );
    let req = SystemOneRequest {
        state: serde_json::json!(state_str),
        model: Some("laya-multilingual".into()),
        questions,
    };

    // Warm-up
    let _ = engine.classify(&req);

    let q_keys: Vec<String> = req.questions.keys().cloned().collect();
    const ITERS: u32 = 20;
    let mut tok_ms = 0f64;
    let mut ffi_ms = 0f64;
    let mut seq_elems = 0usize;
    for _ in 0..ITERS {
        let t0 = Instant::now();
        let mut items = Vec::with_capacity(q_keys.len());
        for key in &q_keys {
            items.push(
                engine
                    .build_sequence(state_str, &req.questions[key])
                    .unwrap(),
            );
        }
        tok_ms += t0.elapsed().as_secs_f64() * 1000.0;
        seq_elems = items.iter().map(|it| it.ids.len()).sum();

        let t1 = Instant::now();
        let _ = engine.run_batch(&items).unwrap();
        ffi_ms += t1.elapsed().as_secs_f64() * 1000.0;
    }
    eprintln!(
        "\n=== LAYA PROFILE ({ITERS} iters, seq_elems={seq_elems}) ===\n  build_sequence (tokenize):  {:>7.2} ms avg\n  run_batch      (ONNX FFI):   {:>7.2} ms avg\n  total classify:              {:>7.2} ms avg",
        tok_ms / ITERS as f64,
        ffi_ms / ITERS as f64,
        (tok_ms + ffi_ms) / ITERS as f64,
    );
}
