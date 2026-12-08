import { afterEach, describe, expect, it, vi } from "vitest";
import { html } from "lit-html";
import { api } from "../../state/api.js";
import { state } from "../../state/index.js";
import { mountView } from "../../state/reactive.js";
import type { Account, ComboTargetWithModel } from "../../lib/types/api.js";
import { testSelectedComboTarget } from "./combo-actions.js";
import { renderTargetRow, type ComboTargetRowDeps } from "./combo-target-row.js";

vi.mock("../../state/api.js", () => ({ api: vi.fn() }));

let cleanup: (() => void) | undefined;
afterEach(() => {
  document.querySelector<HTMLButtonElement>(".target-accounts-dropdown.open button")?.click();
  cleanup?.();
  document.body.replaceChildren();
  state.accounts = [];
  state.comboTestResults = {};
  vi.resetAllMocks();
});

function openSelector(selected_accounts: number[] | null) {
  state.accounts = [1, 2, 3].map((id) => ({ id, provider_id: "p", label: `Account ${id}` }) as Account);
  const target: ComboTargetWithModel = {
    id: 10, combo_id: 7, provider_id: "p", account_id: null, model_row_id: 20,
    sub_combo_id: null, sub_combo_name: null, model_id: "model-x", model_display_name: null,
    priority_order: 1, active: true, provider_active: true, in_cooldown: false,
    cooldown_until: null, cooldown_reason: null, context_length: null, max_output_tokens: null,
    selected_accounts,
  };
  const container = document.createElement("div");
  document.body.append(container);
  const deps = {
    getDetailComboId: () => 7, getDetailCombo: () => null,
  } as ComboTargetRowDeps;
  cleanup = mountView(container, () => html`<table><tbody>${renderTargetRow(target, false, deps)}</tbody></table>`);
  container.querySelector<HTMLButtonElement>(".target-accounts-btn")?.click();
  return { container, target };
}

async function readBoxes(container: HTMLElement): Promise<HTMLInputElement[]> {
  return vi.waitFor(() => {
    const boxes = Array.from(container.querySelectorAll<HTMLInputElement>(".target-accounts-menu input"));
    expect(boxes).toHaveLength(4);
    return boxes;
  });
}

describe("combo target account selector", () => {
  it("never converts a deselection to unrestricted when an old ID is hidden", async () => {
    const { container, target } = openSelector([1, 2, 3, 99]);
    const [, first] = await readBoxes(container);
    first!.click();
    await vi.waitFor(() => {
      expect(api).toHaveBeenCalledWith("/combos/7/targets/10", {
        method: "PATCH", body: JSON.stringify({ selected_accounts: [2, 3, 99] }),
      });
      expect(target.selected_accounts).toEqual([2, 3, 99]);
      expect(first!.checked).toBe(false);
    });
  });

  it("serializes changes per target and restores a rejected checkbox", async () => {
    let rejectSave: (reason: Error) => void = () => {};
    vi.mocked(api).mockImplementationOnce(() => new Promise((_resolve, reject) => { rejectSave = reject; }));
    const { container, target } = openSelector(null);
    const [, first, second] = await readBoxes(container);
    first!.click();
    await vi.waitFor(() => expect(second!.disabled).toBe(true));
    second!.click();
    expect(api).toHaveBeenCalledTimes(1);
    rejectSave(new Error("save rejected"));
    await vi.waitFor(() => {
      expect(second!.disabled).toBe(false);
      expect(first!.checked).toBe(true);
      expect(target.selected_accounts).toBeNull();
    });
  });

  it("tests the combo target, not the model's unrestricted default", async () => {
    vi.mocked(api).mockResolvedValueOnce([]);
    expect(await testSelectedComboTarget(7, 10)).toMatchObject({ target_id: 10, skipped: true });
    expect(api).toHaveBeenCalledWith("/combos/7/test-all?target_id=10", { method: "POST" });
  });
});
