-- 000149_latency_and_proxy_perf_indexes.sql
--
-- Targeted indexes for latency-budget lookups on `usage` and priority-ordered
-- proxy validation/selection on `free_proxies`.

CREATE INDEX IF NOT EXISTS idx_usage_provider_model_row_created
    ON usage(provider_id, model_row_id, created_at DESC)
    WHERE model_row_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_free_proxies_status_priority_validated
    ON free_proxies(status, priority DESC, last_validated ASC);
