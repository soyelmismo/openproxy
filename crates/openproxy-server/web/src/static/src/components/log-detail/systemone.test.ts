import { describe, expect, it } from "vitest";
import { render, type TemplateResult } from "lit-html";
import { renderRequestTab, renderResponseTab } from "./index.js";

function mount(template: TemplateResult): HTMLDivElement {
  const host = document.createElement("div");
  render(template, host);
  return host;
}

describe("SystemOne log detail", () => {
  it("renders structured state and all rubric types without losing IDs or ordering", () => {
    const body = {
      model: "decision-combo", state: { ticket: ["a", false, 0] },
      questions: {
        route: { instructions: "Pick a route", criteria: { RouteA: "First route" }, options: ["ignored"] },
        severity: { type: "score", options: ["low", "high"] },
        match: { type: "noul", criteria: { true: "matches", false_description: "does not match" } },
      },
    };
    const view = mount(renderRequestTab(JSON.stringify(body)));
    const cards = view.querySelectorAll(".decision-log-card");
    expect(cards).toHaveLength(5);
    expect(cards[1]?.textContent).toContain("ticket");
    expect(cards[2]?.querySelector("dt")?.textContent).toBe("RouteA");
    expect(Array.from(cards[3]?.querySelectorAll("ol li") ?? [], el => el.textContent)).toEqual(["low", "high"]);
    expect(Array.from(cards[4]?.querySelectorAll("dt") ?? [], el => el.textContent)).toEqual(["True", "False"]);
    expect(view.querySelector<HTMLDetailsElement>(".decision-log-raw")?.open).toBe(false);
  });

  it("renders choice, score, noul, zero values, legend and usage in normalized responses", () => {
    const view = mount(renderResponseTab(JSON.stringify({ model: "jev-latest", answers: {
      route: { type: "choice", choice: "RouteA", confidence: 0, probabilities: { RouteA: 1, RouteB: 0 }, legend: { RouteA: "First" } },
      severity: { type: "score", score: 0 },
      match: { type: "noul", noul: 0, response: "<img src=x>" },
    }, usage: { input_tokens: 10, output_tokens: 0 } })));
    expect(Array.from(view.querySelectorAll(".decision-log-results dd"), el => el.textContent)).toEqual(["RouteA", "0", "0", "<img src=x>"]);
    expect(Array.from(view.querySelectorAll('[role="meter"]'), el => Number(el.getAttribute("aria-valuenow")))).toEqual([0, 1, 0]);
    expect(view.textContent).toContain("Legend");
    expect(view.textContent).toContain("Output tokens");
    expect(view.querySelector("img")).toBeNull();
  });

  it("keeps unrecognized bodies and missing recordings in the generic views", () => {
    expect(mount(renderRequestTab({ model: "chat", messages: [] })).querySelector(".decision-log")).toBeNull();
    expect(mount(renderResponseTab({ error: "failed" })).querySelector(".decision-log")).toBeNull();
    expect(mount(renderResponseTab(null)).querySelector(".log-detail-placeholder")).not.toBeNull();
    expect(mount(renderResponseTab({ answers: { old: null } })).querySelector(".decision-log-card")?.textContent).toContain("old");
  });
});
