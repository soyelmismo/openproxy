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
    /// Returns a discounted copy of this price using `discount_pct` in `[0.0, 100.0)`.
    /// `0.0` (or non-positive) returns `*self` unchanged.
    #[must_use]
    pub fn apply_discount(self, discount_pct: f64) -> Self {
        if !discount_pct.is_finite() || discount_pct <= 0.0 {
            return self;
        }
        Self {
            input_per_1m: openproxy_types::apply_pricing_discount(self.input_per_1m, discount_pct),
            output_per_1m: openproxy_types::apply_pricing_discount(self.output_per_1m, discount_pct),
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

fn lookup_static_variants(provider: &str, model: &str) -> Option<Price> {
    if let Some(p) = lookup(provider, model) {
        return Some(p);
    }
    for stripped in candidate_normalized_forms(model) {
        if let Some(p) = lookup(provider, stripped) {
            return Some(p);
        }
    }
    None
}

pub fn lookup_with_db(conn: &Connection, provider: &str, model: &str) -> Option<Price> {
    // Audio first and provider-agnostic: whisper-class models are priced per
    // hour of audio and are routinely routed through resellers that models.dev
    // lists with `cost: null`. A provider-scoped DB row would shadow the real
    // list price, so the audio catalog wins whenever the model is known.
    if let Some(price) = lookup_audio_price(model) {
        return Some(price);
    }
    lookup_exact_in_db(conn, provider, model)
        // Kilo Code uses the Kilo API, which models.dev catalogs as `kilo`.
        // Keep this exact: a different route may carry a different tariff.
        .or_else(|| match provider {
            "kilocode" => lookup_exact_in_db(conn, "kilo", model),
            _ => None,
        })
        .or_else(|| lookup_db_variants(conn, provider, model))
        .or_else(|| lookup_catalog_alias(conn, provider, model))
        .or_else(|| lookup_db_normalized_variants(conn, provider, model))
        .or_else(|| lookup_static_variants(provider, model))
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
    combo_is_scheduled, lookup_combo_discount_pct, lookup_combo_price_at, lookup_combo_price_conservative, lookup_for_request,
    lookup_for_request_at, lookup_for_request_conservative, lookup_for_usage_at,
    parse_usage_timestamp,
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
            "ORDER BY (provider_id = ?2) DESC, ",
            "         CASE provider_id ",
            "             WHEN 'google' THEN 0 WHEN 'anthropic' THEN 0 WHEN 'openai' THEN 0 ",
            "             WHEN 'deepseek' THEN 0 WHEN 'zai' THEN 0 WHEN 'zhipuai' THEN 0 ",
            "             WHEN 'minimax' THEN 0 WHEN 'mistral' THEN 0 WHEN 'xai' THEN 0 ",
            "             WHEN 'poolside' THEN 0 ",
            "             WHEN 'merge-gateway' THEN 1 WHEN 'openrouter' THEN 2 ",
            "             ELSE CASE WHEN provider_id LIKE '%-plan%' THEN 4 ELSE 3 END ",
            "         END, ",
            "         (pricing_input_per_1m = 0 AND pricing_output_per_1m = 0), ",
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
