use crate::text_search::contains_case_insensitive_ascii as contains_ci;

/// Public tokenizer pinned for one model family/version.
///
/// The registry only assigns an artifact to the exact version that was
/// verified against the published Hugging Face revision (see
/// `assets/tokenizers/manifest.json`). Older or unverified versions of the
/// same family deliberately fall back to cl100k instead of borrowing a
/// versioned vocabulary they were never checked against.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ModelFamily {
    /// Anthropic's legacy npm tokenizer. Clearly a heuristic: it does not
    /// prove fidelity to modern Claude models.
    Claude,
    Kimi,
    Qwen3,
    DeepSeekV32,
    Glm53,
    MiniMaxM3,
    /// OpenAI models whose published vocabulary is o200k_base.
    OpenAiO200k,
    /// Legacy OpenAI models (gpt-4, gpt-3.5) whose vocabulary is cl100k_base.
    OpenAiCl100k,
    Fallback,
}

#[inline]
fn strip_ascii_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() || !s.is_char_boundary(prefix.len()) {
        return None;
    }
    let (head, rest) = s.split_at(prefix.len());
    head.eq_ignore_ascii_case(prefix).then_some(rest)
}

/// Pick the segment that names the model when an id carries a routing prefix
/// (`openai:gpt-5`) or a provider suffix (`qwen3-coder-next:free`). The last
/// segment carrying a known family marker wins; otherwise keep the last
/// segment, which preserves the legacy behaviour for unknown ids.
pub(crate) fn model_segment(segment: &str) -> &str {
    segment
        .split(':')
        .rev()
        .find(|part| {
            contains_ci(part, "claude")
                || contains_ci(part, "kimi")
                || contains_ci(part, "moonshot")
                || contains_ci(part, "qwen")
                || contains_ci(part, "deepseek")
                || contains_ci(part, "glm")
                || contains_ci(part, "minimax")
                || contains_ci(part, "gpt")
                || contains_ci(part, "openai")
                || contains_ci(part, "chatgpt")
                || strip_ascii_prefix_ignore_case(part, "o1").is_some()
                || strip_ascii_prefix_ignore_case(part, "o3").is_some()
                || strip_ascii_prefix_ignore_case(part, "o4").is_some()
                || strip_ascii_prefix_ignore_case(part, "o5").is_some()
        })
        .unwrap_or_else(|| segment.rsplit(':').next().unwrap_or(segment))
}

/// Family gate: the segment must start with the family token and either end
/// there or continue with a version/attribute separator (`qwen3-32b`,
/// `glm-5.3`, `minimax-m3`). A look-alike such as `notqwen…` never matches
/// because the remainder starts with a letter.
pub(crate) fn starts_with_family(segment: &str, family: &str) -> bool {
    segment.strip_prefix(family).is_some_and(|rest| {
        rest.is_empty()
            || rest
                .as_bytes()
                .first()
                .is_none_or(|byte| !byte.is_ascii_alphabetic())
    })
}

/// Attribute suffixes that keep an otherwise exact id inside its verified
/// family (quantization/deployment markers a hub repo adds to the same
/// vocabulary). Anything else falls back.
const VARIANT_SUFFIXES: [&str; 14] = [
    "instruct", "base", "chat", "it", "preview", "latest", "free", "beta", "fp8", "fp16", "bf16",
    "int4", "int8", "awq",
];

/// True when `segment` is exactly one of the canonical ids, or carries a
/// recognized variant suffix (`qwen3-coder-next-fp8`). Rejects substring
/// look-alikes such as `not-qwen3-coder-next-unknown`, which must never
/// borrow a versioned vocabulary.
pub(crate) fn starts_with_canonical(segment: &str, canon: &[&str]) -> bool {
    canon.iter().any(|token| {
        strip_ascii_prefix_ignore_case(segment, token).is_some_and(|rest| {
            if rest.is_empty() {
                return true;
            }
            let Some(suffix) = rest
                .strip_prefix('-')
                .or_else(|| rest.strip_prefix('_'))
                .or_else(|| rest.strip_prefix('.'))
            else {
                return false;
            };
            let head = suffix.split(['-', '_', '.']).next().unwrap_or_default();
            VARIANT_SUFFIXES
                .iter()
                .any(|variant| variant.eq_ignore_ascii_case(head))
        })
    })
}

/// Canonical family/version dispatch. `model` may carry a provider prefix
/// (`kiro/deepseek-3.2`) or a routing prefix (`openai:gpt-5`); only the last
/// path/colon segment is inspected. Matching is by exact canonical id (plus a
/// non-alphanumeric attribute suffix), never by bare substring: unknown ids
/// must not inherit a versioned vocabulary by family name alone.
pub fn family_for_model(model: &str) -> ModelFamily {
    let path_segment = model.rsplit('/').next().unwrap_or(model);
    let raw_last = model_segment(path_segment);
    let mut stack_buf = [0u8; 128];
    let owned;
    let last: &str = if raw_last.is_ascii() && raw_last.len() <= stack_buf.len() {
        for (dst, &src) in stack_buf.iter_mut().zip(raw_last.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        std::str::from_utf8(&stack_buf[..raw_last.len()]).unwrap_or(raw_last)
    } else {
        owned = raw_last.to_ascii_lowercase();
        &owned
    };

    if starts_with_family(last, "claude") {
        ModelFamily::Claude
    } else if starts_with_family(last, "kimi") || starts_with_family(last, "moonshot") {
        // Only the revision whose vocabulary/pattern was verified against the
        // pinned Kimi-K2.7-Code artifact. Other Kimi versions fall back.
        if starts_with_canonical(
            last,
            &["kimi-k2.7-code", "kimi-k2-7-code", "kimi-k2_7-code"],
        ) {
            ModelFamily::Kimi
        } else {
            ModelFamily::Fallback
        }
    } else if starts_with_family(last, "qwen") {
        // Qwen3-32B and Qwen3-Coder-Next share the pinned vocabulary and
        // merges; other Qwen3 variants were not verified against it.
        if starts_with_canonical(last, &["qwen3-coder-next", "qwen3-coder_next"])
            || last == "qwen3-32b"
            || last == "qwen3_32b"
        {
            ModelFamily::Qwen3
        } else {
            ModelFamily::Fallback
        }
    } else if starts_with_family(last, "deepseek") {
        // `deepseek-3.2` is the documented Kiro integration alias for
        // DeepSeek-V3.2 (wiki: kiro/deepseek-3.2 was verified E2E).
        if starts_with_canonical(
            last,
            &[
                "deepseek-v3.2",
                "deepseek-v3-2",
                "deepseek-v3_2",
                "deepseek-v32",
                "deepseek-3.2",
                "deepseek3.2",
            ],
        ) {
            ModelFamily::DeepSeekV32
        } else {
            ModelFamily::Fallback
        }
    } else if starts_with_family(last, "glm") {
        if starts_with_canonical(last, &["glm-5.3", "glm5.3", "glm_5_3", "glm-5-3"]) {
            ModelFamily::Glm53
        } else {
            ModelFamily::Fallback
        }
    } else if starts_with_family(last, "minimax") {
        if starts_with_canonical(last, &["minimax-m3", "minimax_m3"]) {
            ModelFamily::MiniMaxM3
        } else {
            ModelFamily::Fallback
        }
    } else if is_openai_model(last) {
        openai_family(last)
    } else {
        ModelFamily::Fallback
    }
}

fn is_openai_model(last: &str) -> bool {
    last.contains("gpt")
        || last.contains("openai")
        || last.contains("chatgpt")
        || tiktoken_rs::tokenizer::get_tokenizer(last).is_some()
        || last.starts_with("o1")
        || last.starts_with("o3")
        || last.starts_with("o4")
        // An `o5-*` id is still an OpenAI model (so it is not treated as a
        // foreign family), but its vocabulary is not verified: `openai_family`
        // decides that from the tokenizer crate's map, not from this prefix.
        || last.starts_with("o5")
        || last.starts_with("text-embedding-")
        || last.starts_with("davinci")
        || last.starts_with("babbage")
}

/// OpenAI's published vocabularies, taken from `tiktoken_rs`' verified model
/// map rather than from local prefix guessing: a family only gets o200k when
/// the tokenizer crate documents that vocabulary for the id. Unknown ids
/// (`o5-unknown`, a future `gpt-6`) keep the conservative cl100k estimate
/// instead of claiming a vocabulary no source lists.
fn openai_family(last: &str) -> ModelFamily {
    match tiktoken_rs::tokenizer::get_tokenizer(last) {
        Some(tiktoken_rs::tokenizer::Tokenizer::O200kBase) => ModelFamily::OpenAiO200k,
        // `gpt-oss-*` uses the harmony encoding, which this crate does not
        // expose as a base BPE; estimating with cl100k is the honest fallback.
        Some(_) => ModelFamily::OpenAiCl100k,
        None => ModelFamily::OpenAiCl100k,
    }
}
