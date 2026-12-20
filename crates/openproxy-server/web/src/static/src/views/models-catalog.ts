import { copyWithToast } from '../lib/clipboard.js';
/**
 * Models catalog view — the client-facing table of every model the caller's
 * API key can see (same filtering as `GET /v1/models`), enriched with
 * per-1M pricing from the billing lookup. Sortable columns and a free-text
 * filter. Full mobile support: under 760px the table reflows into labelled
 * cards.
 *
 * Endpoint chips: the view header carries the API base and the session key
 * (masked, revealed on demand) with copy buttons — a caller can wire a CLI
 * from this screen alone.
 *
 * Peak/off-peak schedules: when the catalog entry carries a
 * `pricing_schedule`, the Band cell shows the active band as a badge, the
 * countdown to the next real transition and the visible windows line; the
 * price cells tick with the band. A single one-second timer updates those
 * cells in place (one timer for the whole table, no per-row fetch, no full
 * re-render every second); the table is only rebuilt when a band actually
 * flips while sorting by a price/band column. A present but malformed
 * schedule renders as "unavailable" — never as the flat price.
 */
import { api } from '../state/api.js';
import { getToken } from '../state/auth.js';
import { PROXY_PREFIX } from '../state/proxy-prefix.js';
import { escapeHtml } from '../lib/escape.js';
import { createVisibilityAwareInterval, type VisibilityAwareHandle } from '../lib/visibility-aware-interval.js';
import {
  parsePricingSchedule,
  resolvePricing,
  type PricingBand,
  type PricingSchedule,
} from '../lib/pricing-schedule.js';

interface CatalogEntry {
  id: string;
  display_name?: string | null;
  owned_by?: string | null;
  type?: string | null;
  family?: string | null;
  context_length?: number | null;
  max_output_tokens?: number | null;
  pricing_input_per_1m?: number | null;
  pricing_output_per_1m?: number | null;
  pricing_cached_per_1m?: number | null;
  pricing_discount_pct?: number | null;
  official_pricing_input_per_1m?: number | null;
  official_pricing_output_per_1m?: number | null;
  official_pricing_cached_per_1m?: number | null;
  /** Present when the entry has a peak/off-peak schedule. */
  pricing_schedule?: unknown;
  /** Server epoch seconds the pricing_* fields were computed at. */
  pricing_as_of?: number | null;
}

interface CatalogResponse {
  count: number;
  data: CatalogEntry[];
}

type SortKey = 'id' | 'context' | 'max_out' | 'price_in' | 'price_cached' | 'price_out' | 'band';

interface RowPricing {
  band: PricingBand | null;
  input: number | null;
  output: number | null;
  cached: number | null;
  discountPct: number;
  officialInput: number | null;
  officialOutput: number | null;
  officialCached: number | null;
  /** Absolute epoch ms in the schedule's clock, null when no transition. */
  nextTransitionMs: number | null;
  nextBand: PricingBand | null;
  /** Schedule present but malformed: show unavailable, not the flat price. */
  unavailable: boolean;
  /** Clock used to compute nextTransitionMs (server-corrected). */
  nowMs: number;
  /** Raw parsed schedule for the Band cell tooltip / windows line. */
  schedule: PricingSchedule | null;
}

interface Row {
  entry: CatalogEntry;
  idx: number;
  pricing: RowPricing;
}

const COLUMNS: readonly { key: SortKey; label: string; dataL: string; num?: boolean }[] = [
  { key: 'id', label: 'Model', dataL: 'Model' },
  { key: 'context', label: 'Context', dataL: 'Context', num: true },
  { key: 'max_out', label: 'Max out', dataL: 'Max out', num: true },
  { key: 'price_in', label: '$ in /M', dataL: '$ in /M', num: true },
  { key: 'price_cached', label: '$ cached /M', dataL: '$ cached /M', num: true },
  { key: 'price_out', label: '$ out /M', dataL: '$ out /M', num: true },
  { key: 'band', label: 'Band', dataL: 'Band' },
];

let entries: CatalogEntry[] = [];
let schedules: (PricingSchedule | null)[] = [];
let clockOffsets: number[] = [];
let unavailable: boolean[] = [];
let lastBands: (PricingBand | null)[] = [];
let ticker: VisibilityAwareHandle | null = null;
let loading = true;
let errorMsg: string | null = null;
let query = '';
let sortKey: SortKey = 'id';
let sortDir: 1 | -1 = 1;
let mounted = false;
let keyRevealed = false;

const ICON_EYE =
  '<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true"><path d="M1.5 8s2.5-4.5 6.5-4.5S14.5 8 14.5 8 12 12.5 8 12.5 1.5 8 1.5 8z"/><circle cx="8" cy="8" r="2"/></svg>';
const ICON_EYE_OFF =
  '<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true"><path d="M1.5 8s2.5-4.5 6.5-4.5S14.5 8 14.5 8 12 12.5 8 12.5 1.5 8 1.5 8z"/><circle cx="8" cy="8" r="2"/><path d="M2.5 13.5l11-11"/></svg>';
const ICON_COPY =
  '<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true"><rect x="5.5" y="5.5" width="8" height="8" rx="1.5"/><path d="M10.5 5.5v-2A1.5 1.5 0 0 0 9 2H3.5A1.5 1.5 0 0 0 2 3.5V9a1.5 1.5 0 0 0 1.5 1.5h2"/></svg>';

function maskedKey(token: string): string {
  return token.length > 12 ? `${token.slice(0, 8)}${'•'.repeat(10)}${token.slice(-4)}` : '••••••••';
}

function fmtTokens(n?: number | null): string {
  if (n == null || n <= 0) return '—';
  if (n >= 1_000_000) {
    const v = n / 1_000_000;
    return `${v >= 10 ? Math.round(v) : Math.round(v * 10) / 10}M`;
  }
  if (n >= 1_000) return `${Math.round(n / 1_000)}k`;
  return String(n);
}

function fmtPrice(n?: number | null): string {
  if (n == null) return '—';
  if (n === 0) return 'free';
  if (n < 0.01) return `$${n.toFixed(4)}`;
  if (n < 1) return `$${n.toFixed(3)}`;
  return `$${n.toFixed(2)}`;
}

function fmtCountdown(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const days = Math.floor(total / 86_400);
  const hours = Math.floor((total % 86_400) / 3_600);
  const minutes = Math.floor((total % 3_600) / 60);
  const seconds = total % 60;
  const pad = (n: number): string => String(n).padStart(2, '0');
  if (days > 0) return `${days}d ${pad(hours)}:${pad(minutes)}`;
  return `${pad(hours)}:${pad(minutes)}:${pad(seconds)}`;
}

/** Provider/family text for the free-text filter only — never a column. */
function providerOf(e: CatalogEntry): string {
  if (e.owned_by) return e.owned_by;
  const slash = e.id.indexOf('/');
  return slash > 0 ? e.id.slice(0, slash) : '';
}

const DAY_LABELS = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];

function dayLabel(day: number): string {
  return DAY_LABELS[day - 1] ?? '?';
}

/** ISO weekdays (1=Mon … 7=Sun) → compact label: "Mon–Fri", "daily", "Tue/Sat". */
function fmtWindowDays(days: number[]): string {
  const sorted = [...new Set(days)].filter((d) => d >= 1 && d <= 7).sort((a, b) => a - b);
  if (sorted.length === 0) return '';
  if (sorted.length === 7) return 'daily';
  const first = sorted[0];
  if (first == null) return '';
  const parts: string[] = [];
  let start = first;
  let prev = first;
  for (const d of sorted.slice(1)) {
    if (d === prev + 1) {
      prev = d;
      continue;
    }
    parts.push(start === prev ? dayLabel(start) : `${dayLabel(start)}–${dayLabel(prev)}`);
    start = d;
    prev = d;
  }
  parts.push(start === prev ? dayLabel(start) : `${dayLabel(start)}–${dayLabel(prev)}`);
  return parts.join(', ');
}

/** "Mon–Fri 01:00–07:00; Sat–Sun 02:00–08:00" — empty when no windows. */
function windowsSummary(schedule: PricingSchedule): string {
  const wins = schedule.peak_windows || [];
  if (wins.length === 0) return '';
  return wins
    .map((w) => `${fmtWindowDays(w.days)} ${w.start}–${w.end}`.trim())
    .filter((s) => s !== '' && !s.startsWith(' '))
    .join('; ');
}

/** Full peak/off-peak breakdown for the Band cell tooltip. */
function scheduleTooltip(schedule: PricingSchedule): string {
  const rates = (r: { input_per_1m: number; output_per_1m: number; cached_per_1m: number | null }): string =>
    `${fmtPrice(r.input_per_1m)} in / ${fmtPrice(r.output_per_1m)} out / ${
      r.cached_per_1m == null ? 'input rate' : fmtPrice(r.cached_per_1m)
    } cached`;
  const lines = [`Peak: ${rates(schedule.peak)}`, `Off-peak: ${rates(schedule.off_peak)}`];
  const w = windowsSummary(schedule);
  if (w) lines.push(`Peak windows (UTC): ${w}`);
  if (schedule.off_peak_dates?.length) lines.push(`Forced off-peak: ${schedule.off_peak_dates.join(', ')}`);
  return lines.join('\n');
}

function isPriceSort(key: SortKey): boolean {
  return key === 'price_in' || key === 'price_cached' || key === 'price_out';
}

function validDiscountPct(raw: number | null | undefined): number {
  return typeof raw === 'number' && Number.isFinite(raw) && raw > 0 && raw < 100 ? raw : 0;
}

function applyDiscountRate(rate: number | null, discountPct: number): number | null {
  if (rate == null || discountPct <= 0) return rate;
  return rate * (1 - discountPct / 100);
}

/** Pricing for one entry at `nowMs`, honouring its schedule when present. */
function pricingFor(entry: CatalogEntry, idx: number, nowMs: number): RowPricing {
  const discountPct = validDiscountPct(entry.pricing_discount_pct);
  const schedule = schedules[idx] ?? null;
  if (schedule) {
    const clock = nowMs + (clockOffsets[idx] ?? 0);
    const resolved = resolvePricing(schedule, clock);
    return {
      band: resolved.band,
      input: applyDiscountRate(resolved.rates.input_per_1m, discountPct),
      output: applyDiscountRate(resolved.rates.output_per_1m, discountPct),
      cached: applyDiscountRate(resolved.rates.cached_per_1m, discountPct),
      discountPct,
      officialInput: discountPct > 0 ? resolved.rates.input_per_1m : null,
      officialOutput: discountPct > 0 ? resolved.rates.output_per_1m : null,
      officialCached: discountPct > 0 ? resolved.rates.cached_per_1m : null,
      nextTransitionMs: resolved.nextTransitionMs,
      nextBand: resolved.nextBand,
      unavailable: false,
      nowMs: clock,
      schedule,
    };
  }
  return {
    band: null,
    input: entry.pricing_input_per_1m ?? null,
    output: entry.pricing_output_per_1m ?? null,
    cached: entry.pricing_cached_per_1m ?? null,
    discountPct,
    officialInput: discountPct > 0 ? (entry.official_pricing_input_per_1m ?? null) : null,
    officialOutput: discountPct > 0 ? (entry.official_pricing_output_per_1m ?? null) : null,
    officialCached: discountPct > 0 ? (entry.official_pricing_cached_per_1m ?? null) : null,
    nextTransitionMs: null,
    nextBand: null,
    unavailable: unavailable[idx] === true,
    nowMs,
    schedule: null,
  };
}

function sortValue(row: Row, key: SortKey): string | number {
  const e = row.entry;
  switch (key) {
    case 'id':
      return e.id.toLowerCase();
    case 'context':
      return e.context_length ?? -1;
    case 'max_out':
      return e.max_output_tokens ?? -1;
    case 'price_in':
      return row.pricing.input ?? -1;
    case 'price_cached':
      return row.pricing.cached ?? -1;
    case 'price_out':
      return row.pricing.output ?? -1;
    case 'band':
      return row.pricing.unavailable ? 'unavailable' : (row.pricing.band ?? '');
  }
}

function compareRows(a: Row, b: Row): number {
  const av = sortValue(a, sortKey);
  const bv = sortValue(b, sortKey);
  let cmp: number;
  if (typeof av === 'number' && typeof bv === 'number') cmp = av - bv;
  else cmp = String(av).localeCompare(String(bv));
  if (cmp === 0) cmp = a.entry.id.localeCompare(b.entry.id);
  return cmp * sortDir;
}

function visibleRows(): Row[] {
  const q = query.trim().toLowerCase();
  const now = Date.now();
  const rows: Row[] = [];
  entries.forEach((entry, idx) => {
    const matches =
      q === '' ||
      entry.id.toLowerCase().includes(q) ||
      (entry.display_name || '').toLowerCase().includes(q) ||
      (entry.family || '').toLowerCase().includes(q) ||
      providerOf(entry).toLowerCase().includes(q);
    if (matches) rows.push({ entry, idx, pricing: pricingFor(entry, idx, now) });
  });
  rows.sort(compareRows);
  return rows;
}

function bandCell(p: RowPricing): string {
  if (p.unavailable) {
    return '<span class="mc-band is-unavailable" data-band>unavailable</span>';
  }
  if (p.band == null) return '<span class="mc-muted">—</span>';
  const isPeak = p.band === 'peak';
  const label = isPeak ? 'peak' : 'off-peak';
  const remaining = p.nextTransitionMs != null ? fmtCountdown(p.nextTransitionMs - p.nowMs) : null;
  const next = p.nextBand != null ? (p.nextBand === 'peak' ? 'peak' : 'off-peak') : null;
  const tip = p.schedule ? ` title="${escapeHtml(scheduleTooltip(p.schedule))}"` : '';
  const countdown = remaining != null
    ? `<span class="mc-countdown" data-countdown>${remaining}</span>`
    : '';
  const nextTag = next != null ? `<span class="mc-band-next" data-next>→ ${next}</span>` : '';
  const meta = countdown || nextTag
    ? `<span class="mc-band-meta">${nextTag}${countdown}</span>`
    : '';
  // Visible schedule line: the user must see WHEN peak and off-peak apply,
  // not just which band is active right now.
  const wins = p.schedule ? windowsSummary(p.schedule) : '';
  const scheduleLine = wins
    ? `<span class="mc-schedule-line" title="${escapeHtml(scheduleTooltip(p.schedule as PricingSchedule))}">${escapeHtml(wins)}</span>`
    : '';
  return `<span class="mc-band ${isPeak ? 'is-peak' : 'is-offpeak'}" data-band${tip}><span class="mc-band-dot" aria-hidden="true"></span><span data-band-label>${label}</span></span>${meta}${scheduleLine}`;
}

function fmtPriceCell(effective: number | null, official: number | null, isUnavailable: boolean): string {
  if (isUnavailable) return '—';
  if (official != null && effective != null) {
    return `<span class="mc-price-official" style="text-decoration:line-through;opacity:0.6;margin-right:4px;font-size:0.85em">${fmtPrice(official)}</span>${fmtPrice(effective)}`;
  }
  return fmtPrice(effective);
}

function rowHtml(row: Row): string {
  const e = row.entry;
  const p = row.pricing;
  const discBadge = p.discountPct > 0
    ? ` <span class="mc-discount-badge" style="font-size:10px;padding:1px 5px;border-radius:4px;background:rgba(34,197,94,0.14);color:var(--color-success,#22c55e);font-weight:600">-${Number.isInteger(p.discountPct) ? p.discountPct : p.discountPct.toFixed(1)}%</span>`
    : '';
  const sub = e.display_name && e.display_name !== e.id
    ? `<span class="mc-sub">${escapeHtml(e.display_name)}</span>`
    : '';
  return `<tr class="mc-row" data-mc-idx="${row.idx}">
    <td data-l="Model" class="mc-model"><span class="mc-id">${escapeHtml(e.id)}${discBadge}</span>${sub}</td>
    <td data-l="Context" class="num">${fmtTokens(e.context_length)}</td>
    <td data-l="Max out" class="num">${fmtTokens(e.max_output_tokens)}</td>
    <td data-l="$ in /M" class="num" data-price="in">${fmtPriceCell(p.input, p.officialInput, p.unavailable)}</td>
    <td data-l="$ cached /M" class="num" data-price="cached">${fmtPriceCell(p.cached, p.officialCached, p.unavailable)}</td>
    <td data-l="$ out /M" class="num" data-price="out">${fmtPriceCell(p.output, p.officialOutput, p.unavailable)}</td>
    <td data-l="Band" class="mc-band-cell">${bandCell(p)}</td>
  </tr>`;
}

function tableHtml(rows: Row[]): string {
  const head = COLUMNS.map((c) => {
    const active = sortKey === c.key;
    const arrow = active ? (sortDir === 1 ? '▲' : '▼') : '';
    const aria = active ? (sortDir === 1 ? 'ascending' : 'descending') : 'none';
    return `<th class="sortable${c.num ? ' num' : ''}${active ? ' active' : ''}" scope="col" tabindex="0" role="button" data-key="${c.key}" aria-sort="${aria}">
      ${c.label}<span class="mc-arrow" aria-hidden="true">${arrow}</span>
    </th>`;
  }).join('');
  const body = rows.length > 0
    ? rows.map(rowHtml).join('')
    : `<tr><td class="mc-empty" colspan="${COLUMNS.length}">No models match “${escapeHtml(query)}”.</td></tr>`;
  return `<div class="mc-tablewrap"><table class="mc-table"><thead><tr>${head}</tr></thead><tbody>${body}</tbody></table></div>`;
}

function syncLastBands(rows: Row[]): void {
  lastBands = schedules.map(() => null);
  for (const row of rows) {
    if (schedules[row.idx]) lastBands[row.idx] = row.pricing.band;
  }
}

function renderBody(): void {
  if (!mounted) return;
  const body = document.getElementById('mc-body');
  const countEl = document.getElementById('mc-count');
  const rows = loading || errorMsg ? [] : visibleRows();
  if (countEl) {
    countEl.textContent = loading
      ? ''
      : query.trim()
        ? `${rows.length} of ${entries.length} models`
        : `${entries.length} models`;
  }
  if (!body) return;
  if (loading) {
    body.innerHTML = '<div class="mc-state">Loading models…</div>';
    return;
  }
  if (errorMsg) {
    body.innerHTML = `<div class="mc-error">Could not load the model catalog: ${escapeHtml(errorMsg)}</div>`;
    return;
  }
  body.innerHTML = tableHtml(rows);
  syncLastBands(rows);
}

function setCellHtml(rowEl: HTMLElement, key: string, html: string): void {
  const el = rowEl.querySelector<HTMLElement>(`[data-price="${key}"]`);
  if (el) el.innerHTML = html;
}

/** One tick for every scheduled row: update cells in place. A band flip on a
 *  price/band sort rebuilds the table once so the order stays truthful. */
function tick(): void {
  if (!mounted || loading || errorMsg) return;
  const now = Date.now();
  let bandChanged = false;
  for (let idx = 0; idx < entries.length; idx++) {
    const schedule = schedules[idx];
    if (!schedule) continue;
    const rowEl = document.querySelector<HTMLElement>(`tr[data-mc-idx="${idx}"]`);
    if (!rowEl) continue;
    const clock = now + (clockOffsets[idx] ?? 0);
    const resolved = resolvePricing(schedule, clock);
    if ((lastBands[idx] ?? null) !== resolved.band) {
      lastBands[idx] = resolved.band;
      bandChanged = true;
    }
    const disc = validDiscountPct(entries[idx]?.pricing_discount_pct);
    setCellHtml(rowEl, 'in', fmtPriceCell(applyDiscountRate(resolved.rates.input_per_1m, disc), disc > 0 ? resolved.rates.input_per_1m : null, false));
    setCellHtml(rowEl, 'out', fmtPriceCell(applyDiscountRate(resolved.rates.output_per_1m, disc), disc > 0 ? resolved.rates.output_per_1m : null, false));
    setCellHtml(rowEl, 'cached', fmtPriceCell(applyDiscountRate(resolved.rates.cached_per_1m, disc), disc > 0 ? resolved.rates.cached_per_1m : null, false));

    const bandEl = rowEl.querySelector<HTMLElement>('[data-band]');
    if (bandEl) {
      const isPeak = resolved.band === 'peak';
      const labelEl = bandEl.querySelector<HTMLElement>('[data-band-label]');
      if (labelEl) labelEl.textContent = isPeak ? 'peak' : 'off-peak';
      bandEl.classList.toggle('is-peak', isPeak);
      bandEl.classList.toggle('is-offpeak', !isPeak);
    }
    const remaining = resolved.nextTransitionMs != null ? resolved.nextTransitionMs - clock : null;
    const countdownEl = rowEl.querySelector<HTMLElement>('[data-countdown]');
    if (countdownEl) countdownEl.textContent = remaining != null ? fmtCountdown(remaining) : '—';
    const nextEl = rowEl.querySelector<HTMLElement>('[data-next]');
    if (nextEl) {
      nextEl.textContent = resolved.nextBand
        ? `→ ${resolved.nextBand === 'peak' ? 'peak' : 'off-peak'}`
        : '';
    }
  }
  if (bandChanged && (sortKey === 'band' || isPriceSort(sortKey))) renderBody();
}

function stopTicker(): void {
  ticker?.stop();
  ticker = null;
}

function startTicker(): void {
  stopTicker();
  if (!mounted || !schedules.some((s) => s !== null)) return;
  ticker = createVisibilityAwareInterval(() => tick(), 1_000, { suppressMissedTicks: true });
}

/** Index the freshly loaded entries: parsed schedule, server clock offset,
 *  malformed flag. `pricing_as_of` (epoch seconds) is optional and sampled
 *  once per load — never on every tick. */
function buildPricingIndex(): void {
  schedules = [];
  clockOffsets = [];
  unavailable = [];
  lastBands = [];
  const now = Date.now();
  for (const entry of entries) {
    const parsed = parsePricingSchedule(entry.pricing_schedule);
    schedules.push(parsed.schedule);
    unavailable.push(parsed.status === 'invalid');
    const asOf = entry.pricing_as_of;
    clockOffsets.push(
      typeof asOf === 'number' && Number.isFinite(asOf) ? asOf * 1_000 - now : 0,
    );
  }
}

async function refresh(): Promise<void> {
  loading = true;
  errorMsg = null;
  renderBody();
  try {
    const resp = (await api('/models/catalog')) as CatalogResponse;
    entries = Array.isArray(resp?.data) ? resp.data : [];
  } catch (err) {
    entries = [];
    errorMsg = err instanceof Error ? err.message : String(err);
  } finally {
    loading = false;
    buildPricingIndex();
    renderBody();
    startTicker();
  }
}

export async function mountModelsCatalog(container?: HTMLElement | string): Promise<(() => void) | undefined> {
  const main = typeof container === "object" && container !== null
    ? container
    : document.getElementById('main');
  if (!main) return;
  stopTicker();
  mounted = true;
  entries = [];
  schedules = [];
  clockOffsets = [];
  unavailable = [];
  lastBands = [];
  loading = true;
  errorMsg = null;
  query = '';
  sortKey = 'id';
  sortDir = 1;

  main.innerHTML = `
    <div class="card mc-card">
      <div class="mc-toolbar">
        <div class="mc-heading">
          <h1 class="mc-title">Models</h1>
          <span class="mc-count" id="mc-count" aria-live="polite"></span>
        </div>
        <div class="mc-tools">
          <input id="mc-search" class="mc-search" type="search" autocomplete="off"
                 placeholder="Filter by model, provider or family…" aria-label="Filter models" />
          <select id="mc-sort" class="mc-sort-select" aria-label="Sort models">
            <option value="id:1">Sort: Model (A–Z)</option>
            <option value="id:-1">Sort: Model (Z–A)</option>
            <option value="context:-1">Sort: Context (High–Low)</option>
            <option value="max_out:-1">Sort: Max Out (High–Low)</option>
            <option value="price_in:1">Sort: $ in /M (Low–High)</option>
            <option value="price_out:1">Sort: $ out /M (Low–High)</option>
          </select>
        </div>
      </div>
      <div class="mc-endpoint" id="mc-endpoint">
        <div class="mc-endpoint-chip">
          <span class="mc-endpoint-label">API base</span>
          <code class="mc-endpoint-value" id="mc-apibase"></code>
          <button type="button" class="mc-ep-btn" data-ep="copy-base" title="Copy API base" aria-label="Copy API base">${ICON_COPY}</button>
        </div>
        <div class="mc-endpoint-chip">
          <span class="mc-endpoint-label">API key</span>
          <code class="mc-endpoint-value" id="mc-keyval"></code>
          <button type="button" class="mc-ep-btn" data-ep="toggle-key" id="mc-key-eye" title="Show API key" aria-label="Show API key">${ICON_EYE}</button>
          <button type="button" class="mc-ep-btn" data-ep="copy-key" title="Copy API key" aria-label="Copy API key">${ICON_COPY}</button>
        </div>
      </div>
      <div id="mc-body" class="mc-body"></div>
    </div>`;

  // Endpoint chips: API base + the session's API key (reveal + copy).
  keyRevealed = false;
  const apiBase = `${location.origin}${PROXY_PREFIX}/v1`;
  const token = getToken() ?? '';
  const apiBaseEl = document.getElementById('mc-apibase');
  if (apiBaseEl) apiBaseEl.textContent = apiBase;
  const syncKeyDisplay = (): void => {
    const keyEl = document.getElementById('mc-keyval');
    const eye = document.getElementById('mc-key-eye');
    if (keyEl) {
      keyEl.textContent = token ? (keyRevealed ? token : maskedKey(token)) : '';
      keyEl.classList.toggle('is-revealed', keyRevealed);
    }
    if (eye) {
      eye.innerHTML = keyRevealed ? ICON_EYE_OFF : ICON_EYE;
      eye.title = keyRevealed ? 'Hide API key' : 'Show API key';
      eye.setAttribute('aria-label', eye.title);
    }
  };
  syncKeyDisplay();
  document.getElementById('mc-endpoint')?.addEventListener('click', (ev: Event) => {
    const btn = (ev.target as HTMLElement).closest<HTMLButtonElement>('button[data-ep]');
    if (!btn) return;
    const action = btn.dataset['ep'];
    if (action === 'copy-base') {
      copyWithToast(apiBase, 'Copied');
    } else if (action === 'copy-key') {
      if (token) copyWithToast(token, 'Copied');
    } else if (action === 'toggle-key') {
      keyRevealed = !keyRevealed;
      syncKeyDisplay();
    }
  });

  const search = document.getElementById('mc-search') as HTMLInputElement | null;
  search?.addEventListener('input', () => {
    query = search.value;
    renderBody();
  });

  const sortSelect = document.getElementById('mc-sort') as HTMLSelectElement | null;
  const syncSortSelect = (): void => {
    if (!sortSelect) return;
    const candidate = `${sortKey}:${sortDir}`;
    if (Array.from(sortSelect.options).some((o) => o.value === candidate)) {
      sortSelect.value = candidate;
    }
  };
  sortSelect?.addEventListener('change', () => {
    const [k, d] = sortSelect.value.split(':');
    if (k) {
      sortKey = k as SortKey;
      sortDir = d === '-1' ? -1 : 1;
      renderBody();
    }
  });

  const toggleSortByHeader = (th: HTMLElement, restoreFocus: boolean): void => {
    const key = th.dataset['key'] as SortKey;
    if (sortKey === key) sortDir = sortDir === 1 ? -1 : 1;
    else {
      sortKey = key;
      sortDir = 1;
    }
    syncSortSelect();
    renderBody();
    if (restoreFocus) {
      document.querySelector<HTMLElement>(`#mc-body th[data-key="${key}"]`)?.focus();
    }
  };

  const bodyHost = document.getElementById('mc-body');
  bodyHost?.addEventListener('click', (ev: Event) => {
    const th = (ev.target as HTMLElement).closest('th[data-key]') as HTMLElement | null;
    if (!th) return;
    toggleSortByHeader(th, false);
  });
  bodyHost?.addEventListener('keydown', (ev: KeyboardEvent) => {
    if (ev.key !== 'Enter' && ev.key !== ' ') return;
    const th = (ev.target as HTMLElement).closest('th[data-key]') as HTMLElement | null;
    if (!th) return;
    ev.preventDefault();
    toggleSortByHeader(th, true);
  });

  await refresh();

  return () => {
    mounted = false;
    stopTicker();
  };
}
