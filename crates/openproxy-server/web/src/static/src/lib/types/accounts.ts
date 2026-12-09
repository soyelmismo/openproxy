import type {
  AccountId,
  ApiKeyId,
  AuthType,
  HealthStatus,
  ProviderFormat,
  ProviderId,
} from "./common";

export interface ProviderMetadata {
  built_in: boolean;
  deletable: boolean;
  supports_quota: boolean;
  quota_refresh_supported: boolean;
}

export interface Provider {
  id: ProviderId;
  name: string;
  base_url: string;
  auth_type: AuthType;
  format: ProviderFormat;
  extra_headers_json: string | null;
  auto_activate_keyword: string | null;
  active: boolean;
  created_at: string;
  use_proxies: boolean;
  current_proxy_id: string | null;
  proxy_rotation_errors: string;
  proxy_rotation_mode: string;
  has_favicon?: boolean;
  favicon_base64?: string | null;
  oauth_flows?: string[];
  metadata?: ProviderMetadata;
  active_models?: number;
  total_models?: number;
  notif_keyword_only?: boolean;
  direct_first?: boolean;
  stream_mode?: 'auto' | 'streaming' | 'unary';
  prompt_cache_ttl?: string;
  allow_loopback?: boolean;
  prune_models?: boolean;
  /** Per-provider rate-limit machinery switch (migration 000137). Default
   *  true; false disables the predictive limiter and account parking. */
  predictive_rate_limit_enabled?: boolean;
  /** Per-provider upstream-error masking switch (migration 000138). Default
   *  true; false sends raw upstream errors to the client. */
  sanitize_errors?: boolean;
  /** Furthest future rate_limited_until among active accounts (RFC3339);
   *  absent when nothing is parked right now. Drives the badge. */
  rate_limited_until_max?: string;
}

export interface CreateProviderInput {
  id: string;
  name: string;
  base_url: string;
  auth_type: string;
  format: string;
  extra_headers_json: string | null;
  stream_mode?: 'auto' | 'streaming' | 'unary';
  prompt_cache_ttl?: string;
  /** Per-provider loopback opt-in (audit H-3). Local development backends
   *  only; absent = leave the stored value alone. */
  allow_loopback?: boolean;
}

export interface UpdateProviderInput {
  name?: string;
  base_url?: string;
  extra_headers_json?: string;
  auto_activate_keyword?: string | null;
  use_proxies?: boolean;
  direct_first?: boolean;
  current_proxy_id?: string | null;
  proxy_rotation_errors?: string;
  proxy_rotation_mode?: string;
  stream_mode?: 'auto' | 'streaming' | 'unary';
  prompt_cache_ttl?: string;
  allow_loopback?: boolean;
  predictive_rate_limit_enabled?: boolean;
  sanitize_errors?: boolean;
}

export interface ModelQuotaDetail {
  model_id: string;
  session_used: number;
  session_limit: number;
  session_reset_at: string | null;
  remaining_fraction: number;
}

/** Origin of a Z.ai quota pool. `zcode_starter` is the free one-time grant,
 *  `coding_plan` is the paid subscription bucket. */
export type QuotaPoolSource = "autoclaw_starter" | "zcode_starter" | "coding_plan";

/** Lifecycle of a single quota pool, independent of the others. */
export type QuotaPoolStatus =
  | "active"
  | "absent"
  | "exhausted"
  | "expired"
  | "unavailable";

/** A single, independently-tracked Z.ai quota bucket. Pools never share a unit,
 *  so figures from different pools must never be summed. */
export interface QuotaPool {
  id: string;
  source: QuotaPoolSource;
  plan_name: string | null;
  status: QuotaPoolStatus;
  /** Measurement unit for this pool, e.g. "tokens" or "requests". */
  unit: string;
  used: number | null;
  limit: number | null;
  remaining: number | null;
  /** Rolling reset timestamp (paid plans). */
  reset_at: string | null;
  /** Hard expiry timestamp (one-time starter grants). */
  expires_at: string | null;
  starts_at: string | null;
  model_ids: string[];
  model_details?: ModelQuotaDetail[] | null;
  /** Per-pool fetch failure. Must not hide sibling pools that fetched fine. */
  fetch_error: string | null;
  last_fetched_at: string;
}

export interface AccountQuota {
  session_used: number | null;
  session_limit: number | null;
  session_reset_at: string | null;
  weekly_used: number | null;
  weekly_limit: number | null;
  weekly_reset_at: string | null;
  plan_name: string | null;
  last_fetched_at: string;
  fetch_error: string | null;
  model_details?: ModelQuotaDetail[] | null;
  /** Z.ai dual-quota pools (Starter + Coding Plan). Absent for other providers. */
  pools?: QuotaPool[] | null;
}

export interface Account {
  id: AccountId;
  provider_id: ProviderId;
  label: string | null;
  priority: number;
  extra_config_json: string | null;
  health_status: HealthStatus;
  rate_limited_until: string | null;
  quota_session_used: number | null;
  quota_session_limit: number | null;
  quota_session_reset_at: string | null;
  quota_weekly_used: number | null;
  quota_weekly_limit: number | null;
  quota_weekly_reset_at: string | null;
  quota_plan_name: string | null;
  quota_last_fetched_at: string | null;
  quota_fetch_error: string | null;
  quota_model_details?: ModelQuotaDetail[] | null;
  /** Z.ai dual-quota pools (Starter + Coding Plan). Absent for other providers. */
  quota_pools?: QuotaPool[] | null;
  auth_type: string;
  email: string | null;
  oauth_scope: string | null;
  oauth_provider_specific: string | null;
  expires_at: string | null;
  created_at: string;
  active?: boolean;
}

export interface CreateAccountInput {
  provider_id: string;
  api_key: string | null;
  label: string | null;
  priority: number | null;
  extra_config_json: string | null;
}

export interface BulkCreateAccountItem {
  api_key: string;
  label?: string | null;
  priority?: number | null;
  extra_config_json?: string | null;
}

export interface BulkCreateAccountsInput {
  provider_id: string;
  items: BulkCreateAccountItem[];
}

export interface BulkCreateAccountsResponse {
  created: number;
  ids: number[];
}

export interface ApiKey {
  id: ApiKeyId;
  key_prefix: string | null;
  label: string | null;
  scopes: string[];
  allowed_models: string[] | null;
  allowed_combos: number[] | null;
  blacklisted_providers: string[] | null;
  allowed_providers: string[] | null;
  blacklisted_models: string[] | null;
  /** When true, `allowed_models` is a strict gate instead of an additive
   *  grant: only the listed models are usable. Defaults to false. */
  only_whitelisted: boolean;
  /** Zero Data Retention: disables payload/header logging (analytics metadata
   *  only) and zeroizes in-memory buffers. */
  zdr: boolean;
  is_active: boolean;
  revoked_at: string | null;
  expires_at: string | null;
  last_used_at: string | null;
  created_at: string;
  created_by: string | null;
}
