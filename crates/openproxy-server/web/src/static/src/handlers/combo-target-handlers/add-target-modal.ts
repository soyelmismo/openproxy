// Add-target modal shell and submission for model and sub-combo targets.

import { state } from "../../state/index.js";
import { api } from "../../state/api.js";
import { html, render, type TemplateResult } from "lit-html";
import type { Account, Combo, ComboSummary, ComboTargetWithModel, Provider } from "../../lib/types/api.js";
import { showToast } from "../../components/toast.js";
import { ensureModalRoot, showApiError } from "../../lib/ui-utils.js";
import { invalidateSubCombo } from "../../views/combos/subcombo-group.js";
import { resolveBusyButton, withButtonBusy } from "../../lib/button-busy.js";
import { AddTargetModelPicker } from "./add-target-model-picker.js";

const modelPickers = new WeakMap<HTMLElement, AddTargetModelPicker>();

export { modelMatchesSearch, buildGlobalSearchGroups } from "./add-target-search.js";

function modalOf(element?: Element | null): HTMLElement | null {
  return element?.closest("#add-target-modal") ?? document.getElementById("add-target-modal");
}

function modelPickerOf(element?: Element | null): AddTargetModelPicker | undefined {
  const modal = modalOf(element);
  return modal ? modelPickers.get(modal) : undefined;
}

function removeModal(wrapper: HTMLElement): void {
  modelPickerOf(wrapper.querySelector("#add-target-modal"))?.cancelSearch();
  wrapper.remove();
}

export function computeNextTargetPriority(targets: Array<{ priority_order?: number }>): number {
  if (!targets || targets.length === 0) return 1;
  const maxPriority = targets.reduce((max, t) => {
    const p = typeof t.priority_order === "number" && Number.isFinite(t.priority_order) ? t.priority_order : 0;
    return Math.max(max, p);
  }, 0);
  return maxPriority + 1;
}

// ── Templates ──────────────────────────────────────────────────────────────

export function subComboOptionsTemplate(subCombos: ComboSummary[], totalOtherCombos: number): TemplateResult {
  if (subCombos.length === 0) {
    if (totalOtherCombos === 0) {
      return html`<option value="" disabled selected>No other combos exist to nest</option>`;
    }
    return html`<option value="" disabled selected>All existing combos would create a cycle</option>`;
  }
  return html`
    <option value="" disabled selected>— select a sub-combo —</option>
    ${subCombos.map((c) => html`<option value=${c.id}>${c.name} (id ${c.id})</option>`)}
  `;
}

export function subComboHelpTemplate(subCombosCount: number, totalOtherCombos: number, comboId: number): TemplateResult {
  if (subCombosCount === 0) {
    if (totalOtherCombos === 0) {
      return html`<small class="hint" style="color: var(--color-warn);">No other combos exist yet. Create another combo first before you can nest it as a sub-combo.</small>`;
    }
    return html`<small class="hint" style="color: var(--color-warn);">All existing combos (${totalOtherCombos}) are already part of this combo's hierarchy and would create a cycle with combo ${comboId}.</small>`;
  }
  return html`<small>Only combos that won't close a cycle with combo ${comboId} are listed.</small>`;
}

function addTargetTemplate(
  comboId: number,
  validSubCombos: ComboSummary[],
  totalOtherCombos: number,
  wrapper: HTMLElement,
  initialPriority: number,
): TemplateResult {
  return html`
    <div class="modal-bg" id="add-target-modal"
         @click=${(e: Event) => { if (e.target === e.currentTarget) removeModal(wrapper); }}>
      <div class="modal">
        <div class="modal-header">
          <h2>Add target to combo ${comboId}</h2>
          <button type="button" class="close-btn" @click=${() => removeModal(wrapper)} aria-label="Close">&times;</button>
        </div>
        <form @submit=${(e: Event) => { e.preventDefault(); void addTarget(comboId, e, wrapper); }}>
          <div class="modal-body">
            <div class="field">
              <label>Target Type</label>
              <div class="radio-group">
                <label><input type="radio" name="target_kind" value="model" checked @change=${onTargetKindChange}> Model</label>
                <label><input type="radio" name="target_kind" value="combo" @change=${onTargetKindChange}> Sub-combo</label>
              </div>
            </div>
            <div id="model-fields">
              <div class="field">
                <label for="target-model-search">Search Models</label>
                <div class="model-search-bar">
                  <input type="text" id="target-model-search" placeholder="Search all models across providers (e.g. gpt)…" @input=${onTargetModelSearch} @compositionend=${onTargetModelSearch}>
                  <small class="model-search-hint">Grouped by provider. Type to search all models, or use "Previous" and "Show more" to browse pages.</small>
                </div>
                <div class="model-checkbox-header">
                  <button type="button" class="link" @click=${selectAllModelsInModal}>Select this page</button>
                  <button type="button" class="link" @click=${deselectAllModelsInModal}>Deselect all</button>
                  <span class="model-checkbox-count" id="model-checkbox-count" aria-live="polite">0 selected</span>
                </div>
                <div class="model-checkbox-list" id="target-model-list"></div>
                <div id="target-model-pager"></div>
              </div>
            </div>
            <div id="combo-fields" style="display: none">
              ${validSubCombos.length === 0 ? html`
                <div class="banner banner-info" style="margin: 0 0 var(--space-3); padding: var(--space-2) var(--space-3); font-size: var(--fs-sm);">
                  ${totalOtherCombos === 0
                    ? "No other combos exist in the system. Create another combo first to use it as a sub-combo."
                    : `All existing combos (${totalOtherCombos}) would create a cycle with combo ${comboId}.`}
                </div>
              ` : ""}
              <div class="field">
                <label for="target-sub-combo">Sub-combo</label>
                <select id="target-sub-combo" name="sub_combo_id" ?disabled=${validSubCombos.length === 0} @change=${(e: Event) => { const modal = modalOf(e.currentTarget as Element); if (modal) updateAddButtonLabel(modal); }}>
                  ${subComboOptionsTemplate(validSubCombos, totalOtherCombos)}
                </select>
                ${subComboHelpTemplate(validSubCombos.length, totalOtherCombos, comboId)}
              </div>
              <div class="field">
                <label for="target-priority">Priority</label>
                <input id="target-priority" name="priority_order" type="number" value=${String(initialPriority)} required>
              </div>
              <div class="field">
                <label for="target-sub-combo-desc">Routing Criteria / Description</label>
                <input id="target-sub-combo-desc" name="description" type="text" placeholder="Routing description (optional)">
              </div>
            </div>
          </div>
          <div class="modal-footer">
            <button type="button" @click=${() => removeModal(wrapper)}>Cancel</button>
            <button type="submit" class="primary">Add</button>
          </div>
        </form>
      </div>
    </div>
  `;
}

function updateAddButtonLabel(modal: HTMLElement): void {
  const btn = modal.querySelector<HTMLButtonElement>("button[type='submit']");
  if (!btn || btn.hasAttribute("aria-busy")) return;
  const kind = modal.querySelector<HTMLInputElement>('input[name="target_kind"]:checked')?.value;
  if (kind === "combo") {
    const select = modal.querySelector<HTMLSelectElement>("#target-sub-combo");
    btn.disabled = Boolean(select?.disabled) || !select?.value;
    btn.textContent = "Add";
  } else {
    const count = modelPickerOf(modal)?.count ?? 0;
    btn.disabled = false;
    btn.textContent = count > 0 ? `Add ${count} target${count === 1 ? "" : "s"}` : "Add";
  }
}

export async function showAddTarget(comboId: number): Promise<void> {
  const [modelsResp, accountsResp, providersResp, sResp, allCombosResp] = await Promise.all([
    state.modelsComplete ? Promise.resolve(state.models) : (api("/models") as Promise<typeof state.models>),
    api("/accounts").catch(() => [] as Account[]) as Promise<Account[]>,
    api("/providers").catch(() => [] as Provider[]) as Promise<Provider[]>,
    api(`/combos/${comboId}/targets/valid-sub-combos`).catch(() => [] as ComboSummary[]) as Promise<ComboSummary[]>,
    api("/combos").catch(() => [] as Combo[]) as Promise<Combo[]>,
  ]);
  state.models = modelsResp;
  state.modelsComplete = true;
  state.accounts = accountsResp;
  state.providers = providersResp;
  const validSubCombos: ComboSummary[] = sResp;
  if (Array.isArray(allCombosResp) && allCombosResp.length > 0) {
    state.combos = allCombosResp;
  }
  const totalOtherCombos = (allCombosResp || []).filter((c) => c && c.id !== comboId).length;
  const existing: unknown = await api(`/combos/${comboId}/targets`).catch(() => []);
  const existingTargets: ComboTargetWithModel[] = Array.isArray(existing) ? existing : [];
  const excludedRows = new Set(existingTargets.map((t) => t.model_row_id).filter((id): id is number => typeof id === "number"));
  const nextTargetPriority = computeNextTargetPriority(existingTargets);

  closeAddTarget();
  const wrapper = document.createElement("div");
  ensureModalRoot().appendChild(wrapper);
  render(addTargetTemplate(comboId, validSubCombos, totalOtherCombos, wrapper, nextTargetPriority), wrapper);
  const modal = wrapper.querySelector<HTMLElement>("#add-target-modal");
  const list = modal?.querySelector<HTMLElement>("#target-model-list");
  const pager = modal?.querySelector<HTMLElement>("#target-model-pager");
  if (!modal || !list || !pager) return;
  const picker = new AddTargetModelPicker(list, pager, () => {
    const count = modal.querySelector("#model-checkbox-count");
    if (count) count.textContent = `${picker.count} selected`;
    updateAddButtonLabel(modal);
  }, modelsResp, providersResp, accountsResp, excludedRows, nextTargetPriority);
  modelPickers.set(modal, picker);
}

export function onTargetKindChange(e?: Event): void {
  const modal = modalOf(e?.currentTarget as Element | undefined);
  if (!modal) return;
  const kind = modal.querySelector<HTMLInputElement>('input[name="target_kind"]:checked')?.value;
  const modelFields = modal.querySelector<HTMLElement>("#model-fields");
  const comboFields = modal.querySelector<HTMLElement>("#combo-fields");
  if (!modelFields || !comboFields) return;
  modelFields.style.display = kind === "combo" ? "none" : "";
  comboFields.style.display = kind === "combo" ? "" : "none";
  updateAddButtonLabel(modal);
}

export function closeAddTarget(): void {
  const modal = document.getElementById("add-target-modal");
  if (!modal) return;
  if (modal.parentElement?.parentElement?.id === "modal-root") removeModal(modal.parentElement);
  else {
    modelPickerOf(modal)?.cancelSearch();
    modal.remove();
  }
}

export function onTargetModelSearch(e?: InputEvent): void {
  if (e?.isComposing) return;
  const input = e?.currentTarget ?? document.getElementById("target-model-search");
  if (input instanceof HTMLInputElement) modelPickerOf(input)?.queueSearch(input.value);
}

export function onModelCheckboxChange(e?: Event): void {
  const input = e?.currentTarget;
  if (input instanceof HTMLInputElement) modelPickerOf(input)?.setChecked(Number(input.value), input.checked);
}

export function selectAllModelsInModal(e?: Event): void {
  modelPickerOf(e?.currentTarget as Element | undefined)?.selectPage();
}

export function deselectAllModelsInModal(e?: Event): void {
  modelPickerOf(e?.currentTarget as Element | undefined)?.deselectAll();
}

/** Read the "add as sub-combo" branch of the add-target form into the JSON body for
 *  `POST /admin/combos/:id/targets`.
 *
 *  Follows the `AddTargetInput` XOR contract: `sub_combo_id` is set while `model_row_id` and
 *  `account_id` are explicitly `null` (not omitted — the Rust deserializer rejects
 *  `Option`/`Some(null)` mismatches). `provider_id` is the literal `"combo"` marker.
 *
 *  Pure (form reads + `parseInt`); exported for `add-target-modal.test.ts`. */
export function buildSubComboTargetBodyFromForm(form: HTMLFormElement) {
  const f = new FormData(form);
  const desc = String(f.get("description") || "").trim();
  const body = {
    provider_id: "combo",
    account_id: null,
    model_row_id: null,
    sub_combo_id: parseInt(String(f.get("sub_combo_id"))),
    priority_order: parseInt(String(f.get("priority_order"))),
  };
  return desc ? { ...body, description: desc } : body;
}

export async function addTarget(comboId: number, e: Event, wrapper?: HTMLElement): Promise<void> {
  const target = e.target;
  if (!(target instanceof HTMLFormElement)) return;
  const button = resolveBusyButton(e);
  if (button?.hasAttribute("aria-busy")) return;
  await withButtonBusy(button, { label: "Adding…" }, () => addTargetInner(comboId, target, wrapper));
  const modal = target.closest<HTMLElement>("#add-target-modal");
  if (modal?.isConnected) updateAddButtonLabel(modal);
}

async function addTargetInner(comboId: number, target: HTMLFormElement, wrapper?: HTMLElement): Promise<void> {
  const kind = target.querySelector<HTMLInputElement>('input[name="target_kind"]:checked')?.value;

  if (kind === "combo") {
    const body = buildSubComboTargetBodyFromForm(target);
    if (!body.sub_combo_id) { showToast("Select a sub-combo first.", "error"); return; }
    try {
      await api(`/combos/${comboId}/targets`, { method: "POST", body: JSON.stringify(body) });
      invalidateSubCombo(comboId);
      if (wrapper) removeModal(wrapper); else closeAddTarget();
      const { refreshComboDetail } = await import("../../views/combos.js");
      await refreshComboDetail();
      const { forceRerenderCurrentView } = await import("../../state/router.js");
      forceRerenderCurrentView();
    } catch (err: unknown) {
      showApiError(err, "Error");
    }
    return;
  }

  // Snapshot selected targets, including rows no longer mounted or matching the query.
  const bodies = modelPickerOf(target)?.targetBodies() ?? [];
  if (bodies.length === 0) {
    showToast("Select at least one model.", "error");
    return;
  }

  let added = 0;
  const errors: string[] = [];
  for (const body of bodies) {
    try {
      await api(`/combos/${comboId}/targets`, { method: "POST", body: JSON.stringify(body) });
      added++;
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : String(err);
      errors.push(`Model row #${body.model_row_id}: ${msg}`);
    }
  }

  if (errors.length > 0 && added > 0) {
    showToast(`Added ${added} target(s), but ${errors.length} failed: ${errors.join("; ")}`, "warning");
    if (wrapper) removeModal(wrapper); else closeAddTarget();
  } else if (errors.length > 0) {
    showToast(`All ${errors.length} target(s) failed: ${errors.join("; ")}`, "error");
  } else {
    showToast(`Added ${added} target(s) successfully.`, "success");
    if (wrapper) removeModal(wrapper); else closeAddTarget();
  }

  if (added > 0 && comboId) {
    invalidateSubCombo(comboId);
    const { refreshComboDetail } = await import("../../views/combos.js");
    await refreshComboDetail();
    const { forceRerenderCurrentView } = await import("../../state/router.js");
    forceRerenderCurrentView();
  }
}
