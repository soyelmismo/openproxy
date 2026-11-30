-- 000148_usage_and_models_perf_indexes.sql
--
-- Partial and targeted indexes to eliminate full table scans on `usage` and
-- `models`, and drop redundant indexes already covered by wider composites.

CREATE INDEX IF NOT EXISTS idx_usage_recording_bodies
    ON usage(created_at)
    WHERE request_body_json IS NOT NULL
       OR response_body_json IS NOT NULL
       OR request_headers IS NOT NULL
       OR response_headers IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_usage_trace_id
    ON usage(trace_id);

CREATE INDEX IF NOT EXISTS idx_usage_combo_created
    ON usage(combo_id, created_at)
    WHERE combo_id IS NOT NULL AND combo_id > 0;

CREATE INDEX IF NOT EXISTS idx_usage_null_cost_prompt
    ON usage(created_at, provider_id, upstream_model_id)
    WHERE cost_usd IS NULL AND prompt_tokens > 0;

CREATE INDEX IF NOT EXISTS idx_usage_zero_or_null_cost
    ON usage(provider_id, upstream_model_id)
    WHERE cost_usd = 0.0 OR cost_usd IS NULL;

CREATE INDEX IF NOT EXISTS idx_usage_errors_created
    ON usage(created_at DESC, id DESC)
    WHERE status_code >= 400;

CREATE INDEX IF NOT EXISTS idx_models_expires_at
    ON models(expires_at)
    WHERE expires_at IS NOT NULL;

-- Covered by idx_usage_tenant_analytics (api_key_id, created_at, ...)
DROP INDEX IF EXISTS idx_usage_api_key;
-- Covered by idx_usage_created_provider (created_at, provider_id)
DROP INDEX IF EXISTS idx_usage_created;
-- Redundant low-selectivity partial index on client_response = 1
DROP INDEX IF EXISTS idx_usage_client_response;
