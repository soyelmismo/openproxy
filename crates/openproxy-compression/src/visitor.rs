use openproxy_types::OpenAIMessage;
use serde_json::Value;

/// Applies `transform` to the textual content of an `OpenAIMessage`, whether it
/// is a plain `String` or an `Array` of content parts
/// (`{"type":"text","text":"..."}`). `transform` returns the replacement for a
/// changed string, or `None` to leave it alone.
///
/// Returns `true` if any text content changed.
pub fn mutate_message_text<F>(msg: &mut OpenAIMessage, mut transform: F) -> bool
where
    F: FnMut(&str) -> Option<String>,
{
    let mut mutated = false;
    match &mut msg.content {
        Some(Value::String(s)) => {
            if let Some(new_s) = transform(s)
                && &new_s != s
            {
                *s = new_s;
                mutated = true;
            }
        }
        Some(Value::Array(parts)) => {
            for part in parts.iter_mut() {
                if let Some(obj) = part.as_object_mut() {
                    if let Some(text) = obj.get("text").and_then(|v| v.as_str()) {
                        if let Some(new_text) = transform(text)
                            && new_text != text
                        {
                            obj.insert("text".to_string(), Value::String(new_text));
                            mutated = true;
                        }
                    } else if let Some(content) = obj.get("content").and_then(|v| v.as_str())
                        && let Some(new_text) = transform(content)
                        && new_text != content
                    {
                        obj.insert("content".to_string(), Value::String(new_text));
                        mutated = true;
                    }
                } else if let Value::String(text) = part
                    && let Some(new_text) = transform(text)
                    && &new_text != text
                {
                    *part = Value::String(new_text);
                    mutated = true;
                }
            }
        }
        _ => {}
    }
    mutated
}

#[cfg(test)]
#[path = "../tests/unit/visitor.rs"]
mod tests;
