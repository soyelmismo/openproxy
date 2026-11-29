import { html, type TemplateResult } from 'lit-html';
import { repeat } from 'lit-html/directives/repeat.js';
import { state } from "../state/index.js";
import { api } from "../state/api.js";
import { requestUpdate } from "../state/reactive.js";
import { createView } from "../lib/view-utils.js";
import { showToast } from "../components/toast.js";
import { flashButton } from "../lib/ui-utils.js";
import { showConfirm, showPrompt } from "../lib/show-confirm.js";
import { testAllTargets } from "../handlers/combo-handlers.js";
import { showAddTarget } from "../handlers/combo-target-handlers/index.js";
import { hasDraggedModel, parseDraggedModelFromEvent, setDraggedModel, type DraggedModelPayload } from "../lib/drag-model.js";
import { icons } from "../lib/icons.js";
import { t } from "../i18n/index.js";
import { statusPillClass, PRIORITY_MODE_LABELS, PRIORITY_MODE_TOOLTIPS, COOLDOWN_MODE_TOOLTIPS } from "../lib/constants.js";
import type { Combo, ComboTargetWithModel, PriorityMode, CooldownMode } from "../lib/types/api.js";
import {
  isSubComboExpanded,
  toggleSubCombo,
  showEditSubComboModal,
  renderSubComboAccordion,
  getSubComboData,
  loadSubComboData,
  resolveTargetEffectiveCw,
  clearSubComboCache,
} from "./combos/subcombo-group.js";
import { renderCombosList, loadComboHealth } from "./combos/combos-list.js";
import { showTargetPrefixesModal } from "./combos/target-prefixes-modal.js";
import { showPricingScheduleEditor } from "./combos/pricing-schedule-editor.js";
import {
  loadComboTimeoutOverrides,
  renderTimeoutOverridesPanel,
} from "./combos/timeout-overrides-panel.js";
import { parsePricingSchedule, resolvePricing } from "../lib/pricing-schedule.js";
import { renderClientProfileSelect } from "../components/client-profile-select.js";
import type { ClientProfile } from "../lib/types/client-profile.js";

const PARAM_TOOLTIPS = {
  exploration_rate: "Probability (0.0–1.0) of trying a different target instead of the best-known one. 0.1 = 10% exploration. The exploration is priority-weighted: targets positioned first in the combo are more likely to be explored. Higher exploration rates discover alternatives faster but may pick suboptimal targets.",
  base_secs: "Initial cooldown duration in seconds. For exponential mode, this is multiplied by factor^(failures-1).",
  factor: "Multiplier applied to the cooldown after each failure. 2 = doubling.",
  max_secs: "Maximum cooldown duration in seconds. The exponential growth is capped at this value.",
  window_secs: "How far back to look at usage data for the selection algorithm. 3600 = 1 hour.",
  weight: "Relative weight for weighted random selection. Higher = more likely to be selected. Default 1.",
};

const priorityModeOf = (c: Combo): PriorityMode => (c.priority_mode ?? "strict") as PriorityMode;
const cooldownModeOf = (c: Combo): CooldownMode => (c.cooldown_mode ?? "flat") as CooldownMode;

function formatTokens(n: number): string {
  if (n >= 1_000_000) return (n / 1_000_000).toFixed(1).replace(/\.0$/, "") + "M";
  return n >= 1_000 ? (n / 1_000).toFixed(0) + "k" : String(n);
}

let detailComboId: number | null = null;
let detailCombo: Combo | null = null;
let detailTargets: ComboTargetWithModel[] = [];
let openAccountMenuTargetId: number | null = null;
let openAccountMenuPos: { top: number; left: number } | null = null;

async function patchCombo(id: number, body: Record<string, unknown>): Promise<void> {
  try {
    await api("/combos/" + id, { method: "PATCH", body: JSON.stringify(body) });
    if (detailCombo) Object.assign(detailCombo, body);
    const combo = (state.combos || []).find((c) => c.id === id);
    if (combo) Object.assign(combo, body);
    requestUpdate();
  } catch (err: unknown) { showToast(t("combos.toast.error", { message: err instanceof Error ? err.message : String(err) }), "error"); }
}

async function onNumInput(field: string, e: Event): Promise<void> {
  if (e.type === "input") return;
  const raw = (e.target as HTMLInputElement).value.trim();
  const val = raw === "" ? null : parseInt(raw, 10);
  if (raw !== "" && !Number.isFinite(val)) return;
  await patchCombo(detailComboId!, { [field]: val });
}

async function onFloatInput(field: string, e: Event): Promise<void> {
  if (e.type === "input") return;
  const raw = (e.target as HTMLInputElement).value.trim();
  const val = raw === "" ? null : parseFloat(raw);
  if (raw !== "" && !Number.isFinite(val)) return;
  if (field === "lkgp_exploration_rate" && val != null && (val < 0 || val > 1)) return;
  await patchCombo(detailComboId!, { [field]: val });
}

/** Persist the combo's own list price from the bar.
 *
 *  Input/output is all-or-nothing: both rates or both cleared. A half-filled
 *  pair would bill one side of the request at the model's rate, so it is
 *  rejected here instead of being silently merged server-side. The cached-input
 *  rate is optional and priced in dollars like the other two: blank means "no
 *  explicit rate", so cache reads bill at the input rate. It can only exist
 *  alongside the pair. */
async function patchComboPricingFromBar(bar: HTMLElement | null): Promise<void> {
  if (!bar) return;
  const inEl = bar.querySelector<HTMLInputElement>("input[data-rate='input']");
  const outEl = bar.querySelector<HTMLInputElement>("input[data-rate='output']");
  const cachedEl = bar.querySelector<HTMLInputElement>("input[data-rate='cached']");
  if (!inEl || !outEl || !cachedEl) return;
  const inRaw = inEl.value.trim();
  const outRaw = outEl.value.trim();
  const cachedRaw = cachedEl.value.trim();
  if (inRaw === "" && outRaw === "") {
    if (cachedRaw !== "") {
      cachedEl.toggleAttribute("aria-invalid", true);
      showToast(t("combos.toast.pricing_pair"), "error");
      return;
    }
    inEl.removeAttribute("aria-invalid");
    outEl.removeAttribute("aria-invalid");
    await patchCombo(detailComboId!, {
      pricing_input_per_1m: null,
      pricing_output_per_1m: null,
      pricing_cached_per_1m: null,
    });
    return;
  }
  const priceIn = parseFloat(inRaw);
  const priceOut = parseFloat(outRaw);
  const priceCached = cachedRaw === "" ? null : parseFloat(cachedRaw);
  const valid =
    inRaw !== "" &&
    outRaw !== "" &&
    Number.isFinite(priceIn) &&
    Number.isFinite(priceOut) &&
    priceIn >= 0 &&
    priceOut >= 0 &&
    (priceCached === null || (Number.isFinite(priceCached) && priceCached >= 0));
  inEl.toggleAttribute("aria-invalid", !valid);
  outEl.toggleAttribute("aria-invalid", !valid);
  cachedEl.toggleAttribute("aria-invalid", !valid);
  if (!valid) {
    showToast(t("combos.toast.pricing_pair"), "error");
    return;
  }
  await patchCombo(detailComboId!, {
    pricing_input_per_1m: priceIn,
    pricing_output_per_1m: priceOut,
    pricing_cached_per_1m: priceCached,
  });
}

/** Combo list price. When both rates are set, every request routed through the
 *  combo bills at them — member model prices (often missing entirely) never
 *  enter the bill. The cached-input rate is optional and priced in dollars;
 *  blank bills cache reads at the input rate. Blank both base fields to inherit
 *  again. */
function renderPricingBar(combo: Combo): TemplateResult {
  const hasPrice = combo.pricing_input_per_1m != null && combo.pricing_output_per_1m != null;
  const rate = (v: number | null | undefined): string => (v != null ? String(v) : "");
  return html`<div class="combo-settings-bar combo-settings-field combo-pricing-bar">
    <span class="combo-field-label"><abbr title=${t("combos.detail.pricing_hint")}>${t("combos.detail.pricing")}</abbr></span>
    <label class="combo-field-subfield">
      <abbr title="USD per 1M input tokens">${t("combos.detail.pricing_in")}</abbr>
      <input type="number" min="0" step="0.0001" data-rate="input" class="cw-input"
        .value=${rate(combo.pricing_input_per_1m)}
        placeholder=${t("combos.detail.pricing_inherit")}
        @change=${(e: Event) => void patchComboPricingFromBar((e.target as HTMLElement).closest(".combo-pricing-bar"))}>
    </label>
    <label class="combo-field-subfield">
      <abbr title="USD per 1M output tokens">${t("combos.detail.pricing_out")}</abbr>
      <input type="number" min="0" step="0.0001" data-rate="output" class="cw-input"
        .value=${rate(combo.pricing_output_per_1m)}
        placeholder=${t("combos.detail.pricing_inherit")}
        @change=${(e: Event) => void patchComboPricingFromBar((e.target as HTMLElement).closest(".combo-pricing-bar"))}>
    </label>
    <label class="combo-field-subfield">
      <abbr title=${t("combos.detail.pricing_cached_hint")}>${t("combos.detail.pricing_cached")}</abbr>
      <input type="number" min="0" step="0.0001" data-rate="cached" class="cw-input"
        .value=${rate(combo.pricing_cached_per_1m)}
        placeholder=${t("combos.detail.pricing_cached_default")}
        @change=${(e: Event) => void patchComboPricingFromBar((e.target as HTMLElement).closest(".combo-pricing-bar"))}>
    </label>
    ${hasPrice ? html`<span class="muted">${t("combos.detail.pricing_own")}</span>` : html`<span class="muted">${t("combos.detail.pricing_inherit")}</span>`}
  </div>`;
}

function fmtRate(n: number): string {
  if (n === 0) return "$0";
  if (n < 0.01) return `$${n.toFixed(4)}`;
  if (n < 1) return `$${n.toFixed(3)}`;
  return `$${n.toFixed(2)}`;
}

function fmtRemaining(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const days = Math.floor(total / 86_400);
  const hours = Math.floor((total % 86_400) / 3_600);
  const minutes = Math.floor((total % 3_600) / 60);
  const seconds = total % 60;
  const pad = (n: number): string => String(n).padStart(2, "0");
  if (days > 0) return `${days}d ${pad(hours)}:${pad(minutes)}`;
  return `${pad(hours)}:${pad(minutes)}:${pad(seconds)}`;
}

/** Status + entry point for the peak/off-peak schedule. Invalid stored
 *  schedules are surfaced as unavailable — never silently rendered as the
 *  flat price, which would hide a billing misconfiguration. */
function renderPricingSchedulePanel(combo: Combo): TemplateResult {
  const open = (): void =>
    showPricingScheduleEditor({ combo, onSaved: () => void refreshComboDetail() });
  const parsed = parsePricingSchedule(combo.pricing_schedule);

  if (parsed.status === "invalid") {
    return html`<div class="combo-schedule-panel is-invalid">
      <span class="combo-schedule-label">${t("combos.detail.pricing_schedule")}</span>
      <span class="combo-schedule-warn">Schedule unavailable: ${parsed.reason ?? "invalid value"}</span>
      <button type="button" class="small" @click=${open}>Fix schedule</button>
    </div>`;
  }

  if (!parsed.schedule) {
    return html`<div class="combo-schedule-panel">
      <span class="combo-schedule-label">${t("combos.detail.pricing_schedule")}</span>
      <span class="muted">No peak/off-peak schedule — flat price.</span>
      <button type="button" class="small" @click=${open}>Add schedule</button>
    </div>`;
  }

  const now = Date.now();
  const resolved = resolvePricing(parsed.schedule, now);
  const remaining = resolved.nextTransitionMs != null
    ? fmtRemaining(resolved.nextTransitionMs - now)
    : null;
  return html`<div class="combo-schedule-panel">
    <span class="combo-schedule-label">${t("combos.detail.pricing_schedule")}</span>
    <span class="combo-band-pill ${resolved.band === "peak" ? "is-peak" : "is-offpeak"}">
      ${resolved.band === "peak" ? "peak now" : "off-peak now"}
    </span>
    <span class="muted">
      ${fmtRate(resolved.rates.input_per_1m)} in / ${fmtRate(resolved.rates.output_per_1m)} out per 1M UTC
    </span>
    ${remaining && resolved.nextBand
      ? html`<span class="muted">→ ${resolved.nextBand === "peak" ? "peak" : "off-peak"} in ${remaining}</span>`
      : html`<span class="muted">no transition</span>`}
    <button type="button" class="small" @click=${open}>Edit schedule</button>
  </div>`;
}

async function onRenameCombo(): Promise<void> {
  if (!detailCombo || !detailComboId) return;
  const currentName = detailCombo.name;
  const newName = await showPrompt(
    t("combos.detail.rename_title", { defaultValue: "Rename combo" }),
    t("combos.detail.rename_prompt", { defaultValue: "New combo name:" }),
    currentName
  );
  if (!newName || newName === currentName) return;
  try {
    await api("/combos/" + detailComboId, {
      method: "PATCH",
      body: JSON.stringify({ name: newName }),
    });
    detailCombo.name = newName;
    const item = (state.combos || []).find((c) => c.id === detailComboId);
    if (item) item.name = newName;
    showToast(t("combos.detail.renamed_toast", { name: newName, defaultValue: `Combo renamed to "${newName}"` }), "success");
    requestUpdate();
  } catch (err: unknown) {
    showToast(t("combos.toast.error", { message: err instanceof Error ? err.message : String(err) }), "error");
  }
}

async function onDeleteCombo(): Promise<void> {
  if (!detailComboId || !(await showConfirm({ title: t("combos.confirm.delete_title"), message: t("combos.confirm.delete_message", { name: detailCombo?.name ?? String(detailComboId) }), danger: true, confirmLabel: t("combos.confirm.delete_btn") }))) return;
  try { await api(`/combos/${detailComboId}`, { method: "DELETE" }); location.hash = "#/combos"; }
  catch (err: unknown) { showToast(t("combos.toast.error", { message: err instanceof Error ? err.message : String(err) }), "error"); }
}

async function onCloneCombo(): Promise<void> {
  if (!detailComboId) return;
  try {
    const res = await api(`/combos/${detailComboId}/clone`, {
      method: "POST",
      body: JSON.stringify({}),
    }) as { id: number };
    showToast(`Cloned combo "${detailCombo?.name || detailComboId}"`, "success");
    location.hash = `#/combos/${res.id}`;
  } catch (err: unknown) {
    showToast(t("combos.toast.error", { message: err instanceof Error ? err.message : String(err) }), "error");
  }
}

async function onToggleTargetActive(targetId: number, currentActive: boolean): Promise<void> {
  try {
    await api(`/combos/${detailComboId}/targets/${targetId}`, { method: "PATCH", body: JSON.stringify({ active: !currentActive }) });
    const tgt = detailTargets.find((t) => t.id === targetId);
    if (tgt) tgt.active = !currentActive;
    requestUpdate();
  } catch (err: unknown) { showToast(t("combos.toast.error", { message: err instanceof Error ? err.message : String(err) }), "error"); }
}

async function onDeleteTarget(targetId: number): Promise<void> {
  if (!(await showConfirm({ title: t("combos.confirm.remove_title"), message: t("combos.confirm.remove_message"), danger: true, confirmLabel: t("combos.confirm.remove_btn") }))) return;
  try {
    await api(`/combos/${detailComboId}/targets/${targetId}`, { method: "DELETE" });
    detailTargets = detailTargets.filter((t) => t.id !== targetId);
    requestUpdate();
  } catch (err: unknown) { showToast(t("combos.toast.error", { message: err instanceof Error ? err.message : String(err) }), "error"); }
}

function onChangePriority(targetId: number, delta: number): void {
  const ordered = orderedTargets();
  const from = ordered.findIndex(target => target.id === targetId);
  const destination = from < 0 ? undefined : ordered[from + delta];
  if (destination) void executeTargetReorder(targetId, destination.id);
}

async function onResetCooldown(targetId: number): Promise<void> {
  try {
    await api(`/combos/${detailComboId}/targets/${targetId}/clear-cooldown`, { method: "POST" });
    const t = detailTargets.find((x) => x.id === targetId);
    if (t) { t.in_cooldown = false; t.cooldown_until = null; t.cooldown_reason = null; }
    requestUpdate();
  } catch (err: unknown) { showToast(t("combos.toast.error", { message: err instanceof Error ? err.message : String(err) }), "error"); }
}

async function onTestTarget(targetId: number, modelRowId: number | null, e: Event): Promise<void> {
  const btn = (e && e.target instanceof HTMLButtonElement ? e.target : null) as HTMLButtonElement | null;
  if (!modelRowId) { showToast(t("combos.target.no_model_to_test"), "warning"); return; }
  const oldText = btn?.textContent ?? null;
  if (btn) { btn.disabled = true; btn.textContent = t("combos.target.testing"); }
  try {
    const res = await api(`/models/${modelRowId}/test`, { method: "POST" }) as { status: number; elapsed_ms?: number };
    if (btn) flashButton(btn, res.status >= 200 && res.status < 300 ? "✓" : `✗ ${res.status || "net"}`, res.status >= 200 && res.status < 300 ? "#a6e3a1" : "#f38ba8");
    if (detailComboId) {
      const prev = (state.comboTestResults[detailComboId] || []).filter((r) => r.target_id !== targetId);
      prev.push({ target_id: targetId, provider_id: "", model_row_id: modelRowId, status: res.status, elapsed_ms: res.elapsed_ms ?? null, error_msg: null, skipped: false });
      state.comboTestResults[detailComboId] = prev;
    }
    requestUpdate();
  } catch (err: unknown) {
    if (btn) flashButton(btn, "✗", "#f38ba8");
    showToast(t("combos.target.test_failed", { message: err instanceof Error ? err.message : String(err) }), "error");
  } finally {
    if (btn) setTimeout(() => { btn.disabled = false; btn.textContent = oldText || t("combos.target.test_btn"); }, 1500);
  }
}

function priorityModeOptions(selected: PriorityMode): TemplateResult {
  const modes: PriorityMode[] = ["strict", "lkgp", "weighted", "least_used", "p2c", "decision"];
  return html`${modes.map((m) => html`<option value=${m} ?selected=${m === selected}>${PRIORITY_MODE_LABELS[m]}</option>`)}`;
}

function cooldownModeOptions(selected: CooldownMode): TemplateResult {
  const modes: CooldownMode[] = ["flat", "exponential", "none"];
  return html`${modes.map((m) => html`<option value=${m} ?selected=${m === selected}>${m === "flat" ? t("combos.detail.mode.flat") : m === "exponential" ? t("combos.detail.mode.exponential") : t("combos.detail.mode.disabled")}</option>`)}`;
}

function renderPriorityModeBar(combo: Combo): TemplateResult {
  const pm = priorityModeOf(combo);
  return html`<div class="combo-settings-bar combo-settings-field">
    <span class="combo-field-label"><abbr title=${PRIORITY_MODE_TOOLTIPS[pm]}>${t("combos.detail.priority_mode")}</abbr></span>
    <select aria-label=${t("combos.detail.priority_mode")} @change=${(e: Event) => patchCombo(detailComboId!, { priority_mode: (e.target as HTMLSelectElement).value })}>${priorityModeOptions(pm)}</select>
  </div>`;
}

function renderPriorityModeParams(combo: Combo): TemplateResult {
  const pm = priorityModeOf(combo);
  let body: TemplateResult | null = null;
  if (pm === "lkgp") {
    body = html`<label><abbr title=${PARAM_TOOLTIPS.exploration_rate}>Exploration Rate</abbr><input type="number" min="0" max="1" step="0.05" .value=${combo.lkgp_exploration_rate != null ? String(combo.lkgp_exploration_rate) : ""} placeholder="0.1" @change=${(e: Event) => onFloatInput("lkgp_exploration_rate", e)} class="cw-input"></label>`;
  } else if (pm === "least_used" || pm === "p2c") {
    body = html`<label><abbr title=${PARAM_TOOLTIPS.window_secs}>Window (s)</abbr><input type="number" min="1" .value=${combo.selection_window_secs != null ? String(combo.selection_window_secs) : ""} placeholder="3600" @change=${(e: Event) => onNumInput("selection_window_secs", e)} class="cw-input"></label>`;
  } else if (pm === "weighted") {
    body = html`<span class="muted">${t("combos.detail.weighted_hint")}</span>`;
  } else if (pm === "decision") {
    body = html`
      <label><abbr title="System One model used for real-time prompt classification and routing (e.g., jev-latest, laya)">Decision Model</abbr><input type="text" .value=${combo.decision_model || ""} placeholder="jev-latest" @change=${(e: Event) => patchCombo(detailComboId!, { decision_model: (e.target as HTMLInputElement).value.trim() || null })} class="cw-input"></label>
      <label><abbr title="Timeout in milliseconds for the System One routing call before falling back to default priority">Timeout (ms)</abbr><input type="number" min="10" .value=${combo.decision_timeout_ms != null ? String(combo.decision_timeout_ms) : ""} placeholder="150" @change=${(e: Event) => onNumInput("decision_timeout_ms", e)} class="cw-input"></label>`;
  }
  if (!body) return html``;
  return html`<details class="combo-mode-params" open><summary>${t("combos.detail.parameters")}</summary><div class="combo-mode-params-body">${body}</div></details>`;
}

function renderCooldownBar(combo: Combo): TemplateResult {
  const cm = cooldownModeOf(combo);
  return html`<div class="combo-settings-bar combo-settings-field">
    <span class="combo-field-label"><abbr title=${COOLDOWN_MODE_TOOLTIPS[cm]}>${t("combos.detail.cooldown_mode")}</abbr></span>
    <select aria-label=${t("combos.detail.cooldown_mode")} @change=${(e: Event) => patchCombo(detailComboId!, { cooldown_mode: (e.target as HTMLSelectElement).value })}>${cooldownModeOptions(cm)}</select>
  </div>`;
}

function renderCooldownParams(combo: Combo): TemplateResult {
  if (cooldownModeOf(combo) !== "exponential") return html``;
  return html`<details class="combo-mode-params" open><summary>${t("combos.detail.parameters")}</summary><div class="combo-mode-params-body">
    <label><abbr title=${PARAM_TOOLTIPS.base_secs}>Base (s)</abbr><input type="number" min="1" .value=${combo.cooldown_base_secs != null ? String(combo.cooldown_base_secs) : ""} placeholder="60" @change=${(e: Event) => onNumInput("cooldown_base_secs", e)} class="cw-input"></label>
    <label><abbr title=${PARAM_TOOLTIPS.factor}>Factor</abbr><input type="number" min="2" .value=${combo.cooldown_factor != null ? String(combo.cooldown_factor) : ""} placeholder="2" @change=${(e: Event) => onNumInput("cooldown_factor", e)} class="cw-input"></label>
    <label><abbr title=${PARAM_TOOLTIPS.max_secs}>Max (s)</abbr><input type="number" min="1" .value=${combo.cooldown_max_secs != null ? String(combo.cooldown_max_secs) : ""} placeholder="3600" @change=${(e: Event) => onNumInput("cooldown_max_secs", e)} class="cw-input"></label>
  </div></details>`;
}

function renderModalityGateBar(combo: Combo): TemplateResult {
  const value = combo.modality_gate === true ? "on" : combo.modality_gate === false ? "off" : "";
  const onSelect = (e: Event): void => {
    const raw = (e.target as HTMLSelectElement).value;
    const next = raw === "on" ? true : raw === "off" ? false : null;
    void patchCombo(detailComboId!, { modality_gate: next });
  };
  return html`<div class="combo-settings-bar combo-settings-field">
    <span class="combo-field-label"><abbr title=${t("combos.detail.modality_gate_hint")}>${t("combos.detail.modality_gate")}</abbr></span>
    <select aria-label=${t("combos.detail.modality_gate")} @change=${onSelect}>
      <option value="" ?selected=${value === ""}>${t("combos.detail.modality_gate_inherit")}</option>
      <option value="on" ?selected=${value === "on"}>${t("combos.detail.modality_gate_on")}</option>
      <option value="off" ?selected=${value === "off"}>${t("combos.detail.modality_gate_off")}</option>
    </select>
  </div>`;
}

function renderSanitizeResponseBar(combo: Combo): TemplateResult {
  const isSanitizeOn = combo.sanitize_response === true;
  const value = isSanitizeOn ? "on" : combo.sanitize_response === false ? "off" : "";
  const onSelect = (e: Event): void => {
    const raw = (e.target as HTMLSelectElement).value;
    const next = raw === "on" ? true : raw === "off" ? false : null;
    void patchCombo(detailComboId!, { sanitize_response: next });
  };
  const onRealModelBlur = (e: Event): void => {
    const val = (e.target as HTMLInputElement).value.trim();
    void patchCombo(detailComboId!, { real_model_id: val.length > 0 ? val : null });
  };
  const onRealModelKeyDown = (e: KeyboardEvent): void => {
    if (e.key === "Enter") {
      (e.target as HTMLInputElement).blur();
    }
  };
  return html`<div class="combo-settings-bar combo-settings-field">
    <span class="combo-field-label"><abbr title=${t("combos.detail.sanitize_response_hint")}>${t("combos.detail.sanitize_response")}</abbr></span>
    <select aria-label=${t("combos.detail.sanitize_response")} @change=${onSelect}>
      <option value="" ?selected=${value === "" || value === "off"}>${t("combos.detail.sanitize_response_off")}</option>
      <option value="on" ?selected=${value === "on"}>${t("combos.detail.sanitize_response_on")}</option>
    </select>
    ${isSanitizeOn ? html`
      <label class="combo-field-subfield">
        <abbr title=${t("combos.detail.purge_reasoning_hint")}>${t("combos.detail.purge_reasoning")}</abbr>
        <input
          type="checkbox"
          ?checked=${combo.purge_reasoning === true}
          @change=${(e: Event) => {
            const checked = (e.target as HTMLInputElement).checked;
            void patchCombo(detailComboId!, { purge_reasoning: checked });
          }}
        />
      </label>
      <label class="combo-field-subfield">
        <abbr title=${t("combos.detail.real_model_id_hint")}>${t("combos.detail.real_model_id")}</abbr>
        <input
          type="text"
          class="input real-model-input"
          placeholder=${t("combos.detail.real_model_id_placeholder")}
          .value=${combo.real_model_id ?? ""}
          @blur=${onRealModelBlur}
          @keydown=${onRealModelKeyDown}
        />
      </label>
    ` : ""}
  </div>`;
}

const pendingReorders = new Set<number>();
type TargetGesture = { id: number; row: HTMLElement; over: HTMLElement | null; touch: boolean };
let targetGesture: TargetGesture | null = null;
let externalDropRow: HTMLElement | null = null;
let externalDropPos: "before" | "after" | null = null;
let externalDropEmpty = false;

function orderedTargets(): ComboTargetWithModel[] {
  return [...detailTargets].sort((a, b) => a.priority_order - b.priority_order);
}

function clearExternalDropVisuals(): void {
  if (externalDropRow) {
    externalDropRow.removeAttribute("data-model-drop-pos");
    externalDropRow = null;
  }
  externalDropPos = null;
  if (externalDropEmpty) {
    document.querySelectorAll<HTMLElement>("[data-model-drop-empty]").forEach((el) => el.removeAttribute("data-model-drop-empty"));
    externalDropEmpty = false;
  }
}

function clearTargetGesture(): void {
  targetGesture?.row.removeAttribute("data-target-dragging");
  targetGesture?.over?.removeAttribute("data-target-drop");
  targetGesture = null;
  clearExternalDropVisuals();
}

function startTargetGesture(row: HTMLElement, touch: boolean): boolean {
  if (detailComboId == null || pendingReorders.has(detailComboId)) return false;
  const id = Number(row.dataset['dragId']);
  if (!id) return false;
  clearTargetGesture();
  targetGesture = { id, row, over: null, touch };
  row.setAttribute("data-target-dragging", "");
  return true;
}

function setTargetDrop(row: HTMLElement | null): void {
  const gesture = targetGesture;
  if (!gesture) return;
  const next = row && row !== gesture.row && row.parentElement === gesture.row.parentElement ? row : null;
  if (gesture.over === next) return;
  gesture.over?.removeAttribute("data-target-drop");
  gesture.over = next;
  next?.setAttribute("data-target-drop", "");
}

function finishTargetGesture(row: HTMLElement | null): void {
  const gesture = targetGesture;
  clearTargetGesture();
  if (!gesture?.row.isConnected || Number(gesture.row.dataset['dragId']) !== gesture.id ||
      !row?.isConnected || row.parentElement !== gesture.row.parentElement) return;
  void executeTargetReorder(gesture.id, Number(row.dataset['dragId']));
}

function onTouchStartHandle(e: TouchEvent): void {
  const row = (e.currentTarget as HTMLElement).closest<HTMLElement>(".combo-target-card-row");
  if (row && e.touches.length === 1) startTargetGesture(row, true);
}

function onTouchMoveHandle(e: TouchEvent): void {
  if (!targetGesture?.touch) return;
  const touch = e.touches[0];
  if (!touch) return;
  if (e.cancelable) e.preventDefault();
  setTargetDrop(document.elementFromPoint(touch.clientX, touch.clientY)?.closest<HTMLElement>(".combo-target-card-row") ?? null);
}

async function executeTargetReorder(draggedId: number, dropTargetId: number): Promise<void> {
  const comboId = detailComboId;
  if (comboId == null || pendingReorders.has(comboId) || draggedId === dropTargetId) return;
  const previous = detailTargets;
  const ordered = orderedTargets();
  const from = ordered.findIndex(target => target.id === draggedId);
  const to = ordered.findIndex(target => target.id === dropTargetId);
  if (from < 0 || to < 0 || new Set(ordered.map(target => target.id)).size !== ordered.length) return;
  ordered.splice(to, 0, ordered.splice(from, 1)[0]!);
  // The server assigns 1-based positions in the submitted complete order.
  const optimistic = ordered.map((target, i) => ({ ...target, priority_order: i + 1 }));
  pendingReorders.add(comboId);
  detailTargets = optimistic;
  requestUpdate();
  try {
    await api(`/combos/${comboId}/targets/reorder`, { method: "POST", body: JSON.stringify({ target_ids: optimistic.map(target => target.id) }) });
    if (detailComboId === comboId) showToast(t("combos.toast.target_priority_updated"), "success");
  } catch (err: unknown) {
    if (detailComboId !== comboId) return;
    if (detailTargets === optimistic) {
      // Keep edits to the target objects that completed while the POST was pending.
      const oldPriority = new Map(previous.map(target => [target.id, target.priority_order]));
      detailTargets = optimistic.map(target => ({ ...target, priority_order: oldPriority.get(target.id)! }));
      requestUpdate();
    }
    showToast(t("combos.toast.reorder_failed", { message: err instanceof Error ? err.message : String(err) }), "error");
    // Resync after a stale order or an ambiguous network failure, without
    // overwriting a newer mount or target-list mutation.
    const snapshot = detailTargets;
    try {
      const fresh = await api(`/combos/${comboId}/targets`) as ComboTargetWithModel[];
      if (detailComboId === comboId && detailTargets === snapshot) { detailTargets = fresh; requestUpdate(); }
    } catch { /* The rollback is already visible. */ }
  } finally {
    pendingReorders.delete(comboId);
  }
}

async function addDroppedModelAtPosition(
  payload: DraggedModelPayload,
  insertIndex: number | null,
): Promise<void> {
  const comboId = detailComboId;
  if (comboId == null || pendingReorders.has(comboId)) return;
  pendingReorders.add(comboId);
  try {
    const ordered = orderedTargets();
    const res = await api(`/combos/${comboId}/targets`, {
      method: "POST",
      body: JSON.stringify({
        provider_id: payload.provider_id,
        account_id: null,
        model_row_id: payload.model_row_id,
        sub_combo_id: null,
        priority_order: ordered.length + 1,
        description: null,
      }),
    }) as { id?: number } | null;

    const newId = typeof res?.id === "number" ? res.id : null;
    if (newId != null && insertIndex != null && ordered.length > 0) {
      const targetIds = ordered.map(target => target.id);
      const boundedIdx = Math.max(0, Math.min(insertIndex, targetIds.length));
      targetIds.splice(boundedIdx, 0, newId);
      await api(`/combos/${comboId}/targets/reorder`, {
        method: "POST",
        body: JSON.stringify({ target_ids: targetIds }),
      });
    }

    await refreshComboDetail();
    showToast(`Added ${payload.display_name || payload.model_id} to combo.`, "success");
  } catch (err: unknown) {
    showToast(t("combos.toast.error", { message: err instanceof Error ? err.message : String(err) }), "error");
  } finally {
    pendingReorders.delete(comboId);
  }
}

function onTargetDragStart(e: DragEvent): void {
  if ((e.target as Element | null)?.closest("input, select, textarea, button, a, .target-desc-row") ||
      !startTargetGesture(e.currentTarget as HTMLElement, false)) {
    e.preventDefault();
    return;
  }
  e.dataTransfer?.setData("text/plain", String(targetGesture?.id));
  if (e.dataTransfer) e.dataTransfer.effectAllowed = "move";
}

function onTargetDragOver(e: DragEvent): void {
  const row = e.currentTarget as HTMLElement;
  if (hasDraggedModel(e) && !targetGesture) {
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
    const rect = row.getBoundingClientRect();
    const pos: "before" | "after" = e.clientY < rect.top + rect.height / 2 ? "before" : "after";
    if (externalDropRow && externalDropRow !== row) {
      externalDropRow.removeAttribute("data-model-drop-pos");
    }
    externalDropRow = row;
    externalDropPos = pos;
    row.setAttribute("data-model-drop-pos", pos);
    return;
  }
  if (!targetGesture || targetGesture.touch || row.parentElement !== targetGesture.row.parentElement) return;
  e.preventDefault();
  if (e.dataTransfer) e.dataTransfer.dropEffect = "move";
  setTargetDrop(row);
}

function onTargetDragLeave(e: DragEvent): void {
  const row = e.currentTarget as HTMLElement;
  if (externalDropRow === row && !(e.relatedTarget instanceof Node && row.contains(e.relatedTarget))) {
    row.removeAttribute("data-model-drop-pos");
    externalDropRow = null;
    externalDropPos = null;
  }
  if (targetGesture?.over === row && !(e.relatedTarget instanceof Node && row.contains(e.relatedTarget))) setTargetDrop(null);
}

function onTargetDrop(e: DragEvent): void {
  if (hasDraggedModel(e) && !targetGesture) {
    e.preventDefault();
    e.stopPropagation();
    const row = e.currentTarget as HTMLElement;
    const dropPos = externalDropPos ?? (e.clientY < row.getBoundingClientRect().top + row.getBoundingClientRect().height / 2 ? "before" : "after");
    const targetId = Number(row.dataset['dragId']);
    const payload = parseDraggedModelFromEvent(e);
    clearExternalDropVisuals();
    setDraggedModel(null);
    if (!payload) return;
    const ordered = orderedTargets();
    const idx = ordered.findIndex(t => t.id === targetId);
    const insertIndex = idx >= 0 ? (dropPos === "after" ? idx + 1 : idx) : ordered.length;
    void addDroppedModelAtPosition(payload, insertIndex);
    return;
  }
  if (!targetGesture || targetGesture.touch) return;
  e.preventDefault();
  finishTargetGesture(e.currentTarget as HTMLElement);
}

function onEmptyTargetsDragOver(e: DragEvent): void {
  if (!hasDraggedModel(e) || targetGesture) return;
  e.preventDefault();
  if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
  const el = e.currentTarget as HTMLElement;
  el.setAttribute("data-model-drop-empty", "");
  externalDropEmpty = true;
}

function onEmptyTargetsDragLeave(e: DragEvent): void {
  const el = e.currentTarget as HTMLElement;
  if (!(e.relatedTarget instanceof Node && el.contains(e.relatedTarget))) {
    el.removeAttribute("data-model-drop-empty");
    externalDropEmpty = false;
  }
}

function onEmptyTargetsDrop(e: DragEvent): void {
  if (!hasDraggedModel(e) || targetGesture) return;
  e.preventDefault();
  e.stopPropagation();
  const payload = parseDraggedModelFromEvent(e);
  clearExternalDropVisuals();
  setDraggedModel(null);
  if (!payload) return;
  void addDroppedModelAtPosition(payload, null);
}

function onTouchEndHandle(): void {
  if (targetGesture?.touch) finishTargetGesture(targetGesture.over);
}

function renderTargetRow(target: ComboTargetWithModel, showWeight: boolean): TemplateResult {
  const isSub = target.sub_combo_id != null;
  const isDecisionMode = detailCombo?.priority_mode === "decision";
  const cdBadge = target.in_cooldown ? html` <span class="badge badge-cooldown">⏸</span>` : html``;
  const inactBadge = (target.provider_active === false || target.active === false) ? html` <span class="badge badge-inactive">⏸ inactive</span>` : html``;
  const missingBadge = target.is_missing ? html` <span class="badge badge-missing" title="Model is currently missing from provider catalog. Automatically skipped during routing and will re-enable when rediscovered.">👻 missing</span>` : html``;

  if (isSub) {
    const isExpanded = isSubComboExpanded(target.id);
    const subData = getSubComboData(target.sub_combo_id!);
    const subCombo = subData?.combo;
    const subTargetsCount = subData?.targets?.length;
    const pm = subCombo?.priority_mode ? String(subCombo.priority_mode) : null;

    const descTag = isDecisionMode ? html`
      <div class="target-desc-row" style="margin-top:4px;">
        <input type="text"
               draggable="false"
               class="cw-input"
               style="font-size:0.75rem;padding:2px 6px;width:100%;max-width:280px;"
               placeholder="Routing description for Decision router..."
               title="Semantic description / routing criteria for System One decision routing"
               .value=${target.description ?? ""}
               @dragstart=${(e: DragEvent) => e.stopPropagation()}
               @change=${async (e: Event) => {
                 const val = (e.target as HTMLInputElement).value.trim() || null;
                 await api(`/combos/${detailComboId}/targets/${target.id}`, { method: "PATCH", body: JSON.stringify({ description: val }) });
                 target.description = val;
                 requestUpdate();
               }}>
      </div>` : html``;

    const modelCell = html`
      <div class="subcombo-title-wrap">
        <button
          type="button"
          class="subcombo-toggle-btn"
          aria-expanded=${isExpanded ? "true" : "false"}
          title=${isExpanded ? "Collapse sub-combo" : "Expand sub-combo models"}
          @click=${() => void toggleSubCombo(target.id, target.sub_combo_id!, () => requestUpdate())}>
          ${isExpanded ? icons.caretDown() : icons.chevronRight()}
        </button>
        <span class="chip chip-subcombo">${icons.navCombos()} Sub-Combo</span>
        <strong class="subcombo-name">${target.sub_combo_name ?? "#" + target.sub_combo_id}</strong>
        ${subCombo ? html`<span class="chip chip-strategy" title="Strategy: ${subCombo.strategy}">${subCombo.strategy}</span>` : html``}
        ${pm ? html`<span class="chip chip-pm" title="Priority mode: ${pm}">${pm}</span>` : html``}
        ${subTargetsCount != null ? html`<span class="chip chip-targets-count" title="Configured models in sub-combo">${subTargetsCount} models</span>` : html``}
      </div>
      ${descTag}
    `;

    const actionsCell = html`
      <div class="target-actions-wrap">
        <button class="small" title="Manage dynamic System Prefixes inherited by this sub-combo" @click=${() => {
          if (detailComboId != null) {
            void showTargetPrefixesModal(detailComboId, target.id, target.sub_combo_name ?? `Sub-Combo #${target.sub_combo_id}`, () => {
              void refreshComboDetail();
            });
          }
        }}>
          ${icons.tag()} ${target.system_prefixes_count ? html`<span class="badge" style="margin-left:2px;font-size:0.7rem;padding:1px 4px;">${target.system_prefixes_count}</span>` : html``}
        </button>
        <button
          class="small primary"
          title="Configure sub-combo settings"
          @click=${() => void showEditSubComboModal(target.sub_combo_id!, () => requestUpdate())}>
          ${icons.pencil()}
        </button>
        <button
          class="small"
          title="Add a model target into this sub-combo"
          @click=${() => showAddTarget(target.sub_combo_id!)}>
          ${icons.plus()}
        </button>
        <button
          class="small"
          title=${target.active !== false ? t("combos.target.deactivate_title") : t("combos.target.activate_title")}
          @click=${() => onToggleTargetActive(target.id, target.active !== false)}>
          ${target.active !== false ? html`${icons.pause()}` : html`${icons.play()}`}
        </button>
        <button
          class="small reorder-btn"
          title=${t("combos.target.move_up_title")}
          @click=${() => onChangePriority(target.id, -1)}>
          ${icons.caretUp()}
        </button>
        <button
          class="small reorder-btn"
          title=${t("combos.target.move_down_title")}
          @click=${() => onChangePriority(target.id, 1)}>
          ${icons.caretDown()}
        </button>
        <button
          class="small danger"
          title=${t("combos.target.remove_title")}
          @click=${() => onDeleteTarget(target.id)}>
          ${icons.close()}
        </button>
      </div>
    `;

    return html`
      <tr draggable="true" data-drag-id=${String(target.id)} class="combo-target-card-row subcombo-group-row ${isExpanded ? "subcombo-expanded" : ""}"
        @dragstart=${onTargetDragStart} @dragend=${clearTargetGesture}
        @dragover=${onTargetDragOver} @dragleave=${onTargetDragLeave} @drop=${onTargetDrop}>
        <td class="drag-handle col-target-drag" @touchstart=${onTouchStartHandle} @touchmove=${onTouchMoveHandle} @touchend=${onTouchEndHandle} @touchcancel=${clearTargetGesture}>${icons.dragHandle()}</td>
        <td class="col-target-order">${target.priority_order}</td>
        <td class="col-target-provider"><span class="virtual-provider">${target.provider_id}</span></td>
        <td class="col-target-account"><em>${t("combos.target.na")}</em></td>
        <td class="col-target-model"><div class="target-model-title">${modelCell}</div></td>
        <td class="col-target-context">${(() => {
          if (target.sub_combo_id != null) {
            const subCw = resolveTargetEffectiveCw(target);
            return subCw != null
              ? html`<span title=${String(subCw)}>${formatTokens(subCw)}</span> <small class="muted">(${t("combos.target.sub_combo")})</small>`
              : html`<em>${t("combos.target.sub_combo")}</em>`;
          }
          return target.context_length
            ? html`<span title=${String(target.context_length)}>${formatTokens(target.context_length)}</span>`
            : html`<span class="muted">—</span>`;
        })()}</td>
        ${showWeight ? html`<td class="col-target-weight"><em>${t("combos.target.na")}</em></td>` : html``}
        <td class="col-target-thinking">
          <select class="combo-table-select" .value=${target.thinking_effort ?? ""} @change=${async (e: Event) => {
            const val = (e.target as HTMLSelectElement).value || null;
            await api(`/combos/${detailComboId}/targets/${target.id}`, { method: "PATCH", body: JSON.stringify({ thinking_effort: val }) });
            target.thinking_effort = val; requestUpdate();
          }}>
            <option value="" ?selected=${!target.thinking_effort}>${t("combos.target.thinking_passthrough")}</option>
            ${["none", "low", "medium", "high", "max"].map((ef) => html`<option value=${ef} ?selected=${target.thinking_effort === ef}>${ef}</option>`)}
          </select>
        </td>
        <td class="col-target-profile"><em>${t("combos.target.sub_combo")}</em></td>
        <td class="col-target-cooldown"><em>${t("combos.target.sub_combo")}</em></td>
        <td class="last-test-cell col-target-test-status"><span class="muted">—</span></td>
        <td class="col-target-actions">${actionsCell}</td>
      </tr>
      ${isExpanded ? renderSubComboAccordion(target, showWeight ? 12 : 11, () => requestUpdate()) : html``}
    `;
  }

  const descTag = isDecisionMode ? html`
    <div class="target-desc-row" style="margin-top:3px;">
      <input type="text"
             draggable="false"
             class="cw-input"
             style="font-size:0.75rem;padding:2px 5px;width:100%;max-width:220px;"
             placeholder="Routing description..."
             title="Semantic description / routing criteria for System One decision routing"
             .value=${target.description ?? ""}
             @dragstart=${(e: DragEvent) => e.stopPropagation()}
             @change=${async (e: Event) => {
               const val = (e.target as HTMLInputElement).value.trim() || null;
               await api(`/combos/${detailComboId}/targets/${target.id}`, { method: "PATCH", body: JSON.stringify({ description: val }) });
               target.description = val;
               requestUpdate();
             }}>
    </div>` : html``;
  const modelCell = html`${target.model_display_name || target.model_id || "missing"}${cdBadge}${inactBadge}${missingBadge}${descTag}`;
  const providerCell = html`<a href="#/providers/${encodeURIComponent(target.provider_id)}">${target.provider_id}</a>`;

  // Render accounts selector or display
  let accountCell: TemplateResult;
  if (target.sub_combo_id != null) {
    accountCell = html`—`;
  } else {
    const provAccounts = (state.accounts || []).filter((a) => a.provider_id === target.provider_id);
    if (provAccounts.length <= 1) {
      accountCell = target.account_id ? html`#${target.account_id}` : html`<em>${t("combos.target.rotate")}</em>`;
    } else {
      const isOpen = openAccountMenuTargetId === target.id;
      const selected = target.selected_accounts ?? null;
      let label = t("combos.target.rotate");
      if (selected !== null) {
        if (selected.length === 0) {
          label = "None (skipped)";
        } else if (selected.length === 1) {
          const acc = provAccounts.find((a) => a.id === selected[0]);
          label = acc ? (acc.label || `#${acc.id}`) : `#${selected[0]}`;
        } else if (selected.length === provAccounts.length) {
          label = `All (${provAccounts.length})`;
        } else {
          label = `${selected.length}/${provAccounts.length} selected`;
        }
      }

      const isAllSelected = selected === null || selected.length === provAccounts.length;

      accountCell = html`
        <div class="target-accounts-dropdown ${isOpen ? "open" : ""}" @click=${(e: Event) => e.stopPropagation()}>
          <button type="button" class="target-accounts-btn" @click=${(e: MouseEvent) => {
            e.stopPropagation();
            if (isOpen) {
              openAccountMenuTargetId = null;
              openAccountMenuPos = null;
            } else {
              openAccountMenuTargetId = target.id;
              const btn = e.currentTarget as HTMLElement;
              const rect = btn.getBoundingClientRect();
              const menuWidth = 260;
              const menuMaxHeight = 280;
              const margin = 8;

              let left = rect.left;
              if (left + menuWidth > window.innerWidth - margin) {
                left = Math.max(margin, window.innerWidth - menuWidth - margin);
              }

              let top = rect.bottom + 4;
              if (top + menuMaxHeight > window.innerHeight - margin) {
                const spaceAbove = rect.top - margin;
                if (spaceAbove > 150) {
                  top = Math.max(margin, rect.top - menuMaxHeight - 4);
                }
              }
              openAccountMenuPos = { top, left };
            }
            requestUpdate();
          }}>
            <span>${label}</span>
            <small style="opacity:0.7">▾</small>
          </button>
          ${isOpen && openAccountMenuPos ? html`
            <div class="target-accounts-backdrop" @click=${(e: Event) => {
              e.stopPropagation();
              openAccountMenuTargetId = null;
              openAccountMenuPos = null;
              requestUpdate();
            }}></div>
            <div class="target-accounts-menu"
                 style="top:${openAccountMenuPos.top}px; left:${openAccountMenuPos.left}px;"
                 @click=${(e: Event) => e.stopPropagation()}>
              <label class="target-accounts-item" style="font-weight:600">
                <input type="checkbox"
                       .checked=${isAllSelected}
                       @change=${async (e: Event) => {
                         const chk = (e.target as HTMLInputElement).checked;
                         const newVal = chk ? null : [];
                         await api(`/combos/${detailComboId}/targets/${target.id}`, {
                           method: "PATCH",
                           body: JSON.stringify({ selected_accounts: newVal }),
                         });
                         target.selected_accounts = newVal;
                         requestUpdate();
                       }}>
                <span>All (${t("combos.target.rotate")})</span>
              </label>
              <div class="target-accounts-divider"></div>
              ${provAccounts.map((acc) => {
                const isChecked = selected === null ? true : selected.includes(acc.id);
                return html`
                  <label class="target-accounts-item">
                    <input type="checkbox"
                           .checked=${isChecked}
                           @change=${async (e: Event) => {
                             const chk = (e.target as HTMLInputElement).checked;
                             let currentList: number[] = selected === null
                               ? provAccounts.map((a) => a.id)
                               : [...selected];
                             if (chk) {
                               if (!currentList.includes(acc.id)) currentList.push(acc.id);
                             } else {
                               currentList = currentList.filter((id) => id !== acc.id);
                             }
                             const toSend = currentList.length === provAccounts.length ? null : currentList;
                             await api(`/combos/${detailComboId}/targets/${target.id}`, {
                               method: "PATCH",
                               body: JSON.stringify({ selected_accounts: toSend }),
                             });
                             target.selected_accounts = toSend;
                             requestUpdate();
                           }}>
                    <span>${acc.label ? `${acc.label} (#${acc.id})` : `#${acc.id}`}${acc.active === false ? " (paused)" : ""}</span>
                  </label>
                `;
              })}
            </div>
          ` : html``}
        </div>
      `;
    }
  }

  const contextCell = target.is_missing
    ? html`<span class="muted" title="Model is missing upstream">— (missing)</span>`
    : (target.context_length != null ? html`<span title=${String(target.context_length)}>${formatTokens(target.context_length)}</span>` : html`—`);
  const weightCell = showWeight ? html`<td class="col-target-weight"><input type="number" min="1" draggable="false" @dragstart=${(e: DragEvent) => e.stopPropagation()} .value=${String(target.weight ?? 1)} @change=${async (e: Event) => {
    const val = parseInt((e.target as HTMLInputElement).value, 10) || 1;
    await api(`/combos/${detailComboId}/targets/${target.id}`, { method: "PATCH", body: JSON.stringify({ weight: val }) });
    target.weight = val; requestUpdate();
  }} class="cw-input weight-input" title=${PARAM_TOOLTIPS.weight}></td>` : html``;

  const thinkingCell = html`<td class="col-target-thinking">
    <select class="combo-table-select" .value=${target.thinking_effort ?? ""} @change=${async (e: Event) => {
      const val = (e.target as HTMLSelectElement).value || null;
      await api(`/combos/${detailComboId}/targets/${target.id}`, { method: "PATCH", body: JSON.stringify({ thinking_effort: val }) });
      target.thinking_effort = val; requestUpdate();
    }}>
      <option value="" ?selected=${!target.thinking_effort}>${t("combos.target.thinking_passthrough")}</option>
      ${["none", "low", "medium", "high", "max"].map((ef) => html`<option value=${ef} ?selected=${target.thinking_effort === ef}>${ef}</option>`)}
    </select></td>`;

  const profileCell = html`<td class="col-target-profile">
    ${renderClientProfileSelect({
      className: "combo-table-select-sm",
      value: target.client_profile,
      inheritedProfile: target.model_client_profile,
      allowInherit: true,
      inheritLabel: "Inherit (none)",
      onChange: async (newProfile: ClientProfile | null) => {
        await api(`/combos/${detailComboId}/targets/${target.id}`, {
          method: "PATCH",
          body: JSON.stringify({ client_profile: newProfile }),
        });
        target.client_profile = newProfile;
        requestUpdate();
      },
    })}
  </td>`;

  const cooldownCell = html`<td class="col-target-cooldown">
    <div style="display:flex;align-items:center;gap:4px">
      <select class="combo-table-select-sm" @change=${async (e: Event) => {
        const val = (e.target as HTMLSelectElement).value || null;
        await api(`/combos/${detailComboId}/targets/${target.id}`, { method: "PATCH", body: JSON.stringify({ cooldown_mode: val }) });
        target.cooldown_mode = val as CooldownMode | null; requestUpdate();
      }}>
        <option value="" ?selected=${!target.cooldown_mode && target.cooldown_base_secs == null}>${t("combos.target.inherit")}</option>
        <option value="none" ?selected=${target.cooldown_mode === "none" || target.cooldown_base_secs === 0}>${t("combos.target.disabled")}</option>
        <option value="flat" ?selected=${target.cooldown_mode === "flat" && target.cooldown_base_secs !== 0}>${t("combos.detail.mode.flat")}</option>
        <option value="exponential" ?selected=${target.cooldown_mode === "exponential" && target.cooldown_base_secs !== 0}>${t("combos.detail.mode.exponential")}</option>
      </select>
    </div></td>`;

  const tr = detailComboId != null ? state.comboTestResults[detailComboId]?.find((r) => r.target_id === target.id) : undefined;
  const lastTestCell = !tr ? html`<span class="muted">—</span>` : (tr.skipped ? html`<span class="status-pill off">skipped</span>` : html`<span class=${"status-pill " + statusPillClass(tr.status)}>${String(tr.status)}</span>${tr.elapsed_ms != null ? html` <small>${tr.elapsed_ms}ms</small>` : html``}`);

  return html`<tr draggable="true" data-drag-id=${String(target.id)} class="combo-target-card-row ${target.is_missing ? "target-ghost" : ""}"
    @dragstart=${onTargetDragStart} @dragend=${clearTargetGesture}
        @dragover=${onTargetDragOver} @dragleave=${onTargetDragLeave} @drop=${onTargetDrop}>
    <td class="drag-handle col-target-drag" @touchstart=${onTouchStartHandle} @touchmove=${onTouchMoveHandle} @touchend=${onTouchEndHandle} @touchcancel=${clearTargetGesture}>${icons.dragHandle()}</td>
    <td class="col-target-order">${target.priority_order}</td>
    <td class="col-target-provider">${providerCell}</td>
    <td class="col-target-account">${accountCell}</td>
    <td class="col-target-model"><div class="target-model-title">${modelCell}</div></td>
    <td class="col-target-context">${contextCell}</td>
    ${weightCell}${thinkingCell}${profileCell}${cooldownCell}
    <td class="last-test-cell col-target-test-status">${lastTestCell}</td>
    <td class="col-target-actions">
      <div class="target-actions-wrap">
        <button class="small" title="Manage dynamic System Prefixes" @click=${() => {
          if (detailComboId != null) {
            void showTargetPrefixesModal(detailComboId, target.id, target.model_display_name || target.model_id, () => {
              void refreshComboDetail();
            });
          }
        }}>
          ${icons.tag()} ${target.system_prefixes_count ? html`<span class="badge" style="margin-left:2px;font-size:0.7rem;padding:1px 4px;">${target.system_prefixes_count}</span>` : html``}
        </button>
        <button class="small primary" title=${t("combos.target.test_title")} @click=${(e: Event) => onTestTarget(target.id, target.model_row_id, e)}>${icons.flask()}<span class="target-action-label">${t("combos.target.test_btn")}</span></button>
        <button class="small" title=${target.active !== false ? t("combos.target.deactivate_title") : t("combos.target.activate_title")} @click=${() => onToggleTargetActive(target.id, target.active !== false)}>${target.active !== false ? html`${icons.pause()}` : html`${icons.play()}`}</button>
        <button class="small reorder-btn" title=${t("combos.target.move_up_title")} @click=${() => onChangePriority(target.id, -1)}>${icons.caretUp()}</button>
        <button class="small reorder-btn" title=${t("combos.target.move_down_title")} @click=${() => onChangePriority(target.id, 1)}>${icons.caretDown()}</button>
        ${target.in_cooldown ? html`<button class="small" title=${t("combos.target.reset_cd_title")} @click=${() => onResetCooldown(target.id)}>${icons.refresh()}</button>` : html``}
        <button class="small danger" title=${t("combos.target.remove_title")} @click=${() => onDeleteTarget(target.id)}>${icons.close()}</button>
      </div>
    </td>
  </tr>`;
}

function renderComboDetail(): TemplateResult {
  if (!detailCombo) return html`<div class="loading">${t("combos.target.load_error")}</div>`;
  const combo = detailCombo;
  const pm = priorityModeOf(combo);
  const showWeight = pm === "weighted";
  const targets = [...detailTargets].sort((a, b) => a.priority_order - b.priority_order);
  const activeTargets = targets.filter((t) => t.active !== false && t.provider_active !== false);
  const knownCtx = activeTargets
    .map((t) => resolveTargetEffectiveCw(t))
    .filter((c): c is number => c != null && c > 0);
  const autoCw = knownCtx.length > 0 ? Math.min(...knownCtx) : null;
  const autoCwLabel = autoCw != null ? formatTokens(autoCw) : "—";
  const overrideCw = combo.context_window ?? null;
  const effectiveCw = overrideCw != null && autoCw != null ? Math.min(overrideCw, autoCw) : (overrideCw ?? autoCw);
  const effectiveCwLabel = effectiveCw != null ? formatTokens(effectiveCw) : "—";

  const knownMot = targets
    .map((t) => t.max_output_tokens)
    .filter((c): c is number => c != null && c > 0);
  const autoMot = knownMot.length > 0 ? Math.min(...knownMot) : null;
  const autoMotLabel = autoMot != null ? formatTokens(autoMot) : "—";
  const overrideMot = combo.max_output_tokens ?? null;
  const effectiveMot = overrideMot != null && autoMot != null ? Math.min(overrideMot, autoMot) : (overrideMot ?? autoMot);
  const effectiveMotLabel = effectiveMot != null ? formatTokens(effectiveMot) : "—";
  const cds = targets.filter((t) => t.in_cooldown);
  const weightTh = showWeight ? html`<th><abbr title=${PARAM_TOOLTIPS.weight}>${t("combos.detail.col.weight")}</abbr></th>` : html``;

  const pmHasParams = pm === "lkgp" || pm === "least_used" || pm === "p2c" || pm === "weighted" || pm === "decision";
  const cdHasParams = cooldownModeOf(combo) === "exponential";

  return html`
    <div class="combo-detail-header-card">
      <div class="combo-header-top-row">
        <a href="#/combos" class="back-link combo-back-link" title=${t("combos.detail.back")}>${icons.arrowLeft()} <span class="combo-back-label">${t("combos.detail.back")}</span></a>
        <div class="combo-header-identity">
          <div class="combo-title-wrap">
            <h2 class="combo-header-title">${combo.name}</h2>
            <button type="button" class="combo-title-edit-btn" @click=${onRenameCombo} title="${t("combos.detail.rename_tooltip", { defaultValue: "Rename combo" })}" aria-label="${t("combos.detail.rename", { defaultValue: "Rename" })}">
              ${icons.pencil()}
            </button>
          </div>
          <div class="combo-header-pills">
            <span class="subcombo-meta-pill" title="Combo ID">#${combo.id}</span>
            <span class="subcombo-meta-pill mode" title="Priority Mode: ${PRIORITY_MODE_LABELS[pm]}">${PRIORITY_MODE_LABELS[pm]}</span>
            <span class="subcombo-meta-pill info" title="Targets configured">${targets.length} ${targets.length === 1 ? "target" : "targets"}</span>
          </div>
        </div>
        <div class="combo-header-quick-actions">
          <button type="button" class="button small secondary combo-rename-btn" @click=${onRenameCombo} title="${t("combos.detail.rename_tooltip", { defaultValue: "Rename combo" })}" aria-label="${t("combos.detail.rename", { defaultValue: "Rename" })}">
            ${icons.pencil()} <span>${t("combos.detail.rename", { defaultValue: "Rename" })}</span>
          </button>
          <button type="button" class="button small secondary" @click=${onCloneCombo} title="${t("combos.detail.clone_tooltip", { defaultValue: "Clone combo" })}" aria-label="Clone">
            ${icons.copy()} <span>Clone</span>
          </button>
          <button type="button" class="button small danger" @click=${onDeleteCombo} title="${t("combos.detail.delete_tooltip", { defaultValue: "Delete combo" })}" aria-label="${t("combos.detail.delete")}">
            ${icons.trash()} <span>${t("combos.detail.delete")}</span>
          </button>
        </div>
      </div>

      <div class="combo-header-controls-card">
        <div class="combo-control-group">
          <span class="combo-control-label">${t("combos.detail.strategy")}</span>
          <select class="combo-strategy-select" aria-label=${t("combos.detail.strategy")} .value=${combo.strategy} @change=${(e: Event) => patchCombo(detailComboId!, { strategy: (e.target as HTMLSelectElement).value })}>
            ${["priority", "round_robin", "shuffle"].map((s) => html`<option value=${s} ?selected=${combo.strategy === s}>${s}</option>`)}
          </select>
        </div>

        <div class="combo-control-divider"></div>

        <div class="combo-control-group">
          <span class="combo-control-label">${t("combos.detail.race_size")}</span>
          <input type="number" min="1" max="8" .value=${String(combo.race_size)} @change=${(e: Event) => {
            const val = parseInt((e.target as HTMLInputElement).value, 10);
            if (Number.isFinite(val) && val >= 1 && val <= 8) patchCombo(detailComboId!, { race_size: val });
          }} class="race-input" aria-label=${t("combos.detail.race_size")} title="Parallel race attempts (1-8)">
        </div>

        <div class="combo-control-divider"></div>

        <label class="combo-toggle-control" title=${t("combos.detail.predictive_rl_hint")}>
          <input type="checkbox" ?checked=${combo.preventive_rate_limit ?? false} @change=${(e: Event) => patchCombo(detailComboId!, { preventive_rate_limit: (e.target as HTMLInputElement).checked })}>
          <span class="combo-toggle-icon">${icons.lightning()}</span>
          <span class="combo-toggle-label">${t("combos.detail.predictive_rl")}</span>
        </label>
      </div>
    </div>
    <div class="combo-settings-grid">
      <div class="combo-settings-bar combo-settings-field combo-context-window-bar">
        <span class="combo-field-label"><abbr title=${t("combos.detail.override_hint")}>${t("combos.detail.context_window")}</abbr></span>
        <input type="number" min="1" placeholder="auto (${autoCwLabel})" .value=${overrideCw != null ? String(overrideCw) : ""} @change=${(e: Event) => onNumInput("context_window", e)} class="cw-input" aria-label=${t("combos.detail.context_window")} title=${t("combos.detail.override_hint")}>
        <span class="cw-hint">${t("combos.detail.auto", { value: autoCwLabel })} · ${t("combos.detail.effective", { value: effectiveCwLabel })}</span>
      </div>
      <div class="combo-settings-bar combo-settings-field combo-context-window-bar">
        <span class="combo-field-label"><abbr title=${t("combos.detail.override_hint")}>${t("combos.detail.max_output_tokens")}</abbr></span>
        <input type="number" min="1" placeholder="auto (${autoMotLabel})" .value=${overrideMot != null ? String(overrideMot) : ""} @change=${(e: Event) => onNumInput("max_output_tokens", e)} class="cw-input" aria-label=${t("combos.detail.max_output_tokens")} title=${t("combos.detail.override_hint")}>
        <span class="cw-hint">${t("combos.detail.auto", { value: autoMotLabel })} · ${t("combos.detail.effective", { value: effectiveMotLabel })}</span>
      </div>
      ${renderPriorityModeBar(combo)}
      ${renderCooldownBar(combo)}
      ${renderModalityGateBar(combo)}
      ${renderSanitizeResponseBar(combo)}
      ${renderPricingBar(combo)}
    </div>
    ${renderPricingSchedulePanel(combo)}
     ${renderTimeoutOverridesPanel(combo.id)}
    ${(pmHasParams || cdHasParams) ? html`<div class="combo-settings-params">
      ${pmHasParams ? renderPriorityModeParams(combo) : html``}
      ${cdHasParams ? renderCooldownParams(combo) : html``}
    </div>` : html``}
    ${cds.length > 0 ? html`<div class="cooldown-banner">${icons.pause()} ${t("combos.detail.cooldown_banner", { count: cds.length, total: targets.length })}</div>` : html``}
    <section class="detail-section"><div class="section-header"><h3>${t("combos.detail.targets_heading", { count: targets.length })}</h3>
      <div class="actions"><button @click=${(e: Event) => detailComboId && testAllTargets(detailComboId, e)}>${icons.flask()} ${t("combos.detail.test_all")}</button><button class="primary" @click=${() => showAddTarget(combo.id)}>${icons.plus()} ${t("combos.detail.add_target")}</button></div></div>
      ${targets.length === 0 ? html`<p class="empty combo-targets-dropzone" @dragover=${onEmptyTargetsDragOver} @dragleave=${onEmptyTargetsDragLeave} @drop=${onEmptyTargetsDrop}>${t("combos.detail.targets_empty")}</p>` : html`<div class="table-wrap"><table class="combo-targets-table">
        <thead><tr><th></th><th>${t("combos.detail.col.priority")}</th><th>${t("combos.detail.col.provider")}</th><th>${t("combos.detail.col.account")}</th><th>${t("combos.detail.col.model")}</th><th>${t("combos.detail.col.context")}</th>${weightTh}<th>${t("combos.detail.col.thinking")}</th><th>${t("combos.detail.col.client_profile")}</th><th>${t("combos.detail.col.cooldown")}</th><th>${t("combos.detail.col.last_test")}</th><th>${t("combos.detail.col.actions")}</th></tr></thead>
        <tbody>${repeat(targets, target => target.id, target => renderTargetRow(target, showWeight))}</tbody></table></div>`}
    </section>`;
}

export async function refreshComboDetail(): Promise<void> {
  if (!detailComboId) return;
  try {
    const [combo, targets] = await Promise.all([
      api("/combos/" + detailComboId).catch(() => null) as Promise<Combo | null>,
      api("/combos/" + detailComboId + "/targets") as Promise<ComboTargetWithModel[]>,
    ]);
    detailCombo = combo;
    detailTargets = targets || [];
    clearSubComboCache();
    for (const tgt of detailTargets) {
      if (tgt.sub_combo_id != null) {
        void loadSubComboData(tgt.sub_combo_id, () => requestUpdate(), true);
      }
    }
    requestUpdate();
  } catch (err: unknown) {
    console.error("[openproxy] refreshComboDetail failed:", err);
  }
}

export async function mountCombos(
  opts: { detailId?: number } = {},
  target?: HTMLElement | null | string,
): Promise<(() => void) | void> {
  const container = (target instanceof HTMLElement) ? target : document.getElementById("main");
  if (!container) return;

  if (opts.detailId) {
    clearTargetGesture();
    detailComboId = opts.detailId; detailCombo = null; detailTargets = [];
    return createView<{ combo: Combo | null; targets: ComboTargetWithModel[] }>({
      container,
      loader: async () => {
        if (!state.accounts || state.accounts.length === 0) {
          try {
            state.accounts = (await api("/accounts")) as typeof state.accounts;
          } catch {
            // ignore
          }
        }
        const [combo, targets] = await Promise.all([
          api("/combos/" + opts.detailId).catch(() => null) as Promise<Combo | null>,
          api("/combos/" + opts.detailId + "/targets") as Promise<ComboTargetWithModel[]>,
        ]);
        return { combo, targets: targets || [] };
      },
      onLoaded: (data) => {
        detailCombo = data.combo;
        detailTargets = data.targets;
        clearSubComboCache();
         if (data.combo) loadComboTimeoutOverrides(data.combo);
        for (const tgt of data.targets) {
          if (tgt.sub_combo_id != null) {
            void loadSubComboData(tgt.sub_combo_id, () => requestUpdate(), true);
          }
        }
      },
      render: () => renderComboDetail(),
      loading: () => html`<div class="loading">${t("common.loading")}</div>`,
      error: (err) => html`<div class="banner banner-error">${err instanceof Error ? err.message : String(err)}</div>`,
    });
  }
  return createView<Combo[]>({
    container,
    loader: () => api("/combos") as Promise<Combo[]>,
    onLoaded: (combos) => {
      state.combos = combos;
      // Health loads after the grid is usable: the columns fill in when the
      // aggregate lands, and a failure leaves them as em dashes.
      void loadComboHealth();
    },
    render: () => renderCombosList(),
    loading: () => html`<div class="loading">${t("common.loading")}</div>`,
    empty: () => false,
    error: (err) => html`<div class="banner banner-error">${err instanceof Error ? err.message : String(err)}</div>`,
  });
}
