import { afterEach, expect, it, vi } from "vitest";
import * as apiModule from "../../state/api.js";
import { byDay, errorMsg, loading, usageSnapshotTime } from "./shared.js";
import { mountAnalytics } from "./index.js";

vi.mock("./charts.js", async (importOriginal) => ({
  ...await importOriginal<typeof import("./charts.js")>(),
  createAnalyticsCharts: vi.fn(), ensureAnalyticsChartsAlive: vi.fn(), destroyAnalyticsCharts: vi.fn(),
}));
vi.mock("./quota-panel.js", async (importOriginal) => ({
  ...await importOriginal<typeof import("./quota-panel.js")>(), syncQuotaPanelForFetch: vi.fn(),
}));

afterEach(() => { vi.restoreAllMocks(); vi.useRealTimers(); localStorage.clear(); document.body.innerHTML = ""; });

const emptyDash = (by_day: object[]) => ({
  summary: {},
  by_model: [],
  by_provider: [],
  monthly_by_provider: [],
  latency: null,
  races: null,
  by_day,
  by_status: [],
  by_combo: [],
  errors: [],
});

it("discards a slow previous range that resolves after Today's series", async () => {
  const el = document.body.appendChild(document.createElement("div"));
  let resolveOld!: (payload: object) => void;
  const old = new Promise<object>((resolve) => { resolveOld = resolve; });
  const row = { date: new Date().toISOString().slice(0, 10) + "T00:00:00Z" };
  vi.spyOn(apiModule, "api").mockImplementation(async (path) => {
    if (path.startsWith("/usage/dashboard")) {
      return path.includes("preset=7d") ? old : emptyDash([row]);
    }
    return [];
  });
  location.hash = "#/analytics?range=7d";
  const stopOld = mountAnalytics(el);
  stopOld?.();
  location.hash = "#/analytics?range=today";
  const stopNew = mountAnalytics(el);
  try {
    await vi.waitFor(() => expect(byDay).toEqual([row]));
    resolveOld(emptyDash([{ date: "2001-01-01" }]));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(byDay).toEqual([row]);
    expect(errorMsg).toBeNull();
  } finally { stopNew?.(); }
});

it("refreshes Today at UTC midnight and ignores the previous day's in-flight series", async () => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date("2026-12-05T23:59:59Z"));
  const el = document.body.appendChild(document.createElement("div"));
  let resolveOld!: (payload: object) => void;
  const old = new Promise<object>((resolve) => { resolveOld = resolve; });
  const row = { date: "2026-12-06T00:00:00Z" };
  const api = vi.spyOn(apiModule, "api").mockImplementation(async (path) => {
    if (path.startsWith("/usage/dashboard")) {
      return new URL(path, "http://localhost").searchParams.get("from")?.startsWith("2026-12-05")
        ? old
        : emptyDash([row]);
    }
    return [];
  });
  location.hash = "#/analytics?range=today";
  const stop = mountAnalytics(el);
  try {
    await vi.advanceTimersByTimeAsync(1100);
    expect(api.mock.calls.some(([path]) => path.startsWith("/usage/dashboard") && path.includes("granularity=hour") && path.includes("from=2026-12-06"))).toBe(true);
    expect(byDay).toEqual([row]);
    expect(usageSnapshotTime).toBe(Date.parse("2026-12-06T00:00:00Z"));
    resolveOld(emptyDash([{ date: "2026-12-05T23:00:00Z" }]));
    await vi.advanceTimersByTimeAsync(1);
    expect(byDay).toEqual([row]);
    expect(loading).toBe(false);
  } finally { stop?.(); }
});
