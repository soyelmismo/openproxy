use openproxy_types::{candidate_normalized_forms, normalize_model_id};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::LazyLock;

/// Combo-level pricing: flat rates and time-of-day schedules.
pub mod schedule;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PriceKind {
    #[default]
    Chat,
    Audio,
    Image,
    Video,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
pub struct Price {
    pub input_per_1m: f64,
    pub output_per_1m: f64,
    /// Cached-input rate, USD per 1M tokens, in the same unit as the other two
    /// rates. `None` bills cache reads at `input_per_1m` (see
    /// [`compute_cost_opt_with_cache`]): the ledger never derives a price from a
    /// percentage of another rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_per_1m: Option<f64>,
    #[serde(default)]
    pub kind: PriceKind,
    /// Audio duration pricing, in USD per hour of audio. Only meaningful for
    /// [`PriceKind::Audio`]. Whisper-class STT bills by the hour, not by token,
    /// and that unit cannot be expressed as a per-1M-token rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_per_hour: Option<f64>,
}

impl Price {
    /// Returns `true` when every configured rate on this price is zero (or unset).
    ///
    /// Used so `$0` free-tier or coding-plan catalog rows do not shadow a real
    /// non-zero metered tariff for the underlying model.
    #[must_use]
    pub fn is_zero(self) -> bool {
        self.input_per_1m <= 0.0
            && self.output_per_1m <= 0.0
            && self.cached_per_1m.unwrap_or(0.0) <= 0.0
            && self.audio_per_hour.unwrap_or(0.0) <= 0.0
    }

    /// Returns a discounted copy of this price using `discount_pct` in `[0.0, 100.0)`.
    /// `0.0` (or non-positive) returns `*self` unchanged.
    #[must_use]
    pub fn apply_discount(self, discount_pct: f64) -> Self {
        if !discount_pct.is_finite() || discount_pct <= 0.0 {
            return self;
        }
        Self {
            input_per_1m: openproxy_types::apply_pricing_discount(self.input_per_1m, discount_pct),
            output_per_1m: openproxy_types::apply_pricing_discount(
                self.output_per_1m,
                discount_pct,
            ),
            cached_per_1m: self
                .cached_per_1m
                .map(|r| openproxy_types::apply_pricing_discount(r, discount_pct)),
            kind: self.kind,
            audio_per_hour: self
                .audio_per_hour
                .map(|r| openproxy_types::apply_pricing_discount(r, discount_pct)),
        }
    }
}

const fn catalog_price(input_per_1m: f64, output_per_1m: f64, kind: PriceKind) -> Price {
    Price {
        input_per_1m,
        output_per_1m,
        cached_per_1m: None,
        kind,
        audio_per_hour: None,
    }
}

macro_rules! pricing_catalog {
    ($( ($provider:literal, $model:literal) => ($inp:expr, $out:expr $(, $kind:expr)? ) ),* $(,)?) => {{
        let mut table: HashMap<(&'static str, &'static str), Price> = HashMap::new();
        $(
            table.insert(
                ($provider, $model),
                catalog_price($inp, $out, pricing_catalog!(@kind $($kind)?)),
            );
        )*
        table
    }};
    (@kind) => {
        PriceKind::Chat
    };
    (@kind $kind:expr) => {
        $kind
    };
}

/// Model-keyed audio pricing catalog: USD per **hour** of audio.
///
/// Whisper-class STT providers bill by the hour of audio submitted, a unit that
/// has no per-token equivalent. Entries are keyed by normalized model id alone,
/// deliberately ignoring the provider: an operator routing `whisper-large-v3`
/// through a reseller must still see the vendor's official list price rather
/// than a blank cell, and provider-scoped keys were the reason audio always
/// priced at zero.
/// Keyed by *normalized model id*, never by provider: the rate belongs to the
/// model family, and reseller aliases (`@cf/openai/whisper-large-v3-turbo`,
/// `whisper-large-v3:free`) are the same model at a subsidised price. Only
/// the canonical published rate is stored, so a lookup can never return a
/// provider-specific discount as if it were the official price.
const AUDIO_PRICING_TABLE: &[(&str, f64)] = &[
    // Groq — https://groq.com/pricing (10s minimum billed per request)
    ("whisper-large-v3", 0.111),
    ("whisper-large-v3-turbo", 0.04),
    // OpenAI — https://openai.com/api/pricing
    ("whisper-1", 0.36),
    ("gpt-4o-transcribe", 0.36),
    ("gpt-4o-mini-transcribe", 0.18),
];

/// Strip provider prefix and reseller suffixes for zero-allocation audio lookup.
///
/// Deliberately more aggressive than [`normalize_model_id`]: STT ids arrive
/// with provider prefixes (`openai/whisper-1`), reseller suffixes
/// (`whisper-large-v3:free`) and arbitrary casing. The price is a property of
/// the model family, so all of that has to collapse away.
fn strip_audio_model_id(model: &str) -> &str {
    const SUFFIXES: &[&str] = &[
        ":free", "-free", ":beta", "-beta", ":latest", "-latest", ":online", "-online",
    ];
    let mut s = model.rsplit('/').next().unwrap_or(model).trim();
    loop {
        let mut stripped = None;
        for suffix in SUFFIXES {
            if s.len() > suffix.len() {
                let split = s.len() - suffix.len();
                if s.is_char_boundary(split) && s[split..].eq_ignore_ascii_case(suffix) {
                    stripped = Some(&s[..split]);
                    break;
                }
            }
        }
        match stripped {
            Some(rest) if !rest.is_empty() => s = rest,
            _ => break,
        }
    }
    s
}

/// Look up hourly audio pricing for a model, ignoring the provider.
///
/// Falls back through the same normalization ladder as the token catalog so
/// `openai/whisper-large-v3`, `whisper-large-v3:free` and `Whisper-Large-V3`
/// all resolve to the same rate.
pub fn lookup_audio_price_per_hour(model: &str) -> Option<f64> {
    let stripped = strip_audio_model_id(model);
    AUDIO_PRICING_TABLE
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(stripped))
        .map(|(_, rate)| *rate)
}

/// Build a [`Price`] for an audio model from the hourly table.
///
/// `input_per_1m` mirrors the hourly rate so callers that only understand the
/// token-shaped [`Price`] still see a non-zero number; cost math for
/// [`PriceKind::Audio`] reads [`Price::audio_per_hour`] exclusively.
pub fn lookup_audio_price(model: &str) -> Option<Price> {
    let per_hour = lookup_audio_price_per_hour(model)?;
    Some(Price {
        input_per_1m: per_hour,
        output_per_1m: 0.0,
        cached_per_1m: None,
        kind: PriceKind::Audio,
        audio_per_hour: Some(per_hour),
    })
}

static PRICING_TABLE: LazyLock<HashMap<(&'static str, &'static str), Price>> =
    LazyLock::new(|| {
        pricing_catalog! {
            // OpenRouter
            ("openrouter", "anthropic/claude-sonnet-4") => (3.0, 15.0),
            ("openrouter", "anthropic/claude-3-5-sonnet") => (3.0, 15.0),
            ("openrouter", "anthropic/claude-3-haiku") => (0.25, 1.25),
            ("openrouter", "openai/gpt-4o") => (2.5, 10.0),
            ("openrouter", "openai/gpt-4o-mini") => (0.15, 0.6),
            ("openrouter", "openai/gpt-4.1") => (2.0, 8.0),
            ("openrouter", "openai/gpt-4.1-mini") => (0.4, 1.6),
            ("openrouter", "google/gemini-2.5-pro") => (1.25, 10.0),
            ("openrouter", "google/gemini-2.5-flash") => (0.075, 0.30),
            ("openrouter", "meta-llama/llama-3.3-70b-instruct") => (0.59, 0.79),
            ("openrouter", "deepseek/deepseek-chat") => (0.14, 0.28),
            ("openrouter", "deepseek/deepseek-r1") => (0.55, 2.19),
            ("openrouter", "qwen/qwen-2.5-72b-instruct") => (0.23, 0.40),
            ("openrouter", "mistralai/mistral-large") => (2.0, 6.0),
            ("openrouter", "x-ai/grok-2") => (2.0, 10.0),

            // MiniMax
            ("minimax", "minimax-m2.1") => (0.2, 0.2),
            ("minimax", "MiniMax-M2") => (0.2, 0.2),
            ("minimax", "MiniMax-M3") => (1.0, 1.0),
            ("nvidia-nim", "minimaxai/minimax-m3") => (1.0, 1.0),
            ("tokenrouter", "MiniMax-M3") => (1.0, 1.0),

            // NVIDIA NIM
            ("nvidia-nim", "meta/llama-3.3-70b-instruct") => (0.77, 0.77),
            ("nvidia-nim", "meta/llama-3.1-8b-instruct") => (0.18, 0.18),
            ("nvidia-nim", "nvidia/nemotron-3-ultra-550b-a55b") => (0.77, 0.77),
            ("nvidia-nim", "moonshotai/kimi-k2.6") => (0.60, 2.50),
            ("nvidia-nim", "z-ai/glm-5.1") => (0.14, 0.28),
            ("nvidia-nim", "z-ai/glm-4.6") => (0.14, 0.28),

            // z.ai GLM
            ("zenmux", "z-ai/glm-5.2") => (0.14, 0.28),

            // Google Decisions API (System One) — $0.10 / 1M input, $0 output
            ("google", "gemini-decision-1") => (0.10, 0.0),
            ("google", "gemini-decision-2") => (0.10, 0.0),

            // Inception Labs Decisions API (System One) — $0.02 / 1M input, $0 output
            ("inceptionlabs", "mercury-decide") => (0.02, 0.0),

            // Vercel AI Gateway
            ("vercel-gateway", "zai/glm-5.2") => (0.0, 0.0),
            ("vercel-gateway", "zai/glm-5.2-fast") => (0.0, 0.0),
        }
    });

static PRICING_BY_MODEL: LazyLock<HashMap<&'static str, Price>> = LazyLock::new(|| {
    let mut by_model = HashMap::with_capacity(PRICING_TABLE.len());
    for (&(_, model), &price) in &*PRICING_TABLE {
        by_model.entry(model).or_insert(price);
    }
    by_model
});

static PRICING_BY_NORMALIZED: LazyLock<HashMap<String, Price>> = LazyLock::new(|| {
    let mut by_norm = HashMap::with_capacity(PRICING_TABLE.len());
    for (&(_, model), &price) in &*PRICING_TABLE {
        by_norm.entry(normalize_model_id(model)).or_insert(price);
    }
    by_norm
});

pub fn lookup(provider: &str, model: &str) -> Option<Price> {
    if let Some(price) = PRICING_TABLE.get(&(provider, model)) {
        return Some(*price);
    }
    if let Some(price) = PRICING_BY_MODEL.get(model) {
        return Some(*price);
    }
    let normalized = normalize_model_id(model);
    PRICING_BY_NORMALIZED.get(&normalized).copied()
}

fn lookup_db_variants(conn: &Connection, provider: &str, model: &str) -> Option<Price> {
    for stripped in candidate_normalized_forms(model) {
        if let Some(p) = lookup_exact_in_db(conn, provider, stripped) {
            return Some(p);
        }
    }
    None
}

// Keep punctuation folding narrower than capability matching: never discard a
// dated/versioned release until the older, less precise fallback is tried.
pub fn catalog_model_key(model: &str) -> String {
    let leaf = model
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let mut alias = leaf.as_str();
    while let Some(base) = ["-sonar", " sonar", ":free", "-free", " free"]
        .iter()
        .find_map(|suffix| alias.strip_suffix(suffix))
    {
        alias = base.trim_end();
    }
    alias
        .chars()
        .filter(|c| !matches!(c, '.' | '-' | '_' | ' '))
        .collect()
}

fn lookup_catalog_alias(conn: &Connection, provider: &str, model: &str) -> Option<Price> {
    let key = catalog_model_key(model);
    if key.is_empty() {
        return None;
    }
    lookup_catalog_key(conn, CATALOG_BY_PRICING_KEY_SQL, &key, provider)
}

fn lookup_db_normalized_variants(conn: &Connection, provider: &str, model: &str) -> Option<Price> {
    for form in std::iter::once(model).chain(candidate_normalized_forms(model)) {
        let key = normalize_model_id(form);
        if let Some(price) = lookup_catalog_key(conn, CATALOG_BY_NORMALIZED_ID_SQL, &key, provider)
        {
            return Some(price);
        }
    }
    None
}

/// Canonical catalog aliases for route/reseller model IDs whose naming does not
/// match `models.dev` by punctuation folding alone. Matched against the leaf
/// model ID (after the last `/`, stripped of free/tier suffixes, ASCII
/// case-insensitive).
const PRICING_MODEL_ALIASES: &[(&str, &str)] = &[
    ("subq-savant-latest", "subq-savant-1.5"),
    ("gemewni-4-carbon", "gemini-4-carbon"),
    ("glmeow-5.3", "glm-5.3"),
    (
        "deepseek-v4.1-flash-1017-uncen",
        "deepseek-v4.1-flash-1017-uncensored",
    ),
    ("grok-4.7-build-fast", "grok-4.7"),
    ("nemotron-3.5-super", "nemotron-3.5-super-vl"),
    ("nemotron-3.5-super-vl-120b-a12b", "nemotron-3.5-super-vl"),
    ("nemotron-3.5-lightning-30b-a3b", "nemotron-3.5-lightning"),
    (
        "nemotron-3-nano-omni-30b-a3b-reasoning",
        "nemotron-3-nano-omni-30b-tee",
    ),
    ("mistral-large-4-1t-a52b", "mistral-large-4"),
];

fn strip_ascii_suffixes_ci<'a>(mut s: &'a str, suffixes: &[&str]) -> &'a str {
    loop {
        let mut matched = None;
        for suffix in suffixes {
            if s.len() > suffix.len() {
                let split = s.len() - suffix.len();
                if s.is_char_boundary(split) && s[split..].eq_ignore_ascii_case(suffix) {
                    matched = Some(s[..split].trim_end());
                    break;
                }
            }
        }
        match matched {
            Some(rest) if !rest.is_empty() => s = rest,
            _ => break,
        }
    }
    s
}

fn lookup_canonical_alias(conn: &Connection, provider: &str, model: &str) -> Option<Price> {
    const FREE_SUFFIXES: &[&str] = &["-free-trial", ":free", "-free", " free"];
    let leaf = model.rsplit('/').next().unwrap_or(model).trim();
    let stripped = strip_ascii_suffixes_ci(leaf, FREE_SUFFIXES);
    let canonical = PRICING_MODEL_ALIASES
        .iter()
        .find(|(alias, _)| alias.eq_ignore_ascii_case(stripped))
        .map(|(_, target)| *target)?;
    lookup_catalog_alias(conn, provider, canonical)
        .or_else(|| lookup_db_normalized_variants(conn, provider, canonical))
}

fn lookup_relaxed_suffix_variants(conn: &Connection, provider: &str, model: &str) -> Option<Price> {
    const RELAXED_SUFFIXES: &[&str] = &[
        "-free-trial",
        ":free",
        "-free",
        " free",
        "-preview",
        ":preview",
        "-latest",
        ":latest",
        "-economy",
    ];
    let stripped = strip_ascii_suffixes_ci(model.trim(), RELAXED_SUFFIXES);
    if stripped.eq_ignore_ascii_case(model.trim()) {
        return None;
    }
    lookup_catalog_alias(conn, provider, stripped)
        .or_else(|| lookup_db_normalized_variants(conn, provider, stripped))
}

fn lookup_static_variants(provider: &str, model: &str) -> Option<Price> {
    let mut zero_fallback = None;
    for candidate in std::iter::once(model).chain(candidate_normalized_forms(model)) {
        if let Some(p) = lookup(provider, candidate) {
            if !p.is_zero() {
                return Some(p);
            }
            zero_fallback.get_or_insert(p);
        }
    }
    zero_fallback
}

pub fn lookup_with_db(conn: &Connection, provider: &str, model: &str) -> Option<Price> {
    // Audio first and provider-agnostic: whisper-class models are priced per
    // hour of audio and are routinely routed through resellers that models.dev
    // lists with `cost: null`. A provider-scoped DB row would shadow the real
    // list price, so the audio catalog wins whenever the model is known.
    if let Some(price) = lookup_audio_price(model) {
        return Some(price);
    }

    // Prefer any non-zero real catalog price over a `$0` free-tier or
    // coding-plan row: `-free`/`:free` and zero-priced reseller routes still
    // run the underlying model and should report its real metered tariff.
    // Keep the first `$0` match only as a fallback when no non-zero tariff
    // exists anywhere for the model (e.g. `kilo-auto/free`).
    let mut zero_fallback: Option<Price> = None;
    let mut consider = |candidate: Option<Price>| -> Option<Price> {
        let p = candidate?;
        if !p.is_zero() {
            return Some(p);
        }
        zero_fallback.get_or_insert(p);
        None
    };

    if let Some(p) = consider(lookup_exact_in_db(conn, provider, model)) {
        return Some(p);
    }
    // Kilo Code uses the Kilo API, which models.dev catalogs as `kilo`.
    if provider == "kilocode"
        && let Some(p) = consider(lookup_exact_in_db(conn, "kilo", model))
    {
        return Some(p);
    }
    if let Some(p) = consider(lookup_db_variants(conn, provider, model)) {
        return Some(p);
    }
    if let Some(p) = consider(lookup_catalog_alias(conn, provider, model)) {
        return Some(p);
    }
    if let Some(p) = consider(lookup_db_normalized_variants(conn, provider, model)) {
        return Some(p);
    }
    if let Some(p) = consider(lookup_canonical_alias(conn, provider, model)) {
        return Some(p);
    }
    if let Some(p) = consider(lookup_relaxed_suffix_variants(conn, provider, model)) {
        return Some(p);
    }
    if let Some(p) = consider(lookup_static_variants(provider, model)) {
        return Some(p);
    }
    zero_fallback
}

/// The combo's flat list price, when the operator set one.
///
/// See [`schedule::lookup_combo_price`]: this re-export is the legacy accessor
/// that ignores a combo's
/// [`openproxy_types::pricing_schedule::PricingSchedule`] entirely. Billing
/// paths use [`lookup_for_request_at`] (or
/// [`lookup_for_request_conservative`] to reserve credits) so a combo that only
/// carries a schedule is still priced.
pub use schedule::lookup_combo_price;
pub use schedule::{
    combo_is_scheduled, lookup_combo_discount_pct, lookup_combo_price_at,
    lookup_combo_price_conservative, lookup_for_request, lookup_for_request_at,
    lookup_for_request_conservative, lookup_for_usage_at, parse_usage_timestamp,
};

crate::def_table_select!(
    pricing_select,
    "model_capabilities_sync",
    "pricing_input_per_1m, pricing_output_per_1m, pricing_cached_per_1m"
);

fn lookup_exact_in_db(conn: &Connection, provider: &str, model: &str) -> Option<Price> {
    use rusqlite::OptionalExtension;
    let result: Result<Option<(f64, f64, Option<f64>)>, _> = conn
        .query_row(
            pricing_select!(
                "WHERE provider_id = ?1 AND model_id = ?2 \
                 AND pricing_input_per_1m IS NOT NULL \
                 AND pricing_output_per_1m IS NOT NULL"
            ),
            rusqlite::params![provider, model],
            |row| crate::map_row_tuple!(row => ((0, f64), (1, f64), (2, Option<f64>))),
        )
        .optional();
    result.ok().flatten().map(|(inp, out, cached)| Price {
        input_per_1m: inp,
        output_per_1m: out,
        cached_per_1m: cached,
        ..Default::default()
    })
}

macro_rules! catalog_key_sql {
    ($column:literal) => {
        concat!(
            "SELECT pricing_input_per_1m, pricing_output_per_1m, pricing_cached_per_1m ",
            "FROM model_capabilities_sync ",
            "WHERE ",
            $column,
            " = ?1 ",
            "  AND pricing_input_per_1m IS NOT NULL AND pricing_output_per_1m IS NOT NULL ",
            "  AND (provider_id = ?2 OR ((pricing_input_per_1m > 0 OR pricing_output_per_1m > 0) ",
            "       AND provider_id NOT LIKE '%-coding-plan%' AND provider_id NOT LIKE '%-token-plan-intl')) ",
            "ORDER BY (pricing_input_per_1m = 0 AND pricing_output_per_1m = 0), ",
            "         (provider_id = ?2) DESC, ",
            "         CASE provider_id ",
            "             WHEN 'google' THEN 0 WHEN 'anthropic' THEN 0 WHEN 'openai' THEN 0 ",
            "             WHEN 'deepseek' THEN 0 WHEN 'zai' THEN 0 WHEN 'zhipuai' THEN 0 ",
            "             WHEN 'minimax' THEN 0 WHEN 'mistral' THEN 0 WHEN 'xai' THEN 0 ",
            "             WHEN 'poolside' THEN 0 ",
            "             WHEN 'merge-gateway' THEN 1 WHEN 'openrouter' THEN 2 ",
            "             ELSE CASE WHEN provider_id LIKE '%-plan%' THEN 4 ELSE 3 END ",
            "         END, ",
            "         provider_id, model_id ",
            "LIMIT 1"
        )
    };
}

const CATALOG_BY_PRICING_KEY_SQL: &str = catalog_key_sql!("pricing_model_key");
const CATALOG_BY_NORMALIZED_ID_SQL: &str = catalog_key_sql!("model_id_normalized");

fn lookup_catalog_key(
    conn: &Connection,
    sql: &'static str,
    key: &str,
    provider: &str,
) -> Option<Price> {
    // Scoped prices win, even explicit zero. For cross-provider reference
    // pricing prefer first-party catalogs and published metered prices over
    // reseller offers. A coding-plan zero is not a cross-provider price.
    conn.prepare_cached(sql)
        .ok()?
        .query_row(rusqlite::params![key, provider], |row| {
            Ok(Price {
                input_per_1m: row.get(0)?,
                output_per_1m: row.get(1)?,
                cached_per_1m: row.get(2)?,
                ..Default::default()
            })
        })
        .ok()
}

pub fn compute_cost_opt_with_cache(
    price: Option<Price>,
    prompt_tokens: u32,
    completion_tokens: u32,
    cached_tokens: Option<u32>,
) -> Option<f64> {
    let price = price?;
    match price.kind {
        // Audio bills by duration, never by token. `prompt_tokens` carries
        // *milliseconds* of audio on this path (see `UsageInput::audio_ms`), so
        // the per-hour rate converts as ms / 3_600_000 * usd_per_hour.
        PriceKind::Audio => {
            let per_hour = price.audio_per_hour.unwrap_or(price.input_per_1m);
            let hours = f64::from(prompt_tokens) / 3_600_000.0;
            Some(per_hour * hours)
        }
        PriceKind::Image => Some(price.input_per_1m * f64::from(prompt_tokens) / 1_000_000.0),
        _ => {
            let cached = cached_tokens.unwrap_or(0).min(prompt_tokens);
            let non_cached = prompt_tokens.saturating_sub(cached);
            // Every rate is USD per 1M tokens, cached included. Without an
            // explicit cached rate, cache reads bill at the input rate: no
            // percentage is ever derived from the input rate.
            let cached_price_per_1m = price.cached_per_1m.unwrap_or(price.input_per_1m);
            let input_cost = (price.input_per_1m * f64::from(non_cached)
                + cached_price_per_1m * f64::from(cached))
                / 1_000_000.0;
            let output_cost = price.output_per_1m * f64::from(completion_tokens) / 1_000_000.0;
            Some(input_cost + output_cost)
        }
    }
}

pub fn compute_cost_opt(
    price: Option<Price>,
    prompt_tokens: u32,
    completion_tokens: u32,
) -> Option<f64> {
    compute_cost_opt_with_cache(price, prompt_tokens, completion_tokens, None)
}

pub fn compute_cost_with_cache(
    price: Option<Price>,
    prompt_tokens: u32,
    completion_tokens: u32,
    cached_tokens: Option<u32>,
) -> f64 {
    compute_cost_opt_with_cache(price, prompt_tokens, completion_tokens, cached_tokens)
        .unwrap_or(0.0)
}

pub fn compute_cost(price: Option<Price>, prompt_tokens: u32, completion_tokens: u32) -> f64 {
    compute_cost_opt(price, prompt_tokens, completion_tokens).unwrap_or(0.0)
}

#[cfg(test)]
#[path = "../tests/unit/pricing.rs"]
mod tests;
