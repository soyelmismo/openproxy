// views/home/activity-feed.ts — last 20 usage rows with scroll
// preservation across re-renders (new rows prepend without moving the user).

import { html, nothing, type TemplateResult } from "lit-html";
import { ref } from "lit-html/directives/ref.js";
import { repeat } from "lit-html/directives/repeat.js";
import { styleMap } from "lit-html/directives/style-map.js";
import { formatRequestAge, parseRequestTime, requestGrayscale } from "../../lib/request-age.js";

import { t } from "../../i18n/index.js";
import { statusPillClass } from "../../lib/constants.js";
import type { RecentUsageRow } from "../../lib/types/api.js";
import type { Snapshot, SavedScroll } from "./types.js";
import { formatLatency, formatCostAdaptive } from "../../lib/format.js";
import { formatTokensInOut } from "./kpis.js";


/** Activity feed scroll container, captured via `ref` to save/restore scrollTop. */
let activityFeedEl: HTMLElement | null = null;

/** Scroll state saved pre-render, restored in the post-render `requestAnimationFrame`. */
let savedScroll: SavedScroll | null = null;

/** Callback ref that captures the activity feed scroll container. */
function activityFeedRef(el: Element | undefined): void {
  activityFeedEl = el instanceof HTMLElement ? el : null;
}

// Row rendering

function renderActivityRow(r: RecentUsageRow, nowMs: number): TemplateResult {
  const cls = statusPillClass(r.status_code);
  const createdAt = parseRequestTime(r.created_at);
  const ageMs = nowMs - createdAt;
  const iso = Number.isFinite(createdAt) ? new Date(createdAt).toISOString() : nothing;
  const age = html`<time class="home-activity-time" datetime=${iso} title=${iso}>${formatRequestAge(ageMs)}</time>`;
  const statusCode = r.status_code ?? "—";
  const tint = styleMap({ "--request-grayscale": requestGrayscale(ageMs) });
  const tokensStr: string = formatTokensInOut(r.prompt_tokens, r.completion_tokens);
  const latencyStr: string = formatLatency(r.total_ms);
  const cost: number = r.cost_usd ?? 0;
  const provider: string = r.provider_id || "—";
  const model: string = r.upstream_model_id || "—";
  const provModel: string = `${provider} / ${model}`;

  return html`<a class="home-activity-row" href=${`#/logs?request_id=${encodeURIComponent(r.request_id || "")}`} data-id=${r.id} style=${tint}>
    <div class="home-desktop-cells">
      <span class="home-activity-model" title="${model}">${model}</span>
      <span class="home-activity-provider" title="${provider}">${provider}</span>
      <span class="home-activity-status"><span class="status-pill ${cls}">${statusCode} ${age}</span></span>
      <span class="home-activity-latency">${latencyStr}</span>
      <span class="home-activity-tokens">${tokensStr}</span>
      <span class="home-activity-cost">${formatCostAdaptive(r.cost_usd)}</span>
    </div>
    <div class="home-mobile-card">
      <div class="home-m-line-1">
        <div class="home-m-left">
          <span class="home-activity-status"><span class="status-pill ${cls}">${statusCode}</span></span>
          ${age}
        </div>
        <div class="home-m-right">
          <span class="home-activity-tokens">${tokensStr}</span>
          <span class="home-activity-latency">${latencyStr}</span>
          ${cost > 0 ? html`<span class="home-activity-cost">${formatCostAdaptive(cost)}</span>` : ""}
        </div>
      </div>
      <div class="home-m-line-2">
        <div class="home-m-left">
          <span class="home-activity-model-prov" title="${provModel}">
            <span class="prov-label">${provider}</span> / ${model}
          </span>
        </div>
      </div>
    </div>
  </a>`;
}

// Feed rendering

/** Last 20 rows. `repeat` keyed by row id so lit-html reuses DOM nodes —
 *  required for scroll preservation. */
export function renderActivityFeed(snapshot: Snapshot | null): TemplateResult {
  const rows: RecentUsageRow[] = snapshot ? snapshot.recentRows : [];
  const nowMs = Date.now();
  const body: TemplateResult = rows.length === 0
    ? html`<div class="home-activity-empty muted">${t("home.activity_feed.empty")}</div>`
    : html`<div class="home-activity-list" ${ref(activityFeedRef)}>
        ${repeat(rows, (r) => r.id, (r) => renderActivityRow(r, nowMs))}
      </div>`;

  return html`<section class="card home-activity-card">
    <div class="home-card-heading"><div><h3>${t("home.activity_feed")}</h3><p>${t("home.activity_feed.subtitle")}</p></div><a href="#/logs">${t("home.activity_feed.view_all")} →</a></div>
    <div class="home-activity-header">
      <span class="col-act-model">${t("home.activity_feed.col_model") || "Model"}</span>
      <span class="col-act-provider">${t("home.activity_feed.col_provider") || "Provider"}</span>
      <span class="col-act-status">${t("home.activity_feed.col_status") || "Status"}</span>
      <span class="col-act-latency num">${t("home.activity_feed.col_latency") || "Latency"}</span>
      <span class="col-act-tokens num">${t("home.activity_feed.col_tokens") || "Tokens (in/out)"}</span>
      <span class="col-act-cost num">${t("home.activity_feed.col_cost") || "Cost"}</span>
    </div>
    ${body}
  </section>`;
}

// The clock only touches the live text and tint; charts and row templates are
// driven by snapshots, not by time passing.
export function updateActivityAges(nowMs: number): void {
  if (!activityFeedEl?.isConnected) return;
  for (const row of activityFeedEl.querySelectorAll<HTMLElement>(".home-activity-row")) {
    const labels = row.querySelectorAll<HTMLTimeElement>("time.home-activity-time");
    const timestamp = Date.parse(labels[0]?.dateTime ?? "");
    const ageMs = nowMs - timestamp;
    const label = formatRequestAge(ageMs);
    const tint = requestGrayscale(ageMs);
    if (row.style.getPropertyValue("--request-grayscale") !== tint) {
      row.style.setProperty("--request-grayscale", tint);
    }
    for (const time of labels) {
      // Keep Lit's text node connected so later snapshot renders can update it.
      const text = time.lastChild;
      if (text && text.nodeValue !== label) text.nodeValue = label;
    }
  }
}

// Scroll preservation

/** Save the activity feed scroll state BEFORE a lit-html re-render. */
export function saveActivityScroll(): void {
  if (activityFeedEl) {
    savedScroll = {
      scrollTop: activityFeedEl.scrollTop,
      scrollHeight: activityFeedEl.scrollHeight,
    };
  }
}

/** Restore scroll position post-render. At scrollTop=0 leave it (newest row on top);
 *  otherwise shift scrollTop by the scrollHeight delta to pin the same content. */
export function restoreActivityScroll(): void {
  if (!activityFeedEl || !savedScroll) return;
  const newScrollHeight: number = activityFeedEl.scrollHeight;
  const delta: number = newScrollHeight - savedScroll.scrollHeight;
  if (savedScroll.scrollTop > 0 && delta !== 0) {
    activityFeedEl.scrollTop = savedScroll.scrollTop + delta;
  }
  savedScroll = null;
}

/** Reset scroll state. Called on mount to clear stale state. */
export function resetActivityScroll(): void {
  activityFeedEl = null;
  savedScroll = null;
}
