// views/combos-model-drop.test.ts — tests for dragging a provider model into a combo.
import { describe, it, expect, vi, beforeEach } from "vitest";
import { mountCombos } from "./combos.js";
import { setDraggedModel, MODEL_DRAG_MIME } from "../lib/drag-model.js";
import { api } from "../state/api.js";
import { state } from "../state/index.js";

vi.mock("../state/api.js", () => ({
  api: vi.fn(),
}));

describe("drag and drop model from provider into combo", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    setDraggedModel(null);
    state.accounts = [];
    state.comboTestResults = {};
    document.body.innerHTML = "";
  });

  it("adds dropped model and reorders it before/after the target row", async () => {
    const apiMock = vi.mocked(api);
    const combo = { id: 7, name: "test-combo", strategy: "fallback", priority_mode: "priority", cooldown_mode: "flat", cooldown_base_secs: 60 };
    const initialTargets = [
      { id: 101, combo_id: 7, provider_id: "openai", account_id: null, model_row_id: 10, sub_combo_id: null, priority_order: 1, weight: 1, active: true, model_id: "gpt-4o", model_display_name: "GPT-4o", in_cooldown: false, cooldown_until: null, cooldown_reason: null, context_length: null, max_output_tokens: null, provider_active: true, sub_combo_name: null },
      { id: 102, combo_id: 7, provider_id: "anthropic", account_id: null, model_row_id: 11, sub_combo_id: null, priority_order: 2, weight: 1, active: true, model_id: "claude-3.5", model_display_name: "Claude 3.5", in_cooldown: false, cooldown_until: null, cooldown_reason: null, context_length: null, max_output_tokens: null, provider_active: true, sub_combo_name: null },
    ];

    apiMock.mockImplementation(async (path: string, opts?: RequestInit) => {
      if (path === "/combos/7" && !opts) return combo;
      if (path === "/combos/7/targets" && !opts) return initialTargets;
      if (path === "/combos/7/targets" && opts?.method === "POST") return { id: 103 };
      if (path === "/combos/7/targets/reorder" && opts?.method === "POST") return { ok: true };
      return [];
    });

    const container = document.createElement("div");
    document.body.appendChild(container);
    const cleanup = await mountCombos({ detailId: 7 }, container);

    const rows = container.querySelectorAll<HTMLTableRowElement>("tr.combo-target-card-row");
    expect(rows.length).toBe(2);

    const secondRow = rows[1]!;
    vi.spyOn(secondRow, "getBoundingClientRect").mockReturnValue({
      top: 100,
      height: 40,
      bottom: 140,
      left: 0,
      right: 500,
      width: 500,
      x: 0,
      y: 100,
      toJSON: () => ({}),
    });

    setDraggedModel({
      provider_id: "minimax",
      model_row_id: 55,
      model_id: "MiniMax-M3",
      display_name: "MiniMax M3",
    });

    const dataTransfer = {
      types: [MODEL_DRAG_MIME],
      dropEffect: "none",
      getData: (type: string) => type === MODEL_DRAG_MIME
        ? JSON.stringify({ provider_id: "minimax", model_row_id: 55, model_id: "MiniMax-M3", display_name: "MiniMax M3" })
        : "",
    };

    const dragOverEvent = new Event("dragover", { bubbles: true, cancelable: true }) as unknown as DragEvent;
    Object.defineProperty(dragOverEvent, "clientY", { value: 105 });
    Object.defineProperty(dragOverEvent, "dataTransfer", { value: dataTransfer });
    secondRow.dispatchEvent(dragOverEvent);
    expect(secondRow.getAttribute("data-model-drop-pos")).toBe("before");

    const dropEvent = new Event("drop", { bubbles: true, cancelable: true }) as unknown as DragEvent;
    Object.defineProperty(dropEvent, "clientY", { value: 105 });
    Object.defineProperty(dropEvent, "dataTransfer", { value: dataTransfer });
    secondRow.dispatchEvent(dropEvent);

    await vi.waitFor(() => {
      expect(apiMock).toHaveBeenCalledWith("/combos/7/targets", expect.objectContaining({ method: "POST" }));
      expect(apiMock).toHaveBeenCalledWith("/combos/7/targets/reorder", {
        method: "POST",
        body: JSON.stringify({ target_ids: [101, 103, 102] }),
      });
    });

    if (typeof cleanup === "function") cleanup();
  });
});
