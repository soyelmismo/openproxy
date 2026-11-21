// views/combos/timeout-overrides-draft.ts — pure draft model for the per-combo
// phased timeout overrides.
//
// The panel keeps every deadline as a string so a half-typed value survives a
// re-render. This module is the only place that turns that draft into the
// `timeout_overrides` JSON the admin API stores, and back again. A blank field
// means "inherit" (or "off" for the opt-in rotation budget); PATCH replaces the
// whole object, so only the fields the operator actually set are sent.

import type { ComboTimeoutOverrides } from "../../lib/types/combos.js";

/** Hard limit the admin API enforces: 1 hour in milliseconds. */
export const MAX_TIMEOUT_MS = 3_600_000;

export type TimeoutField =
  | "connect_ms"
  | "request_send_ms"
  | "ttft_ms"
  | "idle_chunk_ms"
  | "total_ms"
  | "rotation_budget_ms";

export const TIMEOUT_FIELDS: readonly TimeoutField[] = [
  "connect_ms",
  "request_send_ms",
  "ttft_ms",
  "idle_chunk_ms",
  "total_ms",
  "rotation_budget_ms",
];

/** String-backed form values; blank is meaningful, not zero. */
export interface TimeoutDraft {
  connect_ms: string;
  request_send_ms: string;
  ttft_ms: string;
  idle_chunk_ms: string;
  total_ms: string;
  rotation_budget_ms: string;
}

export type TimeoutIssueCode = "positive" | "too_large";

/** One validation problem, keyed to the field that owns it. */
export interface TimeoutIssue {
  field: TimeoutField;
  code: TimeoutIssueCode;
}

export interface BuiltTimeoutOverrides {
  /** `null` when every field is blank: PATCH null removes all overrides. */
  value: ComboTimeoutOverrides | null;
  issues: TimeoutIssue[];
}

export interface ParsedTimeoutField {
  value: number | null;
  issue: TimeoutIssueCode | null;
}

export function emptyTimeoutDraft(): TimeoutDraft {
  return {
    connect_ms: "",
    request_send_ms: "",
    ttft_ms: "",
    idle_chunk_ms: "",
    total_ms: "",
    rotation_budget_ms: "",
  };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function timeoutValue(raw: unknown): number | null {
  if (raw == null) return null;
  if (
    typeof raw !== "number" ||
    !Number.isInteger(raw) ||
    raw < 1 ||
    raw > MAX_TIMEOUT_MS
  ) {
    throw new Error("invalid timeout_overrides response");
  }
  return raw;
}

/** Validate and materialise the `timeout_overrides` value from GET
 *  /admin/api/combos/{id}. `null`/omitted/empty means every phase inherits.
 *
 *  A malformed object throws instead of becoming "all inherited": rendering
 *  blank fields from a value the panel never actually understood would let the
 *  operator PATCH null over stored overrides. Unknown keys also throw because
 *  PATCH replaces the whole object and silently dropping a future field would
 *  be data loss. */
export function parseTimeoutOverrides(raw: unknown): ComboTimeoutOverrides | null {
  if (raw == null) return null;
  if (!isRecord(raw)) throw new Error("invalid timeout_overrides response");

  const known = new Set<string>(TIMEOUT_FIELDS);
  for (const key of Object.keys(raw)) {
    if (!known.has(key)) throw new Error("invalid timeout_overrides response");
  }

  const value: ComboTimeoutOverrides = {};
  for (const field of TIMEOUT_FIELDS) {
    const parsed = timeoutValue(raw[field]);
    if (parsed != null) value[field] = parsed;
  }
  return Object.keys(value).length > 0 ? value : null;
}

/** Hydrate the editor from a stored override object. Always returns a
 *  detached draft; `null`/omitted starts every field blank. */
export function draftFromTimeoutOverrides(
  overrides: ComboTimeoutOverrides | null | undefined,
): TimeoutDraft {
  const draft = emptyTimeoutDraft();
  if (!overrides) return draft;
  for (const field of TIMEOUT_FIELDS) {
    const value = overrides[field];
    if (value != null) draft[field] = String(value);
  }
  return draft;
}

/** Parse one field. Blank is `null` (inherit / off); anything else must be a
 *  positive whole number no greater than one hour. */
export function parseTimeoutDraft(raw: string): ParsedTimeoutField {
  const value = raw.trim();
  if (value === "") return { value: null, issue: null };
  if (!/^\d+$/.test(value)) return { value: null, issue: "positive" };
  const parsed = Number(value);
  if (parsed < 1) return { value: null, issue: "positive" };
  if (!Number.isSafeInteger(parsed)) return { value: null, issue: "too_large" };
  if (parsed > MAX_TIMEOUT_MS) return { value: null, issue: "too_large" };
  return { value: parsed, issue: null };
}

/** Turn the panel draft into the `timeout_overrides` PATCH value.
 *
 *  Blank fields are omitted (they inherit). When every field is blank the
 *  result is `null`, which the API reads as "remove all overrides". The caller
 *  must not PATCH when `issues` is non-empty. */
export function buildTimeoutOverrides(draft: TimeoutDraft): BuiltTimeoutOverrides {
  const issues: TimeoutIssue[] = [];
  const value: ComboTimeoutOverrides = {};
  for (const field of TIMEOUT_FIELDS) {
    const parsed = parseTimeoutDraft(draft[field]);
    if (parsed.issue) issues.push({ field, code: parsed.issue });
    if (parsed.value != null) value[field] = parsed.value;
  }
  return {
    value: Object.keys(value).length > 0 ? value : null,
    issues,
  };
}
