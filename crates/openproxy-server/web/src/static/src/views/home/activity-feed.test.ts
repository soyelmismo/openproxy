import { afterEach, expect, it, vi } from "vitest";
import { render } from "lit-html";
import { renderActivityFeed, resetActivityScroll, updateActivityAges } from "./activity-feed.js";
import type { Snapshot } from "./types.js";

afterEach(() => {
  resetActivityScroll();
  document.body.replaceChildren();
  vi.useRealTimers();
});

it("updates desktop and mobile ages and tint without replacing the row or rerendering the feed", () => {
  vi.useFakeTimers();
  const createdAt = Date.parse("2026-01-01T00:00:00Z");
  vi.setSystemTime(createdAt);
  const container = document.createElement("div");
  document.body.append(container);
  const snapshot = { recentRows: [{ id: 1, status_code: 200, created_at: "2026-01-01T00:00:00Z" }] } as Snapshot;
  render(renderActivityFeed(snapshot), container);
  const row = container.querySelector<HTMLElement>(".home-activity-row")!;
  const labels = Array.from(row.querySelectorAll("time"));
  expect(labels.map((label) => label.textContent)).toEqual(["0s ago", "0s ago"]);

  updateActivityAges(createdAt + 150_000);
  expect(labels.map((label) => label.textContent)).toEqual(["2m ago", "2m ago"]);
  expect(row.style.getPropertyValue("--request-grayscale")).toBe("50%");
  expect(labels[0]?.dateTime).toBe("2026-01-01T00:00:00.000Z");

  vi.setSystemTime(createdAt + 300_000);
  render(renderActivityFeed(snapshot), container);
  expect(container.querySelector(".home-activity-row")).toBe(row);
  expect(labels.map((label) => label.textContent)).toEqual(["5m ago", "5m ago"]);
  expect(row.style.getPropertyValue("--request-grayscale")).toBe("100%");
});
