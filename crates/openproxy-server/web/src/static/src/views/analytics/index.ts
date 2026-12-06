// views/analytics/index.ts — layout, data fetch and mount sequence.

import { html, nothing, type TemplateResult } from "lit-html";
import { state } from "../../state/index.js";
import { rememberAnalyticsRange, subscribeUtcDay, todayQuery, utcDayStart } from "../../state/analytics-range.js";
import { api } from "../../state/api.js";
import { mountView, requestUpdate } from "../../state/reactive.js";
import { t } from "../../i18n/index.js";
import { isFullAdmin, getProfile } from "../../state/auth.js";
import { loadKeyKinds } from "../../lib/keys-api.js";
import {
  buildUsageQuery,
  byModel,
  byProvider,
  clearRankExclusions,
  errorMsg,
  exclusionsExtra,
  fmtCost,
  fmtNumber,
  keyKindExtra,
  loading,
  parseHashParams,
  rankMetric,
  RANK_LABEL_KEYS,
  setRankMetric,
  setViewState,
  summary,
  toggleRankExclusion,
  usageTrendPath,
  type ApiKeyFilterRow,
  type LatencyPayload,
  type RaceStatsPayload,
  type RankingItem,
} from "./shared.js";
import {
  createAnalyticsCharts,
  destroyAnalyticsCharts,
  ensureAnalyticsChartsAlive,
  refreshAnalyticsChartTheme,
  renderAnalyticsToolbar,
  renderRankMetricSwitch,
  resetAnalyticsMenus,
} from "./charts.js";
import { renderComboHealth } from "./combo-health.js";
import {
  renderByModelTable,
  renderByProviderTable,
  renderMonthlyMatrix,
  renderRecentErrors,
} from "./tables.js";
import {
  renderLatencyBlock,
  renderMetrics,
  renderRaceBlock,
  renderRanking,
  renderStatusHealth,
} from "./cards.js";
import {
  quotaWindowList,
  renderQuotaPanel,
  stopCountdownTicker,
  syncQuotaPanelForFetch,
} from "./quota-panel.js";
import type {
  ByComboRow,
  ByDayRow,
  ByModelRow,
  ByProviderRow,
  ByStatusRow,
  ErrorRow,
  MonthlyByProviderRow,
  Provider,
  UsageSummary,
} from "../../lib/types/api.js";

export { quotaWindowList };

// ── Body composition ────────────────────────────────────────────────

// The details section holds ~4k nodes (two dense grids + the monthly
// matrix). Rendering it while collapsed paid a full template diff on every
// live-update tick, so the body mounts only when first expanded and stays.
let detailsExpanded = false;

function onDetailsToggle(e: Event): void {
  const el = e.target as HTMLElement;
  if (!el.classList.contains("analytics-details") || detailsExpanded) return;
  detailsExpanded = true;
  requestUpdate();
}

function renderBody(hourly: boolean): TemplateResult {
  if (loading) return html`<div class="loading">${t("common.loading")}</div>`;
  if (errorMsg) return html`<div class="banner banner-error">${errorMsg}</div>`;
  if (!summary) return html`<div class="loading">${t("common.loading")}</div>`;

  const nullPricingCount = summary.rows_with_null_pricing ?? 0;
  const nullPricingBanner = isFullAdmin() && nullPricingCount > 0
    ? html`<div class="banner banner-warning">${t("analytics.null_pricing_warning", { count: nullPricingCount })}</div>`
    : html``;

  const referenceRows = summary.reference_cost_rows ?? 0;
  const referenceBanner = isFullAdmin() && referenceRows > 0
    ? html`<p>${t("analytics.reference_cost_note", {
        count: referenceRows, cost: fmtCost(summary.reference_cost_usd ?? 0),
      })}</p>`
    : nothing;

  const modelItems: RankingItem[] = byModel.map((row) => ({
    name: row.upstream_model_id,
    context: row.provider_id,
    requests: row.unique_requests,
    tokens: row.total_prompt_tokens + row.total_completion_tokens,
    cost: row.total_cost_usd,
  }));
  const providerItems: RankingItem[] = byProvider.map((row) => ({
    name: row.provider_id,
    context: `${fmtNumber(row.total_prompt_tokens + row.total_completion_tokens)} tok`,
    requests: row.unique_requests,
    tokens: row.total_prompt_tokens + row.total_completion_tokens,
    cost: row.total_cost_usd,
  }));
  const rankSubtitle = t("analytics.rank.by", { metric: t(RANK_LABEL_KEYS[rankMetric]) });

  const trendCard = html`<section class="card analytics-trend-card">
    <div class="analytics-card-heading"><div><h3>${t(hourly ? "analytics.chart.hourly_usage" : "analytics.chart.daily_usage")}</h3><p>${t(hourly ? "analytics.chart.hourly_usage.subtitle" : "analytics.chart.daily_usage.subtitle")}</p></div></div>
    <div class="analytics-chart-container" id="chart-daily-usage" data-hourly=${String(hourly)}></div>
  </section>`;
  const rankHead = html`<div class="analytics-rank-head">
    <span class="analytics-rank-head-label">${t("analytics.rank.label")}</span>
    ${renderRankMetricSwitch()}
  </div>`;

  // Customer dashboard: spend, the daily trend and the per-model split. Status
  // distribution, latency percentiles, race outcomes, combo health and the
  // detailed tables are operator telemetry; the server does not send their
  // payloads to a customer key at all, so nothing here may depend on them.
  if (!isFullAdmin()) {
    return html`
      ${nullPricingBanner}
      ${renderMetrics()}
      ${renderQuotaPanel()}
      <div class="analytics-primary-grid">
        ${trendCard}
      </div>
      <div class="analytics-insight-grid">
        ${rankHead}
        ${renderRanking(t("analytics.chart.by_model"), rankSubtitle, modelItems, "models", onRankToggle, onClearExclusions)}
      </div>`;
  }

  return html`
    ${nullPricingBanner}
    ${referenceBanner}
    ${renderMetrics()}
    ${renderQuotaPanel()}
    <div class="analytics-primary-grid">
      ${trendCard}
      ${renderStatusHealth()}
    </div>
    <div class="analytics-insight-grid">
      ${rankHead}
      ${renderRanking(t("analytics.chart.by_model"), rankSubtitle, modelItems, "models", onRankToggle, onClearExclusions)}
      ${isFullAdmin()
        ? renderRanking(t("analytics.chart.by_provider"), rankSubtitle, providerItems, "providers", onRankToggle, onClearExclusions)
        : nothing}
    </div>
    <div class="analytics-insight-grid">
      ${renderLatencyBlock()}
      ${renderRaceBlock()}
    </div>
    ${renderComboHealth()}
    <details class="analytics-details" .open=${detailsExpanded} @toggle=${onDetailsToggle}>
      <summary><span>${t("analytics.details.title")}</span><small>${t("analytics.details.subtitle")}</small></summary>
      ${detailsExpanded ? html`
      <div class="analytics-details-body">
        ${renderByModelTable()}
        ${renderByProviderTable()}
        ${renderMonthlyMatrix()}
      </div>` : nothing}
    ${renderRecentErrors()}`;
}

function renderAnalytics(): TemplateResult {
  // Post-commit self-heal: if this re-render removed the uPlot canvas from
  // its container (lit re-created the chart div), rebuild it. Runs after the
  // render() call in mountView commits, before the browser paints.
  queueMicrotask(() => {
    if (mountedEl?.isConnected) ensureAnalyticsChartsAlive();
  });
  const { preset, providerId, apiKeyId, modelId, keyKind } = parseHashParams();
  return html`
    <div class="analytics-dashboard">
      <div class="page-header analytics-header">
        <div class="analytics-title-wrap">
          <h2 class="view-identity" title=${t("analytics.subtitle")}>${t("analytics.title")}</h2>
        </div>
      </div>
      ${renderAnalyticsToolbar(providerId, apiKeyId, modelId, preset, keyKind)}
      ${renderBody(preset === "today")}
    </div>`;
}

// ── Mount ───────────────────────────────────────────────────────────

export function mountAnalytics(
  target?: HTMLElement | null | string,
): (() => void) | void {
  const el = (target instanceof HTMLElement) ? target : document.getElementById("main");
  if (!el || !el.isConnected) return;

  mountedEl = el;
  // Fresh start: the previous mount's charts died with its cleanup fn.
  setViewState({
    loading: true,
    errorMsg: null,
  });
  // A hash change remounts the view: clear any popover left anchored to a
  // trigger rect that no longer exists.
  resetAnalyticsMenus();
  const cleanupReactive = mountView(el, renderAnalytics);
  document.addEventListener("themechange", refreshAnalyticsChartTheme);

  const { rank, preset } = parseHashParams();
  rememberAnalyticsRange(preset);
  setRankMetric(rank);
  const stopUtcDay = preset === "today" ? subscribeUtcDay(() => {
    if (mountedEl === el && el.isConnected) void fetchAndApply(el, { showLoading: true });
  }) : undefined;
  void fetchAndApply(el, { showLoading: true });
  return () => {
    stopUtcDay?.();
    cleanupReactive();
    if (mountedEl !== el) return;
    mountedEl = null;
    fetchGeneration++;
    stopCountdownTicker();
    destroyAnalyticsCharts();
    document.removeEventListener("themechange", refreshAnalyticsChartTheme);
  };
}

// ── Data fetch (mount + ranking exclusion toggles) ──────────────────

let mountedEl: HTMLElement | null = null;
let fetchGeneration = 0;

/** Fetch every analytics payload and paint only if this load is still current. */
async function fetchAndApply(
  el: HTMLElement,
  opts: { showLoading: boolean } = { showLoading: false },
): Promise<void> {
  const generation = ++fetchGeneration;
  const isCurrent = () => el.isConnected && mountedEl === el && generation === fetchGeneration;
  if (opts.showLoading) {
    setViewState({ loading: true, errorMsg: null });
    requestUpdate();
  }
  const { preset, providerId, apiKeyId, modelId, keyKind } = parseHashParams();
  const snapshot = Date.now();
  const queryPreset = preset === "today" ? "custom" : preset;
  const dayBounds = preset === "today" ? todayQuery(snapshot) : {};
  const refreshIfDayChanged = (): boolean => {
    if (preset !== "today" || utcDayStart(snapshot) === utcDayStart(Date.now())) return false;
    void fetchAndApply(el, { showLoading: true });
    return true;
  };
  try {
    // Shared by every `/usage/*` fetch; errors adds `limit=10` to cap the table.
    // Ranking exclusions ride along on every aggregate.
    const modelFilter = modelId ? { model_id: modelId } : {};
    const usageQ = buildUsageQuery(queryPreset, providerId, apiKeyId, { ...dayBounds, ...modelFilter, ...keyKindExtra(keyKind), ...exclusionsExtra() });
    const errorsQ = buildUsageQuery(queryPreset, providerId, apiKeyId, { limit: "10", ...dayBounds, ...modelFilter, ...keyKindExtra(keyKind), ...exclusionsExtra() });
    const [
      summaryResp, byModelResp, byProviderResp, monthlyByProviderResp, latencyResp, racesResp,
      byDayResp, byStatusResp, byComboResp, errorsResp, providersResp, apiKeysResp, kindsResp,
    ] = await Promise.all([
      api(`/usage/summary${usageQ}`) as Promise<UsageSummary>,
      api(`/usage/by-model${usageQ}`) as Promise<ByModelRow[]>,
      // Analytics-scope keys: by-provider collapses onto the same public
      // names as by-model, so the redundant list (and its fetch) is skipped.
      isFullAdmin()
        ? (api(`/usage/by-provider${usageQ}`) as Promise<ByProviderRow[]>)
        : Promise.resolve([] as ByProviderRow[]),
      // Operator-only telemetry. A customer key is not allowed on these
      // routes at all, so it must not request them: an unlisted route answers
      // 403 and would turn a healthy dashboard into an error banner.
      isFullAdmin()
        ? (api(`/usage/monthly-by-provider${usageQ}`) as Promise<MonthlyByProviderRow[]>)
        : Promise.resolve([] as MonthlyByProviderRow[]),
      isFullAdmin()
        ? (api(`/usage/latency${usageQ}`) as Promise<LatencyPayload>)
        : Promise.resolve(null as LatencyPayload | null),
      isFullAdmin()
        ? (api(`/usage/races${usageQ}`) as Promise<RaceStatsPayload>)
        : Promise.resolve(null as RaceStatsPayload | null),
      api(`${usageTrendPath(preset)}${usageQ}`) as Promise<ByDayRow[]>,
      isFullAdmin()
        ? (api(`/usage/by-status${usageQ}`) as Promise<ByStatusRow[]>)
        : Promise.resolve([] as ByStatusRow[]),
      isFullAdmin()
        ? (api(`/usage/by-combo${usageQ}`) as Promise<ByComboRow[]>)
        : Promise.resolve([] as ByComboRow[]),
      isFullAdmin()
        ? (api(`/usage/errors${errorsQ}`) as Promise<ErrorRow[]>)
        : Promise.resolve([] as ErrorRow[]),
      // Prefer the bg-poll's cache; fall back to a direct fetch on a cold paint.
      // Non-admin keys cannot access /providers or /keys (they are strictly forbidden).
      isFullAdmin()
        ? ((state.providers && state.providers.length)
            ? Promise.resolve(state.providers)
            : api("/providers") as Promise<Provider[]>)
        : Promise.resolve([] as Provider[]),
      isFullAdmin()
        ? ((state.apiKeys && state.apiKeys.length)
            ? Promise.resolve(state.apiKeys as ApiKeyFilterRow[])
            : api("/keys") as Promise<ApiKeyFilterRow[]>)
        : Promise.resolve(
            getProfile()?.key_id != null
              ? ([{
                  id: getProfile()!.key_id!,
                  key_prefix: getProfile()!.key_prefix,
                  label: getProfile()!.label,
                }] as ApiKeyFilterRow[])
              : ([] as ApiKeyFilterRow[])
          ),
      // Ownership scope for the keys dropdown; also refreshes the shared kind
      // cache so `kindOf(id)` stays right even if another view rewrites
      // `state.apiKeys` later.
      isFullAdmin()
        ? loadKeyKinds()
        : Promise.resolve([] as { id: number; kind: string }[]),
    ]);

    if (!isCurrent() || refreshIfDayChanged()) return;

    const kindById = new Map<number, string>(kindsResp.map((r) => [r.id, r.kind]));
    const keysScoped: ApiKeyFilterRow[] = apiKeysResp.map((k) => ({
      ...k,
      kind: kindById.get(k.id) ?? k.kind ?? "personal",
    }));

    setViewState({
      summary: summaryResp,
      byModel: byModelResp,
      byProvider: byProviderResp,
      monthlyByProvider: monthlyByProviderResp,
      latency: latencyResp,
      races: racesResp,
      byDay: byDayResp,
      usageSnapshotTime: snapshot,
      byStatus: byStatusResp,
      byCombo: byComboResp,
      errors: errorsResp,
      providers: providersResp,
      apiKeys: keysScoped,
      loading: false,
    });

    if (providersResp) state.providers = providersResp;
    if (keysScoped.length) state.apiKeys = keysScoped as typeof state.apiKeys;

    syncQuotaPanelForFetch(apiKeyId);

    requestUpdate();
    // rAF runs after the `requestUpdate()` re-render paints, so the chart
    // containers exist. `createAnalyticsCharts` is idempotent.
    requestAnimationFrame(() => {
      if (isCurrent()) createAnalyticsCharts();
    });
  } catch (e: unknown) {
    if (!isCurrent() || refreshIfDayChanged()) return;
    setViewState({
      errorMsg: e instanceof Error ? e.message : String(e),
      providers: state.providers || [],
      apiKeys: (state.apiKeys || []) as ApiKeyFilterRow[],
      loading: false,
    });
    requestUpdate();
  }
}

/** Toggle a ranking entry out of (or back into) every aggregate and refresh. */
function onRankToggle(kind: "models" | "providers", id: string): void {
  toggleRankExclusion(kind, id);
  const el = mountedEl;
  if (el && el.isConnected) void fetchAndApply(el, { showLoading: false });
}

function onClearExclusions(): void {
  clearRankExclusions();
  const el = mountedEl;
  if (el && el.isConnected) void fetchAndApply(el, { showLoading: false });
}
