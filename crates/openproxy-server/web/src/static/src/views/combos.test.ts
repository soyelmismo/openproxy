import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { state } from "../state/index.js";
import * as apiModule from "../state/api.js";
import { mountCombos } from "./combos.js";
import { rememberAnalyticsRange } from "../state/analytics-range.js";
import { loadComboHealth, resetComboHealth } from "./combos/combos-list.js";

describe("mountCombos native mount target and lifecycle", () => {
  let container: HTMLElement;

  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    state.combos = [];
    state.accounts = [];
  });

  afterEach(() => {
    container.remove();
    document.body.innerHTML = "";
    resetComboHealth();
    rememberAnalyticsRange("this_month");
    vi.restoreAllMocks();
  });

  it("mounts into an explicit target HTMLElement", async () => {
    vi.spyOn(apiModule, "api").mockResolvedValueOnce([
      { id: 1, name: "Combo 1", strategy: "priority", targets: [] },
    ]);

    const cleanup = await mountCombos({}, container);
    expect(typeof cleanup).toBe("function");

    // Container should contain combos list view content once loaded
    expect(container.innerHTML).not.toBe("");

    if (typeof cleanup === "function") {
      cleanup();
    }
  });

  it("uses Analytics range changes and discards stale health responses", async () => {
    let finishOld!: (rows: object[]) => void;
    const old = new Promise<object[]>((resolve) => { finishOld = resolve; });
    const row = (success_rate_pct: number) => ({ combo_id: 1, requests: 10, error_requests: 0, avg_attempts: 1, success_rate_pct });
    const api = vi.spyOn(apiModule, "api")
      .mockResolvedValueOnce([{ id: 1, name: "Alpha", strategy: "priority", targets: [] }])
      .mockReturnValueOnce(old)
      .mockResolvedValueOnce([row(100)])
      .mockResolvedValueOnce([row(90)])
      .mockResolvedValueOnce([]);
    rememberAnalyticsRange("7d");
    const cleanup = await mountCombos({}, container);
    try {
      expect(api).toHaveBeenCalledWith("/usage/by-combo?preset=7d");
      rememberAnalyticsRange("today");
      await vi.waitFor(() => expect(container.querySelector(".combo-health-cell")?.textContent).toContain("100.0%"));
      expect(api).toHaveBeenCalledWith(expect.stringMatching(/^\/usage\/by-combo\?from=.*&to=/));
      finishOld([row(40)]);
      await old;
      expect(container.querySelector(".combo-health-cell")?.textContent).toContain("100.0%");
      rememberAnalyticsRange("30d");
      await vi.waitFor(() => expect(container.querySelector(".combo-health-cell")?.textContent).toContain("90.0%"));
      expect(api).toHaveBeenCalledWith("/usage/by-combo?preset=30d");
      rememberAnalyticsRange("custom");
      await vi.waitFor(() => expect(container.querySelector(".combo-health-cell")?.textContent).toBe("—"));
      expect(api).toHaveBeenCalledWith("/usage/by-combo");
    } finally {
      cleanup?.();
    }
    rememberAnalyticsRange("today");
    expect(api).toHaveBeenCalledTimes(5);
  });

  it("clears the previous health when a same-range refresh fails", async () => {
    vi.spyOn(apiModule, "api")
      .mockResolvedValueOnce([{ id: 1, name: "Alpha", strategy: "priority", targets: [] }])
      .mockResolvedValueOnce([{ combo_id: 1, requests: 10, error_requests: 0, avg_attempts: 1, success_rate_pct: 100 }])
      .mockRejectedValueOnce(new Error("health unavailable"));
    const cleanup = await mountCombos({}, container);
    try {
      await vi.waitFor(() => expect(container.querySelector(".combo-health-cell")?.textContent).toContain("100.0%"));
      await loadComboHealth();
      expect(container.querySelector(".combo-health-cell")?.textContent).toBe("—");
    } finally { cleanup?.(); }
  });

  it("falls back to #main when target is omitted", async () => {
    const main = document.createElement("main");
    main.id = "main";
    document.body.appendChild(main);

    vi.spyOn(apiModule, "api").mockResolvedValueOnce([
      { id: 2, name: "Combo Main", strategy: "priority", targets: [] },
    ]);

    const cleanup = await mountCombos();
    expect(typeof cleanup).toBe("function");
    expect(main.innerHTML).not.toBe("");

    if (typeof cleanup === "function") {
      cleanup();
    }
    main.remove();
  });
});
