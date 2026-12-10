import { describe, it, expect, beforeEach } from "vitest";
import { state } from "../state/index.js";
import {
  openModelPickerModal,
  closeModelPickerModal,
  clearModelPicker,
  toggleModelPicker,
  onFilterChange,
  loadMorePickerItems,
  getCurrentAllowedModels,
  getCurrentAllowedCombos,
  renderAllowedModelsChips,
  removeModelFromKey,
} from "./model-picker.js";
import type { Combo } from "../lib/types/combos.js";
import type { Model, Provider } from "../lib/types/api.js";

function makeCombo(id: number, name: string, strategy: Combo["strategy"]): Combo {
  return {
    id,
    name,
    strategy,
    race_size: 1,
    created_at: "2026-01-01T00:00:00Z",
  };
}

function makeModel(index: number): Model {
  return {
    row_id: index,
    provider_id: index % 2 === 0 ? "provider-a" : "provider-b",
    model_id: `provider-a/gpt-${index}`,
    display_name: null,
    target_format: "openai",
    discovered_at: "2026-01-01T00:00:00Z",
    expires_at: null,
    timeout_overrides_json: null,
    active: true,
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
  };
}

function makeProvider(id: string, name: string): Provider {
  return {
    id,
    name,
    base_url: `https://${id}.example.com`,
    auth_type: "bearer",
    format: "openai",
    extra_headers_json: null,
    auto_activate_keyword: null,
    active: true,
    created_at: "2026-01-01T00:00:00Z",
    use_proxies: false,
    current_proxy_id: null,
    proxy_rotation_errors: "",
    proxy_rotation_mode: "round_robin",
  };
}

describe("model-picker component", () => {
  beforeEach(() => {
    document.body.innerHTML = `
      <div id="modal-root"></div>
      <div id="model-picker-display"></div>
      <div id="blacklisted-models-display"></div>
      <div id="allowed-combos-display"></div>
      <input type="hidden" name="allowed_models" value="">
      <input type="hidden" name="blacklisted_models" value="">
      <input type="hidden" name="allowed_combos" value="">
    `;

    // Seed test combos and models
    state.combos = [
      makeCombo(1, "fast-smart", "priority"),
      makeCombo(2, "fallback-all", "round_robin"),
    ];

    const testModels: Model[] = [];
    for (let i = 1; i <= 120; i++) {
      testModels.push(makeModel(i));
    }
    state.models = testModels;
    state.providers = [
      makeProvider("provider-a", "Provider A"),
      makeProvider("provider-b", "Provider B"),
    ];
  });

  it("includes combos as 'combo:<name>' in allowed_models picker", () => {
    openModelPickerModal("allowed_models");
    const list = document.getElementById("model-picker-list");
    expect(list).not.toBeNull();

    // Combos should be rendered with virtual id combo:fast-smart and combo:fallback-all
    const rows = list!.querySelectorAll(".model-picker-row");
    expect(rows.length).toBe(50); // Default PAGE_SIZE windowing

    const text = list!.textContent || "";
    expect(text).toContain("combo:fast-smart");
    expect(text).toContain("combo:fallback-all");

    // Check remaining count button exists
    expect(text).toContain("Load more");
  });

  it("paginates items in batches of 50 to avoid DOM lag", () => {
    openModelPickerModal("allowed_models");
    const list = document.getElementById("model-picker-list");
    let rows = list!.querySelectorAll(".model-picker-row");
    expect(rows.length).toBe(50);

    loadMorePickerItems();
    rows = list!.querySelectorAll(".model-picker-row");
    expect(rows.length).toBe(100);

    loadMorePickerItems();
    rows = list!.querySelectorAll(".model-picker-row");
    // 120 models + 2 combos = 122 total items
    expect(rows.length).toBe(122);
    expect(list!.textContent).not.toContain("Load more");
  });

  it("filters by combo provider when 'combo' is selected in provider dropdown", () => {
    openModelPickerModal("allowed_models");
    const provSelect = document.getElementById("model-picker-provider") as HTMLSelectElement;
    expect(provSelect).not.toBeNull();

    provSelect.value = "combo";
    onFilterChange();

    const list = document.getElementById("model-picker-list");
    const rows = list!.querySelectorAll(".model-picker-row");
    expect(rows.length).toBe(2);
    expect(list!.textContent).toContain("combo:fast-smart");
    expect(list!.textContent).toContain("combo:fallback-all");
    expect(list!.textContent).not.toContain("provider-a/gpt-");
  });

  it("filters by search term across model id, combo name and combo virtual prefix", () => {
    openModelPickerModal("allowed_models");
    const searchInput = document.getElementById("model-picker-search") as HTMLInputElement;

    searchInput.value = "fast-smart";
    onFilterChange();

    const list = document.getElementById("model-picker-list");
    const rows = list!.querySelectorAll(".model-picker-row");
    expect(rows.length).toBe(1);
    expect(list!.textContent).toContain("combo:fast-smart");

    // Search model by number
    searchInput.value = "gpt-42";
    onFilterChange();
    const rowsGpt = list!.querySelectorAll(".model-picker-row");
    expect(rowsGpt.length).toBe(1);
    expect(list!.textContent).toContain("provider-a/gpt-42");
  });

  it("toggles and saves selected combo in allowed_models hidden input", () => {
    openModelPickerModal("allowed_models");
    toggleModelPicker("combo:fast-smart", { target: { checked: true } } as any);
    closeModelPickerModal();

    const hidden = document.querySelector('input[name="allowed_models"]') as HTMLInputElement;
    expect(hidden.value).toBe("combo:fast-smart");
    expect(getCurrentAllowedModels()).toEqual(["combo:fast-smart"]);
  });

  it("handles allowed_combos target correctly without virtual prefixes", () => {
    openModelPickerModal("allowed_combos");
    const list = document.getElementById("model-picker-list");
    const rows = list!.querySelectorAll(".model-picker-row");
    expect(rows.length).toBe(2);

    toggleModelPicker("1", { target: { checked: true } } as any);
    closeModelPickerModal();

    const hidden = document.querySelector('input[name="allowed_combos"]') as HTMLInputElement;
    expect(hidden.value).toBe("1");
    expect(getCurrentAllowedCombos()).toEqual([1]);
  });

  it("shows unified title when opening allowed_models modal", () => {
    openModelPickerModal("allowed_models");
    const heading = document.querySelector("#model-picker-modal h2");
    expect(heading?.textContent).toBe("Select Allowed Models & Combos");
  });

  it("renders 'all models & combos' when allowed_models is empty", () => {
    renderAllowedModelsChips();
    const display = document.getElementById("model-picker-display");
    expect(display?.textContent).toContain("all models & combos");
    expect(display?.textContent).toContain("Pick models & combos");
    expect(display?.querySelectorAll(".model-chip").length).toBe(0);
  });

  it("renders 'none' when allowed_models is explicitly empty array (' ')", () => {
    const hidden = document.querySelector('input[name="allowed_models"]') as HTMLInputElement;
    hidden.value = " ";
    renderAllowedModelsChips();
    const display = document.getElementById("model-picker-display");
    expect(display?.textContent).toContain("none");
    expect(display?.textContent).toContain("Pick models & combos");
  });

  it("renders chips for a mix of model and combo:fast-smart", () => {
    const hidden = document.querySelector('input[name="allowed_models"]') as HTMLInputElement;
    hidden.value = "provider-a/gpt-1,combo:fast-smart";
    renderAllowedModelsChips();

    const display = document.getElementById("model-picker-display");
    const chips = Array.from(display?.querySelectorAll(".model-chip") || []).map((el) => el.textContent?.trim());
    expect(chips.length).toBe(2);
    expect(chips[0]).toContain("provider-a/gpt-1");
    expect(chips[1]).toContain("combo:fast-smart");
    expect(display?.textContent).toContain("Pick models & combos");
  });

  it("removes chips with removeModelFromKey and resets hidden.value to '' when last chip is removed", () => {
    const hidden = document.querySelector('input[name="allowed_models"]') as HTMLInputElement;
    hidden.value = "provider-a/gpt-1,combo:fast-smart";
    renderAllowedModelsChips();

    removeModelFromKey("provider-a/gpt-1", "allowed_models");
    expect(hidden.value).toBe("combo:fast-smart");
    expect(getCurrentAllowedModels()).toEqual(["combo:fast-smart"]);

    removeModelFromKey("combo:fast-smart", "allowed_models");
    expect(hidden.value).toBe("");
    expect(getCurrentAllowedModels()).toBeNull();

    const display = document.getElementById("model-picker-display");
    expect(display?.textContent).toContain("all models & combos");
  });

  it("clears allowed_models to '' via clearModelPicker and keeps '' on close", () => {
    const hidden = document.querySelector('input[name="allowed_models"]') as HTMLInputElement;
    hidden.value = "provider-a/gpt-1,combo:fast-smart";

    openModelPickerModal("allowed_models");
    clearModelPicker();
    expect(hidden.value).toBe("");

    closeModelPickerModal();
    expect(hidden.value).toBe("");
    expect(getCurrentAllowedModels()).toBeNull();
    const display = document.getElementById("model-picker-display");
    expect(display?.textContent).toContain("all models & combos");
  });
});
