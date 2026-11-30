/**
 * lib/url.ts — Strict URL scheme allowlist helpers for DOM sinks (`href`, `src`, `window.open`).
 */

const LOOPBACK_HOSTS: ReadonlySet<string> = new Set([
  "localhost",
  "127.0.0.1",
  "[::1]",
  "::1",
]);

/**
 * Returns the trimmed URL string if it parses as an absolute `http:` or `https:` URL,
 * otherwise `null`. Rejects `javascript:`, `data:`, `vbscript:`, `file:`, relative paths, etc.
 */
export function safeHttpUrl(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol === "http:" || parsed.protocol === "https:") {
      return trimmed;
    }
    return null;
  } catch {
    return null;
  }
}

/**
 * Returns the trimmed URL string if it is safe for OAuth redirects, popups, or device
 * verification links: strictly `https:`, or `http:` ONLY for loopback hosts
 * (`localhost`, `127.0.0.1`, `[::1]`).
 */
export function safeOAuthUrl(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol === "https:") {
      return trimmed;
    }
    if (parsed.protocol === "http:" && LOOPBACK_HOSTS.has(parsed.hostname.toLowerCase())) {
      return trimmed;
    }
    return null;
  } catch {
    return null;
  }
}
