// views/analytics/quota-panel.ts — dollar-quota panel (5h / weekly / plan balance) and countdown ticker.

import { html, type TemplateResult } from "lit-html";
import { api } from "../../state/api.js";
import { requestUpdate } from "../../state/reactive.js";
import { isFullAdmin } from "../../state/auth.js";
import type {
  KeyQuotaListItem,
  KeyQuotaResponse,
  KeyQuotaStatus,
  PlanStatus,
} from "../../lib/types/api.js";

// ── Dollar-quota panel (5h / weekly / monthly) ─────────────────────

// Client portal: own-key status from `/usage/quota` (null while loading or on failure).
let quotaStatus: KeyQuotaStatus | null = null;
// Admin: keys with a quota row (labels) + the live spend of the picked key.
let adminQuotaKeys: KeyQuotaListItem[] | null = null;
let adminQuota: KeyQuotaResponse | null = null;
let adminQuotaKeyId: number | null = null;
let countdownTimer: number | null = null;

async function loadQuotaStatus(): Promise<void> {
  try {
    quotaStatus = await api("/usage/quota") as KeyQuotaStatus;
  } catch {
    quotaStatus = null;
  }
  requestUpdate();
}

/** Admin: keys that carry a quota row. Labels only — the picked key always
 *  comes from the toolbar filter, never auto-selected here. */
async function loadAdminQuotaKeys(): Promise<void> {
  try {
    const resp = await api("/keys/quotas") as { quotas: KeyQuotaListItem[] };
    adminQuotaKeys = resp.quotas ?? [];
  } catch {
    adminQuotaKeys = [];
  }
  requestUpdate();
}

/** Fetch (admin-only) the live quota status of one key. */
async function loadAdminKeyQuota(keyId: number): Promise<void> {
  adminQuotaKeyId = keyId;
  try {
    adminQuota = await api(`/keys/${keyId}/quota`) as KeyQuotaResponse;
  } catch {
    adminQuota = null;
  }
  requestUpdate();
}

// SQLite UTC "YYYY-MM-DD HH:MM:SS" and ISO stamps both parse here.
function parseQuotaTs(ts: string | null | undefined): Date | null {
  if (!ts) return null;
  const iso = ts.includes("T") ? ts : `${ts.replace(" ", "T")}Z`;
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? null : d;
}

function formatCountdown(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  const parts: string[] = [];
  if (d > 0) parts.push(`${d}d`);
  if (d > 0 || h > 0) parts.push(`${h}h`);
  if (d > 0 || h > 0 || m > 0) parts.push(`${m}m`);
  parts.push(`${s % 60}s`);
  return parts.join(" ");
}

function countdownText(targetIso: string, kind: "reset" | "expire" = "reset"): string {
  const d = new Date(targetIso);
  if (Number.isNaN(d.getTime())) return "";
  const diff = d.getTime() - Date.now();
  if (diff <= 0) return kind === "expire" ? "expired" : "resetting…";
  return kind === "expire" ? `expires in ${formatCountdown(diff)}` : `resets in ${formatCountdown(diff)}`;
}

/** Live-tick every countdown hint in the panel (1s DOM updates, no re-render). */
function startCountdownTicker(): void {
  if (countdownTimer !== null) return;
  const tick = (): void => {
    document.querySelectorAll<HTMLElement>("[data-quota-countdown]").forEach((el) => {
      const attr = el.dataset["quotaCountdown"];
      if (!attr) return;
      const kind = el.dataset["quotaCountdownKind"] === "expire" ? "expire" : "reset";
      el.textContent = countdownText(attr, kind);
    });
  };
  tick();
  countdownTimer = window.setInterval(tick, 1000);
}

export function stopCountdownTicker(): void {
  if (countdownTimer !== null) {
    clearInterval(countdownTimer);
    countdownTimer = null;
  }
}

interface AnalyticsQuotaWindow {
  title: string;
  cap: number | null;
  spent: number;
  /** ISO instant the window resets; null = no scheduled reset. */
  targetIso: string | null;
  /** Hint shown when the window has a cap but no running reset. */
  idleHint: string;
}

// Provider-style quota window: percentage + usage bar + live countdown.
function quotaWindowHtml(w: AnalyticsQuotaWindow): TemplateResult {
  const pct = w.cap && w.cap > 0 ? Math.round((w.spent / w.cap) * 100) : null;
  const color = pct == null ? "" : pct > 80 ? "danger" : pct > 50 ? "warn" : "ok";
  const numberClass = pct != null && pct >= 100 ? "used" : pct != null && pct > 80 ? "warn" : "available";
  const target = w.targetIso ? parseQuotaTs(w.targetIso) : null;
  const targetIso = target ? target.toISOString() : "";
  const staticHint = pct == null ? "window off" : w.idleHint;
  return html`<div class="quota-window">
    <div class="quota-window-header">
      <span class="quota-window-title">${w.title}</span>
      <span class="quota-window-numbers ${numberClass}">${pct == null ? "∞" : `${pct}%`}</span>
    </div>
    <div class="quota-bar mini ${color}">
      <div class="quota-bar-track" role="meter" aria-label="${w.title}" aria-valuenow="${pct ?? 0}" aria-valuemin="0" aria-valuemax="100">
        <div class="quota-bar-fill" style="width: ${pct == null ? 0 : Math.min(100, Math.max(0, pct))}%"></div>
      </div>
    </div>
    <small class="quota-window-hint" data-quota-countdown="${targetIso}">${targetIso ? countdownText(targetIso) : staticHint}</small>
  </div>`;
}

/** The plan bar: its credited balance IS the monthly bound, so it renders as
 *  a percentage of the credit spent, with the plan expiry as the countdown. */
function planBalanceHtml(plan: PlanStatus): TemplateResult {
  const used = Math.max(0, plan.credit_usd - plan.balance_usd);
  const pct = plan.credit_usd > 0 ? Math.round((used / plan.credit_usd) * 100) : 0;
  const color = pct > 80 ? "danger" : pct > 50 ? "warn" : "ok";
  const numberClass = pct >= 100 ? "used" : pct > 80 ? "warn" : "available";
  const target = parseQuotaTs(plan.expires_at);
  const targetIso = target ? target.toISOString() : "";
  const hint = targetIso ? countdownText(targetIso, "expire") : "no expiry";
  return html`<div class="quota-window">
    <div class="quota-window-header">
      <span class="quota-window-title">${plan.name} balance</span>
      <span class="quota-window-numbers ${numberClass}">${pct}%</span>
    </div>
    <div class="quota-bar mini ${color}">
      <div class="quota-bar-track" role="meter" aria-label="${plan.name} balance" aria-valuenow="${pct}" aria-valuemin="0" aria-valuemax="100">
        <div class="quota-bar-fill" style="width: ${Math.min(100, Math.max(0, pct))}%"></div>
      </div>
    </div>
    <small class="quota-window-hint" data-quota-countdown="${targetIso}" data-quota-countdown-kind="expire">${hint}</small>
  </div>`;
}

export function quotaWindowList(spend: KeyQuotaStatus): TemplateResult[] {
  const windows: TemplateResult[] = [];
  if (spend.plan) windows.push(planBalanceHtml(spend.plan));
  // A window without a cap has nothing to show: no bar, no phantom countdown.
  // The 5h window runs only when its anchor is live: the backend sends
  // `resets_at` (anchor + 5h) then; without it, no window is running and the
  // next request opens one — there is no countdown ticking on an idle key.
  if (spend.five_hours.cap_usd != null) {
    windows.push(quotaWindowHtml({ title: "5h Window", cap: spend.five_hours.cap_usd, spent: spend.five_hours.spent_usd, targetIso: spend.five_hours.resets_at, idleHint: "no window running" }));
  }
  if (spend.week.cap_usd != null) {
    windows.push(quotaWindowHtml({ title: "Weekly Window", cap: spend.week.cap_usd, spent: spend.week.spent_usd, targetIso: spend.week.resets_at, idleHint: "next window" }));
  }
  return windows;
}

function quotaPanelCard(label: string | null, spend: KeyQuotaStatus): TemplateResult {
  startCountdownTicker();
  return html`<section class="card analytics-quota-card">
    <div class="analytics-card-heading"><div><h3>Usage & limits</h3><p>${label ? `${label} · ` : ""}plan balance · optional window caps · time to reset</p></div></div>
    <div class="family-quota-grid">
      ${quotaWindowList(spend)}
    </div>
  </section>`;
}

export function renderQuotaPanel(): TemplateResult {
  if (isFullAdmin()) {
    // Admin: ONLY show the panel for the API key explicitly picked in the
    // toolbar filter. No auto-selection, no key tabs — the picker IS the
    // selection. Nothing selected = nothing rendered.
    if (adminQuotaKeyId === null) return html``;
    if (adminQuota === null || adminQuota.api_key_id !== adminQuotaKeyId) return html``;
    if (!adminQuota.enabled && !adminQuota.spend.plan) {
      return html`<p class="empty">This key has no plan or dollar quotas (unlimited).</p>`;
    }
    const label = adminQuotaKeys?.find((r) => r.api_key_id === adminQuotaKeyId)?.label ?? null;
    return quotaPanelCard(label, adminQuota.spend);
  }

  if (!quotaStatus || (!quotaStatus.enabled && !quotaStatus.plan)) return html``;
  return quotaPanelCard(null, quotaStatus);
}

/** Refresh quota panel state after a dashboard data fetch completes. */
export function syncQuotaPanelForFetch(apiKeyId: string): void {
  // Dollar quotas: clients read their own status; admins get the picked
  // key's live spend. No picker selection = no panel at all.
  if (isFullAdmin()) {
    const selectedKeyId = apiKeyId ? Number(apiKeyId) : NaN;
    void loadAdminQuotaKeys();
    if (Number.isNaN(selectedKeyId)) {
      adminQuotaKeyId = null;
      adminQuota = null;
    } else if (adminQuotaKeyId !== selectedKeyId) {
      void loadAdminKeyQuota(selectedKeyId);
    }
  } else {
    void loadQuotaStatus();
    if (adminQuotaKeys !== null) {
      adminQuotaKeys = null;
      adminQuota = null;
      adminQuotaKeyId = null;
    }
  }
}
