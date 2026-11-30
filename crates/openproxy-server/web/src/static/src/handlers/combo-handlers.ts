// handlers/combo-handlers.ts — combo CRUD: create, delete, race size, test-all and
// priority/cooldown settings. Target-specific actions live in combo-target-handlers.ts.
// Per spec §3 + §13.8 nothing is attached to `window.*`.
//
// Migrated to lit-html: the create-combo modal renders into a wrapper `<div>` under `#modal-root`
// via `render()`, and every `data-action` became a direct `@click` / `@submit` / `@change`
// handler. lit-html auto-escapes the combo id / labels, so `escapeHtml` / `escapeAttr` are gone.

import { state } from "../state/index.js";
import { api } from "../state/api.js";
import { html, render, type TemplateResult } from "lit-html";
import type { Combo, CreateComboInput, PriorityMode, CooldownMode } from "../lib/types/api.js";
import type { PricingSchedule } from "../lib/pricing-schedule.js";
import { requestUpdate } from "../state/reactive.js";
import { showToast } from "../components/toast.js";
import { ensureModalRoot, showApiError } from "../lib/ui-utils.js";
import { showConfirm } from "../lib/show-confirm.js";
import { mutateAndRefresh } from "../lib/mutate.js";
import { beginButtonBusy, resolveBusyButton } from "../lib/button-busy.js";

import { PRIORITY_MODE_TOOLTIPS, PRIORITY_MODE_LABELS, COOLDOWN_MODE_TOOLTIPS } from "../lib/constants.js";

export const PARAM_TOOLTIPS = {
  exploration_rate: "Probability (0.0–1.0) of trying a different target instead of the best-known one. 0.1 = 10% exploration. The exploration is priority-weighted: targets positioned first in the combo (lower priority order) are more likely to be explored, respecting the operator's intent that earlier = preferred for speed/intelligence, later = fallback with less desired concurrency. Higher exploration rates discover alternatives faster but may pick suboptimal targets.",
  base_secs: "Initial cooldown duration in seconds. For exponential mode, this is multiplied by factor^(failures-1).",
  factor: "Multiplier applied to the cooldown after each failure. 2 = doubling. The cooldown grows as base × factor^(failures-1).",
  max_secs: "Maximum cooldown duration in seconds. The exponential growth is capped at this value to prevent permanently parking a target.",
  window_secs: "How far back to look at usage data for the selection algorithm. 3600 = 1 hour.",
  weight: "Relative weight for weighted random selection. Higher = more likely to be selected. Default 1.",
} as const;

const COOLDOWN_MODE_LABELS = {
  flat: "Flat",
  exponential: "Exponential",
  none: "Disabled (None)",
} satisfies Record<CooldownMode, string>;

/** Render the priority-mode `<option>`s with `value` preselected. */
export function priorityModeOptions(selected: PriorityMode): TemplateResult {
  const modes: PriorityMode[] = ["strict", "lkgp", "weighted", "least_used", "p2c", "decision"];
  return html`${modes.map((m) => html`<option value=${m} ?selected=${m === selected}>${PRIORITY_MODE_LABELS[m]}</option>`)}`;
}

/** Render the cooldown-mode `<option>`s with `value` preselected. */
export function cooldownModeOptions(
  selected: CooldownMode,
  labels: Record<CooldownMode, string> = COOLDOWN_MODE_LABELS,
): TemplateResult {
  const modes: CooldownMode[] = ["flat", "exponential", "none"];
  return html`${modes.map((m) => html`<option value=${m} ?selected=${m === selected}>${labels[m]}</option>`)}`;
}

function createComboTemplate(wrapper: HTMLElement): TemplateResult {
  return html`
    <div class="modal-bg" id="create-combo-modal"
         @click=${(e: Event) => { if (e.target === e.currentTarget) wrapper.remove(); }}>
      <div class="modal">
        <div class="modal-header">
          <h2>New combo</h2>
          <button type="button" class="close-btn" @click=${() => wrapper.remove()} aria-label="Close">&times;</button>
        </div>
        <form @submit=${(e: Event) => { e.preventDefault(); void createCombo(e, wrapper); }}>
          <div class="modal-body">
            <div class="field"><label for="combo-name">Name</label><input id="combo-name" name="name" type="text" required></div>
            <div class="field">
              <label for="combo-strategy">Strategy</label>
              <select id="combo-strategy" name="strategy">
                <option value="priority">priority</option>
                <option value="round_robin">round_robin</option>
                <option value="shuffle">shuffle</option>
              </select>
            </div>
            <div class="field"><label for="combo-race-size">Race size</label><input id="combo-race-size" name="race_size" type="number" min="1" max="8" value="1"></div>
            <div class="field">
              <label style="display:inline-flex;align-items:center;gap:6px;cursor:pointer;">
                <input id="combo-predictive-rl" name="preventive_rate_limit" type="checkbox">
                <span>Preventive Rate Limit (Predict 429s)</span>
              </label>
            </div>
            <div class="field">
              <label style="display:inline-flex;align-items:center;gap:6px;cursor:pointer;">
                <input id="combo-sanitize-response" name="sanitize_response" type="checkbox">
                <span>Sanitize Responses (Rewrite model)</span>
              </label>
            </div>
            <div class="field" style="margin-left: 20px;">
              <label style="display:inline-flex;align-items:center;gap:6px;cursor:pointer;">
                <input id="combo-purge-reasoning" name="purge_reasoning" type="checkbox">
                <span>Purge Reasoning (Strip internal thinking/reasoning)</span>
              </label>
            </div>
            <div class="field">
              <label for="combo-priority-mode"><abbr title=${PRIORITY_MODE_TOOLTIPS.strict}>Priority mode</abbr></label>
              <select id="combo-priority-mode" name="priority_mode" @change=${() => onCreatePriorityModeChange()}>
                ${priorityModeOptions("strict")}
              </select>
            </div>
            <div class="field" id="create-lkgp-fields" style="display: none;">
              <label for="combo-lkgp-rate"><abbr title=${PARAM_TOOLTIPS.exploration_rate}>Exploration Rate (0.0–1.0)</abbr></label>
              <input id="combo-lkgp-rate" name="lkgp_exploration_rate" type="number" min="0" max="1" step="0.05" value="0.1">
            </div>
            <div class="field" id="create-window-fields" style="display: none;">
              <label for="combo-window"><abbr title=${PARAM_TOOLTIPS.window_secs}>Window (s)</abbr></label>
              <input id="combo-window" name="selection_window_secs" type="number" min="1" value="3600">
            </div>
            <div class="field" id="create-decision-fields" style="display: none;">
              <label for="combo-decision-model"><abbr title="System One model for semantic prompt classification">Decision Model</abbr></label>
              <input id="combo-decision-model" name="decision_model" type="text" placeholder="jev-latest">
              <label for="combo-decision-timeout" style="margin-top: 8px;"><abbr title="Classification timeout in milliseconds">Decision Timeout (ms)</abbr></label>
              <input id="combo-decision-timeout" name="decision_timeout_ms" type="number" min="10" placeholder="150">
            </div>
            <div class="field">
              <label for="combo-cooldown-mode"><abbr title=${COOLDOWN_MODE_TOOLTIPS.flat}>Cooldown mode</abbr></label>
              <select id="combo-cooldown-mode" name="cooldown_mode" @change=${() => onCreateCooldownModeChange()}>
                ${cooldownModeOptions("flat")}
              </select>
            </div>
            <div id="create-cooldown-fields" style="display: none;">
              <div class="field">
                <label for="combo-cd-base"><abbr title=${PARAM_TOOLTIPS.base_secs}>Base (s)</abbr></label>
                <input id="combo-cd-base" name="cooldown_base_secs" type="number" min="1" value="60">
              </div>
              <div class="field">
                <label for="combo-cd-factor"><abbr title=${PARAM_TOOLTIPS.factor}>Factor</abbr></label>
                <input id="combo-cd-factor" name="cooldown_factor" type="number" min="2" value="2">
              </div>
              <div class="field">
                <label for="combo-cd-max"><abbr title=${PARAM_TOOLTIPS.max_secs}>Max (s)</abbr></label>
                <input id="combo-cd-max" name="cooldown_max_secs" type="number" min="1" value="3600">
              </div>
            </div>
            <div class="field">
              <label><abbr title="USD per 1M tokens. Set both rates to give the combo its own price: every request routed through it bills at this rate, whatever the member models cost. Leave both blank to inherit the model price.">Combo pricing (USD / 1M tokens)</abbr></label>
              <div style="display:flex;gap:8px;">
                <input id="combo-pricing-input" name="pricing_input_per_1m" type="number" min="0" step="0.0001" placeholder="input (inherit model)">
                <input id="combo-pricing-output" name="pricing_output_per_1m" type="number" min="0" step="0.0001" placeholder="output (inherit model)">
                <input id="combo-pricing-cached" name="pricing_cached_per_1m" type="number" min="0" step="0.0001" placeholder="cached (same as input)">
              </div>
            </div>
          </div>
          <div class="modal-footer">
            <button type="button" @click=${() => wrapper.remove()}>Cancel</button>
            <button type="submit" class="primary">Create</button>
          </div>
        </form>
      </div>
    </div>
  `;
}

export function showCreateCombo(): void {
  const wrapper = document.createElement("div");
  ensureModalRoot().appendChild(wrapper);
  render(createComboTemplate(wrapper), wrapper);
}

export function closeCreateCombo(): void {
  const m = document.getElementById("create-combo-modal");
  if (m) {
    const wrapper = m.parentElement;
    m.remove();
    if (wrapper && wrapper.children.length === 0 && wrapper.parentElement?.id === "modal-root") {
      wrapper.remove();
    }
  }
}

/** Show/hide the create-combo modal's conditional priority-mode fields, mirroring
 *  `onTargetKindChange` in combo-target-handlers. */
export function onCreatePriorityModeChange(): void {
  const sel = document.getElementById("combo-priority-mode") as HTMLSelectElement | null;
  if (!sel) return;
  const mode = sel.value as PriorityMode;
  const lkgpFields = document.getElementById("create-lkgp-fields");
  const windowFields = document.getElementById("create-window-fields");
  const decisionFields = document.getElementById("create-decision-fields");
  const label = document.querySelector('label[for="combo-priority-mode"] abbr');
  if (lkgpFields) lkgpFields.style.display = mode === "lkgp" ? "" : "none";
  if (windowFields) windowFields.style.display = (mode === "least_used" || mode === "p2c") ? "" : "none";
  if (decisionFields) decisionFields.style.display = mode === "decision" ? "" : "none";
  if (label) label.setAttribute("title", PRIORITY_MODE_TOOLTIPS[mode]);
}

/** Show/hide the create-combo modal's conditional cooldown parameter fields. */
export function onCreateCooldownModeChange(): void {
  const sel = document.getElementById("combo-cooldown-mode") as HTMLSelectElement | null;
  if (!sel) return;
  const mode = sel.value as CooldownMode;
  const cdFields = document.getElementById("create-cooldown-fields");
  const label = document.querySelector('label[for="combo-cooldown-mode"] abbr');
  if (cdFields) cdFields.style.display = mode === "exponential" ? "" : "none";
  if (label) label.setAttribute("title", COOLDOWN_MODE_TOOLTIPS[mode]);
}

/** Read the create-combo form into the JSON body for `POST /admin/combos`.
 *
 *  Always-present fields keep their server defaults when blank (`name` `""`, `strategy`
 *  `"priority"`, `race_size` `1`, `preventive_rate_limit` `false`). Optional fields
 *  (`lkgp_exploration_rate`, `selection_window_secs`, the three `cooldown_*` knobs) are OMITTED
 *  when blank or NaN so the Rust deserializer applies its own defaults — empty strings would
 *  fail u64/f64 coercion.
 *
 *  Pure (form reads + numeric parsing). Exported for `combo-handlers.test.ts`. */
export function buildComboBodyFromForm(form: HTMLFormElement): CreateComboInput {
  const f = new FormData(form);
  const priorityMode = String(f.get("priority_mode") || "strict");
  const cooldownMode = String(f.get("cooldown_mode") || "flat");
  const body: CreateComboInput = {
    name: String(f.get("name") || ""),
    strategy: String(f.get("strategy") || "priority"),
    race_size: parseInt(String(f.get("race_size") || "1"), 10),
    preventive_rate_limit: f.get("preventive_rate_limit") === "on",
    sanitize_response: f.get("sanitize_response") === "on",
    purge_reasoning: f.get("purge_reasoning") === "on",
    priority_mode: priorityMode,
    cooldown_mode: cooldownMode,
  };
  // Optional params are sent only when their mode is selected AND a value was entered;
  // empty strings would fail u64 / f64 parsing on the backend.
  if (priorityMode === "lkgp") {
    const rateRaw = String(f.get("lkgp_exploration_rate") || "").trim();
    if (rateRaw !== "") {
      const rate = parseFloat(rateRaw);
      if (!Number.isNaN(rate)) body.lkgp_exploration_rate = rate;
    }
  }
  if (priorityMode === "least_used" || priorityMode === "p2c") {
    const winRaw = String(f.get("selection_window_secs") || "").trim();
    if (winRaw !== "") {
      const win = parseInt(winRaw, 10);
      if (!Number.isNaN(win)) body.selection_window_secs = win;
    }
  }
  if (priorityMode === "decision") {
    const modelRaw = String(f.get("decision_model") || "").trim();
    if (modelRaw !== "") body.decision_model = modelRaw;
    const timeoutRaw = String(f.get("decision_timeout_ms") || "").trim();
    if (timeoutRaw !== "") {
      const timeout = parseInt(timeoutRaw, 10);
      if (!Number.isNaN(timeout)) body.decision_timeout_ms = timeout;
    }
  }
  if (cooldownMode === "exponential") {
    const baseRaw = String(f.get("cooldown_base_secs") || "").trim();
    if (baseRaw !== "") {
      const base = parseInt(baseRaw, 10);
      if (!Number.isNaN(base)) body.cooldown_base_secs = base;
    }
    const maxRaw = String(f.get("cooldown_max_secs") || "").trim();
    if (maxRaw !== "") {
      const max = parseInt(maxRaw, 10);
      if (!Number.isNaN(max)) body.cooldown_max_secs = max;
    }
    const factorRaw = String(f.get("cooldown_factor") || "").trim();
    if (factorRaw !== "") {
      const factor = parseInt(factorRaw, 10);
      if (!Number.isNaN(factor)) body.cooldown_factor = factor;
    }
  }
  // Combo list price: input/output are a pair. A single base rate would bill
  // only one side of the request, so a half-filled pair is dropped entirely.
  // The cached-input rate is optional and only travels with the pair.
  const priceInRaw = String(f.get("pricing_input_per_1m") || "").trim();
  const priceOutRaw = String(f.get("pricing_output_per_1m") || "").trim();
  const priceCachedRaw = String(f.get("pricing_cached_per_1m") || "").trim();
  if (priceInRaw !== "" || priceOutRaw !== "") {
    const priceIn = parseFloat(priceInRaw);
    const priceOut = parseFloat(priceOutRaw);
    const priceCached = priceCachedRaw === "" ? null : parseFloat(priceCachedRaw);
    if (
      Number.isFinite(priceIn) &&
      Number.isFinite(priceOut) &&
      priceIn >= 0 &&
      priceOut >= 0 &&
      (priceCached === null || (Number.isFinite(priceCached) && priceCached >= 0))
    ) {
      body.pricing_input_per_1m = priceIn;
      body.pricing_output_per_1m = priceOut;
      body.pricing_cached_per_1m = priceCached;
    }
  }
  return body;
}

export async function createCombo(e: Event, wrapper?: HTMLElement): Promise<void> {
  const target = e.target;
  if (!(target instanceof HTMLFormElement)) return;
  const body = buildComboBodyFromForm(target);
  // POST /combos answers `{ "id": n }`, not a full Combo, so GET /combos is re-fetched into
  // `state.combos` BEFORE `requestUpdate()` (the grid renders only from that state). The modal
  // closes only after a successful POST; a failure keeps it open with the form intact.
  const busy = beginButtonBusy(resolveBusyButton(e), { label: "Creating…" });
  try {
    await mutateAndRefresh({
      apiCall: () => api("/combos", { method: "POST", body: JSON.stringify(body) }),
      onSuccess: async () => {
        if (wrapper) wrapper.remove(); else closeCreateCombo();
        state.combos = (await api("/combos")) as Combo[];
      },
    });
  } finally {
    busy.release();
  }
}

export async function deleteCombo(id: number): Promise<void> {
  if (!(await showConfirm({
    title: "Delete combo",
    message: "Delete combo " + id + "?",
    danger: true,
    confirmLabel: "Delete",
  }))) return;
  await mutateAndRefresh({
    apiCall: () => api("/combos/" + id, { method: "DELETE" }),
  });
}

export async function cloneCombo(id: number, currentName?: string): Promise<void> {
  try {
    const res = await api(`/combos/${id}/clone`, {
      method: "POST",
      body: JSON.stringify({}),
    }) as { id: number };
    showToast(`Cloned combo "${currentName || id}"`, "success");
    await mutateAndRefresh({
      apiCall: async () => res,
    });
    location.hash = `#/combos/${res.id}`;
  } catch (e: unknown) {
    showApiError(e, "Error cloning combo");
  }
}

export async function updateRaceSize(id: number, e: Event | null): Promise<void> {
  const val = e && e.target ? parseInt((e.target as HTMLInputElement).value, 10) : NaN;
  if (!Number.isFinite(val) || val < 1 || val > 8) { showToast("Must be 1-8", "error"); requestUpdate(); return; }
  try {
    await api("/combos/" + id, { method: "PATCH", body: JSON.stringify({ race_size: val }) });
  } catch (e: unknown) {
    showApiError(e, "Error");
    requestUpdate();
  }
}

export async function updateContextWindow(id: number, e: Event | null): Promise<void> {
  // Fire on "change" (blur/enter), not on every "input" keystroke.
  if (e && e.type === "input") return;
  const raw = e && e.target ? (e.target as HTMLInputElement).value.trim() : "";
  const body = raw === "" ? { context_window: null } : { context_window: parseInt(raw, 10) };
  if (raw !== "" && !Number.isFinite(body.context_window)) {
    console.error("[openproxy] context_window must be a number or empty");
    return;
  }
  try {
    await api("/combos/" + id, { method: "PATCH", body: JSON.stringify(body) });
    // Update state WITHOUT re-rendering — see patchComboField for the rationale.
    const combo = (state.combos || []).find((c) => c.id === id);
    if (combo) combo.context_window = body.context_window;
  } catch (err: unknown) {
    const msg = err instanceof Error ? err.message : String(err);
    console.error("[openproxy] context_window PATCH failed:", msg);
  }
}

// -- Priority mode + cooldown PATCH handlers --------------------------------
//
// Thin wrappers around `patchComboField` so the boilerplate (state update, error toast,
// re-render) lives in one place. Selects fire only on "change"; number inputs fire on both
// "input" and "change", so those wrappers pass `onlyOnChange: true` to drop per-keystroke
// PATCHes.

async function patchComboField(
  id: number,
  field: string,
  value: unknown,
): Promise<void> {
  try {
    await api("/combos/" + id, {
      method: "PATCH",
      body: JSON.stringify({ [field]: value }),
    });
    // Optimistically update the in-memory combo so the value survives a future re-render.
    // Deliberately NO requestUpdate(): a full DOM rebuild would close open dropdowns and steal
    // focus ("me cierra el dropdown"). The state update is enough — the next natural re-render
    // (page nav, bg-poll) picks the value up.
    const combo = (state.combos || []).find((c) => c.id === id);
    if (combo) {
      Object.assign(combo, { [field]: value });
    }
    // Selects already reflect the user's choice in the DOM; number inputs already hold the
    // value. No re-render needed.
  } catch (err: unknown) {
    const msg = err instanceof Error ? err.message : String(err);
    // Show the error but DON'T re-render — the user may be mid-edit elsewhere and a
    // re-render would lose their focus and unsaved changes.
    console.error("[openproxy] combo PATCH failed:", msg);
    showToast("Error: " + msg, "error");
  }
}

export async function updatePriorityMode(id: number, e: Event | null): Promise<void> {
  const val = e && e.target ? (e.target as HTMLSelectElement).value : "strict";
  await patchComboField(id, "priority_mode", val);
}

export async function updateCooldownMode(id: number, e: Event | null): Promise<void> {
  const val = e && e.target ? (e.target as HTMLSelectElement).value : "flat";
  await patchComboField(id, "cooldown_mode", val);
}

type NumericComboField =
  | "cooldown_base_secs"
  | "cooldown_factor"
  | "cooldown_max_secs"
  | "selection_window_secs";

async function updateNumericComboField(
  id: number,
  e: Event | null,
  field: NumericComboField,
  label: string,
): Promise<void> {
  if (e && e.type === "input") return;
  const raw = e && e.target ? (e.target as HTMLInputElement).value.trim() : "";
  const val: number | null = raw === "" ? null : parseInt(raw, 10);
  if (raw !== "" && !Number.isFinite(val)) {
    showToast(`${label} must be a number or empty`, "error");
    requestUpdate();
    return;
  }
  await patchComboField(id, field, val);
}

export async function updateCooldownBase(id: number, e: Event | null): Promise<void> {
  await updateNumericComboField(id, e, "cooldown_base_secs", "Base");
}

export async function updateCooldownFactor(id: number, e: Event | null): Promise<void> {
  await updateNumericComboField(id, e, "cooldown_factor", "Factor");
}

export async function updateCooldownMax(id: number, e: Event | null): Promise<void> {
  await updateNumericComboField(id, e, "cooldown_max_secs", "Max");
}

export async function updateLkgpExplorationRate(id: number, e: Event | null): Promise<void> {
  if (e && e.type === "input") return;
  const raw = e && e.target ? (e.target as HTMLInputElement).value.trim() : "";
  const val: number | null = raw === "" ? null : parseFloat(raw);
  if (raw !== "" && !Number.isFinite(val)) {
    showToast("Exploration rate must be a number 0.0–1.0 or empty", "error");
    requestUpdate();
    return;
  }
  if (val != null && (val < 0 || val > 1)) {
    showToast("Exploration rate must be between 0.0 and 1.0", "error");
    requestUpdate();
    return;
  }
  await patchComboField(id, "lkgp_exploration_rate", val);
}

export async function updateSelectionWindow(id: number, e: Event | null): Promise<void> {
  await updateNumericComboField(id, e, "selection_window_secs", "Window");
}

// testAllTargets receives (comboId, e); e is the click that started the run. The button is
// resolved synchronously (before the first await) so lit's post-dispatch `currentTarget = null`
// cannot lose it, then restored in `finally` — including on error and after the success
// re-render replaced the node.
export async function testAllTargets(comboId: number, e: Event | null): Promise<void> {
  // Deliberately not mutateAndRefresh (Tier 3): this needs a per-request busy lifecycle.
  const busy = beginButtonBusy(resolveBusyButton(e), { label: "Testing…" });
  try {
    const results = await api(`/combos/${comboId}/test-all`, { method: "POST" });
    state.comboTestResults[comboId] = Array.isArray(results) ? results : [];
    requestUpdate();
  } catch (err: unknown) {
    showApiError(err, "Test all failed");
  } finally {
    busy.release();
  }
}

// -- Peak/off-peak pricing schedule ---------------------------------------
//
// The PATCH body distinguishes three states: omitted (leave the stored
// schedule untouched), `null` (explicitly clear it, back to the flat combo
// price) and an object (replace it). The editor always saves one of the
// latter two, so it never accidentally preserves a schedule the operator
// meant to remove.

/** Build the `pricing_schedule` fragment for `PATCH /combos/:id`.
 *  `undefined` means "field not touched" and yields an empty body. */
export function pricingSchedulePatchBody(
  schedule: PricingSchedule | null | undefined,
): Record<string, unknown> {
  if (schedule === undefined) return {};
  return { pricing_schedule: schedule };
}

/** Persist a combo's schedule (or clear it with `null`). Keeps the list
 *  state in sync; the detail view refreshes through the editor callback. */
export async function saveComboPricingSchedule(
  comboId: number,
  schedule: PricingSchedule | null,
): Promise<void> {
  await api("/combos/" + comboId, {
    method: "PATCH",
    body: JSON.stringify(pricingSchedulePatchBody(schedule)),
  });
  const combo = (state.combos || []).find((c) => c.id === comboId);
  if (combo) combo.pricing_schedule = schedule;
}

// Re-exported for the detail view, which reads `Combo.priority_mode` / `cooldown_mode` as
// `PriorityMode | null` and needs a typed default.
export function priorityModeOf(c: Combo): PriorityMode {
  return (c.priority_mode ?? "strict") as PriorityMode;
}

export function cooldownModeOf(c: Combo): CooldownMode {
  return (c.cooldown_mode ?? "flat") as CooldownMode;
}
