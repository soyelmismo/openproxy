-- 000159_usage_analytics_hot_index.sql
-- Covering index led by created_at so global analytics queries (summary,
-- by_provider, by_model, by_day, by_hour, by_combo, by_status, races, latency)
-- scan a compact index B-tree instead of the wide usage table heap.
CREATE INDEX IF NOT EXISTS idx_usage_analytics_hot ON usage(
  created_at,
  provider_id,
  upstream_model_id,
  account_id,
  combo_id,
  combo_target_id,
  model_row_id,
  api_key_id,
  status_code,
  request_id,
  trace_id,
  race_lost,
  race_total,
  error_msg,
  prompt_tokens,
  completion_tokens,
  cached_tokens,
  cost_usd,
  ttft_ms,
  total_ms,
  connect_ms,
  tokens_per_sec,
  compression_savings_pct,
  client_response
);
