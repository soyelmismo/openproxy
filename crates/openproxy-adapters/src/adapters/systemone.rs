//! Per-attempt wire context shared by the public and internal decision paths.

use bytes::Bytes;
use openproxy_types::systemone::{SystemOneQuestionType, SystemOneResponse};
use openproxy_types::{CoreError, Result};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// A serialized System One request and the context needed to decode its response.
pub struct PreparedSystemOneRequest {
    pub body: Bytes,
    pub choice_ids: SystemOneChoiceIds,
}

/// Maps upstream IDs to original IDs, independently for each remapped question.
/// A `None` value records an unchanged ID accepted alongside the aliases.
#[derive(Default)]
pub struct SystemOneChoiceIds(BTreeMap<String, BTreeMap<String, Option<String>>>);

impl SystemOneChoiceIds {
    pub(super) fn shorten(
        &mut self,
        question: &str,
        criteria: &mut Map<String, Value>,
        max_chars: usize,
    ) {
        let needs_alias = |id: &str| id.len() > max_chars && id.chars().count() > max_chars;
        let mut long_ids: Vec<_> = criteria
            .keys()
            .filter(|id| needs_alias(id))
            .cloned()
            .collect();
        if long_ids.is_empty() {
            return;
        }
        long_ids.sort_unstable();

        let mut wire_ids: BTreeMap<_, _> = criteria
            .keys()
            .filter(|id| !needs_alias(id))
            .map(|id| (id.clone(), None))
            .collect();
        let mut index = 0usize;
        for id in long_ids {
            let Some(description) = criteria.remove(&id) else {
                continue;
            };
            let alias = loop {
                let alias = format!("op_{index:08x}");
                index += 1;
                if !wire_ids.contains_key(&alias) {
                    break alias;
                }
            };
            criteria.insert(alias.clone(), description);
            wire_ids.insert(alias, Some(id));
        }
        self.0.insert(question.to_owned(), wire_ids);
    }

    /// Restore a translated response before validating or consuming its answers.
    /// Unknown IDs in remapped questions are invalid upstream responses.
    pub fn restore(&self, response: &mut SystemOneResponse) -> Result<()> {
        for (question, wire_ids) in &self.0 {
            let Some(answer) = response
                .answers
                .get_mut(question)
                .filter(|answer| answer.question_type == SystemOneQuestionType::Choice)
            else {
                continue;
            };
            let original_id = |id: String| match wire_ids.get(&id) {
                Some(Some(original)) => Ok(original.clone()),
                Some(None) => Ok(id),
                None => Err(CoreError::Parse(format!(
                    "systemone response: unknown choice ID for {question:?}"
                ))),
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
