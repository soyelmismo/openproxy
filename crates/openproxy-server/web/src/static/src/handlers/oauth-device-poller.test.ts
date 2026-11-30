import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { startDeviceCodePoller } from "./oauth-device-poller.js";

describe("startDeviceCodePoller", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.clearAllTimers();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("encodes providerId with encodeURIComponent and stops polling on complete", async () => {
    const fetchMock = vi.fn<typeof fetch>().mockResolvedValue(
      new Response(JSON.stringify({ status: "complete" }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      }),
    );
    vi.stubGlobal("fetch", fetchMock);

    const onComplete = vi.fn();
    const onExpired = vi.fn();

    const handle = startDeviceCodePoller({
      providerId: "vendor/custom provider?x=1",
      deviceCode: "dev-code-123",
      accountId: 7,
      intervalMs: 1000,
      onComplete,
      onExpired,
    });

    await vi.advanceTimersByTimeAsync(1000);

    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(String(url)).toContain(
      `/oauth/${encodeURIComponent("vendor/custom provider?x=1")}/device-poll`,
    );
    expect(init?.method).toBe("POST");
    expect(JSON.parse(String(init?.body))).toEqual({
      device_code: "dev-code-123",
      account_id: 7,
    });
    expect(onComplete).toHaveBeenCalledOnce();
    expect(onExpired).not.toHaveBeenCalled();

    // No further polls after completion.
    await vi.advanceTimersByTimeAsync(5000);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    handle.stop();
  });

  it("halts polling immediately when stop() is called", async () => {
    const fetchMock = vi.fn<typeof fetch>().mockResolvedValue(
      new Response(JSON.stringify({ status: "pending" }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      }),
    );
    vi.stubGlobal("fetch", fetchMock);

    const onComplete = vi.fn();
    const onExpired = vi.fn();

    const handle = startDeviceCodePoller({
      providerId: "kiro",
      deviceCode: "dev-code-456",
      intervalMs: 1000,
      onComplete,
      onExpired,
    });

    await vi.advanceTimersByTimeAsync(1000);
    expect(fetchMock).toHaveBeenCalledTimes(1);

    handle.stop();
    await vi.advanceTimersByTimeAsync(5000);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(onComplete).not.toHaveBeenCalled();
    expect(onExpired).not.toHaveBeenCalled();
  });
});
