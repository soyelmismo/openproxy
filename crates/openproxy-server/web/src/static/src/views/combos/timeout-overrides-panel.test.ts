// views/combos/timeout-overrides-panel.test.ts — DOM wiring for the per-combo
// phased timeout editor: hydration from the combo detail payload, explicit
// Save, blank inheritance, the 1..3,600,000 ms band, reset-to-null, and the
// fail-closed error state when the stored value cannot be understood.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "lit-html";
import {
  _resetTimeoutOverridesPanelForTests,
  loadComboTimeoutOverrides,
  reloadComboTimeoutOverrides,
  renderTimeoutOverridesPanel,
} from "./timeout-overrides-panel.js";
import * as apiModule from "../../state/api.js";
import * as reactiveModule from "../../state/reactive.js";
import * as toastModule from "../../components/toast.js";
import { t } from "../../i18n/index.js";
import { MAX_TIMEOUT_MS } from "./timeout-overrides-draft.js";

const COMBO_ID = 7;

let container: HTMLElement;
let apiSpy: ReturnType<typeof vi.spyOn>;
let toastSpy: ReturnType<typeof vi.spyOn>;

function rerender(): void {
  render(renderTimeoutOverridesPanel(COMBO_ID), container);
}

function field(name: string): HTMLInputElement {
  const el = container.querySelector<HTMLInputElement>(`input[data-field="${name}"]`);
  if (!el) throw new Error(`missing ${name} input`);
  return el;
}

function setField(name: string, value: string): void {
  const el = field(name);
  el.value = value;
  el.dispatchEvent(new Event("input", { bubbles: true }));
}

function button(action: string): HTMLButtonElement {
  const el = container.querySelector<HTMLButtonElement>(`[data-action="${action}"]`);
  if (!el) throw new Error(`missing ${action} button`);
  return el;
}

async function flush(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 0));
  await new Promise((resolve) => setTimeout(resolve, 0));
}

function patchCalls(): { path: string; body: Record<string, unknown> }[] {
  return apiSpy.mock.calls
    .filter((call: unknown[]) => {
      const init = call[1] as { method?: string } | undefined;
      return init?.method === "PATCH";
    })
    .map((call: unknown[]) => {
      const init = call[1] as { body?: string } | undefined;
      return {
        path: String(call[0]),
        body: JSON.parse(init?.body ?? "{}") as Record<string, unknown>,
      };
    });
}

function hydrate(overrides: unknown): void {
  loadComboTimeoutOverrides({ id: COMBO_ID, timeout_overrides: overrides });
}

describe("combo timeout overrides panel", () => {
  beforeEach(() => {
    _resetTimeoutOverridesPanelForTests();
    document.body.innerHTML = "";
    container = document.createElement("div");
    document.body.appendChild(container);
    apiSpy = vi.spyOn(apiModule, "api").mockResolvedValue({});
    toastSpy = vi.spyOn(toastModule, "showToast").mockReturnValue(undefined);
    vi.spyOn(reactiveModule, "requestUpdate").mockImplementation(rerender);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    document.body.innerHTML = "";
  });

  it("shows a loading skeleton until the combo detail load hydrates it", () => {
    rerender();
    expect(container.querySelector(".combo-timeout-panel.is-loading")).not.toBeNull();
    expect(container.querySelector("input[data-field]")).toBeNull();
    expect(apiSpy).not.toHaveBeenCalled();
  });

  it("hydrates all six phases from the combo payload without a second read", () => {
    hydrate({
      connect_ms: 5_000,
      request_send_ms: 30_000,
      ttft_ms: 45_000,
      idle_chunk_ms: 20_000,
      total_ms: 120_000,
      rotation_budget_ms: 90_000,
    });

    expect(apiSpy).not.toHaveBeenCalled();
    expect(field("connect_ms").value).toBe("5000");
    expect(field("ttft_ms").value).toBe("45000");
    expect(field("total_ms").value).toBe("120000");
    expect(field("rotation_budget_ms").value).toBe("90000");
    expect(container.textContent).toContain(t("combos.detail.timeouts"));
  });

  it("starts blank when the combo has no overrides", () => {
    hydrate(null);
    for (const name of [
      "connect_ms",
      "request_send_ms",
      "ttft_ms",
      "idle_chunk_ms",
      "total_ms",
      "rotation_budget_ms",
    ]) {
      expect(field(name).value).toBe("");
    }
  });

  it("PATCHes only the phases the operator set, replacing the object", async () => {
    hydrate({ connect_ms: 5_000, idle_chunk_ms: 20_000 });

    setField("ttft_ms", "40000");
    setField("idle_chunk_ms", "");
    button("save-timeouts").click();
    await flush();

    const patches = patchCalls();
    expect(patches).toHaveLength(1);
    expect(patches[0]?.path).toBe(`/combos/${COMBO_ID}`);
    expect(patches[0]?.body).toEqual({
      timeout_overrides: { connect_ms: 5_000, ttft_ms: 40_000 },
    });
    expect(toastSpy).toHaveBeenCalledWith(t("combos.detail.timeouts.saved"), "success");
  });

  it("PATCHes null when every field is blank (explicit reset)", async () => {
    hydrate({ ttft_ms: 45_000, total_ms: 120_000 });

    setField("ttft_ms", "");
    setField("total_ms", "");
    button("save-timeouts").click();
    await flush();

    expect(patchCalls()[0]?.body).toEqual({ timeout_overrides: null });
    expect(toastSpy).toHaveBeenCalledWith(t("combos.detail.timeouts.reset"), "success");
  });

  it("Clear empties the draft locally and the next Save persists the reset", async () => {
    hydrate({ connect_ms: 5_000, rotation_budget_ms: 90_000 });

    button("clear-timeouts").click();
    expect(field("connect_ms").value).toBe("");
    expect(field("rotation_budget_ms").value).toBe("");
    expect(patchCalls()).toHaveLength(0);

    button("save-timeouts").click();
    await flush();
    expect(patchCalls()[0]?.body).toEqual({ timeout_overrides: null });
  });

  it("blocks the PATCH and marks the field outside the 1..3,600,000 ms band", async () => {
    hydrate(null);

    for (const invalid of ["0", "-1", "1.5", "abc", "3600001"]) {
      setField("connect_ms", invalid);
      button("save-timeouts").click();
      await flush();

      expect(patchCalls()).toHaveLength(0);
      expect(field("connect_ms").getAttribute("aria-invalid")).toBe("true");
      expect(container.querySelector(".combo-timeout-errors")?.getAttribute("role")).toBe(
        "alert",
      );
    }

    setField("connect_ms", String(MAX_TIMEOUT_MS));
    expect(field("connect_ms").getAttribute("aria-invalid")).toBe("false");
    button("save-timeouts").click();
    await flush();
    expect(patchCalls()[0]?.body).toEqual({
      timeout_overrides: { connect_ms: MAX_TIMEOUT_MS },
    });
  });

  it("renders no editable fields for a stored value it cannot understand, then retries", async () => {
    hydrate({ ttft_ms: 1_000, connect_secs: 5 });
    expect(container.querySelector(".combo-timeout-panel.is-error")).not.toBeNull();
    expect(container.querySelector("input[data-field]")).toBeNull();
    expect(container.querySelector('[data-action="save-timeouts"]')).toBeNull();
    expect(patchCalls()).toHaveLength(0);
    expect(container.textContent).toContain(
      t("combos.detail.timeouts.load_error", { message: "invalid timeout_overrides response" }),
    );

    apiSpy.mockResolvedValue({ id: COMBO_ID, timeout_overrides: { total_ms: 60_000 } });
    button("retry-timeouts").click();
    await flush();

    expect(apiSpy.mock.calls[0]?.[0]).toBe(`/combos/${COMBO_ID}`);
    expect(container.querySelector(".combo-timeout-panel.is-error")).toBeNull();
    expect(field("total_ms").value).toBe("60000");
  });

  it("reports a failed retry read without inventing overrides", async () => {
    hydrate({ connect_ms: "nope" });
    apiSpy.mockRejectedValue(new Error("503: unavailable"));

    await reloadComboTimeoutOverrides(COMBO_ID);

    expect(container.querySelector(".combo-timeout-panel.is-error")).not.toBeNull();
    expect(container.textContent).toContain(
      t("combos.detail.timeouts.load_error", { message: "503: unavailable" }),
    );
    expect(container.querySelector("input[data-field]")).toBeNull();
  });

  it("keeps the edited draft visible when the PATCH fails", async () => {
    hydrate({ ttft_ms: 45_000 });
    apiSpy.mockRejectedValue(new Error("500: boom"));

    setField("ttft_ms", "50000");
    button("save-timeouts").click();
    await flush();

    expect(field("ttft_ms").value).toBe("50000");
    expect(field("ttft_ms").disabled).toBe(false);
    expect(container.querySelector(".combo-timeout-error")?.textContent).toContain(
      t("combos.detail.timeouts.save_error", { message: "500: boom" }),
    );
    expect(toastSpy).toHaveBeenCalledWith(
      t("combos.detail.timeouts.save_error", { message: "500: boom" }),
      "error",
    );
  });
});
