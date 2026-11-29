const MINUTE = 60;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
const MONTH = 30 * DAY;
const FADE_SECONDS = 5 * MINUTE;

/** Usage timestamps are UTC, including older SQLite rows without a zone. */
export function parseRequestTime(value: string): number {
  const iso = value.trim().replace(' ', 'T');
  if (!iso) return NaN;
  return Date.parse(/(?:Z|[+-]\d{2}:?\d{2})$/i.test(iso) ? iso : `${iso}Z`);
}

export function formatRequestAge(ageMs: number): string {
  if (!Number.isFinite(ageMs)) return '—';
  const seconds = Math.floor(Math.max(0, ageMs) / 1_000);
  if (seconds < MINUTE) return `${seconds}s ago`;
  if (seconds < HOUR) return `${Math.floor(seconds / MINUTE)}m ago`;
  if (seconds < DAY) return `${Math.floor(seconds / HOUR)}h ago`;
  if (seconds < MONTH) return `${Math.floor(seconds / DAY)}d ago`;
  return `${Math.floor(seconds / MONTH)}mo ago`;
}

export function requestGrayscale(ageMs: number): string {
  if (!Number.isFinite(ageMs)) return '100%';
  return `${Math.min(FADE_SECONDS, Math.floor(Math.max(0, ageMs) / 1_000)) / FADE_SECONDS * 100}%`;
}
