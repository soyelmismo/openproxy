// lib/format.ts — small pure formatters.

import { html, type TemplateResult } from "lit-html";

export function formatContext(n: unknown): string {
  if (n == null) return "—";
  const num = Number(n);
  if (!Number.isFinite(num)) return "—";
  if (num < 1000) return String(num);
  if (num < 10000) return (num / 1000).toFixed(1) + "k";
  if (num < 1_000_000) return Math.round(num / 1000) + "k";
  return (num / 1_000_000).toFixed(1) + "M";
}

/** Compact number formatter: 1234 → "1.2k", 12345 → "12k", 1234567 → "1.2M". */
export function formatCompact(n: number): string {
  if (!Number.isFinite(n)) return "0";
  if (n < 1000) return String(Math.round(n));
  if (n < 10000) return (n / 1000).toFixed(1) + "k";
  if (n < 1_000_000) return Math.round(n / 1000) + "k";
  return (n / 1_000_000).toFixed(1) + "M";
}

// TemplateResult variant of `formatContext`, used inside <td>s where the null case must render as a
// muted <span> (em-dash inside an element, not escaped text) so the column width stays constant
// across rows. Mirrors the legacy inlined copy from components/model-table.ts and
// views/providers.ts.
export function formatContextBadge(tokens: number | null | undefined): TemplateResult {
  if (tokens == null) return html`<span class="muted">—</span>`;
  if (tokens >= 1_000_000) return html`${(tokens / 1_000_000).toFixed(1)}M`;
  if (tokens >= 1000) return html`${Math.round(tokens / 1000)}k`;
  return html`${String(tokens)}`;
}

export function formatCost(usd: unknown): string {
  return "$" + (Number(usd) || 0).toFixed(4);
}

/** Adaptive USD formatter: 4dp under $0.01, 3dp under $1, 2dp above. */
export function formatCostAdaptive(
  usd: number | null | undefined,
  zeroFallback?: string,
): string {
  if (usd == null || !Number.isFinite(usd)) return zeroFallback ?? "—";
  if (zeroFallback !== undefined && usd <= 0) return zeroFallback;
  if (usd < 0.01) return "$" + usd.toFixed(4);
  if (usd < 1) return "$" + usd.toFixed(3);
  return "$" + usd.toFixed(2);
}

/** Analytics currency formatter: 4dp for sub-cent non-zero values, localized USD 2dp otherwise. */
export function formatCostCurrency(v: number): string {
  if (!Number.isFinite(v)) return "$0.00";
  if (v !== 0 && Math.abs(v) < 0.01) return `$${v.toFixed(4)}`;
  return new Intl.NumberFormat(undefined, {
    style: "currency",
    currency: "USD",
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  }).format(v);
}

/** Bare numeric cost label for chart axes (no currency symbol). */
export function formatCostAxis(n: number): string {
  if (n >= 1000) return `${(n / 1000).toFixed(1)}k`;
  if (n >= 1) return n.toFixed(2);
  if (n > 0) return n.toFixed(3);
  return "0";
}

/** Usage cost, not a prepaid-ledger debit. Missing pricing stays unknown. */
export function formatUsageCost(usd: unknown, exact = false): string {
  if (typeof usd !== "number" || !Number.isFinite(usd)) return "—";
  const digits = exact || (Math.abs(usd) > 0 && Math.abs(usd) < 0.0001) ? 6 : 4;
  return "$" + usd.toFixed(digits);
}

export function formatMs(ms: unknown, spaced = false): string {
  if (ms == null) return "—";
  return Math.round(Number(ms)) + (spaced ? " ms" : "ms");
}

/** Latency formatter: 850ms → "850ms", 1234ms → "1.2s", optional minutes for >= 60s. */
export function formatLatency(
  ms: number | null | undefined,
  opts?: { secondsDecimals?: number; minutes?: boolean },
): string {
  if (ms == null || !Number.isFinite(ms)) return "—";
  if (opts?.minutes && ms >= 60_000) return `${(ms / 60_000).toFixed(1)}m`;
  if (ms >= 1_000) return `${(ms / 1_000).toFixed(opts?.secondsDecimals ?? 1)}s`;
  return `${Math.round(ms)}ms`;
}

/** Duration formatter with 2dp seconds for analytics tables & cards: 1500 → "1.50s", 999.6 → "1000ms". */
export function formatDuration(v: number | null | undefined): string {
  if (v == null || !Number.isFinite(v)) return "—";
  return v >= 1000 ? `${(v / 1000).toFixed(2)}s` : `${Math.round(v)}ms`;
}

// Localisation-friendly number for currency / counts. Not a full i18n helper.
export function formatNumber(n: number, opts: Intl.NumberFormatOptions = {}): string {
  return new Intl.NumberFormat(undefined, opts).format(n);
}

/** Format an audio duration in milliseconds as `m:ss` (or `h:mm:ss` when long). */
export function formatAudioDuration(ms: number | null | undefined): string {
  if (ms == null) return "—";
  const num = Number(ms);
  if (!Number.isFinite(num) || num <= 0) return "—";
  const totalSeconds = Math.round(num / 1000);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  const ss = String(seconds).padStart(2, "0");
  if (hours > 0) return `${hours}:${String(minutes).padStart(2, "0")}:${ss}`;
  return `${minutes}:${ss}`;
}
