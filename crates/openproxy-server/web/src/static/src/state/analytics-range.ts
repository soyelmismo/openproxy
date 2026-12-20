import type { UsagePreset } from "../lib/types/api.js";

export const PRESETS: readonly UsagePreset[] = [
  "today", "7d", "30d", "this_month", "last_month", "last_6_months", "ytd", "all_time",
];
const STORAGE_KEY = "openproxy-analytics-range";
const CHANGE_EVENT = "openproxy:analytics-range";
let fallback: UsagePreset = "this_month";

export function validAnalyticsRange(raw: string | null): UsagePreset | undefined {
  if (!raw) return undefined;
  if (raw === "custom") return "custom";
  return (PRESETS as readonly string[]).includes(raw) ? raw as UsagePreset : undefined;
}

export function getAnalyticsRange(): UsagePreset {
  try { return validAnalyticsRange(localStorage.getItem(STORAGE_KEY)) ?? fallback; }
  catch { return fallback; }
}

export function rememberAnalyticsRange(preset: UsagePreset): void {
  const previous = getAnalyticsRange();
  fallback = preset;
  if (previous === preset) return;
  try { localStorage.setItem(STORAGE_KEY, preset); } catch { /* Still sync within this document. */ }
  window.dispatchEvent(new Event(CHANGE_EVENT));
}

export function subscribeAnalyticsRange(update: () => void): () => void {
  function onStorage(event: StorageEvent): void {
    if (event.key !== STORAGE_KEY) return;
    fallback = validAnalyticsRange(event.newValue) ?? "this_month";
    update();
  }
  window.addEventListener(CHANGE_EVENT, update);
  window.addEventListener("storage", onStorage);
  return () => {
    window.removeEventListener(CHANGE_EVENT, update);
    window.removeEventListener("storage", onStorage);
  };
}

export function analyticsRangeQuery(preset: UsagePreset): string {
  return preset === "custom" ? "" : `?preset=${preset}`;
}

export const UTC_DAY_MS = 86_400_000;

export function utcDayStart(now: number): number {
  return Math.floor(now / UTC_DAY_MS) * UTC_DAY_MS;
}

/** Pin all requests in a Today refresh to the same calendar day. */
export function todayQuery(now: number): Record<string, string> {
  const midnight = utcDayStart(now);
  return { from: new Date(midnight).toISOString(), to: new Date(midnight + UTC_DAY_MS).toISOString() };
}

/** Refresh on UTC rollover, including after a suspended tab wakes up. */
export function subscribeUtcDay(update: () => void): () => void {
  let day = utcDayStart(Date.now());
  let timer: ReturnType<typeof setTimeout>;
  function check(): void {
    clearTimeout(timer);
    const now = Date.now();
    const next = utcDayStart(now);
    timer = setTimeout(check, next + UTC_DAY_MS - now);
    if (day !== next) {
      day = next;
      update();
    }
  }
  check();
  document.addEventListener("visibilitychange", check);
  return () => {
    clearTimeout(timer);
    document.removeEventListener("visibilitychange", check);
  };
}
