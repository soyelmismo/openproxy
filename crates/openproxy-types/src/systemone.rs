use serde::{Deserialize, Serialize};
use std::{borrow::Cow, collections::BTreeMap};

impl_string_enum! {
    /// Primitive types for System One (Jev / Laya) questions.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash, Default)]
    #[serde(rename_all = "lowercase")]
    pub enum SystemOneQuestionType {
        #[default]
        Choice => "choice",
        Score => "score",
        Noul => "noul",
    }
    core_error: "systemone_question_type"
}

/// A single question in a System One request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SystemOneQuestion {
    #[serde(default, rename = "type")]
    pub question_type: SystemOneQuestionType,
    #[serde(default)]
    pub instructions: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
}

impl SystemOneQuestion {
    /// Explicit criteria take precedence over the legacy options shorthand.
    pub fn effective_criteria(&self) -> Option<Cow<'_, serde_json::Value>> {
        if let Some(criteria) = &self.criteria {
            return Some(Cow::Borrowed(criteria));
        }
        let options = self.options.as_ref()?;
        let criteria = match self.question_type {
            SystemOneQuestionType::Choice => serde_json::Value::Object(
                options
                    .iter()
                    .map(|option| (option.clone(), serde_json::Value::String(option.clone())))
                    .collect(),
            ),
            SystemOneQuestionType::Score => serde_json::json!(options),
            SystemOneQuestionType::Noul => return None,
        };
        Some(Cow::Owned(criteria))
    }
}

/// A request to the System One protocol (`POST /v1/systemone`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SystemOneRequest {
    /// State can be unstructured text (e.g. ticket, code, prompt) or structured JSON.
    pub state: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub questions: BTreeMap<String, SystemOneQuestion>,
}

/// A calibrated answer to a question produced by a System One model.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SystemOneAnswer {
    #[serde(default, rename = "type")]
    pub question_type: SystemOneQuestionType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noul: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probabilities: Option<BTreeMap<String, f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legend: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<String>,
}

/// Usage tokens accounting for a System One evaluation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SystemOneUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
}

impl SystemOneUsage {
    pub fn total(&self) -> u64 {
        self.total_tokens
            .unwrap_or_else(|| self.input_tokens.saturating_add(self.output_tokens))
    }
}

/// A response from the System One protocol (`POST /v1/systemone`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SystemOneResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub answers: BTreeMap<String, SystemOneAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<SystemOneUsage>,
}

impl SystemOneResponse {
    /// An upstream response must answer each requested question with its typed value.
    pub fn validate_answers(&self, request: &SystemOneRequest) -> crate::Result<()> {
        for (name, question) in &request.questions {
            let answer = self.answers.get(name).ok_or_else(|| {
                crate::CoreError::Parse(format!("systemone response: missing answer for {name:?}"))
            })?;
            let has_value = match question.question_type {
                SystemOneQuestionType::Choice => answer.choice.is_some(),
                SystemOneQuestionType::Score => answer.score.is_some(),
                SystemOneQuestionType::Noul => answer.noul.is_some(),
            };
            if answer.question_type != question.question_type || !has_value {
                return Err(crate::CoreError::Parse(format!(
                    "systemone response: expected a {} answer with a value for {name:?}",
                    question.question_type.as_str(),
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    #[test]
    fn options_supply_criteria_without_overriding_explicit_criteria() {
        let req: SystemOneRequest = serde_json::from_value(json!({
            "state": "state",
            "questions": {
                "choice": {"options": ["a", "b"]},
                "score": {"type": "score", "options": ["low", "high"]},
                "noul": {"type": "noul", "options": ["yes", "no"]},
                "explicit": {"options": ["ignored"], "criteria": {"a": "definition"}}
            }
        }))
        .unwrap();
        assert_eq!(
            req.questions["choice"].effective_criteria().as_deref(),
            Some(&json!({"a": "a", "b": "b"}))
        );
        assert_eq!(
            req.questions["score"].effective_criteria().as_deref(),
            Some(&json!(["low", "high"]))
        );
        assert!(req.questions["noul"].effective_criteria().is_none());
        assert_eq!(
            req.questions["explicit"].effective_criteria().as_deref(),
            Some(&json!({"a": "definition"}))
        );
    }

    #[test]
    fn response_requires_all_requested_typed_values() {
        let req: SystemOneRequest = serde_json::from_value(json!({
            "state": "state", "questions": {"a": {}, "b": {"type": "score"}, "c": {"type": "noul"}}
        }))
        .unwrap();
        let mut response: SystemOneResponse = serde_json::from_value(json!({"answers": {
            "a": {"choice": "ok"}, "b": {"type": "score", "score": 0}, "c": {"type": "noul", "noul": 0}
        }})).unwrap();
        assert!(response.validate_answers(&req).is_ok());
        let mut answer = response.answers.remove("c").unwrap();
        assert!(
            response
                .validate_answers(&req)
                .unwrap_err()
                .to_string()
                .contains("missing answer")
        );
        answer.noul = None;
        response.answers.insert("c".into(), answer);
        assert!(response.validate_answers(&req).is_err());
        let answer = response.answers.get_mut("c").unwrap();
        answer.noul = Some(0.0);
        answer.question_type = SystemOneQuestionType::Choice;
        assert!(response.validate_answers(&req).is_err());
    }

    #[test]
    fn test_systemone_usage_total() {
        let usage_fallback = SystemOneUsage {
            input_tokens: 100,
            output_tokens: 50,
            total_tokens: None,
        };
        assert_eq!(usage_fallback.total(), 150);

        let usage_explicit = SystemOneUsage {
            input_tokens: 100,
            output_tokens: 50,
            total_tokens: Some(200),
        };
        assert_eq!(usage_explicit.total(), 200);
    }

    #[test]
    fn test_systemone_question_type_serde() {
        assert_eq!(
            serde_json::to_string(&SystemOneQuestionType::Choice).expect("serialize"),
            "\"choice\""
        );
        assert_eq!(
            serde_json::to_string(&SystemOneQuestionType::Score).expect("serialize"),
            "\"score\""
        );
        assert_eq!(
            serde_json::to_string(&SystemOneQuestionType::Noul).expect("serialize"),
            "\"noul\""
        );

        let q_type: SystemOneQuestionType =
            serde_json::from_str("\"choice\"").expect("deserialize");
        assert_eq!(q_type, SystemOneQuestionType::Choice);
    }
}
