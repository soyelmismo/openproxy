//! Filter and WHERE-clause builder for usage queries.

use openproxy_types::ids::{AccountId, ApiKeyId, ComboId, ProviderId};
use rusqlite::{Row, ToSql};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageFilter {
    /// Inclusive lower bound on `created_at` (ISO-8601).
    pub from: Option<String>,
    /// Exclusive upper bound on `created_at` (ISO-8601).
    pub to: Option<String>,
    pub provider_id: Option<ProviderId>,
    /// Matches `usage.upstream_model_id`.
    pub model_id: Option<String>,
    pub account_id: Option<AccountId>,
    pub combo_id: Option<ComboId>,
    /// Restrict to rows produced under a specific API key.
    pub api_key_id: Option<ApiKeyId>,
    /// Restrict to keys of one ownership kind: `personal` (the operator's own)
    /// or `customer` (sold through the checkout). Implemented as a subquery so
    /// the aggregate queries never need to join `api_keys`.
    pub key_kind: Option<KeyKind>,
    /// Upstream models excluded from every aggregate (stats-view toggles).
    #[serde(default)]
    pub exclude_models: Vec<String>,
    /// Providers excluded from every aggregate (stats-view toggles).
    #[serde(default)]
    pub exclude_providers: Vec<String>,
    /// Public-space sandbox for non-manage (analytics-scope) keys: rows are
    /// projected to `{combo alias, whitelisted catalog entry}` and the
    /// visibility clause hides upstream internals entirely.
    #[serde(default)]
    pub scope_public: Option<PublicScope>,
}

/// Ownership kind of an API key, as stored in `api_keys.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyKind {
    /// The operator's own key, for private consumption.
    Personal,
    /// A key sold through the checkout and governed by a plan.
    Customer,
}

impl KeyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Customer => "customer",
        }
    }
}

impl std::str::FromStr for KeyKind {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim() {
            "personal" => Ok(Self::Personal),
            "customer" => Ok(Self::Customer),
            other => Err(format!(
                "key_kind must be 'personal' or 'customer', got '{other}'"
            )),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PublicScope {
    /// Public names (combo aliases / catalog model ids) toggled off in the
    /// ranking view. Applies to both branches of the visibility clause.
    #[serde(default)]
    pub excluded_public: Vec<String>,
    /// The key's catalog whitelist: direct rows (combo_id <= 0) must point to
    /// a catalog entry whose provider is whitelisted for this key.
    pub allowed_providers: Option<Vec<String>>,
    /// The key's catalog model whitelist (direct rows only).
    pub allowed_models: Option<Vec<String>>,
}

impl UsageFilter {
    /// Returns `true` if no filter is set.
    pub fn is_empty(&self) -> bool {
        let filters = [
            self.from.is_some(),
            self.to.is_some(),
            self.provider_id.is_some(),
            self.model_id.is_some(),
            self.account_id.is_some(),
            self.combo_id.is_some(),
            self.api_key_id.is_some(),
            self.key_kind.is_some(),
            !self.exclude_models.is_empty(),
            !self.exclude_providers.is_empty(),
            self.scope_public.is_some(),
        ];
        !filters.into_iter().any(|active| active)
    }
}

/// Unboxed SQL bind parameter used by [`BuiltWhere`].
#[derive(Debug, Clone, Copy)]
pub(crate) enum SqlParam<'a> {
    I64(i64),
    Text(&'a str),
}

impl ToSql for SqlParam<'_> {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        match self {
            Self::I64(v) => v.to_sql(),
            Self::Text(s) => s.to_sql(),
        }
    }
}

pub(crate) struct BuiltWhere<'a> {
    pub(crate) sql: String,
    pub(crate) params: Vec<SqlParam<'a>>,
}

fn write_placeholders(sql: &mut String, count: usize) {
    for i in 0..count {
        if i > 0 {
            sql.push_str(", ");
        }
        sql.push('?');
    }
}

#[inline]
fn push_clause_prefix(sql: &mut String) {
    if sql.is_empty() {
        sql.push_str("WHERE ");
    } else {
        sql.push_str(" AND ");
    }
}

fn push_in_clause<'a>(
    sql: &mut String,
    params: &mut Vec<SqlParam<'a>>,
    prefix: &str,
    col: &str,
    negated: bool,
    values: &'a [String],
) {
    if values.is_empty() {
        return;
    }
    sql.push_str(prefix);
    sql.push_str(col);
    if negated {
        sql.push_str(" NOT IN (");
    } else {
        sql.push_str(" IN (");
    }
    write_placeholders(sql, values.len());
    sql.push(')');
    for v in values {
        params.push(SqlParam::Text(v.as_str()));
    }
}

fn push_date_filters<'a>(
    from: Option<&'a str>,
    to: Option<&'a str>,
    sql: &mut String,
    params: &mut Vec<SqlParam<'a>>,
) {
    if let Some(from) = from {
        // Qualified with the table name: public-scope queries LEFT JOIN
        // combos/models, which also have a `created_at` column. Bare
        // `usage.created_at` stays valid for the joinless queries.
        // The bound is normalized on the parameter side because callers pass
        // RFC-3339 strings while rows store SQLite's `YYYY-MM-DD HH:MM:SS`.
        push_clause_prefix(sql);
        sql.push_str("usage.created_at >= datetime(?)");
        params.push(SqlParam::Text(from));
    }
    if let Some(to) = to {
        push_clause_prefix(sql);
        sql.push_str("usage.created_at < datetime(?)");
        params.push(SqlParam::Text(to));
    }
}

fn push_entity_filters<'a>(f: &'a UsageFilter, sql: &mut String, params: &mut Vec<SqlParam<'a>>) {
    if let Some(scope) = &f.scope_public {
        push_public_entity_filters(f, scope, sql, params);
        return;
    }
    if let Some(pid) = &f.provider_id {
        push_clause_prefix(sql);
        sql.push_str("provider_id = ?");
        params.push(SqlParam::Text(pid.0.as_str()));
    }
    if let Some(mid) = &f.model_id {
        push_clause_prefix(sql);
        sql.push_str("upstream_model_id = ?");
        params.push(SqlParam::Text(mid.as_str()));
    }
    if let Some(aid) = f.account_id {
        push_clause_prefix(sql);
        sql.push_str("account_id = ?");
        params.push(SqlParam::I64(aid.0));
    }
    if let Some(cid) = f.combo_id {
        push_clause_prefix(sql);
        sql.push_str("combo_id = ?");
        params.push(SqlParam::I64(cid.0));
    }
    if let Some(kid) = f.api_key_id {
        push_clause_prefix(sql);
        sql.push_str("api_key_id = ?");
        params.push(SqlParam::I64(kid.0));
    }
    if let Some(kind) = f.key_kind {
        // Subquery instead of a join: every aggregate query stays untouched and
        // SQLite resolves the key set once.
        push_clause_prefix(sql);
        sql.push_str("api_key_id IN (SELECT id FROM api_keys WHERE kind = ?)");
        params.push(SqlParam::Text(kind.as_str()));
    }
    let prefix = if sql.is_empty() { "WHERE " } else { " AND " };
    push_in_clause(
        sql,
        params,
        prefix,
        "upstream_model_id",
        true,
        &f.exclude_models,
    );
    let prefix = if sql.is_empty() { "WHERE " } else { " AND " };
    push_in_clause(
        sql,
        params,
        prefix,
        "provider_id",
        true,
        &f.exclude_providers,
    );
}

/// Sandbox clause for non-manage keys. Rows are visible only when:
/// 1. They came through a combo (`combo_id > 0`) - the public name is the
///    combo alias; upstream internals of that combo are never exposed. The
///    excluded-public toggles (ranking) filter the alias set.
/// 2. They were direct catalog calls (`combo_id <= 0` or NULL) - the public
///    name is the catalog `model_id` the key sees in /v1/models, restricted
///    to the key's provider/model whitelists.
///
/// `provider_id` and `account_id` (internal upstream entities) are
/// deliberately not filterable: the projection never exposes them, so
/// probing them via filters must not reveal row counts.
fn push_public_entity_filters<'a>(
    f: &'a UsageFilter,
    scope: &'a PublicScope,
    sql: &mut String,
    params: &mut Vec<SqlParam<'a>>,
) {
    if let Some(cid) = f.combo_id {
        push_clause_prefix(sql);
        sql.push_str("combo_id = ?");
        params.push(SqlParam::I64(cid.0));
    }
    if let Some(kid) = f.api_key_id {
        push_clause_prefix(sql);
        sql.push_str("api_key_id = ?");
        params.push(SqlParam::I64(kid.0));
    }
    if let Some(mid) = &f.model_id {
        // Map the public model filter to its two possible origins: a combo
        // alias or a direct catalog entry. Provider is never matched.
        push_clause_prefix(sql);
        sql.push_str(
            "(combo_id IN (SELECT c.id FROM combos c WHERE c.name = ?) \
             OR (model_row_id IS NOT NULL AND model_row_id IN \
             (SELECT m.id FROM models m WHERE m.model_id = ?)))",
        );
        params.push(SqlParam::Text(mid.as_str()));
        params.push(SqlParam::Text(mid.as_str()));
    }
    push_public_visibility(scope, sql, params);
}

fn push_public_visibility<'a>(
    scope: &'a PublicScope,
    sql: &mut String,
    params: &mut Vec<SqlParam<'a>>,
) {
    let excluded = &scope.excluded_public;

    push_clause_prefix(sql);
    // Branch 1: combo rows. Alias = combos.name; hide the excluded toggles.
    sql.push_str(
        "((combo_id IS NOT NULL AND combo_id > 0 AND combo_id IN \
         (SELECT c.id FROM combos c WHERE 1=1",
    );
    push_in_clause(sql, params, " AND ", "c.name", true, excluded);
    sql.push_str(")) OR ");

    // Branch 2: direct catalog rows. Alias = models.model_id, restricted to
    // the key's whitelists; excluded toggles apply to the catalog name too.
    sql.push_str(
        "((combo_id IS NULL OR combo_id <= 0) AND model_row_id IS NOT NULL \
         AND model_row_id IN (SELECT m.id FROM models m WHERE 1=1",
    );
    push_in_clause(sql, params, " AND ", "m.model_id", true, excluded);
    if let Some(providers) = &scope.allowed_providers {
        if providers.is_empty() {
            sql.push_str(" AND 1=0");
        } else {
            push_in_clause(sql, params, " AND ", "m.provider_id", false, providers);
        }
    }
    if let Some(models) = &scope.allowed_models {
        if models.is_empty() {
            sql.push_str(" AND 1=0");
        } else {
            push_in_clause(sql, params, " AND ", "m.model_id", false, models);
        }
    }
    sql.push_str(")))");
}

impl<'a> BuiltWhere<'a> {
    pub(crate) fn from_filter(f: &'a UsageFilter) -> Self {
        if f.is_empty() {
            return Self {
                sql: String::new(),
                params: Vec::new(),
            };
        }

        let mut sql = String::new();
        let mut params: Vec<SqlParam<'a>> = Vec::new();

        push_date_filters(f.from.as_deref(), f.to.as_deref(), &mut sql, &mut params);
        push_entity_filters(f, &mut sql, &mut params);

        Self { sql, params }
    }

    /// Combines this filter's `WHERE` clause (if any) with an additional SQL
    /// predicate using `AND`, wrapping the existing clause in parentheses to
    /// preserve operator precedence.
    pub(crate) fn and_clause(&self, expr: &str) -> String {
        if self.sql.is_empty() {
            format!("WHERE {expr}")
        } else {
            let bare = self.sql.strip_prefix("WHERE ").unwrap_or(&self.sql);
            format!("WHERE ({bare}) AND {expr}")
        }
    }
}

pub(crate) fn get_u64_col(row: &Row<'_>, idx: usize, field: &'static str) -> rusqlite::Result<u64> {
    as_u64(row.get(idx)?, field)
}

pub(crate) fn collect_rows<T>(
    iter: rusqlite::MappedRows<'_, impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>>,
    query_name: &'static str,
) -> openproxy_types::Result<Vec<T>> {
    iter.map(|r| {
        r.map_err(|e| openproxy_db::error::map_db_error_ctx(format!("read {query_name} row"))(e))
    })
    .collect()
}

pub(crate) fn as_u64(v: i64, field: &'static str) -> rusqlite::Result<u64> {
    if v < 0 {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Integer,
            Box::new(SimpleErr(format!("{field} unexpectedly negative: {v}"))),
        ));
    }
    Ok(v as u64)
}

pub(crate) fn get_status_code_u16(row: &Row<'_>, idx: usize) -> rusqlite::Result<u16> {
    let raw: i64 = row.get(idx)?;
    u16::try_from(raw).map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            idx,
            rusqlite::types::Type::Integer,
            Box::new(SimpleErr(format!("status_code out of u16 range: {raw}"))),
        )
    })
}

pub(crate) fn get_non_neg_i64(
    row: &Row<'_>,
    idx: usize,
    field: &'static str,
) -> rusqlite::Result<i64> {
    let raw: i64 = row.get(idx)?;
    if raw < 0 {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            idx,
            rusqlite::types::Type::Integer,
            Box::new(SimpleErr(format!("{field} unexpectedly negative: {raw}"))),
        ));
    }
    Ok(raw)
}

pub(crate) fn parse_opt_json<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    idx: usize,
) -> rusqlite::Result<Option<T>> {
    match row.get_ref(idx)? {
        rusqlite::types::ValueRef::Null => Ok(None),
        rusqlite::types::ValueRef::Text(bytes) => Ok(serde_json::from_slice(bytes).ok()),
        other => Err(rusqlite::Error::FromSqlConversionFailure(
            idx,
            other.data_type(),
            Box::new(SimpleErr(format!(
                "expected TEXT or NULL for JSON column, got {:?}",
                other.data_type()
            ))),
        )),
    }
}

pub(crate) fn query_filtered_rows<T, F>(
    conn: &rusqlite::Connection,
    sql: &str,
    params: &[SqlParam<'_>],
    query_name: &'static str,
    mapper: F,
) -> openproxy_types::Result<Vec<T>>
where
    F: FnMut(&Row<'_>) -> rusqlite::Result<T>,
{
    let mut stmt = conn
        .prepare(sql)
        .map_err(openproxy_db::error::map_db_error)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(params), mapper)
        .map_err(openproxy_db::error::map_db_error)?;
    collect_rows(rows, query_name)
}

#[derive(Debug)]
pub(crate) struct SimpleErr(pub(crate) String);
impl std::fmt::Display for SimpleErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for SimpleErr {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(transparent)]
pub(crate) struct UsageFlagBits(u8);

impl UsageFlagBits {
    #[inline]
    pub(crate) const fn empty() -> Self {
        Self(0)
    }

    #[inline]
    const fn with_flag(self, enabled: bool, mask: u8) -> Self {
        Self((self.0 & !mask) | (0u8.wrapping_sub(enabled as u8) & mask))
    }

    #[inline]
    pub(crate) const fn with_race_lost(self, enabled: bool) -> Self {
        self.with_flag(enabled, openproxy_types::usage::USAGE_FLAG_RACE_LOST)
    }

    #[inline]
    pub(crate) const fn with_is_streaming(self, enabled: bool) -> Self {
        self.with_flag(enabled, openproxy_types::usage::USAGE_FLAG_IS_STREAMING)
    }

    #[inline]
    pub(crate) const fn with_stream_complete(self, enabled: bool) -> Self {
        self.with_flag(enabled, openproxy_types::usage::USAGE_FLAG_STREAM_COMPLETE)
    }

    #[inline]
    pub(crate) const fn with_client_response(self, enabled: bool) -> Self {
        self.with_flag(enabled, openproxy_types::usage::USAGE_FLAG_CLIENT_RESPONSE)
    }

    #[inline]
    pub(crate) const fn with_prompt_estimated(self, enabled: bool) -> Self {
        self.with_flag(enabled, openproxy_types::usage::USAGE_FLAG_PROMPT_ESTIMATED)
    }

    #[inline]
    pub(crate) const fn with_completion_estimated(self, enabled: bool) -> Self {
        self.with_flag(
            enabled,
            openproxy_types::usage::USAGE_FLAG_COMPLETION_ESTIMATED,
        )
    }

    #[inline]
    pub(crate) const fn with_proxy_rotated(self, enabled: bool) -> Self {
        self.with_flag(enabled, openproxy_types::usage::USAGE_FLAG_PROXY_ROTATED)
    }

    #[inline]
    pub(crate) const fn bits(self) -> u8 {
        self.0
    }
}

#[inline]
pub(crate) const fn pack_usage_flags(bits: UsageFlagBits) -> u8 {
    bits.bits()
}

#[cfg(test)]
#[path = "../../../tests/unit/usage__analytics__filter.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../tests/unit/usage__analytics__filter__wave1_fail_closed_whitelist_tests.rs"]
mod wave1_fail_closed_whitelist_tests;

#[cfg(test)]
#[path = "../../../tests/unit/usage__analytics__filter__pack_usage_flags_tests.rs"]
mod pack_usage_flags_tests;
