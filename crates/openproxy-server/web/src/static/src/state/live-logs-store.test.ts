import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import {
  liveLogsStore, MAX_STORED_ROWS, sessionGroupState, formatSessionLabel, NO_SESSION_KEY,
  type AttemptEventPayload, type AttemptState,
} from "./live-logs-store.js";
import * as apiModule from "../lib/api.js";
import type { RecentUsageRow, StageEvent } from "../lib/types/api.js";

const makeRow = (o: Partial<RecentUsageRow> = {}): RecentUsageRow => ({
  id: 1, request_id: "request-1", trace_id: "attempt-1", provider_id: "provider-1",
  upstream_model_id: "model-1", status_code: 200, total_ms: 100, prompt_tokens: null,
  completion_tokens: null, cached_tokens: null, cost_usd: null, connect_ms: null,
  ttft_ms: null, request_body_json: null, response_body_json: null, request_headers: null,
  response_headers: null, error_message: null, race_total: null, race_attempts: null,
  is_streaming: false, stream_complete: true, race_lost: false, stop_reason: null,
  compression_savings_pct: null, compression_techniques: null, client_response: true,
  prompt_tokens_estimated: false, completion_tokens_estimated: false, proxy_url: null,
  proxy_status: null, is_proxy_rotated: false, created_at: "1970-01-01T00:16:40.000Z", ...o,
});

const makeEvent = (o: Partial<AttemptEventPayload> = {}): AttemptEventPayload => ({
  attempt_key: "attempt-1", request_id: "request-1", trace_id: "attempt-1",
  stage: "started", stage_seq: 0, stage_rank: 0, event_time: 1_000,
  started_at: 1_000, terminal: false, ...o,
});

const makeSnapshotAttempt = (o: Partial<AttemptState> = {}): AttemptState => ({
  attemptKey: "attempt-1", requestId: "request-1", traceId: "attempt-1",
  providerId: "provider-1", upstreamModelId: "model-1", startedAtMs: 1_000,
  updatedAtMs: 1_000, stage: "streaming", stageSeq: 3, stageRank: 3,
  elapsedMsAtEvent: 0, connectMs: null, ttftMs: null, statusCode: null,
  terminal: false, terminalKind: null, error: null, rowId: null, row: null,
  source: "snapshot", endpointKind: null, apiKeyId: null, sessionHash: null, ...o,
});

const makeStageEvent = (o: Partial<StageEvent> = {}): StageEvent => ({
  request_id: "request-1", trace_id: "trace-1", provider_id: "provider-1",
  upstream_model_id: "model-1", stage: "started", elapsed_ms: 0,
  connect_ms: null, ttft_ms: null, status_code: 0, error: null,
  stop_reason: null, timestamp: "2026-01-01T00:00:00.000Z",
  compression_savings_pct: null, compression_techniques: null, ...o,
});

function resetStore() {
  liveLogsStore.clearForTest();
  liveLogsStore.clockOffsetMs = 0;
  liveLogsStore.lastServerNow = 0;
  liveLogsStore.connectionStatus = "disconnected";
}

const dispatchAttemptEvent = (cursor: number, event: AttemptEventPayload) =>
  liveLogsStore.dispatch({ type: "attempt_event", cursor, event });
const dispatchUsageRow = (cursor: number, row: RecentUsageRow) =>
  liveLogsStore.dispatch({ type: "usage_row", cursor, row });
const inflightKeys = () => liveLogsStore.selectInflightRows().map((a) => a.attemptKey);
const finishedKeys = () => liveLogsStore.selectFinishedRows().map((a) => a.attemptKey);

beforeEach(() => liveLogsStore.clearForTest());

describe("liveLogsStore detail management", () => {
  it("stores and selects detail correctly", () => {
    liveLogsStore.attemptsByKey.set("attempt-1", makeSnapshotAttempt({
      attemptKey: "attempt-1", requestId: "req-1", traceId: "tr-1", stage: "completed",
      stageSeq: 1, stageRank: 1, elapsedMsAtEvent: 100, connectMs: 10, ttftMs: 20,
      statusCode: 200, terminal: true, terminalKind: "completed", rowId: 42, source: "live",
    }));
    liveLogsStore.setDetail({ kind: "attempt", attemptKey: "attempt-1" }, { custom_field: "test" });
    expect(liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "attempt-1" })?.detail).toEqual({ custom_field: "test" });
  });

  it("fetchLogDetail extracts query param and updates store", async () => {
    const apiSpy = vi.spyOn(apiModule, "api").mockResolvedValue({ row: { id: 10, model_id: "gpt-4" } });
    const result = await liveLogsStore.fetchLogDetail("10", "trace-10", "attempt-10");
    expect(result).toBe(true);
    expect(apiSpy).toHaveBeenCalledWith("/usage/detail?id=10");
    apiSpy.mockRestore();
  });

  it("separates inflight and finished rows correctly", () => {
    liveLogsStore.clearForTest();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-inflight", request_id: "req-1", trace_id: "tr-inflight", stage: "streaming", event_time: 2000, started_at: 1000, stage_seq: 2, stage_rank: 3, terminal: false }));
    dispatchAttemptEvent(2, makeEvent({ attempt_key: "tr-finished", request_id: "req-2", trace_id: "tr-finished", stage: "completed", event_time: 3000, started_at: 1500, stage_seq: 9999, stage_rank: 4, terminal: true }));
    expect(liveLogsStore.selectInflightRows()[0]?.attemptKey).toBe("tr-inflight");
    expect(liveLogsStore.selectFinishedRows()[0]?.attemptKey).toBe("tr-finished");
  });

  it("cleans orphan unknownKey when trace_id event or row arrives", () => {
    liveLogsStore.clearForTest();
    const ev = makeEvent({ attempt_key: "req-3:unknown", request_id: "req-3", stage: "started", event_time: 1000, started_at: 1000, stage_seq: 0, stage_rank: 0, terminal: false });
    delete ev.trace_id;
    dispatchAttemptEvent(1, ev);
    expect(liveLogsStore.attemptsByKey.has("req-3:unknown")).toBe(true);
    dispatchAttemptEvent(2, makeEvent({ attempt_key: "tr-3", request_id: "req-3", trace_id: "tr-3", stage: "completed", event_time: 2000, started_at: 1000, stage_seq: 9999, stage_rank: 4, terminal: true }));
    expect(liveLogsStore.attemptsByKey.has("req-3:unknown")).toBe(false);
    expect(liveLogsStore.attemptsByKey.has("tr-3")).toBe(true);
  });

  it("marks attempt with status code >= 400 or error as terminal", () => {
    liveLogsStore.clearForTest();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-err", request_id: "req-err", trace_id: "tr-err", stage: "failed", status_code: 500, error: "Upstream failure", event_time: 2000, started_at: 1000, stage_seq: 3, stage_rank: 4, terminal: false }));
    expect(liveLogsStore.selectInflightRows().length).toBe(0);
    const fin = liveLogsStore.selectFinishedRows()[0];
    expect((fin?.terminal, fin?.terminalKind)).toBe("failed");
  });

  it("keeps 6m streaming requests inflight and evicts stale requests older than 15m without faking failure", () => {
    liveLogsStore.clearForTest();
    const sixMinAgo = Date.now() - 360_000;
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-long", request_id: "req-long", trace_id: "tr-long", stage: "streaming", status_code: 200, event_time: sixMinAgo, started_at: sixMinAgo, stage_seq: 3, stage_rank: 3, terminal: false }));
    expect(liveLogsStore.selectInflightRows().map((a) => a.attemptKey)).toEqual(["tr-long"]);
    expect(liveLogsStore.hasActiveInflightRows()).toBe(true);

    const staleTime = Date.now() - 950_000;
    dispatchAttemptEvent(2, makeEvent({ attempt_key: "tr-stale", request_id: "req-stale", trace_id: "tr-stale", stage: "streaming", status_code: 200, event_time: staleTime, started_at: staleTime, stage_seq: 3, stage_rank: 3, terminal: false }));
    expect(liveLogsStore.selectInflightRows().map((a) => a.attemptKey)).toEqual(["tr-long"]);
    expect(liveLogsStore.selectFinishedRows().length).toBe(0);
    expect(liveLogsStore.attemptsByKey.has("tr-stale")).toBe(false);
  });

  it("enforces capacity by evicting oldest terminal entries", () => {
    liveLogsStore.clearForTest();
    for (let i = 1; i <= 5; i++) {
      dispatchUsageRow(i, makeRow({ id: i, request_id: `req-${i}`, trace_id: `tr-${i}`, connect_ms: 10, ttft_ms: 20, created_at: new Date(1000000 + i * 1000).toISOString() }));
    }
    expect(liveLogsStore.selectFinishedRows().length).toBe(5);
    liveLogsStore.enforceCapacity(3);
    expect(liveLogsStore.selectFinishedRows().length).toBe(3);
    expect(liveLogsStore.attemptsByKey.has("tr-1") || liveLogsStore.attemptsByKey.has("tr-2")).toBe(false);
    expect(liveLogsStore.attemptsByKey.has("tr-3")).toBe(true);
  });

  it("reports active inflight rows correctly via hasActiveInflightRows", () => {
    liveLogsStore.clearForTest();
    expect(liveLogsStore.hasActiveInflightRows()).toBe(false);

    dispatchAttemptEvent(1, makeEvent({
      attempt_key: "tr-active",
      request_id: "req-active",
      trace_id: "tr-active",
      stage: "connecting",
      stage_seq: 1,
      stage_rank: 1,
      started_at: 1000,
      event_time: 1000,
      terminal: false,
    }));

    expect(liveLogsStore.hasActiveInflightRows()).toBe(true);

    dispatchUsageRow(2, makeRow({
      id: 99,
      request_id: "req-active",
      trace_id: "tr-active",
      status_code: 200,
      total_ms: 120,
      created_at: "2026-10-23T00:00:00Z",
    }));

    expect(liveLogsStore.hasActiveInflightRows()).toBe(false);
  });
});

describe("liveLogsStore terminality invariants", () => {
  it("a terminal event never returns to inflight, even after a delayed non-terminal event", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-1", trace_id: "tr-1", request_id: "req-1", stage: "completed", stage_seq: 4, stage_rank: 4, event_time: 2_000, started_at: 1_000, terminal: true }));
    expect(finishedKeys()).toEqual(["tr-1"]);
    expect(inflightKeys()).toEqual([]);
    dispatchAttemptEvent(2, makeEvent({ attempt_key: "tr-1", trace_id: "tr-1", request_id: "req-1", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 3_000, started_at: 1_000, terminal: false }));
    expect(inflightKeys()).toEqual([]);
    expect(finishedKeys()).toEqual(["tr-1"]);
    const a = liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-1" });
    expect((a?.stage, a?.updatedAtMs)).toBe(2_000);
  });

  it("status_code >= 400 derives terminality even on a non-terminal stage", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-2", trace_id: "tr-2", request_id: "req-2", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 2_000, started_at: 1_000, status_code: 502, terminal: false }));
    expect(inflightKeys()).toEqual([]);
    const a = liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-2" });
    expect(a?.terminal && a?.terminalKind).toBe("failed");
    expect(a?.statusCode).toBe(502);
    dispatchAttemptEvent(2, makeEvent({ attempt_key: "tr-2", trace_id: "tr-2", request_id: "req-2", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 3_000, started_at: 1_000, terminal: false }));
    expect(finishedKeys()).toEqual(["tr-2"]);
  });

  it("a non-empty error derives terminality and is preserved", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-3", trace_id: "tr-3", request_id: "req-3", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 2_000, started_at: 1_000, error: "boom", terminal: false }));
    expect(finishedKeys()).toEqual(["tr-3"]);
    const a = liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-3" });
    expect((a?.terminal, a?.terminalKind, a?.error)).toBe("boom");
  });

  it("usage_row anchors the attempt and later attempt_events cannot mutate it", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-4", trace_id: "tr-4", request_id: "req-4", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 1_200, started_at: 1_000 }));
    dispatchUsageRow(2, makeRow({ id: 5, trace_id: "tr-4", request_id: "req-4", status_code: 200, total_ms: 400, created_at: "1970-01-01T00:00:01.400Z" }));
    const a = liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-4" });
    expect((a?.terminal, a?.stage, a?.rowId, a?.updatedAtMs)).toBe(1_400);
    dispatchAttemptEvent(3, makeEvent({ attempt_key: "tr-4", trace_id: "tr-4", request_id: "req-4", stage: "failed", stage_seq: 4, stage_rank: 4, event_time: 9_999, started_at: 1_000, status_code: 500, error: "late failure", terminal: true }));
    expect((a?.stage, a?.rowId, a?.error, a?.statusCode)).toBe(200);
  });

  it("cancelled and skipped signals map to their own terminal kinds", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-c", trace_id: "tr-c", request_id: "req-c", stage: "cancelled", stage_seq: 4, stage_rank: 4, event_time: 2_000, started_at: 1_000, terminal: true }));
    expect(liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-c" })?.terminalKind).toBe("cancelled");
    dispatchUsageRow(2, makeRow({ id: 7, trace_id: "tr-s", request_id: "req-s", status_code: 0 }));
    const s = liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-s" });
    expect((s?.stage, s?.terminalKind)).toBe("predict_skipped");
  });
});

describe("liveLogsStore phase progression", () => {
  it("a delayed non-terminal event with a lower stage_rank does not regress the phase", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-p", stage: "started", stage_seq: 0, stage_rank: 0, event_time: 1_000, started_at: 1_000 }));
    dispatchAttemptEvent(2, makeEvent({ attempt_key: "tr-p", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 3_000, started_at: 1_000, ttft_ms: 80 }));
    dispatchAttemptEvent(3, makeEvent({ attempt_key: "tr-p", stage: "connecting", stage_seq: 1, stage_rank: 1, event_time: 4_000, started_at: 1_000, connect_ms: 5 }));
    const a = liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-p" });
    expect(a?.stage).toBe("streaming");
    expect((a?.stageRank, a?.stageSeq, a?.updatedAtMs, a?.connectMs, a?.ttftMs)).toBe(80);
  });

  it("an event at the same stage_rank is still applied (only strictly lower ranks are rejected)", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-q", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 3_000, started_at: 1_000, ttft_ms: 80 }));
    dispatchAttemptEvent(2, makeEvent({ attempt_key: "tr-q", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 3_500, started_at: 1_000, ttft_ms: 90 }));
    const a = liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-q" });
    expect((a?.stage, a?.updatedAtMs, a?.ttftMs)).toBe(90);
  });

  it("merging events keeps the original started_at timeline, so a retry's timestamps never mix in", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-m", stage: "started", stage_seq: 0, stage_rank: 0, event_time: 1_100, started_at: 1_000 }));
    dispatchAttemptEvent(2, makeEvent({ attempt_key: "tr-m", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 2_000, started_at: 9_000 }));
    const a = liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-m" });
    expect((a?.startedAtMs, a?.updatedAtMs, a?.elapsedMsAtEvent)).toBe(1_000);
  });

  it("selectLogRows orders by startedAtMs desc with insertion order as tiebreaker", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-early", started_at: 1_000, event_time: 1_100 }));
    dispatchAttemptEvent(2, makeEvent({ attempt_key: "tr-late", started_at: 5_000, event_time: 5_100 }));
    dispatchAttemptEvent(3, makeEvent({ attempt_key: "tr-tie-1", started_at: 3_000, event_time: 3_100 }));
    dispatchAttemptEvent(4, makeEvent({ attempt_key: "tr-tie-2", started_at: 3_000, event_time: 3_200 }));
    expect(liveLogsStore.selectLogRows().map((a) => a.attemptKey)).toEqual(["tr-late", "tr-tie-2", "tr-tie-1", "tr-early"]);
  });

  it("selectFinishedRows orders by updatedAtMs desc (completion time) so long-running requests finish at top", () => {
    resetStore();
    // Request A finished at t=11000 (created_at is the completion timestamp in DB, total_ms=10000 -> startedAtMs=1000)
    dispatchUsageRow(1, makeRow({ id: 1, trace_id: "tr-long", total_ms: 10_000, created_at: "1970-01-01T00:00:11.000Z" }));
    // Request B finished at t=5500 (created_at is completion timestamp, total_ms=500 -> startedAtMs=5000)
    dispatchUsageRow(2, makeRow({ id: 2, trace_id: "tr-fast", total_ms: 500, created_at: "1970-01-01T00:00:05.500Z" }));

    // By start time, tr-fast would be later (t=5000 > t=1000).
    // By completion time (updatedAtMs), tr-long finished at 11000 > 5500, so it must be first.
    expect(finishedKeys()).toEqual(["tr-long", "tr-fast"]);
  });
});

describe("liveLogsStore cursor deduplication", () => {
  it("a repeated cursor is ignored even when the payload differs", () => {
    resetStore();
    dispatchAttemptEvent(10, makeEvent({ attempt_key: "tr-a", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 2_000, started_at: 1_000 }));
    dispatchAttemptEvent(10, makeEvent({ attempt_key: "tr-a", stage: "failed", stage_seq: 4, stage_rank: 4, event_time: 9_999, started_at: 1_000, status_code: 500, terminal: true }));
    const a = liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-a" });
    expect((a?.stage, a?.terminal, liveLogsStore.lastAppliedCursor)).toBe(10);
  });

  it("a lower cursor is dropped before reaching the reducers", () => {
    resetStore();
    dispatchAttemptEvent(10, makeEvent({ attempt_key: "tr-a", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 2_000, started_at: 1_000 }));
    dispatchAttemptEvent(9, makeEvent({ attempt_key: "tr-older", trace_id: "tr-older", request_id: "req-older", event_time: 1_500, started_at: 1_000 }));
    expect(liveLogsStore.attemptsByKey.has("tr-older")).toBe(false);
    expect(liveLogsStore.lastAppliedCursor).toBe(10);
  });

  it("a repeated cursor on usage_row does not duplicate or overwrite the row", () => {
    resetStore();
    dispatchUsageRow(5, makeRow({ id: 1, total_ms: 100 }));
    dispatchUsageRow(5, makeRow({ id: 1, total_ms: 777, error_message: "mutated" }));
    expect((liveLogsStore.rowsById.size, liveLogsStore.rowsById.get(1)?.total_ms, liveLogsStore.lastAppliedCursor)).toBe(5);
  });

  it("snapshots bypass the cursor guard and reset it (resync wins)", () => {
    resetStore();
    dispatchAttemptEvent(100, makeEvent({ attempt_key: "tr-a", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 2_000, started_at: 1_000 }));
    liveLogsStore.dispatch({
      type: "snapshot", cursor: 7, server_now: 5_000, rows: [],
      attempts: [makeSnapshotAttempt({ attemptKey: "tr-b", stage: "waiting_ttft", stageSeq: 2, stageRank: 2 })],
    });
    expect((liveLogsStore.lastAppliedCursor, liveLogsStore.connectionStatus)).toBe("connected");
    expect(inflightKeys()).toEqual(["tr-b"]);
    dispatchAttemptEvent(8, makeEvent({ attempt_key: "tr-c", trace_id: "tr-c", request_id: "req-c", event_time: 6_000, started_at: 5_000 }));
    expect(liveLogsStore.attemptsByKey.has("tr-c")).toBe(true);
    dispatchAttemptEvent(7, makeEvent({ attempt_key: "tr-d", trace_id: "tr-d", request_id: "req-d", event_time: 5_500, started_at: 5_000 }));
    expect(liveLogsStore.attemptsByKey.has("tr-d")).toBe(false);
  });

  it("gap moves the store into recovering without touching cursor state", () => {
    resetStore();
    dispatchAttemptEvent(10, makeEvent({ attempt_key: "tr-a", event_time: 2_000, started_at: 1_000 }));
    liveLogsStore.dispatch({ type: "gap", from_cursor: 11, to_cursor: 20, reason: "lag" });
    expect(liveLogsStore.connectionStatus).toBe("recovering");
    expect(liveLogsStore.lastAppliedCursor).toBe(10);
  });
});

describe("liveLogsStore inflight_sync", () => {
  it("replaces the inflight set with the server truth and removes only absent inflight attempts", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-live", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 2_000, started_at: 1_000 }));
    dispatchAttemptEvent(2, makeEvent({ attempt_key: "tr-gone", stage: "connecting", stage_seq: 1, stage_rank: 1, event_time: 1_500, started_at: 1_000 }));
    dispatchUsageRow(3, makeRow({ id: 1, trace_id: "tr-done", request_id: "req-done", status_code: 200 }));
    liveLogsStore.dispatch({
      type: "inflight_sync", server_now: 9_000,
      attempts: [makeSnapshotAttempt({ attemptKey: "tr-live", stage: "waiting_ttft", stageSeq: 2, stageRank: 2, startedAtMs: 1_000, updatedAtMs: 2_500 })],
    });
    expect(inflightKeys()).toEqual(["tr-live"]);
    expect(liveLogsStore.attemptsByKey.has("tr-gone")).toBe(false);
    expect(liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-done" })?.terminal).toBe(true);
  });

  it("a finished attempt stays finished even when the sync still lists it (broadcast lag)", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-x", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 1_200, started_at: 1_000 }));
    dispatchUsageRow(2, makeRow({ id: 9, trace_id: "tr-x", request_id: "req-x", status_code: 200, total_ms: 300 }));
    liveLogsStore.dispatch({
      type: "inflight_sync", server_now: 9_000,
      attempts: [makeSnapshotAttempt({ attemptKey: "tr-x", stage: "streaming", stageSeq: 3, stageRank: 3, startedAtMs: 1_000, updatedAtMs: 1_200 })],
    });
    const a = liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-x" });
    expect(a?.terminal && a?.rowId).toBe(9);
    expect(inflightKeys()).toEqual([]);
  });
});

describe("liveLogsStore eviction and capacity", () => {
  it("eviction keeps inflight attempts and removes the oldest terminal ones, keeping selectors coherent", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-hot", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 2_000, started_at: 1_000 }));
    const base = Date.parse("2026-01-01T00:00:00.000Z");
    for (let i = 1; i <= 4; i++) {
      dispatchUsageRow(i + 1, makeRow({ id: i, trace_id: `tr-${i}`, request_id: `req-${i}`, created_at: new Date(base + i * 1_000).toISOString() }));
    }
    liveLogsStore.enforceCapacity(2);
    expect(inflightKeys()).toEqual(["tr-hot"]);
    expect(finishedKeys().sort()).toEqual(["tr-3", "tr-4"]);
    expect(liveLogsStore.rowsById.has(1) || liveLogsStore.rowsById.has(2)).toBe(false);
    expect(liveLogsStore.rowsById.has(3) && liveLogsStore.rowsById.has(4)).toBe(true);
  });

  it("ties on startedAtMs are broken by insertion order (oldest inserted evicted first)", () => {
    resetStore();
    const same = "2026-01-01T00:00:00.000Z";
    dispatchUsageRow(1, makeRow({ id: 1, trace_id: "tr-a", created_at: same }));
    dispatchUsageRow(2, makeRow({ id: 2, trace_id: "tr-b", created_at: same }));
    liveLogsStore.enforceCapacity(1);
    expect(finishedKeys()).toEqual(["tr-b"]);
  });

  it("enforceCapacity(0) evicts every terminal attempt but never the inflight ones", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-hot", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 2_000, started_at: 1_000 }));
    dispatchUsageRow(2, makeRow({ id: 1, trace_id: "tr-fin", status_code: 200 }));
    liveLogsStore.enforceCapacity(0);
    expect(finishedKeys()).toEqual([]);
    expect(inflightKeys()).toEqual(["tr-hot"]);
  });

  it("default capacity keeps MAX_STORED_ROWS terminal attempts", () => {
    resetStore();
    for (let i = 1; i <= MAX_STORED_ROWS + 1; i++) {
      liveLogsStore.attemptsByKey.set(`tr-bulk-${i}`, makeSnapshotAttempt({ attemptKey: `tr-bulk-${i}`, startedAtMs: i, updatedAtMs: i, terminal: true }));
    }
    liveLogsStore.enforceCapacity();
    expect(liveLogsStore.attemptsByKey.size).toBe(MAX_STORED_ROWS);
    expect(liveLogsStore.attemptsByKey.has("tr-bulk-1")).toBe(false);
  });
});

describe("liveLogsStore retries and usage rows", () => {
  it("retries of the same request stay separate attempts with their own rows", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-r1", request_id: "req-r", trace_id: "tr-r1", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 1_200, started_at: 1_000 }));
    dispatchUsageRow(2, makeRow({ id: 11, trace_id: "tr-r1", request_id: "req-r", status_code: 200 }));
    dispatchAttemptEvent(3, makeEvent({ attempt_key: "tr-r2", request_id: "req-r", trace_id: "tr-r2", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 2_200, started_at: 2_000 }));
    dispatchUsageRow(4, makeRow({ id: 12, trace_id: "tr-r2", request_id: "req-r", status_code: 200 }));
    expect(liveLogsStore.requestGroups.get("req-r")).toEqual(new Set(["tr-r1", "tr-r2"]));
    expect(finishedKeys().sort()).toEqual(["tr-r1", "tr-r2"]);
  });

  it("a usage row renames an unknown-key attempt and keeps its live phase", () => {
    resetStore();
    liveLogsStore.dispatch({ type: "attempt_event", cursor: 1, event: { attempt_key: "req-u:unknown", request_id: "req-u", stage: "streaming", stage_seq: 3, stage_rank: 3, event_time: 1_200, started_at: 1_000, terminal: false } });
    dispatchUsageRow(2, makeRow({ id: 3, trace_id: "tr-u", request_id: "req-u", total_ms: 250 }));
    expect(liveLogsStore.attemptsByKey.has("req-u:unknown")).toBe(false);
    const a = liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-u" });
    expect((a?.rowId, a?.terminal)).toBe(true);
  });

  it("a row whose attempt already exists anchors without restoring the unknown placeholder's phase", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-d", request_id: "req-d", trace_id: "tr-d", stage: "waiting_ttft", stage_seq: 2, stage_rank: 2, event_time: 1_500, started_at: 1_000 }));
    liveLogsStore.dispatch({ type: "attempt_event", cursor: 2, event: { attempt_key: "req-d:unknown", request_id: "req-d", stage: "started", stage_seq: 0, stage_rank: 0, event_time: 1_300, started_at: 1_000, terminal: false } });
    dispatchUsageRow(3, makeRow({ id: 4, trace_id: "tr-d", request_id: "req-d", status_code: 200 }));
    expect(liveLogsStore.attemptsByKey.size).toBe(1);
    expect(liveLogsStore.attemptsByKey.has("req-d:unknown")).toBe(false);
    expect(liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-d" })?.stage).toBe("completed");
  });
});

describe("liveLogsStore legacy envelope normalization", () => {
  it("legacy stage events become attempt_events keyed by trace_id with derived timing", () => {
    resetStore();
    const t0 = Date.now();
    liveLogsStore.dispatch({ type: "stage", data: makeStageEvent({ request_id: "req-l", trace_id: "tr-l", stage: "streaming", elapsed_ms: 250, connect_ms: 30, ttft_ms: 90 }) });
    const t1 = Date.now();
    const a = liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-l" });
    expect((a?.stage, a?.stageRank, a?.elapsedMsAtEvent, a?.connectMs, a?.ttftMs)).toBe(90);
    expect(a?.updatedAtMs).toBeGreaterThanOrEqual(t0);
    expect(a?.updatedAtMs).toBeLessThanOrEqual(t1);
  });

  it("legacy stage events without trace_id use the unknown placeholder and redirect when the trace arrives", () => {
    resetStore();
    liveLogsStore.dispatch({ type: "stage", data: makeStageEvent({ request_id: "req-r2", trace_id: "", stage: "started", elapsed_ms: 0 }) });
    expect(liveLogsStore.attemptsByKey.has("req-r2:unknown")).toBe(true);
    liveLogsStore.dispatch({ type: "stage", data: makeStageEvent({ request_id: "req-r2", trace_id: "tr-r2", stage: "streaming", elapsed_ms: 300 }) });
    expect(liveLogsStore.attemptsByKey.has("req-r2:unknown")).toBe(false);
    expect(liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-r2" })?.stage).toBe("streaming");
  });

  it("legacy stage events derive terminality from stage, status and error", () => {
    resetStore();
    liveLogsStore.dispatch({ type: "stage", data: makeStageEvent({ request_id: "req-e", trace_id: "tr-e", stage: "streaming", status_code: 500, elapsed_ms: 400 }) });
    expect(inflightKeys()).toEqual([]);
    expect(liveLogsStore.selectDetail({ kind: "attempt", attemptKey: "tr-e" })?.terminalKind).toBe("failed");
  });

  it("legacy row and history envelopes hydrate the store like their V2 counterparts", () => {
    resetStore();
    liveLogsStore.dispatch({ type: "history", rows: [makeRow({ id: 1, trace_id: "tr-h1", status_code: 200 }), makeRow({ id: 2, trace_id: "tr-h2", status_code: 404, error_message: "nope" })] });
    expect(liveLogsStore.rowsById.size).toBe(2);
    expect(finishedKeys().sort()).toEqual(["tr-h1", "tr-h2"]);
    liveLogsStore.dispatch({ type: "row", data: makeRow({ id: 3, trace_id: "tr-h3", status_code: 200 }) });
    expect(liveLogsStore.rowsById.has(3)).toBe(true);
  });

  it("pong accepts numeric and ISO string server_time and tolerates garbage without crashing", () => {
    resetStore();
    liveLogsStore.dispatch({ type: "pong", server_time: 5_000_000 });
    expect(liveLogsStore.lastServerNow).toBe(5_000_000);
    const iso = "2026-01-01T00:00:00.000Z";
    liveLogsStore.dispatch({ type: "pong", server_time: iso });
    expect(liveLogsStore.lastServerNow).toBe(Date.parse(iso));
    expect(() => liveLogsStore.dispatch({ type: "pong", server_time: "garbage" })).not.toThrow();
  });
});

describe("liveLogsStore malformed payloads", () => {
  it("ignores non-object, unknown and log-only envelopes without touching state", () => {
    resetStore();
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    for (const g of [null, undefined, 42, "envelope", [], {}, { type: "mystery" }, { type: "lag_warning" }, { type: "resync" }]) {
      expect(() => liveLogsStore.dispatch(g)).not.toThrow();
    }
    expect((liveLogsStore.attemptsByKey.size, liveLogsStore.rowsById.size, liveLogsStore.connectionStatus)).toBe("disconnected");
    warn.mockRestore();
  });

  it("error envelopes are logged and leave state untouched", () => {
    resetStore();
    const err = vi.spyOn(console, "error").mockImplementation(() => {});
    liveLogsStore.dispatch({ type: "error", message: "boom" });
    expect(liveLogsStore.attemptsByKey.size).toBe(0);
    err.mockRestore();
  });
});

describe("liveLogsStore inflight expiry (fake timers)", () => {
  afterEach(() => vi.useRealTimers());

  it("inflight attempts expire only after 15 minutes of silence without fabricating a failed row", () => {
    vi.useFakeTimers({ now: 1_700_000_000_000, toFake: ["Date"] });
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-exp", trace_id: "tr-exp", request_id: "req-exp", stage: "streaming", status_code: 200, stage_seq: 3, stage_rank: 3, event_time: 1_700_000_000_000, started_at: 1_700_000_000_000 }));
    vi.setSystemTime(1_700_000_000_000 + 900_000);
    expect(inflightKeys()).toEqual(["tr-exp"]);
    vi.setSystemTime(1_700_000_000_000 + 900_001);
    expect(inflightKeys()).toEqual([]);
    expect(liveLogsStore.hasActiveInflightRows()).toBe(false);
    expect(liveLogsStore.selectFinishedRows()).toEqual([]);

    // If a real DB usage row arrives afterward, it populates cleanly as completed 200.
    dispatchUsageRow(2, makeRow({ id: 77, request_id: "req-exp", trace_id: "tr-exp", status_code: 200, total_ms: 901_000, error_message: null }));
    const finished = liveLogsStore.selectFinishedRows();
    expect(finished.length).toBe(1);
    expect(finished[0]?.terminalKind).toBe("completed");
    expect(finished[0]?.statusCode).toBe(200);
    expect(finished[0]?.error).toBeNull();
  });

  it("stores and preserves apiKeyId across inflight and row events", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({
      attempt_key: "tr-key",
      trace_id: "tr-key",
      request_id: "req-key",
      api_key_id: 42,
    }));
    const inflight = liveLogsStore.selectInflightRows();
    expect(inflight[0]?.apiKeyId).toBe(42);

    liveLogsStore.dispatch({
      type: "usage_row",
      cursor: 2,
      row: makeRow({ id: 99, request_id: "req-key", trace_id: "tr-key", api_key_id: 42 }),
    });
    const finished = liveLogsStore.selectFinishedRows();
    expect(finished[0]?.apiKeyId).toBe(42);

    expect(liveLogsStore.selectActiveApiKeyIds()).toEqual(new Set([42]));
    expect(liveLogsStore.hasNoApiKeyAttempts()).toBe(false);
  });
});

describe("liveLogsStore session grouping", () => {
  it("legacy stage events pass session_hash through the normalizer (in-flight sessions group correctly)", () => {
    resetStore();
    liveLogsStore.dispatch({
      type: "stage",
      data: { request_id: "req-s1", trace_id: "tr-s1", stage: "streaming", elapsed_ms: 120, session_hash: "12345" },
    });
    const a = liveLogsStore.attemptsByKey.get("tr-s1");
    expect(a).toBeTruthy();
    expect(a?.sessionHash).toBe("12345");
    const g = liveLogsStore.selectSessionGroups().find((x) => x.key === "12345");
    expect(g?.inflightCount).toBe(1);
  });

  it("groups attempts by session_hash, sorts groups by recent activity, and buckets unhashed rows", () => {
    resetStore();
    // Session A: finished at t=2000 (older activity)
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-a1", request_id: "req-a1", trace_id: "tr-a1", stage: "completed", event_time: 2000, started_at: 1000, stage_seq: 9999, stage_rank: 4, terminal: true, session_hash: "12345" }));
    // Session B: finished at t=3000 (newest activity -> first group)
    dispatchAttemptEvent(2, makeEvent({ attempt_key: "tr-b1", request_id: "req-b1", trace_id: "tr-b1", stage: "completed", event_time: 3000, started_at: 2500, stage_seq: 9999, stage_rank: 4, terminal: true, session_hash: "99999" }));
    // No session: standalone attempt
    dispatchAttemptEvent(3, makeEvent({ attempt_key: "tr-x1", request_id: "req-x1", trace_id: "tr-x1", stage: "streaming", event_time: 2500, started_at: 2400, stage_seq: 2, stage_rank: 3, terminal: false }));

    const groups = liveLogsStore.selectSessionGroups();
    expect(groups.map((g) => g.key)).toEqual(["99999", NO_SESSION_KEY, "12345"]);
    expect(groups[0]?.total).toBe(1);
    const noSession = groups.find((g) => g.key === NO_SESSION_KEY);
    expect(noSession?.attempts[0]?.attemptKey).toBe("tr-x1");
    expect(noSession?.inflightCount).toBe(1);
    // Label: low 8 hex digits of the u64 fingerprint (99999 = 0x1869F)
    expect(groups[0]?.label).toBe("…0001869F");
    expect(formatSessionLabel("12345")).toMatch(/^…[0-9A-F]{8}$/);
    expect(formatSessionLabel(NO_SESSION_KEY)).toBe("No session");
  });

  it("sessionGroupState: pending wins, then the last finished attempt decides", () => {
    resetStore();
    // Group pending: one inflight attempt
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-p1", request_id: "req-p1", trace_id: "tr-p1", stage: "streaming", event_time: 1000, started_at: 900, stage_seq: 2, stage_rank: 3, terminal: false, session_hash: "11" }));
    // Group error: finished with 500 (older), then 200 (newest -> decides ok)... and a pending one to prove pending wins
    dispatchAttemptEvent(2, makeEvent({ attempt_key: "tr-e1", request_id: "req-e1", trace_id: "tr-e1", stage: "failed", status_code: 500, event_time: 1100, started_at: 1000, stage_seq: 3, stage_rank: 4, terminal: false, session_hash: "22" }));
    dispatchAttemptEvent(3, makeEvent({ attempt_key: "tr-e2", request_id: "req-e2", trace_id: "tr-e2", stage: "streaming", event_time: 1200, started_at: 1150, stage_seq: 2, stage_rank: 3, terminal: false, session_hash: "22" }));
    // Group ok: single 200
    dispatchAttemptEvent(4, makeEvent({ attempt_key: "tr-o1", request_id: "req-o1", trace_id: "tr-o1", stage: "completed", status_code: 200, event_time: 1300, started_at: 1200, stage_seq: 9999, stage_rank: 4, terminal: true, session_hash: "33" }));

    const byKey = new Map(liveLogsStore.selectSessionGroups().map((g) => [g.key, g]));
    expect(byKey.get("11") && sessionGroupState(byKey.get("11")!)).toBe("pending");
    expect(byKey.get("22") && sessionGroupState(byKey.get("22")!)).toBe("pending");
    expect(byKey.get("33") && sessionGroupState(byKey.get("33")!)).toBe("ok");
  });

  it("a finished 5xx decays the group to error state once nothing is in flight", () => {
    resetStore();
    dispatchAttemptEvent(1, makeEvent({ attempt_key: "tr-f1", request_id: "req-f1", trace_id: "tr-f1", stage: "failed", status_code: 502, error: "bad gateway", event_time: 1000, started_at: 900, stage_seq: 3, stage_rank: 4, terminal: false, session_hash: "44" }));
    const g = liveLogsStore.selectSessionGroups().find((x) => x.key === "44");
    expect(g && sessionGroupState(g)).toBe("error");
  });

  it("evicts oldest non-terminal inflight attempts when exceeding MAX_STORED_ROWS", () => {
    resetStore();
    const total = MAX_STORED_ROWS + 25;
    for (let i = 1; i <= total; i++) {
      dispatchAttemptEvent(
        i,
        makeEvent({
          attempt_key: `inflight-${i}`,
          request_id: `req-inflight-${i}`,
          trace_id: `inflight-${i}`,
          stage: "streaming",
          event_time: 1_000 + i,
          started_at: 1_000 + i,
          stage_seq: 1,
          stage_rank: 2,
          terminal: false,
        }),
      );
    }

    expect(liveLogsStore.attemptsByKey.size).toBeLessThanOrEqual(MAX_STORED_ROWS);
    expect(liveLogsStore.selectInflightRows().length).toBeLessThanOrEqual(MAX_STORED_ROWS);
    expect(liveLogsStore.attemptsByKey.has("inflight-1")).toBe(false);
    expect(liveLogsStore.attemptsByKey.has(`inflight-${total}`)).toBe(true);
  });
});
