use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

use super::count_tokens_cl100k;
use super::family::{ModelFamily, family_for_model};

/// A tiktoken-style BPE vocab (bytes -> rank) with its pre-tokenizer pattern.
struct TiktokenCustom {
    ranks: HashMap<Box<[u8]>, u32>,
    split: fancy_regex::Regex,
}

fn tokenizer_dir() -> std::path::PathBuf {
    std::env::var("OPENPROXY_TOKENIZER_DIR").map_or_else(
        |_| std::path::PathBuf::from("/root/.openproxy/tokenizers"),
        std::path::PathBuf::from,
    )
}

/// Pinned artifacts are optional in normal operation (missing files fall back
/// to cl100k) but must never be silently accepted when the operator asks for
/// strict accounting: `OPENPROXY_TOKENIZER_STRICT=1` turns every missing or
/// hash-mismatched artifact into an error log and `validate_tokenizer_assets`
/// into a hard failure.
fn strict_assets() -> bool {
    std::env::var("OPENPROXY_TOKENIZER_STRICT")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes"))
}

#[derive(Debug, serde::Deserialize)]
pub(super) struct Manifest {
    pub(super) artifacts: Vec<ManifestArtifact>,
    #[serde(default)]
    templates: Vec<ManifestTemplate>,
}

#[derive(Debug, serde::Deserialize)]
struct ManifestTemplate {
    pub(super) id: String,
    embedded: bool,
    pub(super) sha256: String,
    #[serde(default)]
    bytes: Option<u64>,
}

#[derive(Debug, serde::Deserialize)]
pub(super) struct ManifestArtifact {
    pub(super) id: String,
    kind: String,
    filename: String,
    #[serde(default)]
    legacy_filenames: Vec<String>,
    pub(super) url: String,
    pub(super) revision: String,
    pub(super) sha256: String,
    #[serde(default)]
    bytes: Option<u64>,
}

static MANIFEST: OnceLock<Option<Manifest>> = OnceLock::new();

pub(super) fn manifest() -> Option<&'static Manifest> {
    MANIFEST
        .get_or_init(|| {
            match serde_json::from_str::<Manifest>(include_str!(
                "../../assets/tokenizers/manifest.json"
            )) {
                Ok(manifest) => Some(manifest),
                Err(error) => {
                    tracing::error!(%error, "tokenizer manifest is invalid");
                    None
                }
            }
        })
        .as_ref()
}

fn artifact(id: &str) -> Option<&'static ManifestArtifact> {
    manifest()?.artifacts.iter().find(|a| a.id == id)
}

/// Resolve the artifact path, preferring the pinned versioned filename and
/// only then a legacy compatibility name. Returns whether the file is the
/// pinned versioned artifact (and therefore must match the manifest hash).
fn resolve_artifact_path(
    dir: &Path,
    artifact: &ManifestArtifact,
) -> Option<(std::path::PathBuf, bool)> {
    let versioned = dir.join(&artifact.filename);
    if versioned.is_file() {
        return Some((versioned, true));
    }
    for legacy in &artifact.legacy_filenames {
        let path = dir.join(legacy);
        if path.is_file() {
            return Some((path, false));
        }
    }
    None
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn note_missing_artifact(artifact: &ManifestArtifact, dir: &Path) {
    if strict_assets() {
        tracing::error!(
            artifact = %artifact.id,
            dir = %dir.display(),
            filename = %artifact.filename,
            "required tokenizer artifact is missing; strict accounting is enabled"
        );
    } else {
        tracing::warn!(
            artifact = %artifact.id,
            dir = %dir.display(),
            filename = %artifact.filename,
            "tokenizer artifact unavailable; using cl100k fallback"
        );
    }
}

/// Load a manifest artifact and verify its sha256 when it is the pinned
/// versioned file. Legacy compatibility names are accepted without a hash
/// (the manifest does not pin them) but are logged as such.
fn load_artifact_bytes(artifact: &ManifestArtifact) -> Option<Vec<u8>> {
    let dir = tokenizer_dir();
    let Some((path, versioned)) = resolve_artifact_path(&dir, artifact) else {
        note_missing_artifact(artifact, &dir);
        return None;
    };
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "failed to read tokenizer artifact");
            return None;
        }
    };
    if versioned {
        let actual = sha256_hex(&bytes);
        if actual != artifact.sha256 {
            if strict_assets() {
                tracing::error!(
                    artifact = %artifact.id,
                    path = %path.display(),
                    expected = %artifact.sha256,
                    actual = %actual,
                    "tokenizer artifact sha256 mismatch; strict accounting is enabled"
                );
            } else {
                tracing::warn!(
                    artifact = %artifact.id,
                    path = %path.display(),
                    expected = %artifact.sha256,
                    actual = %actual,
                    "tokenizer artifact sha256 mismatch; using cl100k fallback"
                );
            }
            return None;
        }
        if let Some(expected) = artifact.bytes
            && bytes.len() as u64 != expected
        {
            tracing::warn!(
                artifact = %artifact.id,
                path = %path.display(),
                expected,
                actual = bytes.len(),
                "tokenizer artifact size differs from the manifest"
            );
        }
    } else {
        tracing::warn!(
            artifact = %artifact.id,
            path = %path.display(),
            "legacy tokenizer filename used; sha256 is not pinned for this name"
        );
    }
    Some(bytes)
}

/// Validate every pinned artifact under `dir` (used by tests and operators).
/// Legacy filenames satisfy presence but not hash verification; a missing or
/// corrupt versioned artifact is always reported, regardless of
/// `OPENPROXY_TOKENIZER_STRICT`.
pub fn validate_tokenizer_assets(dir: &Path) -> Result<(), Vec<String>> {
    let Some(manifest) = manifest() else {
        return Err(vec!["tokenizer manifest is invalid".to_string()]);
    };
    let mut problems = Vec::new();
    for artifact in &manifest.artifacts {
        if artifact.revision.len() != 40 || !artifact.url.contains(&artifact.revision) {
            problems.push(format!(
                "artifact '{}' does not pin a 40-char revision in its URL",
                artifact.id
            ));
        }
        let Some((path, versioned)) = resolve_artifact_path(dir, artifact) else {
            problems.push(format!(
                "missing tokenizer artifact '{}' ({})",
                artifact.id, artifact.filename
            ));
            continue;
        };
        if !versioned {
            continue;
        }
        match std::fs::read(&path) {
            Ok(bytes) => {
                let actual = sha256_hex(&bytes);
                if actual != artifact.sha256 {
                    problems.push(format!(
                        "sha256 mismatch for '{}' at {}: expected {}, got {}",
                        artifact.id,
                        path.display(),
                        artifact.sha256,
                        actual
                    ));
                }
                if let Some(expected) = artifact.bytes
                    && bytes.len() as u64 != expected
                {
                    problems.push(format!(
                        "size mismatch for '{}' at {}: expected {}, got {}",
                        artifact.id,
                        path.display(),
                        expected,
                        bytes.len()
                    ));
                }
            }
            Err(error) => problems.push(format!(
                "cannot read tokenizer artifact '{}' at {}: {error}",
                artifact.id,
                path.display()
            )),
        }
    }
    for template in &manifest.templates {
        if !template.embedded {
            continue;
        }
        let actual = sha256_hex(crate::prompt_template::QWEN3_CODER_NEXT_TEMPLATE.as_bytes());
        if actual != crate::prompt_template::QWEN3_CODER_NEXT_TEMPLATE_SHA256 {
            problems.push(format!(
                "embedded template '{}' does not match its compiled sha256 constant",
                template.id
            ));
        }
        if actual != template.sha256 {
            problems.push(format!(
                "embedded template '{}' sha256 mismatch: expected {}, got {}",
                template.id, template.sha256, actual
            ));
        }
        if let Some(expected) = template.bytes
            && crate::prompt_template::QWEN3_CODER_NEXT_TEMPLATE.len() as u64 != expected
        {
            problems.push(format!(
                "embedded template '{}' size mismatch: expected {}, got {}",
                template.id,
                expected,
                crate::prompt_template::QWEN3_CODER_NEXT_TEMPLATE.len()
            ));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

static CLAUDE_TOK: OnceLock<Option<Arc<TiktokenCustom>>> = OnceLock::new();
static KIMI_TOK: OnceLock<Option<Arc<TiktokenCustom>>> = OnceLock::new();
static QWEN_TOK: OnceLock<Option<Arc<tokenizers::Tokenizer>>> = OnceLock::new();
static DEEPSEEK_V32_TOK: OnceLock<Option<Arc<tokenizers::Tokenizer>>> = OnceLock::new();
static GLM_TOK: OnceLock<Option<Arc<tokenizers::Tokenizer>>> = OnceLock::new();
static MINIMAX_TOK: OnceLock<Option<Arc<tokenizers::Tokenizer>>> = OnceLock::new();
static O200K: OnceLock<tiktoken_rs::CoreBPE> = OnceLock::new();

/// Anthropic's official npm tokenizer file (`@anthropic-ai/tokenizer`
/// claude.json). Format: `"<literal_token> <reserved_rank> <b64> <b64> ..."`
/// where the first entry is a literal byte token occupying `reserved_rank`,
/// and the remaining base64 tokens take sequential ranks that skip it.
/// The wrapper normalizes input with NFKC before encoding.
fn load_claude_ranks(path: &Path) -> Option<TiktokenCustom> {
    let raw = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let pat_str = v.get("pat_str")?.as_str()?.to_string();
    let items: Vec<&str> = v.get("bpe_ranks")?.as_str()?.split(' ').collect();
    if items.len() < 3 {
        return None;
    }
    let literal: Box<[u8]> = Box::from(items[0].as_bytes());
    let reserved: usize = items[1].parse().ok()?;
    let mut ranks: HashMap<Box<[u8]>, u32> = HashMap::with_capacity(items.len());
    for (i, item) in items[2..].iter().enumerate() {
        let bytes = B64.decode(item).ok()?.into_boxed_slice();
        let rank = if i < reserved { i as u32 } else { i as u32 + 1 };
        ranks.insert(bytes, rank);
    }
    ranks.insert(literal, reserved as u32);
    let split = fancy_regex::Regex::new(&pat_str).ok()?;
    Some(TiktokenCustom { ranks, split })
}

/// Standard tiktoken vocab file: one `"<b64> <rank>"` pair per line
/// (Moonshot Kimi-K2 `tiktoken.model`), paired with Kimi's own pre-tokenizer
/// pattern from `tokenization_kimi.py` (Han-aware, with `&&` class
/// intersections that fancy_regex supports).
const KIMI_PAT_STR: &str = r"[\p{Han}]+|[^\r\n\p{L}\p{N}]?[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}&&[^\p{Han}]]*[\p{Ll}\p{Lm}\p{Lo}\p{M}&&[^\p{Han}]]+(?i:'s|'t|'re|'ve|'m|'ll|'d)?|[^\r\n\p{L}\p{N}]?[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}&&[^\p{Han}]]+[\p{Ll}\p{Lm}\p{Lo}\p{M}&&[^\p{Han}]]*(?i:'s|'t|'re|'ve|'m|'ll|'d)?|\p{N}{1,3}| ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+|\s+(?!\S)|\s+";

fn load_kimi_ranks_bytes(raw: &[u8]) -> Option<TiktokenCustom> {
    let raw = std::str::from_utf8(raw).ok()?;
    let mut ranks: HashMap<Box<[u8]>, u32> = HashMap::with_capacity(raw.len() / 12);
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut it = line.split(' ');
        let tok = it.next()?;
        let rank: u32 = it.next()?.parse().ok()?;
        ranks.insert(B64.decode(tok).ok()?.into_boxed_slice(), rank);
    }
    let split = fancy_regex::Regex::new(KIMI_PAT_STR).ok()?;
    Some(TiktokenCustom { ranks, split })
}

fn custom(
    cell: &'static OnceLock<Option<Arc<TiktokenCustom>>>,
    id: &'static str,
    load: fn(&[u8]) -> Option<TiktokenCustom>,
) -> Option<Arc<TiktokenCustom>> {
    cell.get_or_init(|| {
        let artifact = artifact(id)?;
        if artifact.kind != "tiktoken_ranks" {
            tracing::warn!(artifact = %artifact.id, kind = %artifact.kind, "unexpected artifact kind for custom tokenizer");
            return None;
        }
        let bytes = load_artifact_bytes(artifact)?;
        match load(&bytes) {
            Some(t) => Some(Arc::new(t)),
            None => {
                tracing::warn!(artifact = %artifact.id, "failed to parse custom tokenizer");
                None
            }
        }
    })
    .clone()
}

fn hf(
    cell: &'static OnceLock<Option<Arc<tokenizers::Tokenizer>>>,
    id: &'static str,
) -> Option<Arc<tokenizers::Tokenizer>> {
    cell.get_or_init(|| {
        let artifact = artifact(id)?;
        if artifact.kind != "hf_tokenizer_json" {
            tracing::warn!(artifact = %artifact.id, kind = %artifact.kind, "unexpected artifact kind for HF tokenizer");
            return None;
        }
        let bytes = load_artifact_bytes(artifact)?;
        match tokenizers::Tokenizer::from_bytes(&bytes) {
            Ok(t) => Some(Arc::new(t)),
            Err(error) => {
                tracing::warn!(artifact = %artifact.id, %error, "failed to parse HF tokenizer");
                None
            }
        }
    })
    .clone()
}

fn claude_custom() -> Option<Arc<TiktokenCustom>> {
    CLAUDE_TOK
        .get_or_init(|| {
            let path = tokenizer_dir().join("claude.json");
            match load_claude_ranks(&path) {
                Some(t) => {
                    tracing::debug!(
                        path = %path.display(),
                        "loaded Anthropic npm tokenizer as a labelled legacy heuristic"
                    );
                    Some(Arc::new(t))
                }
                None => {
                    tracing::warn!(
                        path = %path.display(),
                        "Anthropic npm tokenizer unavailable; using cl100k fallback"
                    );
                    None
                }
            }
        })
        .clone()
}

pub(super) fn o200k() -> &'static tiktoken_rs::CoreBPE {
    O200K.get_or_init(|| match tiktoken_rs::o200k_base() {
        Ok(vocab) => vocab,
        Err(err) => panic!("built-in o200k_base vocab must load: {err}"),
    })
}

/// True when the family's pinned tokenizer is actually loaded. Used by the
/// prompt-template path: a rendered prompt is only counted with the exact
/// family tokenizer, never silently with cl100k.
pub fn has_family_tokenizer(model: &str) -> bool {
    match family_for_model(model) {
        ModelFamily::Claude => claude_custom().is_some(),
        ModelFamily::Kimi => custom(&KIMI_TOK, "kimi-k2.7-code", load_kimi_ranks_bytes).is_some(),
        ModelFamily::Qwen3 => hf(&QWEN_TOK, "qwen3-coder-next").is_some(),
        ModelFamily::DeepSeekV32 => hf(&DEEPSEEK_V32_TOK, "deepseek-v3.2").is_some(),
        ModelFamily::Glm53 => hf(&GLM_TOK, "glm-5.3").is_some(),
        ModelFamily::MiniMaxM3 => hf(&MINIMAX_TOK, "minimax-m3").is_some(),
        ModelFamily::OpenAiO200k | ModelFamily::OpenAiCl100k => true,
        ModelFamily::Fallback => false,
    }
}

/// Count tokens of `text` using a pre-resolved [`ModelFamily`].
pub(super) fn count_tokens_for_family(family: ModelFamily, text: &str) -> u32 {
    match family {
        ModelFamily::Claude => match claude_custom() {
            Some(t) => count_custom(&t, text, true),
            None => count_tokens_cl100k(text),
        },
        ModelFamily::Kimi => match custom(&KIMI_TOK, "kimi-k2.7-code", load_kimi_ranks_bytes) {
            Some(t) => count_custom(&t, text, false),
            None => count_tokens_cl100k(text),
        },
        ModelFamily::Qwen3 => match hf(&QWEN_TOK, "qwen3-coder-next") {
            Some(t) => count_hf(&t, text),
            None => count_tokens_cl100k(text),
        },
        ModelFamily::DeepSeekV32 => match hf(&DEEPSEEK_V32_TOK, "deepseek-v3.2") {
            Some(t) => count_hf(&t, text),
            None => count_tokens_cl100k(text),
        },
        ModelFamily::Glm53 => match hf(&GLM_TOK, "glm-5.3") {
            Some(t) => count_hf(&t, text),
            None => count_tokens_cl100k(text),
        },
        ModelFamily::MiniMaxM3 => match hf(&MINIMAX_TOK, "minimax-m3") {
            Some(t) => count_hf(&t, text),
            None => count_tokens_cl100k(text),
        },
        ModelFamily::OpenAiO200k => {
            u32::try_from(o200k().encode_ordinary(text).len()).unwrap_or(u32::MAX)
        }
        ModelFamily::OpenAiCl100k | ModelFamily::Fallback => count_tokens_cl100k(text),
    }
}

/// Count tokens of `text` with the tokenizer of `model`'s family.
/// `model` is the best-known model id (upstream id preferred over the client
/// name); `None` or unknown families use cl100k_base.
pub fn count_tokens_for_model(model: Option<&str>, text: &str) -> u32 {
    let family = model.map_or(ModelFamily::Fallback, family_for_model);
    count_tokens_for_family(family, text)
}

fn count_hf(t: &tokenizers::Tokenizer, text: &str) -> u32 {
    t.encode(text, false).map_or_else(
        |_| count_tokens_cl100k(text),
        |e| u32::try_from(e.get_ids().len()).unwrap_or(u32::MAX),
    )
}

/// tiktoken-style count: NFKC-normalize (Anthropic wrapper behavior, skipped
/// for pure ASCII), pre-split with the vocab's pattern directly via iterator,
/// then BPE-merge each piece.
fn count_custom(t: &TiktokenCustom, text: &str, nfkc: bool) -> u32 {
    let normalized: std::borrow::Cow<'_, str> = if nfkc && !text.is_ascii() {
        use unicode_normalization::UnicodeNormalization;
        text.nfkc().collect::<String>().into()
    } else {
        std::borrow::Cow::Borrowed(text)
    };
    let mut total: u32 = 0;
    for m in t.split.find_iter(&normalized) {
        let Ok(m) = m else {
            break;
        };
        let bytes = m.as_str().as_bytes();
        if bytes.is_empty() {
            continue;
        }
        if bytes.len() == 1 || t.ranks.contains_key(bytes) {
            total = total.saturating_add(1); // every single byte is in these vocabs
        } else {
            total = total.saturating_add(bpe_token_count(bytes, &t.ranks));
        }
    }
    total
}

#[derive(PartialEq, Eq)]
struct Merge {
    start: u32,
    rank: u32,
}

impl Ord for Merge {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Inverted so BinaryHeap pops the smallest rank first (leftmost on ties).
        other
            .rank
            .cmp(&self.rank)
            .then(other.start.cmp(&self.start))
    }
}

impl PartialOrd for Merge {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

struct BpeState {
    prev: u32,
    end: u32,
    next_end: u32,
    next_rank: u32,
}

const MAX_BPE_SCRATCH_CAP: usize = 4096;

thread_local! {
    static BPE_SCRATCH: std::cell::RefCell<(Vec<BpeState>, std::collections::BinaryHeap<Merge>)> =
        const { std::cell::RefCell::new((Vec::new(), std::collections::BinaryHeap::new())) };
}

/// Faithful port of tiktoken's `_byte_pair_merge_large`; returns the number of
/// tokens the piece merges into. Uses compact `u32` indices and bounded
/// thread-local scratch buffers to minimize per-piece heap allocations.
fn bpe_token_count(piece: &[u8], ranks: &HashMap<Box<[u8]>, u32>) -> u32 {
    const MAX: u32 = u32::MAX;
    if piece.len() < 2 {
        return u32::try_from(piece.len()).unwrap_or(u32::MAX);
    }
    let Ok(piece_len) = u32::try_from(piece.len()) else {
        return u32::MAX;
    };
    if piece_len > u32::MAX - 2 {
        return u32::MAX;
    }

    BPE_SCRATCH.with_borrow_mut(|(state, heap)| {
        state.clear();
        heap.clear();
        state.reserve(piece.len());
        heap.reserve(piece.len());

        state.push(BpeState {
            prev: u32::MAX,
            end: 1,
            next_end: 2,
            next_rank: MAX,
        });
        for i in 0..piece_len - 1 {
            let i_usize = i as usize;
            if let Some(&rank) = ranks.get(&piece[i_usize..i_usize + 2]) {
                heap.push(Merge { start: i, rank });
                state[i_usize].next_rank = rank;
            }
            state.push(BpeState {
                prev: i,
                end: i + 2,
                next_end: i + 3,
                next_rank: MAX,
            });
        }

        let potential_merge = |state: &mut [BpeState],
                               heap: &mut std::collections::BinaryHeap<Merge>,
                               start: u32,
                               next_end_item: u32| {
            let start_usize = start as usize;
            state[start_usize].next_end = next_end_item;
            state[start_usize].next_rank = MAX; // always invalidate the old merge
            if next_end_item <= piece_len
                && let Some(&rank) = ranks.get(&piece[start_usize..next_end_item as usize])
            {
                heap.push(Merge { start, rank });
                state[start_usize].next_rank = rank;
            }
        };

        while let Some(left) = heap.pop() {
            if left.rank == MAX {
                break;
            }
            let left_start = left.start;
            let left_idx = left_start as usize;
            if left.rank != state[left_idx].next_rank {
                continue; // this merge was invalidated; ignore it
            }

            let right_start = state[left_idx].end;
            let right_end = state[left_idx].next_end;
            let right_next_end = state[right_start as usize].next_end;

            // Merge left and right into a single token
            state[left_idx].end = right_end;
            potential_merge(state, heap, left_start, right_next_end);
            if (right_end as usize) < state.len() {
                state[right_end as usize].prev = left_start;
            }
            if left_start > 0 {
                let prev_start = state[left_idx].prev;
                potential_merge(state, heap, prev_start, right_end);
            }
            state[right_start as usize].next_rank = MAX;
        }

        let mut count: u32 = 0;
        let mut i: usize = 0;
        while i < state.len() {
            count += 1;
            i = state[i].end as usize;
        }

        state.clear();
        if state.capacity() > MAX_BPE_SCRATCH_CAP {
            state.shrink_to(MAX_BPE_SCRATCH_CAP);
        }
        heap.clear();
        if heap.capacity() > MAX_BPE_SCRATCH_CAP {
            heap.shrink_to(MAX_BPE_SCRATCH_CAP);
        }

        count
    })
}
