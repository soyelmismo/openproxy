import type {
  AccountId,
  ComboId,
  ComboTargetId,
  CooldownMode,
  ModelRowId,
  PriorityMode,
  ProviderId,
  Strategy,
} from "./common";
import type { PricingSchedule } from "../pricing-schedule.js";

// Re-exported so views/handlers can pull the shared schedule types from the
// domain barrel (`lib/types/api.js`) without a second import path.
export type {
  PricingBand,
  PricingSchedule,
  PricingWindow,
  ResolvedPricing,
  TokenRates,
} from "../pricing-schedule.js";

/** Per-combo phased timeout overrides, in milliseconds. Every field is
 *  optional: an omitted field inherits the global/model timeout. The whole
 *  object is omitted or null when the combo defines no overrides. */
export interface ComboTimeoutOverrides {
  /** TCP/TLS connect deadline per upstream attempt. */
  connect_ms?: number;
  /** Deadline to write the full request body to the upstream. */
  request_send_ms?: number;
  /** Streaming only: deadline from request sent to the first response chunk. */
  ttft_ms?: number;
  /** Streaming only: maximum gap between response chunks. */
  idle_chunk_ms?: number;
  /** Unary only: wall-clock deadline for the whole attempt. */
  total_ms?: number;
  /** Opt-in wall-clock budget before any response bytes, across every try. */
  rotation_budget_ms?: number;
}

export interface Combo {
  id: ComboId;
  name: string;
  strategy: Strategy;
  race_size: number;
  created_at: string;
  context_window?: number | null;
  max_output_tokens?: number | null;
  priority_mode?: PriorityMode | null;
  cooldown_mode?: CooldownMode | null;
  cooldown_base_secs?: number | null;
  cooldown_max_secs?: number | null;
  cooldown_factor?: number | null;
  lkgp_exploration_rate?: number | null;
  selection_window_secs?: number | null;
  preventive_rate_limit?: boolean;
  decision_model?: string | null;
  decision_timeout_ms?: number | null;
  /** Optional phased timeout overrides in ms; null/omitted inherits. */
  timeout_overrides?: ComboTimeoutOverrides | null;
  modality_gate?: boolean | null;
  sanitize_response?: boolean | null;
  real_model_id?: string | null;
  purge_reasoning?: boolean | null;
  /** Combo list price, USD per 1M input tokens. Both rates are set together. */
  pricing_input_per_1m?: number | null;
  /** Combo list price, USD per 1M output tokens. */
  pricing_output_per_1m?: number | null;
  /** Combo list price, USD per 1M cached input tokens. Only valid with the pair. */
  pricing_cached_per_1m?: number | null;
  /** Percentage discount in [0, 100) applied to the combo's official list price. */
  pricing_discount_pct?: number;
  /** Optional peak/off-peak schedule. `null`/missing keeps the flat price. */
  pricing_schedule?: PricingSchedule | null;
}

export interface ComboTarget {
  id: ComboTargetId;
  combo_id: ComboId;
  provider_id: ProviderId;
  account_id: AccountId | null;
  model_row_id: ModelRowId | null;
  sub_combo_id: ComboId | null;
  priority_order: number;
  weight?: number;
  active: boolean;
  reserve?: boolean;
  cooldown_mode?: CooldownMode | null;
  cooldown_base_secs?: number | null;
  thinking_effort?: string | null;
  description?: string | null;
  selected_accounts?: number[] | null;
  system_prefixes_count?: number;
  client_profile?: string | null;
}

export interface ComboTargetSystemPrefix {
  id: number;
  target_id: ComboTargetId;
  name: string;
  criteria: string;
  system_text: string;
  active: boolean;
  priority_order: number;
  created_at: string;
}

export interface CreateSystemPrefixInput {
  name: string;
  criteria: string;
  system_text: string;
  active?: boolean;
  priority_order?: number;
}

export interface UpdateSystemPrefixInput {
  name?: string;
  criteria?: string;
  system_text?: string;
  active?: boolean;
  priority_order?: number;
}

export interface ComboTargetWithModel extends ComboTarget {
  sub_combo_name: string | null;
  model_id: string;
  model_display_name: string | null;
  in_cooldown: boolean;
  cooldown_until: string | null;
  cooldown_reason: string | null;
  context_length: number | null;
  max_output_tokens: number | null;
  provider_active: boolean;
  is_missing?: boolean;
  model_client_profile?: string | null;
}

export interface ComboSummary {
  id: number;
  name: string;
}

export interface CreateComboInput {
  name: string;
  strategy: string;
  race_size: number | null;
  priority_mode?: string;
  cooldown_mode?: string;
  cooldown_base_secs?: number;
  cooldown_max_secs?: number;
  cooldown_factor?: number;
  lkgp_exploration_rate?: number;
  selection_window_secs?: number;
  preventive_rate_limit?: boolean;
  decision_model?: string;
  decision_timeout_ms?: number;
  sanitize_response?: boolean;
  real_model_id?: string | null;
  purge_reasoning?: boolean;
  pricing_input_per_1m?: number;
  pricing_output_per_1m?: number;
  pricing_cached_per_1m?: number | null;
  pricing_discount_pct?: number;
  /** Optional peak/off-peak schedule; omit to keep the legacy flat price. */
  pricing_schedule?: PricingSchedule | null;
}

export interface AddTargetInput {
  provider_id: string;
  account_id: AccountId | null;
  model_row_id: ModelRowId | null;
  sub_combo_id: ComboId | null;
  priority_order: number;
  description?: string;
}
