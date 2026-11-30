import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { mountLiveStore, unmountLiveStore, getSnapshot } from "./store.js";
import { dispatchWs } from "../ws-bus.js";
import { state } from "../index.js";

describe("live-store activeRequests bounds and predict_skipped cleanup", () => {
  let unmount: (() => void) | null = null;

  beforeEach(() => {
    vi.stubGlobal(
      "fetch",
      vi.fn<typeof fetch>().mockResolvedValue(
        new Response(JSON.stringify({ rows: [] }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        }),
      ),
    );
    // Keep connectLogsWebSocket from opening a real socket during unit tests.
    state.logs.ws = { readyState: WebSocket.OPEN } as unknown as WebSocket;
    unmount = mountLiveStore();
  });

  afterEach(() => {
    unmount?.();
    unmount = null;
    unmountLiveStore();
    state.logs.ws = null;
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("removes active request on predict_skipped stage event", () => {
    const baseline = getSnapshot(60).activeRequests;

    dispatchWs({
      type: "stage",
      data: {
        request_id: "req-predict-1",
        trace_id: "tr-1",
        provider_id: "openai",
        upstream_model_id: "gpt-4o",
        stage: "attempt_started",
        elapsed_ms: 10,
        connect_ms: null,
        ttft_ms: null,
        status_code: 0,
        error: null,
        stop_reason: null,
        timestamp: "2026-01-01T00:00:00.000Z",
        compression_savings_pct: null,
        compression_techniques: null,
      },
    });
    expect(getSnapshot(60).activeRequests).toBe(baseline + 1);

    dispatchWs({
      type: "stage",
      data: {
        request_id: "req-predict-1",
        trace_id: "tr-1",
        provider_id: "openai",
        upstream_model_id: "gpt-4o",
        stage: "predict_skipped",
        elapsed_ms: 12,
        connect_ms: null,
        ttft_ms: null,
        status_code: 0,
        error: null,
        stop_reason: null,
        timestamp: "2026-01-01T00:00:01.000Z",
        compression_savings_pct: null,
        compression_techniques: null,
      },
    });
    expect(getSnapshot(60).activeRequests).toBe(baseline);
  });

  it("bounds activeRequests to at most 1000 entries under sustained non-terminal flood", () => {
    for (let i = 1; i <= 1050; i++) {
      dispatchWs({
        type: "stage",
        data: {
          request_id: `req-flood-${i}`,
          trace_id: `tr-flood-${i}`,
          provider_id: "openai",
          upstream_model_id: "gpt-4o",
          stage: "attempt_started",
          elapsed_ms: i,
          connect_ms: null,
          ttft_ms: null,
          status_code: 0,
          error: null,
          stop_reason: null,
          timestamp: "2026-01-01T00:00:00.000Z",
          compression_savings_pct: null,
          compression_techniques: null,
        },
      });
    }

    const activeCount = getSnapshot(60).activeRequests;
    expect(activeCount).toBeLessThanOrEqual(1000);
    expect(activeCount).toBe(1000);
  });
});
