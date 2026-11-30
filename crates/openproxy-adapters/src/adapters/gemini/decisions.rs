//! Wire contract for https://ai.google.dev/gemini-api/docs/decisions-api#request.

use crate::adapters::{PreparedSystemOneRequest, SystemOneResponseContext};
use openproxy_types::systemone::{
    SystemOneQuestion, SystemOneQuestionType, SystemOneRequest, SystemOneResponse, SystemOneUsage,
};
use openproxy_types::{CoreError, Result};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn prepare(
    req: &SystemOneRequest,
    upstream_model: &str,
) -> Result<PreparedSystemOneRequest> {
    if !(1..=1000).contains(&req.questions.len()) {
        return Err(invalid("requires 1 to 1000 questions"));
    }
    let input = match &req.state {
        Value::Array(items)
            if !items.is_empty()
                && items
                    .iter()
                    .all(|item| item.as_object().is_some_and(|o| o.contains_key("type"))) =>
        {
            Value::Array(items.clone())
        }
        Value::Object(obj)
            if obj.get("parts").is_some_and(Value::is_array) || obj.contains_key("type") =>
        {
            if obj.contains_key("type") {
                Value::Array(vec![Value::Object(obj.clone())])
            } else {
                obj.get("parts").cloned().unwrap_or_else(|| json!([]))
            }
        }
        Value::String(text) => json!([{"type": "text", "text": text}]),
        other => json!([{"type": "text", "text": other.to_string()}]),
    };
    let mut questions = Map::with_capacity(req.questions.len());
    let mut response_context = SystemOneResponseContext::default();
    let mut question_ids = BTreeMap::new();
    let mut used = valid_ids(req.questions.keys(), valid_question_id);
    let mut next = 0;
    for (name, question) in &req.questions {
        let wire_id = wire_id(name, valid_question_id, &mut used, &mut next);
        let mut wire_question = json!({
            "type": question.question_type.as_str(),
            "instructions": question.instructions,
        });
        if let Some(criteria) = criteria(question, name, &mut response_context)? {
            wire_question["criteria"] = criteria;
        }
        question_ids.insert(wire_id.clone(), name.clone());
        questions.insert(wire_id, wire_question);
    }
    response_context.question_ids = Some(question_ids);
    let body = serde_json::to_vec(&json!({
        "model": upstream_model,
        "input": input,
        "questions": questions,
    }))
    .map_err(|e| CoreError::Internal(format!("serialize decisions payload: {e}")))?;
    Ok(PreparedSystemOneRequest {
        body: body.into(),
        response_context,
    })
}

fn criteria(
    question: &SystemOneQuestion,
    name: &str,
    context: &mut SystemOneResponseContext,
) -> Result<Option<Value>> {
    use SystemOneQuestionType::{Choice, Noul, Score};
    let effective = question.effective_criteria();
    match question.question_type {
        Choice => {
            let options = effective
                .as_deref()
                .and_then(Value::as_object)
                .filter(|options| {
                    (1..=255).contains(&options.len()) && options.values().all(Value::is_string)
                })
                .ok_or_else(|| invalid("choice criteria must map 1 to 255 IDs to strings"))?;
            let mut used = valid_ids(options.keys(), valid_option_id);
            let mut next = 0;
            let mut ids = BTreeMap::new();
            let mut wire = Map::with_capacity(options.len());
            // Iterate deterministically regardless of serde_json's map backend.
            let sorted_ids: BTreeSet<_> = options.keys().collect();
            for id in sorted_ids {
                let alias = wire_id(id, valid_option_id, &mut used, &mut next);
                let description = &options[id];
                // The reference allows an empty description when the ID itself
                // carries the meaning. Do not lose that meaning on aliasing.
                let description = if alias != *id && description.as_str() == Some("") {
                    Value::String(id.clone())
                } else {
                    description.clone()
                };
                wire.insert(alias.clone(), description);
                ids.insert(alias, id.clone());
            }
            if wire.len() == 1 {
                let mut sentinel_idx = 0usize;
                let sentinel = loop {
                    let candidate = if sentinel_idx == 0 {
                        "__none__".to_string()
                    } else {
                        format!("__none_{sentinel_idx}__")
                    };
                    if !wire.contains_key(&candidate) {
                        break candidate;
                    }
                    sentinel_idx += 1;
                };
                wire.insert(
                    sentinel.clone(),
                    Value::String("None of the above options apply".to_string()),
                );
                ids.insert(sentinel.clone(), sentinel);
            }
            context.choice_ids.insert(name.to_owned(), ids);
            Ok(Some(Value::Object(wire)))
        }
        Score => {
            effective
                .as_deref()
                .and_then(Value::as_array)
                .filter(|levels| {
                    (2..=255).contains(&levels.len())
                        && levels
                            .iter()
                            .all(|level| level.as_str().is_some_and(|s| !s.is_empty()))
                })
                .ok_or_else(|| {
                    invalid("score criteria must be an ordered array of 2 to 255 non-empty strings")
                })?;
            Ok(effective.map(std::borrow::Cow::into_owned))
        }
        Noul => {
            let Some(effective) = effective else {
                return Ok(None);
            };
            let entries = effective
                .as_object()
                .ok_or_else(|| invalid("noul criteria must be a description object"))?;
            let mut wire = Map::new();
            for (key, value) in entries {
                let canonical = match key.as_str() {
                    "true" | "true_description" => "true_description",
                    "false" | "false_description" => "false_description",
                    _ => return Err(invalid("noul criteria accept only true/false descriptions")),
                };
                if !value.is_string() {
                    return Err(invalid("noul descriptions must be strings"));
                }
                if let Some(previous) = wire.insert(canonical.to_owned(), value.clone())
                    && previous != *value
                {
                    return Err(invalid("conflicting noul descriptions"));
                }
            }
            Ok((!wire.is_empty()).then_some(Value::Object(wire)))
        }
    }
}

fn invalid(message: &str) -> CoreError {
    CoreError::Validation(format!("Gemini Decisions: {message}"))
}

fn valid_question_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn valid_option_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 512
        && id.chars().count() <= 128
        && !id.starts_with(' ')
        && !id.ends_with(' ')
        && id
            .chars()
            .all(|c| !c.is_control() && (!c.is_whitespace() || c == ' '))
}

fn valid_ids<'a>(
    keys: impl Iterator<Item = &'a String>,
    valid: fn(&str) -> bool,
) -> BTreeSet<String> {
    keys.filter(|key| valid(key)).cloned().collect()
}

fn wire_id(
    id: &str,
    valid: fn(&str) -> bool,
    used: &mut BTreeSet<String>,
    next: &mut usize,
) -> String {
    if valid(id) {
        return id.to_owned();
    }
    loop {
        let alias = format!("op_{next:08x}");
        *next += 1;
        if used.insert(alias.clone()) {
            return alias;
        }
    }
}

pub(super) fn translate(mut response: Value) -> Result<SystemOneResponse> {
    let obj = response
        .as_object_mut()
        .ok_or_else(|| CoreError::Parse("decisions response: expected object".into()))?;
    let answers = obj
        .remove("answers")
        .ok_or_else(|| CoreError::Parse("decisions response: missing 'answers'".into()))?;
    let answers = serde_json::from_value(answers)
        .map_err(|e| CoreError::Parse(format!("decisions answers: {e}")))?;
    let usage = obj.get("usage").map(parse_usage).transpose()?.flatten();
    Ok(SystemOneResponse {
        model: None,
        answers,
        usage,
    })
}

fn parse_usage(usage: &Value) -> Result<Option<SystemOneUsage>> {
    let count = |key| usage.get(key).and_then(Value::as_u64);
    let total = count("total_tokens");
    let explicit_output = count("total_output_tokens");
    let output = explicit_output.unwrap_or(0);
    let input = count("total_input_tokens")
        .or_else(|| {
            let parts = usage.get("input_tokens_by_modality")?.as_array()?;
            if parts.is_empty() {
                return None;
            }
            parts.iter().try_fold(0u64, |sum, entry| {
                sum.checked_add(entry.get("tokens")?.as_u64()?)
            })
        })
        .or_else(|| total.and_then(|total| total.checked_sub(output)));
    let input = match (input, explicit_output) {
        (Some(i), _) => i,
        (None, Some(_)) => 0,
        (None, None) => return Ok(None),
    };
    // The usage ledger stores u32 counts. Reject out-of-range counters rather
    // than letting malformed upstream data wrap during billing.
    if u32::try_from(input).is_err() || u32::try_from(output).is_err() {
        return Err(CoreError::Parse(
            "decisions usage: token count out of range".into(),
        ));
    }
    Ok(Some(SystemOneUsage {
        input_tokens: input,
        output_tokens: output,
        total_tokens: total,
    }))
}
