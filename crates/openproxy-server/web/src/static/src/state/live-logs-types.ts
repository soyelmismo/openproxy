import type { RecentUsageRow } from "../lib/types/api.js";


export type StageName =
  | "started"
  | "connecting"
  | "waiting_ttft"
  | "streaming"
  | "completed"
  | "failed"
  | "cancelled"
  | "predict_skipped";

export interface AttemptState {
  attemptKey: string;
  requestId: string;
  traceId: string;
  providerId: string;
  upstreamModelId: string;
  startedAtMs: number;
  updatedAtMs: number;
  stage: StageName;
  stageSeq: number;
  stageRank: number;
  elapsedMsAtEvent: number;
  connectMs: number | null;
  ttftMs: number | null;
  statusCode: number | null;
  terminal: boolean;
  terminalKind: "completed" | "failed" | "cancelled" | "predict_skipped" | null;
  error: string | null;
  rowId: number | null;
  row: RecentUsageRow | null;
  detail?: Record<string, unknown> | null;
  source: "live" | "snapshot" | "db";
  endpointKind: string | null;
  apiKeyId: number | null;
  /** Session fingerprint (decimal string) grouping this attempt in the sessions view. */
  sessionHash: string | null;
}

/** Bucket key for attempts that carry no session fingerprint. */
export const NO_SESSION_KEY = "__none__";

export interface SessionGroup {
  /** Session fingerprint (decimal string), or `NO_SESSION_KEY`. */
  key: string;
  /** Short display label, e.g. `0x9f3a21bc…` or `No session`. */
  label: string;
  attempts: AttemptState[];
  inflightCount: number;
  lastFinished: AttemptState | null;
  /** Max `updatedAtMs` across the group's attempts (recency sort key). */
  lastActivityMs: number;
  total: number;
}

export type SessionGroupState = "pending" | "ok" | "error" | "neutral";

/**
 * Color state of a session header: any in-flight attempt wins (pending),
 * otherwise the last finished attempt decides (ok / error / neutral for
 * cancelled or predict-skipped rows).
 */
export function sessionGroupState(g: SessionGroup): SessionGroupState {
  if (g.inflightCount > 0) return "pending";
  const last = g.lastFinished;
  if (!last) return "neutral";
  if (
    last.terminalKind === "cancelled" ||
    last.terminalKind === "predict_skipped" ||
    last.statusCode === 0
  ) {
    return "neutral";
  }
  if (last.statusCode != null && last.statusCode >= 400) return "error";
  if (last.statusCode != null && last.statusCode < 300) return "ok";
  if (last.error) return "error";
  return "neutral";
}

/** Short display label for a session bucket key. */
export function formatSessionLabel(key: string): string {
  if (key === NO_SESSION_KEY) return "No session";
  try {
    // Low 8 hex digits of the u64 fingerprint (high digits are usually zero,
    // so truncating from the left would collapse distinct sessions).
    const hex = BigInt(key).toString(16).toUpperCase().padStart(8, "0");
    return `…${hex.slice(-8)}`;
  } catch {
    return key.slice(0, 10);
  }
}

export type LiveLogEnvelopeV2 =
  | { type: "snapshot"; cursor: number; server_now: number; rows: RecentUsageRow[]; attempts: AttemptState[] }
  | { type: "inflight_sync"; server_now: number; attempts: AttemptState[] }
  | { type: "attempt_event"; cursor: number; event: AttemptEventPayload }
  | { type: "usage_row"; cursor: number; row: RecentUsageRow }
  | { type: "gap"; from_cursor: number; to_cursor: number; reason: string }
  | { type: "pong"; server_time: number }
  | { type: "error"; message: string };

export interface AttemptEventPayload {
  attempt_key: string;
  request_id: string;
  trace_id?: string;
  stage_seq: number;
  stage_rank: number;
  event_time: number;
  started_at: number;
  terminal: boolean;
  stage: string;
  connect_ms?: number;
  ttft_ms?: number;
  error?: string;
  status_code?: number;
  provider_id?: string;
  upstream_model_id?: string;
  endpoint_kind?: string;
  api_key_id?: number;
  session_hash?: string | null;
}

export const STAGE_RANK = {
  started: 0,
  connecting: 1,
  waiting_ttft: 2,
  streaming: 3,
  completed: 4,
  failed: 4,
  cancelled: 4,
  predict_skipped: 4,
} satisfies Record<string, number>;

export function rankStage(stage: string): number {
  return (stage in STAGE_RANK) ? STAGE_RANK[stage as keyof typeof STAGE_RANK] : -1;
}

export function isTerminalStage(stage: string): boolean {
  return stage === "completed" || stage === "failed" || stage === "cancelled" || stage === "predict_skipped";
}

export function deriveTerminal(stage: string, statusCode: number | null | undefined, error: string | null | undefined): boolean {
  return isTerminalStage(stage)
    || (statusCode != null && statusCode >= 400)
    || (!!error && error.length > 0);
}

export function deriveTerminalKind(stage: string, statusCode: number | null | undefined): "completed" | "failed" | "cancelled" | "predict_skipped" | null {
  if (stage === "predict_skipped") return "predict_skipped";
  if (stage === "cancelled") return "cancelled";
  if (stage === "failed" || (statusCode != null && statusCode >= 400)) return "failed";
  if (stage === "completed") return "completed";
  return "failed"; // fallback for terminal with unknown stage
}

/** Insertion-order tiebreaker for attempts sharing a `startedAtMs`. */
export const MAX_STORED_ROWS = 2000;

