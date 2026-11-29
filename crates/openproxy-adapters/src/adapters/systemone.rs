//! Per-attempt wire context shared by the public and internal decision paths.

use bytes::Bytes;
use openproxy_types::systemone::{SystemOneQuestionType, SystemOneResponse};
use openproxy_types::{CoreError, Result};
use std::collections::BTreeMap;

/// A serialized System One request and the context needed to decode its response.
pub struct PreparedSystemOneRequest {
    pub body: Bytes,
    pub response_context: SystemOneResponseContext,
}

/// Reversible wire IDs for adapters whose key restrictions differ from SystemOne.
#[derive(Default)]
pub struct SystemOneResponseContext {
    pub(super) question_ids: Option<BTreeMap<String, String>>,
    pub(super) choice_ids: BTreeMap<String, BTreeMap<String, String>>,
}

impl SystemOneResponseContext {
    /// Restore wire keys before validating answers against the original request.
    pub fn restore(&self, response: &mut SystemOneResponse) -> Result<()> {
        if let Some(question_ids) = &self.question_ids {
            response.answers = std::mem::take(&mut response.answers)
                .into_iter()
                .map(|(wire_id, answer)| {
                    let original_id = question_ids.get(&wire_id).ok_or_else(|| {
                        CoreError::Parse("systemone response: unknown question ID".into())
                    })?;
                    Ok((original_id.clone(), answer))
                })
                .collect::<Result<_>>()?;
        }
        for (question, wire_ids) in &self.choice_ids {
            let Some(answer) = response
                .answers
                .get_mut(question)
                .filter(|answer| answer.question_type == SystemOneQuestionType::Choice)
            else {
                continue;
            };
            let original_id = |id: String| {
                wire_ids
                    .get(&id)
                    .cloned()
                    .ok_or_else(|| CoreError::Parse("systemone response: unknown choice ID".into()))
            };
            answer.choice = answer.choice.take().map(original_id).transpose()?;
            answer.probabilities = restore_keys(answer.probabilities.take(), original_id)?;
            answer.legend = restore_keys(answer.legend.take(), original_id)?;
        }
        Ok(())
    }
}

fn restore_keys<T>(
    values: Option<BTreeMap<String, T>>,
    original_id: impl Fn(String) -> Result<String>,
) -> Result<Option<BTreeMap<String, T>>> {
    values
        .map(|values| {
            values
                .into_iter()
                .map(|(id, value)| Ok((original_id(id)?, value)))
                .collect()
        })
        .transpose()
}
