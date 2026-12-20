// components/uplot-chart/builders.ts — one builder per dashboard/analytics chart, each
// returning a uPlot instance for a specific data shape. Axis/value formatters
// (`timeFormatter`, `formatRate`, `compactValue`, `dateFormatter`, …) are shared across
// builders but module-private.
//
// Public API: `buildThroughputChart`, `buildStatusCodesChart`, `buildLatencyChart`,
// `buildDailyUsageChart`.

import uPlot from "uplot";

import { CHART_COLORS, cssVar } from "./colors.js";
import {
  AXIS_FONT,
  areaFill,
  createLiveChart,
  smoothPath,
} from "./lifecycle.js";

// ── Axis / value formatters (home-view builders) ───────────────────────────

/** X-axis ticks as "HH:MM:SS" (uPlot's default is fine, but the live dashboard is about
 *  recent activity, not dates). */
function timeFormatter(u: uPlot, vals: number[]): string[] {
  const scale = u.scales["x"];
  const span: number = (scale?.max ?? 0) - (scale?.min ?? 0);
  return vals.map((v: number) => {
    if (!Number.isFinite(v)) return "";
    const d: Date = new Date(v * 1000);
    const hh: string = String(d.getHours()).padStart(2, "0");
    const mm: string = String(d.getMinutes()).padStart(2, "0");
    if (span <= 300) {
      const ss: string = String(d.getSeconds()).padStart(2, "0");
      return `${hh}:${mm}:${ss}`;
    }
    return `${hh}:${mm}`;
  });
}

function formatRate(_u: uPlot, raw: number): string {
  if (!Number.isFinite(raw)) return "";
  return compactValue(raw) + "/s";
}

function formatCount(_u: uPlot, raw: number): string {
  return Number.isFinite(raw) ? compactValue(raw) : "";
}

function formatDuration(_u: uPlot, raw: number): string {
  if (!Number.isFinite(raw)) return "";
  return raw >= 1000 ? (raw / 1000).toFixed(2) + "s" : Math.round(raw) + "ms";
}

function compactValue(v: number): string {
  if (Math.abs(v) >= 1_000_000) return (v / 1_000_000).toFixed(1) + "M";
  if (Math.abs(v) >= 1_000) return (v / 1_000).toFixed(1) + "k";
  if (Number.isInteger(v)) return String(v);
  return v.toFixed(2);
}

/** Axis ticks in compact notation (1.2k, 8.2k). */
function compactNumber(_u: uPlot, vals: number[]): string[] {
  return vals.map((v: number) => Number.isFinite(v) ? compactValue(v) : "");
}

function latencyAxisFormatter(_u: uPlot, vals: number[]): string[] {
  return vals.map((v: number) => {
    if (!Number.isFinite(v)) return "";
    if (v >= 1000) return (v / 1000).toFixed(1) + "s";
    return Math.round(v) + "ms";
  });
}

function positiveRange(_u: uPlot, _min: number, max: number): [number, number] {
  if (!Number.isFinite(max) || max <= 0) return [0, 1];
  return [0, max * 1.05];
}

// ── Shared axis / series factories ─────────────────────────────────────────

function timeXAxis(values: uPlot.Axis.Values): uPlot.Axis {
  return {
    grid: { stroke: cssVar("--color-border-soft"), width: 1 },
    ticks: { stroke: cssVar("--color-border"), width: 1 },
    stroke: cssVar("--color-text-muted"),
    font: AXIS_FONT,
    values,
  };
}

interface YAxisOpts {
  scale?: string;
  side?: uPlot.Axis.Side;
  stroke?: string;
  values?: uPlot.Axis.Values;
  size?: number;
}

function yAxis(opts: YAxisOpts = {}): uPlot.Axis {
  const axis: uPlot.Axis = {
    side: opts.side ?? 3,
    grid: { show: false },
    stroke: opts.stroke ?? cssVar("--color-text-muted"),
    font: AXIS_FONT,
    values: opts.values ?? compactNumber,
    size: opts.size ?? 40,
  };
  if (opts.scale !== undefined) axis.scale = opts.scale;
  return axis;
}

function smoothSeries(
  label: string,
  stroke: string,
  extra: Partial<uPlot.Series> = {},
): uPlot.Series {
  return {
    label,
    stroke,
    width: 2,
    paths: smoothPath,
    points: { show: false },
    ...extra,
  };
}

function pointSeries(
  label: string,
  stroke: string,
  extra: Partial<uPlot.Series> = {},
): uPlot.Series {
  return {
    label,
    stroke,
    width: 2,
    points: { show: true, size: 5, width: 2 },
    ...extra,
  };
}

// ── Home dashboard builders ────────────────────────────────────────────────

/** Requests and tokens per second on independent Y axes. */
export function buildThroughputChart(container: HTMLElement): uPlot {
  return createLiveChart(container, {
    series: [
      { label: "Time" },
      smoothSeries("Requests", CHART_COLORS.blue, { scale: "rps", value: formatRate }),
      smoothSeries("Tokens", CHART_COLORS.green, { scale: "tps", value: formatRate }),
    ],
    scales: {
      x: { time: true },
      rps: { auto: true, range: positiveRange },
      tps: { auto: true, range: positiveRange },
    },
    axes: [
      timeXAxis(timeFormatter),
      yAxis({ scale: "rps", side: 3, stroke: CHART_COLORS.blue, size: 44 }),
      yAxis({ scale: "tps", side: 1, stroke: CHART_COLORS.green, size: 52 }),
    ],
  });
}

/** Successful, client-error and server-error responses per bucket. */
export function buildStatusCodesChart(container: HTMLElement): uPlot {
  return createLiveChart(container, {
    series: [
      { label: "Time" },
      smoothSeries("Successful", CHART_COLORS.status2xx, {
        fill: areaFill(CHART_COLORS.status2xx, 0.18),
        value: formatCount,
      }),
      smoothSeries("Client error", CHART_COLORS.status4xx, { value: formatCount }),
      smoothSeries("Server error", CHART_COLORS.status5xx, { value: formatCount }),
    ],
    scales: {
      x: { time: true },
      y: { auto: true, range: positiveRange },
    },
    axes: [
      timeXAxis(timeFormatter),
      yAxis(),
    ],
  });
}

/** Latency chart: p50/p95/p99 in ms, one shared Y axis. */
export function buildLatencyChart(container: HTMLElement): uPlot {
  return createLiveChart(container, {
    series: [
      { label: "Time" },
      smoothSeries("p50", CHART_COLORS.blue, {
        fill: areaFill(CHART_COLORS.blue, 0.14),
        value: formatDuration,
      }),
      smoothSeries("p95", CHART_COLORS.orange, { value: formatDuration }),
      smoothSeries("p99", CHART_COLORS.red, { value: formatDuration }),
    ],
    scales: {
      x: { time: true },
      y: { auto: true, range: positiveRange },
    },
    axes: [
      timeXAxis(timeFormatter),
      yAxis({ values: latencyAxisFormatter }),
    ],
  });
}

// ── Analytics-view builder (B3) ────────────────────────────────────────────

/** Compact, unambiguous UTC dates; includes the year for long ranges. */
function dateFormatter(u: uPlot, vals: number[]): string[] {
  const scale = u.scales["x"];
  const spanDays: number = ((scale?.max ?? 0) - (scale?.min ?? 0)) / 86_400;
  let previous = "";
  return vals.map((v: number) => {
    if (!Number.isFinite(v)) return "";
    const d: Date = new Date(v * 1000);
    if (Number.isNaN(d.getTime())) return "";
    const label = new Intl.DateTimeFormat(undefined, spanDays > 370
      ? { month: "short", year: "2-digit", timeZone: "UTC" }
      : { month: "short", day: "numeric", timeZone: "UTC" }).format(d);
    if (label === previous) return "";
    previous = label;
    return label;
  });
}

/** Right-axis cost formatter: 3 decimals sub-dollar (typical daily cost), 2 at ≥ $1. */
function costAxisFormatter(_u: uPlot, vals: number[]): string[] {
  return vals.map((v: number) => {
    if (!Number.isFinite(v)) return "";
    if (v >= 1) return "$" + v.toFixed(1);
    if (v > 0) return "$" + v.toFixed(3);
    return "$0";
  });
}

/** Usage bucket formatter in UTC. */
function utcHour(value: number): string {
  const date = new Date(value * 1000);
  return Number.isFinite(date.getTime()) ? `${String(date.getUTCHours()).padStart(2, "0")}:${String(date.getUTCMinutes()).padStart(2, "0")}` : "";
}

/** Multi-day hourly tooltip formatter in UTC (e.g. "Dec 20, 14:00"). */
function utcDateHour(value: number): string {
  const date = new Date(value * 1000);
  if (!Number.isFinite(date.getTime())) return "";
  const day = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", timeZone: "UTC" }).format(date);
  return `${day}, ${utcHour(value)}`;
}

/** Multi-day hourly axis tick formatter: date on midnight ticks, HH:MM otherwise. */
function utcMultiDayHourTick(value: number): string {
  const date = new Date(value * 1000);
  if (!Number.isFinite(date.getTime())) return "";
  if (date.getUTCHours() === 0 && date.getUTCMinutes() === 0) {
    return new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", timeZone: "UTC" }).format(date);
  }
  return utcHour(value);
}

/** Align ticks to epoch multiples, independently of the browser timezone. */
export function utcHourSplits(min: number, max: number, increment: number): number[] {
  const step = Math.max(3600, Math.ceil(increment / 3600) * 3600);
  const ticks: number[] = [];
  for (let tick = Math.ceil(min / step) * step; tick <= max; tick += step) ticks.push(tick);
  return ticks;
}

/** Spend and token volume per usage bucket. */
export function buildDailyUsageChart(container: HTMLElement, hourly = false): uPlot {
  return createLiveChart(container, {
    series: [
      hourly ? {
        label: "Hour (UTC)",
        value: (u, value) => ((u.scales["x"]?.max ?? 0) - (u.scales["x"]?.min ?? 0) > 86400 ? utcDateHour(value) : utcHour(value)),
      } : { label: "Date" },
      pointSeries("Cost", CHART_COLORS.orange, {
        fill: areaFill(CHART_COLORS.orange, 0.14),
        scale: "cost",
        value: (_u: uPlot, raw: number): string => Number.isFinite(raw) ? "$" + raw.toFixed(4) : "",
      }),
      pointSeries("Tokens", CHART_COLORS.green, {
        fill: areaFill(CHART_COLORS.green, 0.12),
        scale: "tokens",
        value: formatCount,
      }),
    ],
    scales: {
      x: { time: true },
      cost: { auto: true, range: positiveRange },
      tokens: { auto: true, range: positiveRange },
    },
    axes: [
      hourly ? {
        ...timeXAxis((u, vals) => {
          const multiDay = (u.scales["x"]?.max ?? 0) - (u.scales["x"]?.min ?? 0) > 86400;
          return vals.map(multiDay ? utcMultiDayHourTick : utcHour);
        }),
        incrs: [3600, 7200, 10800, 21600, 43200, 86400],
        splits: (_u, _axis, min, max, increment) => utcHourSplits(min, max, increment),
      } : timeXAxis(dateFormatter),
      yAxis({ scale: "cost", side: 3, stroke: CHART_COLORS.orange, values: costAxisFormatter, size: 44 }),
      yAxis({ scale: "tokens", side: 1, stroke: CHART_COLORS.green, size: 52 }),
    ],
  });
}
