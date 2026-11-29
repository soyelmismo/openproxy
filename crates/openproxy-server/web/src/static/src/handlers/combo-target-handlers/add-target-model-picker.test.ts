import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Model } from "../../lib/types/api.js";
import { state } from "../../state/index.js";
import { showAddTarget, closeAddTarget } from "./add-target-modal.js";

const models = Array.from({ length: 302 }, (_, i): Model => ({
  row_id: i + 1,
  provider_id: "provider",
  model_id: `model-${i + 1}`,
  display_name: i === 299 ? "Very Late Match" : null,
  target_format: "openai",
  discovered_at: "",
  expires_at: null,
  timeout_overrides_json: null,
  active: i !== 300,
  last_test_status: null,
  last_test_at: null,
  custom: false,
  context_length: null,
  max_output_tokens: null,
  capabilities_json: null,
  family: null,
  model_type: "chat",
  input_modalities_json: null,
  output_modalities_json: null,
}));

function get<T extends Element>(selector: string): T {
  const el = document.querySelector<T>(selector);
  if (!el) throw new Error(`Missing ${selector}`);
  return el;
}

function button(label: string): HTMLButtonElement {
  const el = Array.from(document.querySelectorAll("#add-target-modal button"))
    .find((btn) => btn.textContent?.trim() === label);
  if (!(el instanceof HTMLButtonElement)) throw new Error(`Missing ${label}`);
  return el;
}

const rows = () => [...document.querySelectorAll<HTMLInputElement>('#target-model-list [name="model_row_ids"]')];
const selected = () => get("#model-checkbox-count").textContent;
const submit = () => get<HTMLButtonElement>("#add-target-modal button[type='submit']");

function type(query: string, isComposing = false): void {
  const input = get<HTMLInputElement>("#target-model-search");
  input.value = query;
  input.dispatchEvent(new InputEvent("input", { bubbles: true, isComposing }));
}

function edit(selector: string, value: string, event: "input" | "change" = "input"): void {
  const input = get<HTMLInputElement | HTMLSelectElement>(selector);
  input.value = value;
  input.dispatchEvent(new Event(event, { bubbles: true }));
}

const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
  const path = url.slice(url.indexOf("/admin/api") + "/admin/api".length);
  switch (path) {
    case "/models": return Response.json(models);
    case "/providers": return Response.json([{ id: "provider", active: true }]);
    case "/accounts": return Response.json([{ id: 17, provider_id: "provider", label: "Primary" }]);
    case "/combos/8/targets": return Response.json(init?.method === "POST" ? {} : [{ model_row_id: 302, priority_order: 10 }]);
    case "/models/300/test": return Response.json({ status: 200 });
    case "/combos/8/targets/valid-sub-combos": return Response.json([{ id: 9, name: "Nested" }]);
    default: return Response.json([]);
  }
});

beforeEach(async () => {
  vi.useFakeTimers();
  fetchMock.mockClear();
  vi.stubGlobal("fetch", fetchMock);
  state.modelsComplete = false;
  await showAddTarget(8);
});

afterEach(async () => {
  // Submitting the modal lazily imports the combo view and router.
  await vi.dynamicImportSettled();
  closeAddTarget();
  document.body.replaceChildren();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("add-target model catalog", () => {
  it("browses all 300 eligible rows in provider order without accumulating DOM", () => {
    const visited: number[] = [];
    const more = button("Show more");
    expect(document.querySelectorAll(".model-checkbox-controls")).toHaveLength(0);
    for (let page = 0; page < 10; page++) {
      expect(rows()).toHaveLength(30);
      visited.push(...rows().map((row) => Number(row.value)));
      if (page < 9) more.click();
    }
    expect(visited).toEqual(Array.from({ length: 300 }, (_, i) => i + 1));
    expect(more.disabled).toBe(true);
    expect(get("#target-model-pager [role='status']").textContent).toContain("271–300 of 300 models");
    button("Previous").click();
    expect(rows()[0]?.value).toBe("241");
    type("model-302");
    vi.runOnlyPendingTimers();
    expect(rows()).toHaveLength(0);
    expect(get("#target-model-pager").textContent).toContain("No active models");
  });

  it("coalesces typing, ignores composition drafts, and finds the last model by qualified display-name tokens", async () => {
    const initialFirst = rows()[0];
    type("n");
    vi.advanceTimersByTime(90);
    type("\"PROVIDER/very late match\"");
    vi.advanceTimersByTime(90);
    expect(rows()[0]).toBe(initialFirst);
    vi.runOnlyPendingTimers();
    expect(rows().map((row) => row.value)).toEqual(["300"]);
    expect(get(".model-checkbox-group-header").textContent).toBe("provider");
    const lateRow = rows()[0];
    type("unfinished", true);
    vi.runOnlyPendingTimers();
    expect(rows()[0]).toBe(lateRow);
    edit("#target-model-search", "model-1", "change");
    get("#target-model-search").dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
    vi.runOnlyPendingTimers();
    expect(rows()[0]?.value).toBe("1");
    type("provider/very late match");
    vi.runOnlyPendingTimers();
    button("Test").click();
    await vi.advanceTimersByTimeAsync(0);
    expect(fetchMock).toHaveBeenCalledWith(expect.stringContaining("/admin/api/models/300/test"), expect.objectContaining({ method: "POST" }));
    expect(button("OK").disabled).toBe(true);
    expect(selected()).toBe("0 selected");
  });

  it("preserves selected rows and edits across paging and search, then submits only those rows once", async () => {
    rows()[0]?.click();
    edit(".target-per-model-account", "17", "change");
    edit(".target-per-model-priority", "42");
    edit(".target-per-model-description", "  route important requests  ");
    button("Show more").click();
    rows()[0]?.click();
    rows()[1]?.click();
    rows()[1]?.click();
    expect(selected()).toBe("2 selected");
    button("Previous").click();
    expect(rows()[0]?.checked).toBe(true);
    expect(get<HTMLSelectElement>(".target-per-model-account").value).toBe("17");
    expect(get<HTMLInputElement>(".target-per-model-priority").value).toBe("42");
    expect(get<HTMLInputElement>(".target-per-model-description").value).toBe("  route important requests  ");
    type("provider:model-300");
    // The bulk button applies the newly typed search even before the debounce elapses.
    button("Select this page").click();
    button("Select this page").click();
    expect(rows().map((row) => row.value)).toEqual(["300"]);
    expect(selected()).toBe("3 selected");
    expect(submit().textContent).toBe("Add 3 targets");
    const form = get("#add-target-modal form");
    form.dispatchEvent(new SubmitEvent("submit", { bubbles: true, cancelable: true, submitter: submit() }));
    form.dispatchEvent(new SubmitEvent("submit", { bubbles: true, cancelable: true, submitter: submit() }));
    await vi.advanceTimersByTimeAsync(0);
    const posted = fetchMock.mock.calls.filter(([url, init]) => url.endsWith("/admin/api/combos/8/targets") && init?.method === "POST")
      .map(([, init]) => JSON.parse(String(init?.body)));
    expect(posted).toEqual([
      { model_row_id: 1, provider_id: "provider", sub_combo_id: null, priority_order: 42, account_id: 17, description: "route important requests" },
      { model_row_id: 31, provider_id: "provider", sub_combo_id: null, priority_order: 12, account_id: null, description: null },
      { model_row_id: 300, provider_id: "provider", sub_combo_id: null, priority_order: 14, account_id: null, description: null },
    ]);
    expect(document.getElementById("add-target-modal")).toBeNull();
  });

  it("selects only the current page, deselects hidden rows too, and keeps sub-combo actions", async () => {
    button("Select this page").click();
    button("Show more").click();
    button("Select this page").click();
    expect(selected()).toBe("60 selected");
    button("Deselect all").click();
    button("Previous").click();
    expect(selected()).toBe("0 selected");
    expect(rows().some((row) => row.checked)).toBe(false);
    get<HTMLInputElement>('input[name="target_kind"][value="combo"]').click();
    expect(submit().disabled).toBe(true);
    edit("#target-sub-combo", "9", "change");
    expect(submit().disabled).toBe(false);
    submit().click();
    await vi.advanceTimersByTimeAsync(0);
    expect(fetchMock).toHaveBeenCalledWith(expect.stringContaining("/admin/api/combos/8/targets"), expect.objectContaining({ method: "POST", body: JSON.stringify({
      provider_id: "combo", account_id: null, model_row_id: null, sub_combo_id: 9, priority_order: 11,
    }) }));
  });

  it("drops pending work and picker state when the modal closes", async () => {
    type("model-300");
    button("Cancel").click();
    expect(vi.getTimerCount()).toBe(0);
    await showAddTarget(8);
    expect(rows()[0]?.value).toBe("1");
    expect(selected()).toBe("0 selected");
  });
});
