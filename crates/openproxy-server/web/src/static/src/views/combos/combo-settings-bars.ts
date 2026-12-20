import { html, type TemplateResult } from 'lit-html';
import { t } from "../../i18n/index.js";
import { PRIORITY_MODE_TOOLTIPS, COOLDOWN_MODE_TOOLTIPS } from "../../lib/constants.js";
import { priorityModeOptions, cooldownModeOptions, priorityModeOf, cooldownModeOf } from "../../handlers/combo-handlers.js";
import type { Combo } from "../../lib/types/api.js";
import { parsePricingSchedule, resolvePricing } from "../../lib/pricing-schedule.js";
import { showPricingScheduleEditor } from "./pricing-schedule-editor.js";

export interface ComboSettingsBarDeps {
  getDetailComboId: () => number | null;
  patchCombo: (id: number, body: Record<string, unknown>) => Promise<void>;
  onNumInput: (field: string, e: Event) => Promise<void>;
  onFloatInput: (field: string, e: Event) => Promise<void>;
  patchComboPricingFromBar: (bar: HTMLElement | null) => Promise<void>;
  refreshComboDetail: () => Promise<void>;
}

export const PARAM_TOOLTIPS = {
  exploration_rate: "Probability (0.0–1.0) of trying a different target instead of the best-known one. 0.1 = 10% exploration. The exploration is priority-weighted: targets positioned first in the combo are more likely to be explored. Higher exploration rates discover alternatives faster but may pick suboptimal targets.",
  base_secs: "Initial cooldown duration in seconds. For exponential mode, this is multiplied by factor^(failures-1).",
  factor: "Multiplier applied to the cooldown after each failure. 2 = doubling.",
  max_secs: "Maximum cooldown duration in seconds. The exponential growth is capped at this value.",
  window_secs: "How far back to look at usage data for the selection algorithm. 3600 = 1 hour.",
  weight: "Relative weight for weighted random selection. Higher = more likely to be selected. Default 1.",
};


export function formatTokens(n: number): string {
  if (n >= 1_000_000) return (n / 1_000_000).toFixed(1).replace(/\.0$/, "") + "M";
  return n >= 1_000 ? (n / 1_000).toFixed(0) + "k" : String(n);
}


/** Combo list price. When both rates are set, every request routed through the
 *  combo bills at them — member model prices (often missing entirely) never
 *  enter the bill. The cached-input rate is optional and priced in dollars;
 *  blank bills cache reads at the input rate. Blank both base fields to inherit
 *  again. */
export function renderPricingBar(combo: Combo, deps: ComboSettingsBarDeps): TemplateResult {
  const hasPrice = combo.pricing_input_per_1m != null && combo.pricing_output_per_1m != null;
  const discountPct = combo.pricing_discount_pct ?? 0;
  const hasDiscount = Number.isFinite(discountPct) && discountPct > 0 && discountPct < 100;
  const eff = (v: number): number => v * (1 - discountPct / 100);
  const rate = (v: number | null | undefined): string => (v != null ? String(v) : "");
  const discountVal = discountPct > 0 ? String(discountPct) : "";
  return html`<div class="combo-settings-bar combo-settings-field combo-pricing-bar">
    <span class="combo-field-label"><abbr title=${t("combos.detail.pricing_hint")}>${t("combos.detail.pricing")}</abbr></span>
    <label class="combo-field-subfield">
      <abbr title="Official list USD per 1M input tokens">${t("combos.detail.pricing_in")}</abbr>
      <input type="number" min="0" step="0.0001" data-rate="input" class="cw-input"
        .value=${rate(combo.pricing_input_per_1m)}
        placeholder=${t("combos.detail.pricing_inherit")}
        @change=${(e: Event) => void deps.patchComboPricingFromBar((e.target as HTMLElement).closest(".combo-pricing-bar"))}>
    </label>
    <label class="combo-field-subfield">
      <abbr title="Official list USD per 1M output tokens">${t("combos.detail.pricing_out")}</abbr>
      <input type="number" min="0" step="0.0001" data-rate="output" class="cw-input"
        .value=${rate(combo.pricing_output_per_1m)}
        placeholder=${t("combos.detail.pricing_inherit")}
        @change=${(e: Event) => void deps.patchComboPricingFromBar((e.target as HTMLElement).closest(".combo-pricing-bar"))}>
    </label>
    <label class="combo-field-subfield">
      <abbr title=${t("combos.detail.pricing_cached_hint")}>${t("combos.detail.pricing_cached")}</abbr>
      <input type="number" min="0" step="0.0001" data-rate="cached" class="cw-input"
        .value=${rate(combo.pricing_cached_per_1m)}
        placeholder=${t("combos.detail.pricing_cached_default")}
        @change=${(e: Event) => void deps.patchComboPricingFromBar((e.target as HTMLElement).closest(".combo-pricing-bar"))}>
    </label>
    <label class="combo-field-subfield">
      <abbr title="Percentage discount [0, 100) applied to official list price for billing, models catalog, and checkout">Disc %</abbr>
      <input type="number" min="0" max="99.99" step="0.1" data-rate="discount" class="cw-input"
        .value=${discountVal}
        placeholder="0"
        @change=${(e: Event) => void deps.patchComboPricingFromBar((e.target as HTMLElement).closest(".combo-pricing-bar"))}>
    </label>
    ${hasPrice && hasDiscount
      ? html`<span class="muted">Effective: ${fmtRate(eff(combo.pricing_input_per_1m!))} / ${fmtRate(eff(combo.pricing_output_per_1m!))} (-${discountPct}%)</span>`
      : hasPrice
        ? html`<span class="muted">${t("combos.detail.pricing_own")}</span>`
        : hasDiscount
          ? html`<span class="muted">-${discountPct}% off active price</span>`
          : html`<span class="muted">${t("combos.detail.pricing_inherit")}</span>`}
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
export function renderPricingSchedulePanel(combo: Combo, deps: ComboSettingsBarDeps): TemplateResult {
  const open = (): void =>
    showPricingScheduleEditor({ combo, onSaved: () => void deps.refreshComboDetail() });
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




export function renderPriorityModeBar(combo: Combo, deps: ComboSettingsBarDeps): TemplateResult {
  const pm = priorityModeOf(combo);
  return html`<div class="combo-settings-bar combo-settings-field">
    <span class="combo-field-label"><abbr title=${PRIORITY_MODE_TOOLTIPS[pm]}>${t("combos.detail.priority_mode")}</abbr></span>
    <select aria-label=${t("combos.detail.priority_mode")} @change=${(e: Event) => deps.patchCombo(deps.getDetailComboId()!, { priority_mode: (e.target as HTMLSelectElement).value })}>${priorityModeOptions(pm)}</select>
  </div>`;
}

export function renderPriorityModeParams(combo: Combo, deps: ComboSettingsBarDeps): TemplateResult {
  const pm = priorityModeOf(combo);
  let body: TemplateResult | null = null;
  if (pm === "lkgp") {
    body = html`<label><abbr title=${PARAM_TOOLTIPS.exploration_rate}>Exploration Rate</abbr><input type="number" min="0" max="1" step="0.05" .value=${combo.lkgp_exploration_rate != null ? String(combo.lkgp_exploration_rate) : ""} placeholder="0.1" @change=${(e: Event) => deps.onFloatInput("lkgp_exploration_rate", e)} class="cw-input"></label>`;
  } else if (pm === "least_used" || pm === "p2c") {
    body = html`<label><abbr title=${PARAM_TOOLTIPS.window_secs}>Window (s)</abbr><input type="number" min="1" .value=${combo.selection_window_secs != null ? String(combo.selection_window_secs) : ""} placeholder="3600" @change=${(e: Event) => deps.onNumInput("selection_window_secs", e)} class="cw-input"></label>`;
  } else if (pm === "weighted") {
    body = html`<span class="muted">${t("combos.detail.weighted_hint")}</span>`;
  } else if (pm === "decision") {
    body = html`
      <label><abbr title="System One model used for real-time prompt classification and routing (e.g., jev-latest, laya)">Decision Model</abbr><input type="text" .value=${combo.decision_model || ""} placeholder="jev-latest" @change=${(e: Event) => deps.patchCombo(deps.getDetailComboId()!, { decision_model: (e.target as HTMLInputElement).value.trim() || null })} class="cw-input"></label>
      <label><abbr title="Timeout in milliseconds for the System One routing call before falling back to default priority">Timeout (ms)</abbr><input type="number" min="10" .value=${combo.decision_timeout_ms != null ? String(combo.decision_timeout_ms) : ""} placeholder="150" @change=${(e: Event) => deps.onNumInput("decision_timeout_ms", e)} class="cw-input"></label>`;
  }
  if (!body) return html``;
  return html`<details class="combo-mode-params" open><summary>${t("combos.detail.parameters")}</summary><div class="combo-mode-params-body">${body}</div></details>`;
}

export function renderCooldownBar(combo: Combo, deps: ComboSettingsBarDeps): TemplateResult {
  const cm = cooldownModeOf(combo);
  return html`<div class="combo-settings-bar combo-settings-field">
    <span class="combo-field-label"><abbr title=${COOLDOWN_MODE_TOOLTIPS[cm]}>${t("combos.detail.cooldown_mode")}</abbr></span>
    <select aria-label=${t("combos.detail.cooldown_mode")} @change=${(e: Event) => deps.patchCombo(deps.getDetailComboId()!, { cooldown_mode: (e.target as HTMLSelectElement).value })}>${cooldownModeOptions(cm, { flat: t("combos.detail.mode.flat"), exponential: t("combos.detail.mode.exponential"), none: t("combos.detail.mode.disabled") })}</select>
  </div>`;
}

export function renderCooldownParams(combo: Combo, deps: ComboSettingsBarDeps): TemplateResult {
  if (cooldownModeOf(combo) !== "exponential") return html``;
  return html`<details class="combo-mode-params" open><summary>${t("combos.detail.parameters")}</summary><div class="combo-mode-params-body">
    <label><abbr title=${PARAM_TOOLTIPS.base_secs}>Base (s)</abbr><input type="number" min="1" .value=${combo.cooldown_base_secs != null ? String(combo.cooldown_base_secs) : ""} placeholder="60" @change=${(e: Event) => deps.onNumInput("cooldown_base_secs", e)} class="cw-input"></label>
    <label><abbr title=${PARAM_TOOLTIPS.factor}>Factor</abbr><input type="number" min="2" .value=${combo.cooldown_factor != null ? String(combo.cooldown_factor) : ""} placeholder="2" @change=${(e: Event) => deps.onNumInput("cooldown_factor", e)} class="cw-input"></label>
    <label><abbr title=${PARAM_TOOLTIPS.max_secs}>Max (s)</abbr><input type="number" min="1" .value=${combo.cooldown_max_secs != null ? String(combo.cooldown_max_secs) : ""} placeholder="3600" @change=${(e: Event) => deps.onNumInput("cooldown_max_secs", e)} class="cw-input"></label>
  </div></details>`;
}

export function renderModalityGateBar(combo: Combo, deps: ComboSettingsBarDeps): TemplateResult {
  const value = combo.modality_gate === true ? "on" : combo.modality_gate === false ? "off" : "";
  const onSelect = (e: Event): void => {
    const raw = (e.target as HTMLSelectElement).value;
    const next = raw === "on" ? true : raw === "off" ? false : null;
    void deps.patchCombo(deps.getDetailComboId()!, { modality_gate: next });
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

export function renderSanitizeResponseBar(combo: Combo, deps: ComboSettingsBarDeps): TemplateResult {
  const isSanitizeOn = combo.sanitize_response === true;
  const value = isSanitizeOn ? "on" : combo.sanitize_response === false ? "off" : "";
  const onSelect = (e: Event): void => {
    const raw = (e.target as HTMLSelectElement).value;
    const next = raw === "on" ? true : raw === "off" ? false : null;
    void deps.patchCombo(deps.getDetailComboId()!, { sanitize_response: next });
  };
  const onRealModelBlur = (e: Event): void => {
    const val = (e.target as HTMLInputElement).value.trim();
    void deps.patchCombo(deps.getDetailComboId()!, { real_model_id: val.length > 0 ? val : null });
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
            void deps.patchCombo(deps.getDetailComboId()!, { purge_reasoning: checked });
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
