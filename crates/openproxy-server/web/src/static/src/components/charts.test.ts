import { describe, expect, it } from "vitest";
import { dailyUsageChart } from "./charts.js";
import type { ByDayRow } from "../lib/types/api.js";

function makeRow(date: string, reqs = 10, cost = 1.25): ByDayRow {
  return {
    date,
    unique_requests: reqs,
    total_rows: reqs,
    total_prompt_tokens: 100,
    total_completion_tokens: 50,
    total_cost_usd: cost,
    errors: 0,
  };
}

describe("dailyUsageChart", () => {
  it("returns an empty-state placeholder when given no rows", () => {
    const html = dailyUsageChart([]);
    expect(html).toContain("chart-empty");
    expect(html).not.toContain("<svg");
  });

  it("escapes HTML and SVG metacharacters in row.date inside x-axis labels", () => {
    const hostileDate = '2026-</text><svg onload="alert(1)">';
    const svg = dailyUsageChart([makeRow(hostileDate)]);
    expect(svg).toContain("<svg");
    expect(svg).not.toContain('onload="alert(1)"');
    expect(svg).not.toContain("</text><svg");
    expect(svg).toContain("&lt;/text&gt;&lt;svg onload=&quot;alert(1)&quot;&gt;");
  });

  it("renders normal MM-DD axis labels for standard ISO dates", () => {
    const svg = dailyUsageChart([makeRow("2026-11-29"), makeRow("2026-11-30")]);
    expect(svg).toContain(">11-29</text>");
    expect(svg).toContain(">11-30</text>");
  });
});
