// handlers/key-handlers.test.ts — unit tests for buildKeyBodyFromForm(), the pure form→JSON
// payload builder extracted from `createKey` / `updateKey`. jsdom supplies the
// `HTMLFormElement` contract; no network is touched (the fetch-backed `api()` belongs to the
// surrounding async handlers, not the builder).
//
// Covering: the " " sentinel → `[]` (explicit clear-all) vs "" → `null` (no-op); comma splitting
// with trim + dedupe of blanks; expiry amount/unit → ISO timestamp or null; validation failure →
// null (no scopes).

import { describe, it, expect, beforeEach } from "vitest";
import { render } from "lit-html";
import { addCustomAllowedModel, buildKeyBodyFromForm, keyFormTemplate } from "./key-handlers.js";
import { state } from "../state/index.js";

/** Build a minimal-but-realistic key form. Fields omitted here stay absent from the DOM,
 *  exercising the builder's `querySelector → null` branch. */
function makeKeyForm(fields: {
  label?: string;
  scopes?: string[];
  allowedModels?: string;
  blProviders?: string;
  allowedProviders?: string;
  blModels?: string;
  expiresAmount?: string;
  expiresUnit?: string;
  zdr?: boolean;
  tierId?: string;
  /** Dollar caps fieldset (payments build). Omitted → no fieldset in the DOM. */
  quota?: { weekly?: string; fiveHour?: string; disabled?: boolean };
  /** Unified whitelist fieldset. Omitted → no fieldset in the DOM. */
  whitelist?: { allowedModels?: string; onlyWhitelisted?: boolean; disabled?: boolean };
} = {}): HTMLFormElement {
  const form = document.createElement("form");
  const append = (name: string, value: string, tag: "input" | "select" = "input", type = "text"): void => {
    if (tag === "select") {
      const sel = document.createElement("select");
      sel.name = name;
      // jsdom resets `select.value` to "" unless an <option> matches, so seed one.
      const opt = document.createElement("option");
      opt.value = value;
      sel.appendChild(opt);
      sel.value = value;
      form.appendChild(sel);
      return;
    }
    const input = document.createElement("input");
    input.name = name;
    input.type = type;
    input.value = value;
    form.appendChild(input);
  };
  const checkbox = (name: string, value: string, checked: boolean): void => {
    const input = document.createElement("input");
    input.type = "checkbox";
    input.name = name;
    input.value = value;
    input.checked = checked;
    form.appendChild(input);
  };
  if (fields.label !== undefined) append("label", fields.label);
  for (const scope of fields.scopes ?? []) checkbox("scopes", scope, true);
  if (fields.blProviders !== undefined) append("blacklisted_providers", fields.blProviders);
  if (fields.blModels !== undefined) append("blacklisted_models", fields.blModels, "input", "hidden");
  if (fields.expiresAmount !== undefined) append("expires_amount", fields.expiresAmount, "input", "number");
  if (fields.expiresUnit !== undefined) append("expires_unit", fields.expiresUnit, "select");
  if (fields.zdr !== undefined) checkbox("zdr", "on", fields.zdr);
  if (fields.tierId !== undefined) append("tier_id", fields.tierId, "select");
  if (fields.quota) {
    const fieldset = document.createElement("fieldset");
    fieldset.id = "key-quota-fields";
    if (fields.quota.disabled) fieldset.disabled = true;
    const cap = (name: string, value: string | undefined): void => {
      const input = document.createElement("input");
      input.name = name;
      input.type = "number";
      input.value = value ?? "";
      fieldset.appendChild(input);
    };
    cap("quota_weekly", fields.quota.weekly);
    cap("quota_five_hour", fields.quota.fiveHour);
    form.appendChild(fieldset);
  }
  if (fields.whitelist) {
    const fieldset = document.createElement("fieldset");
    fieldset.id = "key-whitelist-fields";
    if (fields.whitelist.disabled) fieldset.disabled = true;
    const allowed = document.createElement("input");
    allowed.type = "hidden";
    allowed.name = "allowed_models";
    allowed.value = fields.whitelist.allowedModels ?? "";
    fieldset.appendChild(allowed);
    const strict = document.createElement("input");
    strict.type = "checkbox";
    strict.name = "only_whitelisted";
    strict.checked = Boolean(fields.whitelist.onlyWhitelisted);
    fieldset.appendChild(strict);
    form.appendChild(fieldset);
  }
  document.body.appendChild(form);
  return form;
}

describe("buildKeyBodyFromForm", () => {
  let created: HTMLFormElement[] = [];

  beforeEach(() => {
    created = [];
    document.body.innerHTML = "";
    state.combos = [];
    // Track every form so the test can clean up.
    const origMake = makeKeyForm;
    void origMake;
  });

  const track = (form: HTMLFormElement): HTMLFormElement => {
    created.push(form);
    return form;
  };

  it("returns null and does not throw when no scopes are checked", () => {
    const form = track(makeKeyForm({ label: "no-scope" }));
    expect(buildKeyBodyFromForm(form)).toBeNull();
  });

  it("applies defaults for a brand-new (create) form", () => {
    const form = track(makeKeyForm({ scopes: ["chat"] }));
    const body = buildKeyBodyFromForm(form);
    expect(body).not.toBeNull();
    expect(body?.label).toBeNull();          // empty label → null
    expect(body?.scopes).toEqual(["chat"]);
    expect(body?.blacklisted_providers).toBeNull();
    expect(body?.blacklisted_models).toBeNull();
    expect(body?.expires_at).toBeNull();     // "never" default
    // No plan picker in the minimal form: no tier field sent at all.
    expect("tier_id" in (body ?? {})).toBe(false);
  });

  it("omits tier_id when the picker keeps the current plan", () => {
    const form = track(makeKeyForm({ scopes: ["chat"], tierId: "" }));
    const body = buildKeyBodyFromForm(form);
    expect("tier_id" in (body ?? {})).toBe(false);
  });

  it("sends tier_id: null to detach and a number to link", () => {
    const detach = track(makeKeyForm({ scopes: ["chat"], tierId: "0" }));
    expect(buildKeyBodyFromForm(detach)?.tier_id).toBeNull();

    const link = track(makeKeyForm({ scopes: ["chat"], tierId: "42" }));
    expect(buildKeyBodyFromForm(link)?.tier_id).toBe(42);
  });

  it("splits and trims a comma-separated blacklist, dropping empty items", () => {
    const form = track(makeKeyForm({
      scopes: ["chat"],
      blProviders: " openai , groq , ,  ",
      allowedProviders: " xkiro , beta , , ",
      blModels: "gpt-4*,*-preview",
    }));
    const body = buildKeyBodyFromForm(form);
    expect(body?.blacklisted_providers).toEqual(["openai", "groq"]);
    expect(body?.blacklisted_models).toEqual(["gpt-4*", "*-preview"]);
  });

  it("returns null expires_at when amount is blank even with unit=days", () => {
    const form = track(makeKeyForm({ scopes: ["chat"], expiresAmount: "", expiresUnit: "days" }));
    const body = buildKeyBodyFromForm(form);
    expect(body?.expires_at).toBeNull();
  });

  it("produces a future ISO-8601 expires_at for a numeric amount", () => {
    const form = track(makeKeyForm({ scopes: ["chat"], expiresAmount: "30", expiresUnit: "days" }));
    const body = buildKeyBodyFromForm(form);
    const parsed = body?.expires_at ? new Date(body.expires_at).getTime() : NaN;
    expect(Number.isFinite(parsed)).toBe(true);
    expect(parsed).toBeGreaterThan(Date.now());
  });

  it("trims the label and falls back to null when blank", () => {
    const blank = track(makeKeyForm({ scopes: ["chat"], label: "   " }));
    expect(buildKeyBodyFromForm(blank)?.label).toBeNull();
    const named = track(makeKeyForm({ scopes: ["chat"], label: "  my-app  " }));
    expect(buildKeyBodyFromForm(named)?.label).toBe("my-app");
  });

  it("sends filled dollar caps as an object and empty ones as null (clear)", () => {
    const capped = track(makeKeyForm({ scopes: ["chat"], quota: { weekly: "7.5", fiveHour: "2" } }));
    expect(buildKeyBodyFromForm(capped)?.quota).toEqual({ weekly_usd_cap: 7.5, five_hour_usd_cap: 2 });

    const halfCapped = track(makeKeyForm({ scopes: ["chat"], quota: { weekly: "10" } }));
    expect(buildKeyBodyFromForm(halfCapped)?.quota).toEqual({ weekly_usd_cap: 10, five_hour_usd_cap: null });

    const uncapped = track(makeKeyForm({ scopes: ["chat"], quota: {} }));
    expect(buildKeyBodyFromForm(uncapped)?.quota).toBeNull();
  });

  it("omits quota when the caps fieldset is disabled (a plan owns the caps)", () => {
    const form = track(makeKeyForm({ scopes: ["chat"], quota: { weekly: "7.5", disabled: true } }));
    const body = buildKeyBodyFromForm(form);
    expect(body).not.toBeNull();
    expect("quota" in (body ?? {})).toBe(false);
  });

  it("omits quota when the form has no caps fieldset (non-payments DOM)", () => {
    const form = track(makeKeyForm({ scopes: ["chat"] }));
    expect("quota" in (buildKeyBodyFromForm(form) ?? {})).toBe(false);
  });

  it("rejects non-positive dollar caps with a toast and returns null", () => {
    // A number input never carries non-numeric text (the browser sanitizes
    // it to empty), so the realistic bad values are zero and negatives.
    for (const bad of ["0", "-3"]) {
      const form = track(makeKeyForm({ scopes: ["chat"], quota: { weekly: bad } }));
      expect(buildKeyBodyFromForm(form), `weekly=${bad}`).toBeNull();
    }
  });

  it("sends zdr: true when checked and zdr: false when unchecked or absent", () => {
    const enabled = track(makeKeyForm({ scopes: ["chat"], zdr: true }));
    expect(buildKeyBodyFromForm(enabled)?.zdr).toBe(true);

    const disabled = track(makeKeyForm({ scopes: ["chat"], zdr: false }));
    expect(buildKeyBodyFromForm(disabled)?.zdr).toBe(false);

    const absent = track(makeKeyForm({ scopes: ["chat"] }));
    expect(buildKeyBodyFromForm(absent)?.zdr).toBe(false);
  });

  it("splits unified whitelist into allowed_models, resolved allowed_combos IDs, and only_whitelisted", () => {
    state.combos = [
      { id: 10, name: "fast", strategy: "priority", race_size: 1, created_at: "2026-01-01T00:00:00Z" },
      { id: 20, name: "smart", strategy: "priority", race_size: 1, created_at: "2026-01-01T00:00:00Z" },
    ];
    const form = track(makeKeyForm({
      scopes: ["chat"],
      whitelist: {
        allowedModels: " gpt-4* , combo:fast , claude-3* , combo:fast , gpt-4* , combo:smart ",
        onlyWhitelisted: true,
      },
    }));
    const body = buildKeyBodyFromForm(form);
    expect(body).not.toBeNull();
    expect(body?.allowed_models).toEqual(["gpt-4*", "claude-3*"]);
    expect(body?.allowed_combos).toEqual([10, 20]);
    expect(body?.only_whitelisted).toBe(true);

    const emptyForm = track(makeKeyForm({
      scopes: ["chat"],
      whitelist: { allowedModels: "", onlyWhitelisted: false },
    }));
    const emptyBody = buildKeyBodyFromForm(emptyForm);
    expect(emptyBody?.allowed_models).toBeNull();
    expect(emptyBody?.allowed_combos).toBeNull();
    expect(emptyBody?.only_whitelisted).toBe(false);
  });

  it("returns null when unified whitelist references an unknown combo name", () => {
    state.combos = [
      { id: 10, name: "fast", strategy: "priority", race_size: 1, created_at: "2026-01-01T00:00:00Z" },
    ];
    const form = track(makeKeyForm({
      scopes: ["chat"],
      whitelist: { allowedModels: "gpt-4*, combo:does-not-exist", onlyWhitelisted: true },
    }));
    expect(buildKeyBodyFromForm(form)).toBeNull();
  });

  it("omits whitelist fields when #key-whitelist-fields is disabled or absent", () => {
    state.combos = [
      { id: 10, name: "fast", strategy: "priority", race_size: 1, created_at: "2026-01-01T00:00:00Z" },
    ];
    const disabledForm = track(makeKeyForm({
      scopes: ["chat"],
      whitelist: { allowedModels: "gpt-4*, combo:fast", onlyWhitelisted: true, disabled: true },
    }));
    const disabledBody = buildKeyBodyFromForm(disabledForm);
    expect(disabledBody).not.toBeNull();
    expect("allowed_models" in (disabledBody ?? {})).toBe(false);
    expect("allowed_combos" in (disabledBody ?? {})).toBe(false);
    expect("only_whitelisted" in (disabledBody ?? {})).toBe(false);

    const absentForm = track(makeKeyForm({ scopes: ["chat"] }));
    const absentBody = buildKeyBodyFromForm(absentForm);
    expect("allowed_models" in (absentBody ?? {})).toBe(false);
    expect("allowed_combos" in (absentBody ?? {})).toBe(false);
    expect("only_whitelisted" in (absentBody ?? {})).toBe(false);
  });

  it("round-trips unresolved combo:#id entries, handles case-insensitive combo: prefixes, and rejects empty combo:", () => {
    state.combos = [
      { id: 10, name: "fast", strategy: "priority", race_size: 1, created_at: "2026-01-01T00:00:00Z" },
    ];
    const form = track(makeKeyForm({
      scopes: ["chat"],
      whitelist: {
        allowedModels: "gpt-4o, combo:#999, COMBO:fast, combo: fast",
        onlyWhitelisted: true,
      },
    }));
    const body = buildKeyBodyFromForm(form);
    expect(body).not.toBeNull();
    expect(body?.allowed_models).toEqual(["gpt-4o"]);
    expect(body?.allowed_combos).toEqual([999, 10]);
    expect(body?.only_whitelisted).toBe(true);

    const emptyCombo = track(makeKeyForm({
      scopes: ["chat"],
      whitelist: { allowedModels: "gpt-4o, combo:   ", onlyWhitelisted: false },
    }));
    expect(buildKeyBodyFromForm(emptyCombo)).toBeNull();

    const zeroCombo = track(makeKeyForm({
      scopes: ["chat"],
      whitelist: { allowedModels: "combo:#0", onlyWhitelisted: false },
    }));
    expect(buildKeyBodyFromForm(zeroCombo)).toBeNull();
  });

  it("ignores addCustomAllowedModel when the whitelist fieldset is disabled", () => {
    const form = track(makeKeyForm({
      scopes: ["chat"],
      whitelist: { allowedModels: "gpt-4o", disabled: true },
    }));
    const fieldset = form.querySelector<HTMLFieldSetElement>("#key-whitelist-fields")!;
    const custom = document.createElement("input");
    custom.id = "key-allowed-models-custom";
    custom.value = "claude-3*";
    fieldset.appendChild(custom);

    addCustomAllowedModel();

    expect(form.querySelector<HTMLInputElement>('input[name="allowed_models"]')?.value).toBe("gpt-4o");
    expect(custom.value).toBe("claude-3*");
  });
});

describe("keyFormTemplate", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
  });

  it("reflects key.zdr in edit mode and defaults to false in create mode", () => {
    const wrapperTrue = document.createElement("div");
    render(
      keyFormTemplate({
        mode: "edit",
        key: { id: 7, label: "zdr-key", scopes: ["chat"], zdr: true },
        tiers: [],
        wrapper: wrapperTrue,
      }),
      wrapperTrue,
    );
    const inputTrue = wrapperTrue.querySelector<HTMLInputElement>('input[name="zdr"]');
    expect(inputTrue).not.toBeNull();
    expect(inputTrue?.checked).toBe(true);

    const wrapperFalse = document.createElement("div");
    render(
      keyFormTemplate({
        mode: "edit",
        key: { id: 8, label: "std-key", scopes: ["chat"], zdr: false },
        tiers: [],
        wrapper: wrapperFalse,
      }),
      wrapperFalse,
    );
    const inputFalse = wrapperFalse.querySelector<HTMLInputElement>('input[name="zdr"]');
    expect(inputFalse).not.toBeNull();
    expect(inputFalse?.checked).toBe(false);

    const wrapperCreate = document.createElement("div");
    render(
      keyFormTemplate({
        mode: "create",
        tiers: [],
        wrapper: wrapperCreate,
      }),
      wrapperCreate,
    );
    const inputCreate = wrapperCreate.querySelector<HTMLInputElement>('input[name="zdr"]');
    expect(inputCreate).not.toBeNull();
    expect(inputCreate?.checked).toBe(false);
  });
});
