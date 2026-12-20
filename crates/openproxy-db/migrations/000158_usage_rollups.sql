-- 000158_usage_rollups.sql
-- Three-tier compact analytics storage for thousands of API keys x thousands of days:
--   1. Hot: `usage` (raw per-request rows for recent window)
--   2. Warm: `usage_daily_rollups` (WITHOUT ROWID, STRICT, integer-keyed daily buckets)
--   3. Cold: `usage_monthly_rollups` (WITHOUT ROWID, STRICT, integer-keyed monthly buckets)
--
-- `analytics_dim_dict` interns repeated TEXT dimensions (`provider_id`,
-- `upstream_model_id`) into compact integer varints (1-2 bytes) instead of
-- duplicating strings across millions of rollup rows.

CREATE TABLE IF NOT EXISTS analytics_dim_dict (
    id   INTEGER PRIMARY KEY AUTOINCREMENT,
    kind INTEGER NOT NULL CHECK (kind IN (1, 2)),
    val  TEXT    NOT NULL,
    UNIQUE(kind, val)
);

CREATE TABLE IF NOT EXISTS usage_daily_rollups (
    day_num                   INTEGER NOT NULL,
    api_key_id                INTEGER NOT NULL,
    provider_sym              INTEGER NOT NULL,
    model_sym                 INTEGER NOT NULL,
    account_id                INTEGER NOT NULL,
    combo_id                  INTEGER NOT NULL,
    model_row_id              INTEGER NOT NULL,
    unique_requests           INTEGER NOT NULL DEFAULT 0,
    all_requests              INTEGER NOT NULL DEFAULT 0,
    total_rows                INTEGER NOT NULL DEFAULT 0,
    total_attempts            INTEGER NOT NULL DEFAULT 0,
    winners                   INTEGER NOT NULL DEFAULT 0,
    losers                    INTEGER NOT NULL DEFAULT 0,
    errors                    INTEGER NOT NULL DEFAULT 0,
    prompt_tokens             INTEGER NOT NULL DEFAULT 0,
    completion_tokens         INTEGER NOT NULL DEFAULT 0,
    cached_tokens             INTEGER NOT NULL DEFAULT 0,
    cost_micros               INTEGER NOT NULL DEFAULT 0,
    rows_with_null_pricing    INTEGER NOT NULL DEFAULT 0,
    total_ms_sum              INTEGER NOT NULL DEFAULT 0,
    total_ms_count            INTEGER NOT NULL DEFAULT 0,
    success_connect_ms_sum    INTEGER NOT NULL DEFAULT 0,
    success_connect_ms_count  INTEGER NOT NULL DEFAULT 0,
    success_ttft_ms_sum       INTEGER NOT NULL DEFAULT 0,
    success_ttft_ms_count     INTEGER NOT NULL DEFAULT 0,
    success_total_ms_sum      INTEGER NOT NULL DEFAULT 0,
    success_total_ms_count    INTEGER NOT NULL DEFAULT 0,
    compression_pct_x100_sum  INTEGER NOT NULL DEFAULT 0,
    compression_pct_count     INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (day_num, api_key_id, provider_sym, model_sym, account_id, combo_id, model_row_id)
) WITHOUT ROWID, STRICT;

CREATE INDEX IF NOT EXISTS idx_udr_apikey_day
    ON usage_daily_rollups (api_key_id, day_num);

CREATE INDEX IF NOT EXISTS idx_udr_provider_day
    ON usage_daily_rollups (provider_sym, day_num);

CREATE TABLE IF NOT EXISTS usage_monthly_rollups (
    month_num                 INTEGER NOT NULL,
    api_key_id                INTEGER NOT NULL,
    provider_sym              INTEGER NOT NULL,
    model_sym                 INTEGER NOT NULL,
    account_id                INTEGER NOT NULL,
    combo_id                  INTEGER NOT NULL,
    model_row_id              INTEGER NOT NULL,
    unique_requests           INTEGER NOT NULL DEFAULT 0,
    all_requests              INTEGER NOT NULL DEFAULT 0,
    total_rows                INTEGER NOT NULL DEFAULT 0,
    total_attempts            INTEGER NOT NULL DEFAULT 0,
    winners                   INTEGER NOT NULL DEFAULT 0,
    losers                    INTEGER NOT NULL DEFAULT 0,
    errors                    INTEGER NOT NULL DEFAULT 0,
    prompt_tokens             INTEGER NOT NULL DEFAULT 0,
    completion_tokens         INTEGER NOT NULL DEFAULT 0,
    cached_tokens             INTEGER NOT NULL DEFAULT 0,
    cost_micros               INTEGER NOT NULL DEFAULT 0,
    rows_with_null_pricing    INTEGER NOT NULL DEFAULT 0,
    total_ms_sum              INTEGER NOT NULL DEFAULT 0,
    total_ms_count            INTEGER NOT NULL DEFAULT 0,
    success_connect_ms_sum    INTEGER NOT NULL DEFAULT 0,
    success_connect_ms_count  INTEGER NOT NULL DEFAULT 0,
    success_ttft_ms_sum       INTEGER NOT NULL DEFAULT 0,
    success_ttft_ms_count     INTEGER NOT NULL DEFAULT 0,
    success_total_ms_sum      INTEGER NOT NULL DEFAULT 0,
    success_total_ms_count    INTEGER NOT NULL DEFAULT 0,
    compression_pct_x100_sum  INTEGER NOT NULL DEFAULT 0,
    compression_pct_count     INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (month_num, api_key_id, provider_sym, model_sym, account_id, combo_id, model_row_id)
) WITHOUT ROWID, STRICT;

CREATE INDEX IF NOT EXISTS idx_umr_apikey_month
    ON usage_monthly_rollups (api_key_id, month_num);

CREATE INDEX IF NOT EXISTS idx_umr_provider_month
    ON usage_monthly_rollups (provider_sym, month_num);
