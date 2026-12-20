import { html, type TemplateResult } from 'lit-html';
import { repeat } from 'lit-html/directives/repeat.js';
import { state } from "../state/index.js";
import { api } from "../state/api.js";
import { requestUpdate } from "../state/reactive.js";
import { createView } from "../lib/view-utils.js";
import { showToast } from "../components/toast.js";
import { testAllTargets, priorityModeOf, cooldownModeOf } from "../handlers/combo-handlers.js";
import { showAddTarget } from "../handlers/combo-target-handlers/index.js";
import { icons } from "../lib/icons.js";
import { t } from "../i18n/index.js";
import { PRIORITY_MODE_LABELS } from "../lib/constants.js";
import type { Combo, ComboTargetWithModel } from "../lib/types/api.js";
import {
  loadSubComboData,
  resolveTargetEffectiveCw,
  clearSubComboCache,
} from "./combos/subcombo-group.js";
import { renderCombosList, loadComboHealth } from "./combos/combos-list.js";
import { getAnalyticsRange, subscribeAnalyticsRange, subscribeUtcDay } from "../state/analytics-range.js";
import {
  loadComboTimeoutOverrides,
  renderTimeoutOverridesPanel,
} from "./combos/timeout-overrides-panel.js";

import {
  PARAM_TOOLTIPS,
  formatTokens,
  renderPricingBar,
  renderPricingSchedulePanel,
  renderPriorityModeBar,
  renderPriorityModeParams,
  renderCooldownBar,
  renderCooldownParams,
  renderModalityGateBar,
  renderSanitizeResponseBar,
  type ComboSettingsBarDeps,
} from "./combos/combo-settings-bars.js";
import { createComboDnd } from "./combos/combo-dnd.js";
import { createComboActions } from "./combos/combo-actions.js";
import { renderTargetRow, type ComboTargetRowDeps } from "./combos/combo-target-row.js";
let detailComboId: number | null = null;
let detailCombo: Combo | null = null;
let detailTargets: ComboTargetWithModel[] = [];

const settingsBarDeps: ComboSettingsBarDeps = {
  getDetailComboId: () => detailComboId,
  patchCombo,
  onNumInput,
  onFloatInput,
  patchComboPricingFromBar,
  refreshComboDetail,
};

const {
  orderedTargets,
  clearTargetGesture,
  executeTargetReorder,
  onTouchStartHandle,
  onTouchMoveHandle,
  onTouchEndHandle,
  onTargetDragStart,
  onTargetDragOver,
  onTargetDragLeave,
  onTargetDrop,
  onEmptyTargetsDragOver,
  onEmptyTargetsDragLeave,
  onEmptyTargetsDrop,
} = createComboDnd({
  getDetailComboId: () => detailComboId,
  getDetailTargets: () => detailTargets,
  setDetailTargets: (targets) => { detailTargets = targets; },
  refreshComboDetail,
});

const {
  onRenameCombo,
  onDeleteCombo,
  onCloneCombo,
  onToggleTargetActive,
  onDeleteTarget,
  onChangePriority,
  onResetCooldown,
  onTestTarget,
} = createComboActions({
  getDetailComboId: () => detailComboId,
  getDetailCombo: () => detailCombo,
  getDetailTargets: () => detailTargets,
  clearDetailSelection: () => {
    detailComboId = null;
    detailCombo = null;
    detailTargets = [];
  },
  setDetailComboId: (id: number) => {
    detailComboId = id;
  },
  setDetailTargets: (targets) => { detailTargets = targets; },
  orderedTargets,
  executeTargetReorder,
  refreshComboDetail,
});

const targetRowDeps: ComboTargetRowDeps = {
  getDetailComboId: () => detailComboId,
  getDetailCombo: () => detailCombo,
  clearTargetGesture,
  onTouchStartHandle,
  onTouchMoveHandle,
  onTouchEndHandle,
  onTargetDragStart,
  onTargetDragOver,
  onTargetDragLeave,
  onTargetDrop,
  onToggleTargetActive,
  onDeleteTarget,
  onChangePriority,
  onResetCooldown,
  onTestTarget,
  refreshComboDetail,
};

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
  const discEl = bar.querySelector<HTMLInputElement>("input[data-rate='discount']");
  if (!inEl || !outEl || !cachedEl) return;
  const inRaw = inEl.value.trim();
  const outRaw = outEl.value.trim();
  const cachedRaw = cachedEl.value.trim();
  const discRaw = discEl ? discEl.value.trim() : "";
  const discountPct = discRaw === "" ? 0 : parseFloat(discRaw);
  const discValid = Number.isFinite(discountPct) && discountPct >= 0 && discountPct < 100;
  if (discEl) discEl.toggleAttribute("aria-invalid", !discValid);
  if (!discValid) {
    showToast("Discount must be between 0 and 99.99%", "error");
    return;
  }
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
      pricing_discount_pct: discountPct,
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
    pricing_discount_pct: discountPct,
  });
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
      ${renderPriorityModeBar(combo, settingsBarDeps)}
      ${renderCooldownBar(combo, settingsBarDeps)}
      ${renderModalityGateBar(combo, settingsBarDeps)}
      ${renderSanitizeResponseBar(combo, settingsBarDeps)}
      ${renderPricingBar(combo, settingsBarDeps)}
    </div>
    ${renderPricingSchedulePanel(combo, settingsBarDeps)}
     ${renderTimeoutOverridesPanel(combo.id)}
    ${(pmHasParams || cdHasParams) ? html`<div class="combo-settings-params">
      ${pmHasParams ? renderPriorityModeParams(combo, settingsBarDeps) : html``}
      ${cdHasParams ? renderCooldownParams(combo, settingsBarDeps) : html``}
    </div>` : html``}
    ${cds.length > 0 ? html`<div class="cooldown-banner">${icons.pause()} ${t("combos.detail.cooldown_banner", { count: cds.length, total: targets.length })}</div>` : html``}
    <section class="detail-section"><div class="section-header"><h3>${t("combos.detail.targets_heading", { count: targets.length })}</h3>
      <div class="actions"><button @click=${(e: Event) => detailComboId && testAllTargets(detailComboId, e)}>${icons.flask()} ${t("combos.detail.test_all")}</button><button class="primary" @click=${() => showAddTarget(combo.id)}>${icons.plus()} ${t("combos.detail.add_target")}</button></div></div>
      ${targets.length === 0 ? html`<p class="empty combo-targets-dropzone" @dragover=${onEmptyTargetsDragOver} @dragleave=${onEmptyTargetsDragLeave} @drop=${onEmptyTargetsDrop}>${t("combos.detail.targets_empty")}</p>` : html`<div class="table-wrap"><table class="combo-targets-table">
        <thead><tr><th></th><th>${t("combos.detail.col.priority")}</th><th>${t("combos.detail.col.provider")}</th><th>${t("combos.detail.col.account")}</th><th>${t("combos.detail.col.model")}</th><th>${t("combos.detail.col.context")}</th>${weightTh}<th>${t("combos.detail.col.thinking")}</th><th>${t("combos.detail.col.client_profile")}</th><th>${t("combos.detail.col.cooldown")}</th><th>${t("combos.detail.col.last_test")}</th><th>${t("combos.detail.col.actions")}</th></tr></thead>
        <tbody>${repeat(targets, target => target.id, target => renderTargetRow(target, showWeight, targetRowDeps))}</tbody></table></div>`}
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
  let unsubscribe: (() => void) | undefined;
  return createView<Combo[]>({
    container,
    loader: () => api("/combos") as Promise<Combo[]>,
    onLoaded: (combos) => {
      state.combos = combos;
      // Health loads after the grid is usable: the columns fill in when the
      // aggregate lands, and a failure leaves them as em dashes.
      const stopRange = subscribeAnalyticsRange(() => void loadComboHealth());
      const stopDay = subscribeUtcDay(() => {
        if (getAnalyticsRange() === "today") void loadComboHealth();
      });
      unsubscribe = () => { stopRange(); stopDay(); };
      void loadComboHealth();
    },
    cleanup: () => unsubscribe?.(),
    render: () => renderCombosList(),
    loading: () => html`<div class="loading">${t("common.loading")}</div>`,
    empty: () => false,
    error: (err) => html`<div class="banner banner-error">${err instanceof Error ? err.message : String(err)}</div>`,
  });
}
