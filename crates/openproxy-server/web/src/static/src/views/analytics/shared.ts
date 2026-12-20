// views/analytics/shared.ts — view-local state, types, formatters, hash helpers, data transforms.

import { html, type TemplateResult } from "lit-html";
import { formatCostCurrency, formatDuration } from "../../lib/format.js";
import type uPlot from "uplot";
import { analyticsRangeQuery, getAnalyticsRange, validAnalyticsRange } from "../../state/analytics-range.js";
export { PRESETS } from "../../state/analytics-range.js";
import type {
  ByDayRow,
  ByComboRow,
  ByModelRow,
  ByProviderRow,
  ByStatusRow,
  ErrorRow,
  MonthlyByProviderRow,
  Provider,
  UsagePreset,
  UsageSummary,
} from "../../lib/types/api.js";

// ── Interfaces ──────────────────────────────────────────────────────

/** API key row shape used by the filter dropdown. */
export interface ApiKeyFilterRow {
  id: number;
  label: string | null;
  key_prefix: string | null;
  /** "personal" | "customer", merged from `/admin/api/keys/kinds`. */
  kind?: string;
}

/** Flat numeric payload from the `/usage/latency` endpoint. */
export interface LatencyPayload {
  samples?: number;
  p50_connect_ms?: number | null;
  p95_connect_ms?: number | null;
  p50_ttft_ms?: number | null;
  p95_ttft_ms?: number | null;
  p50_total_ms?: number | null;
  p95_total_ms?: number | null;
  p50_tokens_per_sec?: number | null;
  p95_tokens_per_sec?: number | null;
}

/** Flat numeric payload from the `/usage/races` endpoint. */
export interface RaceStatsPayload {
  total_races?: number;
  winners?: number;
  losers?: number;
  avg_winner_position?: number | null;
  avg_ttft_savings_ms?: number | null;
  wins_by_target?: Array<[number, number]>;
}

/** Pivoted providers × months matrix with pre-computed totals. */
export interface MonthlyMatrix {
  providers: string[];
  months: string[];
  cells: Map<string, Map<string, MonthlyByProviderRow>>;
  totalsByProvider: Map<string, number>;
  totalsByMonth: Map<string, number>;
  grandTotal: number;
}

/** Grouped status-code buckets for the health chart. */
export interface StatusBuckets {
  s2xx: number;
  s4xx: number;
  s5xx: number;
  other: number;
}

/** Hash query-string parameters parsed from `location.hash`. */
export interface AnalyticsHashParams {
  preset: UsagePreset;
  providerId: string;
  apiKeyId: string;
  modelId: string;
  rank: RankMetric;
  /** Ownership scope: "" (all), "personal" or "customer". */
  keyKind: string;
}

/** A valid ownership scope, or "" for all keys. */
export function parseKeyKind(raw: string | null): string {
  return raw === "personal" || raw === "customer" ? raw : "";
}

/** `buildUsageQuery` extra carrying the ownership scope when one is active. */
export function keyKindExtra(keyKind: string): Record<string, string> {
  return keyKind ? { api_key_kind: keyKind } : {};
}

/** Ranking list item used by `renderRanking`. */
export interface RankingItem {
  name: string;
  context: string;
  requests: number;
  tokens: number;
  cost: number;
}

/** Metric the model/provider ranking lists sort and display by. */
export type RankMetric = "cost" | "requests" | "tokens";

/** Ordered metrics rendered as the segmented control above the rankings. */
export const RANK_METRICS: readonly RankMetric[] = ["cost", "requests", "tokens"];

/** i18n label keys for the ranking metric switch, keyed by metric value. */
export const RANK_LABEL_KEYS = {
  cost: "analytics.rank.cost",
  requests: "analytics.rank.requests",
  tokens: "analytics.rank.tokens",
} satisfies Record<RankMetric, string>;

// ── Presets ─────────────────────────────────────────────────────────

/** Friendly labels for the preset buttons, keyed by preset value. */
export const PRESET_LABEL_KEYS = {
  today: "analytics.preset.today",
  "7d": "analytics.preset.7d",
  "30d": "analytics.preset.30d",
  this_month: "analytics.preset.this_month",
  last_month: "analytics.preset.last_month",
  last_6_months: "analytics.preset.last_6_months",
  ytd: "analytics.preset.ytd",
  all_time: "analytics.preset.all_time",
  custom: "analytics.preset.custom",
} satisfies Record<UsagePreset, string>;

// ── Formatters ──────────────────────────────────────────────────────

export { formatCostCurrency as fmtCost };

export function fmtNumber(v: number): string {
  return new Intl.NumberFormat(undefined, { notation: "compact", maximumFractionDigits: 1 }).format(v);
}

export function fmtPercent(v: number): string {
  return Number.isFinite(v) ? `${(v * 100).toFixed(v === 0 || v >= 0.1 ? 1 : 2)}%` : "—";
}

export { formatDuration as fmtDuration };

export function fmtDateTime(v: string): string {
  const date = new Date(v);
  if (Number.isNaN(date.getTime())) return "—";
  return new Intl.DateTimeFormat(undefined, {
    month: "short", day: "numeric", hour: "2-digit", minute: "2-digit",
  }).format(date);
}

// ── URL hash helpers ────────────────────────────────────────────────

/** Parse `location.hash` into structured analytics parameters. */
export function parseHashParams(): AnalyticsHashParams {
  const hash = document.querySelector<HTMLElement>('.tile-view[data-view="analytics"]')?.dataset['route'] || location.hash || "#/analytics";
  const qIdx = hash.indexOf("?");
  const query = qIdx >= 0 ? hash.slice(qIdx + 1) : "";
  const params = new URLSearchParams(query);
  const preset = validAnalyticsRange(params.get("range")) ?? getAnalyticsRange();
  return {
    preset,
    providerId: params.get("provider_id") || "",
    apiKeyId: params.get("api_key_id") || "",
    modelId: params.get("model_id") || "",
    rank: parseRank(params.get("rank")),
    keyKind: parseKeyKind(params.get("key_kind")),
  };
}

/** Coerce a raw hash value into a `RankMetric`, defaulting to cost. */
export function parseRank(raw: string | null): RankMetric {
  return (RANK_METRICS as readonly string[]).includes(raw || "")
    ? (raw as RankMetric)
    : "cost";
}

export function setHashParams(updates: Partial<AnalyticsHashParams>): void {
  const hash = document.querySelector<HTMLElement>('.tile-view[data-view="analytics"]')?.dataset['route'] || location.hash || "#/analytics";
  const qIdx = hash.indexOf("?");
  const path = qIdx >= 0 ? hash.slice(0, qIdx) : hash;
  const query = qIdx >= 0 ? hash.slice(qIdx + 1) : "";
  const params = new URLSearchParams(query);
  if (updates.preset !== undefined) params.set("range", updates.preset);
  if (updates.providerId !== undefined) {
    if (updates.providerId) params.set("provider_id", updates.providerId);
    else params.delete("provider_id");
  }
  if (updates.apiKeyId !== undefined) {
    if (updates.apiKeyId) params.set("api_key_id", updates.apiKeyId);
    else params.delete("api_key_id");
  }
  if (updates.modelId !== undefined) {
    if (updates.modelId) params.set("model_id", updates.modelId);
    else params.delete("model_id");
  }
  if (updates.keyKind !== undefined) {
    // Changing the ownership scope invalidates any key picked under the old
    // one (a personal key can never appear under "customers"), so it clears.
    if (updates.apiKeyId === undefined) params.delete("api_key_id");
    if (updates.keyKind) params.set("key_kind", updates.keyKind);
    else params.delete("key_kind");
  }
  if (updates.rank !== undefined) {
    // `cost` is the default, so an explicit cost clears the param and keeps
    // shared URLs clean.
    if (updates.rank && updates.rank !== "cost") params.set("rank", updates.rank);
    else params.delete("rank");
  }
  const qs = params.toString();
  location.hash = qs ? `${path}?${qs}` : path;
}

/** Build the combined query string used by every `/usage/*` fetch. */
export function buildUsageQuery(
  preset: UsagePreset,
  providerId: string,
  apiKeyId: string,
  extra: Record<string, string> = {},
): string {
  const params = new URLSearchParams(analyticsRangeQuery(preset));
  if (providerId) params.set("provider_id", providerId);
  if (apiKeyId) params.set("api_key_id", apiKeyId);
  for (const [k, v] of Object.entries(extra)) {
    if (v) params.set(k, v);
  }
  const qs = params.toString();
  return qs ? `?${qs}` : "";
}

// ── Stats exclusions ────────────────────────────────────────────────

// The analytics ranking entries toggle themselves in and out of every
// aggregate: excluded ids travel to every /usage/* endpoint as
// `exclude_models` / `exclude_providers` and the backend drops those rows
// before computing anything (requests, tokens, cost, errors, latency).
// Deliberately session-persistent so exploring one provider's noise does
// not reset when the hash changes.
export const excludedModels = new Set<string>();
export const excludedProviders = new Set<string>();

export function toggleRankExclusion(kind: "models" | "providers", id: string): boolean {
  const set = kind === "models" ? excludedModels : excludedProviders;
  if (set.has(id)) {
    set.delete(id);
    return false;
  }
  set.add(id);
  return true;
}

export function countRankExclusions(): number {
  return excludedModels.size + excludedProviders.size;
}

export function clearRankExclusions(): void {
  excludedModels.clear();
  excludedProviders.clear();
}

/** `extra` map for `buildUsageQuery` carrying the current exclusions. */
export function exclusionsExtra(): Record<string, string> {
  const extra: Record<string, string> = {};
  if (excludedModels.size > 0) extra["exclude_models"] = [...excludedModels].join(",");
  if (excludedProviders.size > 0) extra["exclude_providers"] = [...excludedProviders].join(",");
  return extra;
}

// ── Data transforms ─────────────────────────────────────────────────

/** Pivot `MonthlyByProviderRow[]` into a providers × months matrix
 *  with top-N providers and visible-month windowing. */
export function pivotMonthlyByProvider(
  rows: MonthlyByProviderRow[],
  topN: number = 10,
  maxMonths: number = 6,
): MonthlyMatrix {
  const allCells = new Map<string, Map<string, MonthlyByProviderRow>>();
  const monthsSet = new Set<string>();
  for (const r of rows) {
    monthsSet.add(r.month);
    const p = r.provider_id;
    if (!allCells.has(p)) allCells.set(p, new Map());
    allCells.get(p)!.set(r.month, r);
  }

  const allMonths = [...monthsSet].sort();
  // `slice(-0)` === `slice(0)`, so a `maxMonths` of 0 would return every month.
  // Short-circuit: zero months means an empty list, not the whole timeline.
  const windowSize = Math.max(0, maxMonths | 0);
  const months = windowSize === 0 ? [] : allMonths.slice(-windowSize);
  const monthSet = new Set(months);

  const totalsByProvider = new Map<string, number>();
  for (const [p, pCells] of allCells) {
    let t = 0;
    let hasVisible = false;
    for (const m of months) {
      const r = pCells.get(m);
      if (r) { hasVisible = true; t += r.total_cost_usd; }
    }
    if (hasVisible) totalsByProvider.set(p, t);
  }

  const sortedProviders = [...totalsByProvider.entries()]
    .sort((a, b) => b[1] - a[1]);
  const topProviders = sortedProviders.slice(0, topN).map(([p]) => p);
  const otherProviders = sortedProviders.slice(topN).map(([p]) => p);

  const cells = new Map<string, Map<string, MonthlyByProviderRow>>();
  for (const p of topProviders) {
    const pCells = allCells.get(p);
    if (!pCells) continue;
    const restricted = new Map<string, MonthlyByProviderRow>();
    for (const [m, r] of pCells) if (monthSet.has(m)) restricted.set(m, r);
    cells.set(p, restricted);
  }

  if (otherProviders.length > 0) {
    const otherMonths = new Map<string, MonthlyByProviderRow>();
    let otherTotal = 0;
    for (const p of otherProviders) {
      const pCells = allCells.get(p);
      if (!pCells) continue;
      for (const m of months) {
        const r = pCells.get(m);
        if (!r) continue;
        otherTotal += r.total_cost_usd;
        const existing = otherMonths.get(m);
        if (existing) {
          existing.unique_requests += r.unique_requests;
          existing.total_rows += r.total_rows;
          existing.total_prompt_tokens += r.total_prompt_tokens;
          existing.total_completion_tokens += r.total_completion_tokens;
          existing.total_cost_usd += r.total_cost_usd;
        } else {
          otherMonths.set(m, { ...r, provider_id: "Other" });
        }
      }
    }
    cells.set("Other", otherMonths);
    totalsByProvider.set("Other", otherTotal);
    topProviders.push("Other");
  }

  const totalsByMonth = new Map<string, number>();
  let grandTotal = 0;
  for (const m of months) {
    let mTotal = 0;
    for (const p of topProviders) {
      const r = cells.get(p)?.get(m);
      if (r) mTotal += r.total_cost_usd;
    }
    totalsByMonth.set(m, mTotal);
    grandTotal += mTotal;
  }

  return {
    providers: topProviders,
    months,
    cells,
    totalsByProvider,
    totalsByMonth,
    grandTotal,
  };
}

/** Group by-status rows into 2xx / 4xx / 5xx / other buckets. */
export function groupByStatus(rows: ByStatusRow[]): StatusBuckets {
  let s2 = 0, s4 = 0, s5 = 0, other = 0;
  for (const r of rows) {
    if (r.status_code >= 200 && r.status_code < 300) s2 += r.count;
    else if (r.status_code >= 400 && r.status_code < 500) s4 += r.count;
    else if (r.status_code >= 500 && r.status_code < 600) s5 += r.count;
    else other += r.count;
  }
  return { s2xx: s2, s4xx: s4, s5xx: s5, other };
}

export function isHourlyPreset(preset: UsagePreset): boolean {
  return preset === "today" || preset === "7d";
}

export function usageTrendPath(preset: UsagePreset): string {
  return isHourlyPreset(preset) ? "/usage/by-hour" : "/usage/by-day";
}

/** Parse daily dates and RFC 3339 hour buckets into UTC seconds. */
export function dateToSeconds(date: string): number {
  const ms: number = Date.parse(date.length === 10 ? date + "T00:00:00Z" : date);
  if (!Number.isFinite(ms)) return 0;
  return ms / 1000;
}

/** Convert daily usage rows into uPlot `AlignedData`: [xs, cost, tokens]. */
export function dailyUsageData(rows: ByDayRow[]): uPlot.AlignedData {
  const xs: number[] = Array.from({ length: rows.length });
  const cost: number[] = Array.from({ length: rows.length });
  const tokens: number[] = Array.from({ length: rows.length });
  for (let i = 0; i < rows.length; i++) {
    const r: ByDayRow = rows[i]!;
    xs[i] = dateToSeconds(r.date);
    cost[i] = r.total_cost_usd;
    tokens[i] = r.total_prompt_tokens + r.total_completion_tokens;
  }
  return [xs, cost, tokens];
}

/** Fill elapsed UTC hours with zero and leave future hours unplotted (24h for Today, 168h rolling for 7d). */
export function hourlyUsageData(
  rows: ByDayRow[],
  now = Date.now(),
  preset: UsagePreset = "today",
): uPlot.AlignedData {
  const hour = 3600;
  const current = Math.floor(now / 1000 / hour) * hour;
  const byHour = new Map(rows.map((row) => [dateToSeconds(row.date), row]));
  let times: number[];
  if (preset === "7d") {
    const totalHours = 7 * 24;
    const start = current - (totalHours - 1) * hour;
    times = Array.from({ length: totalHours }, (_, i) => start + i * hour);
  } else {
    const midnight = Math.floor(current / 86400) * 86400;
    times = Array.from({ length: 24 }, (_, i) => midnight + i * hour);
  }
  const values = (getValue: (row: ByDayRow) => number) => times.map((time) => {
    const row = byHour.get(time);
    return row ? getValue(row) : time <= current ? 0 : null;
  });
  return [times, values((row) => row.total_cost_usd), values((row) => row.total_prompt_tokens + row.total_completion_tokens)];
}

// ── View-local mutable state ────────────────────────────────────────
// Reset on every mount; read by all render functions via live bindings.

export let loading = true;
export let errorMsg: string | null = null;
export let summary: UsageSummary | null = null;
export let byDay: ByDayRow[] = [];
export let usageSnapshotTime = 0;
export let byModel: ByModelRow[] = [];
export let byProvider: ByProviderRow[] = [];
export let byStatus: ByStatusRow[] = [];
export let byCombo: ByComboRow[] = [];
export let monthlyByProvider: MonthlyByProviderRow[] = [];
export let latency: LatencyPayload | null = null;
export let races: RaceStatsPayload | null = null;
export let errors: ErrorRow[] = [];
export let providers: Provider[] = [];
export let apiKeys: ApiKeyFilterRow[] = [];

/** Bulk-set view-local state; importers read live bindings. */
export function setViewState(next: {
  loading?: boolean;
  errorMsg?: string | null;
  summary?: UsageSummary | null;
  byDay?: ByDayRow[];
  usageSnapshotTime?: number;
  byModel?: ByModelRow[];
  byProvider?: ByProviderRow[];
  byStatus?: ByStatusRow[];
  byCombo?: ByComboRow[];
  monthlyByProvider?: MonthlyByProviderRow[];
  latency?: LatencyPayload | null;
  races?: RaceStatsPayload | null;
  errors?: ErrorRow[];
  providers?: Provider[];
  apiKeys?: ApiKeyFilterRow[];
}): void {
  if (next.loading !== undefined) loading = next.loading;
  if (next.errorMsg !== undefined) errorMsg = next.errorMsg;
  if (next.summary !== undefined) summary = next.summary;
  if (next.usageSnapshotTime !== undefined) usageSnapshotTime = next.usageSnapshotTime;
  if (next.byDay !== undefined) byDay = next.byDay;
  if (next.byModel !== undefined) byModel = next.byModel;
  if (next.byProvider !== undefined) byProvider = next.byProvider;
  if (next.byStatus !== undefined) byStatus = next.byStatus;
  if (next.byCombo !== undefined) byCombo = next.byCombo;
  if (next.monthlyByProvider !== undefined) monthlyByProvider = next.monthlyByProvider;
  if (next.latency !== undefined) latency = next.latency;
  if (next.races !== undefined) races = next.races;
  if (next.errors !== undefined) errors = next.errors;
  if (next.providers !== undefined) providers = next.providers;
  if (next.apiKeys !== undefined) apiKeys = next.apiKeys;
}

// ── Chart lifecycle state ───────────────────────────────────────────

export interface AnalyticsCharts {
  dailyUsage: uPlot;
  resizeDisposers: Array<() => void>;
}
export let charts: AnalyticsCharts | null = null;

export function setCharts(c: AnalyticsCharts | null): void {
  charts = c;
}

// ── Ranking metric state ────────────────────────────────────────────
// Presentation-only: switching the metric re-sorts the two ranking cards
// without refetching. Initialized from the `rank` hash param on mount so a
// shared URL keeps the selection.

export let rankMetric: RankMetric = "cost";

export function setRankMetric(m: RankMetric): void {
  rankMetric = m;
}

/** Numeric value a ranking item contributes under the given metric. */
export function rankMetricValue(item: RankingItem, metric: RankMetric): number {
  if (metric === "requests") return item.requests;
  if (metric === "tokens") return item.tokens;
  return item.cost;
}

/** Display string for a ranking value under the given metric. */
export function formatRankValue(metric: RankMetric, v: number): string {
  if (metric === "cost") return formatCostCurrency(v);
  if (metric === "requests") return `${fmtNumber(v)} req`;
  return `${fmtNumber(v)} tok`;
}

// ── Utility templates ───────────────────────────────────────────────

export function card(title: string, body: TemplateResult, className: string = ""): TemplateResult {
  return html`<section class="card analytics-data-card ${className}">
    <div class="analytics-card-heading"><h3>${title}</h3></div>
    ${body}
  </section>`;
}

export function metric(label: string, value: string, meta: string, tone: string = ""): TemplateResult {
  return html`<div class="analytics-metric ${tone}">
    <span class="analytics-metric-label">${label}</span>
    <strong class="analytics-metric-value">${value}</strong>
    <span class="analytics-metric-meta">${meta}</span>
  </div>`;
}
