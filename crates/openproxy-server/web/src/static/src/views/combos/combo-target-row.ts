import { html, type TemplateResult } from "lit-html";
import { live } from "lit-html/directives/live.js";
import { state } from "../../state/index.js";
import { api } from "../../state/api.js";
import { showToast } from "../../components/toast.js";
import { requestUpdate } from "../../state/reactive.js";
import { showAddTarget } from "../../handlers/combo-target-handlers/index.js";
import { icons } from "../../lib/icons.js";
import { t } from "../../i18n/index.js";
import { statusPillClass } from "../../lib/constants.js";
import type { Combo, ComboTargetWithModel, CooldownMode } from "../../lib/types/api.js";
import {
  isSubComboExpanded,
  toggleSubCombo,
  showEditSubComboModal,
  renderSubComboAccordion,
  getSubComboData,
  resolveTargetEffectiveCw,
} from "./subcombo-group.js";
import { showTargetPrefixesModal } from "./target-prefixes-modal.js";
import { renderClientProfileSelect } from "../../components/client-profile-select.js";
import type { ClientProfile } from "../../lib/types/client-profile.js";
import { PARAM_TOOLTIPS, formatTokens } from "./combo-settings-bars.js";

let openAccountMenuTargetId: number | null = null;
const savingAccountTargets = new Set<number>();
let openAccountMenuPos: { top: number; left: number } | null = null;

export interface ComboTargetRowDeps {
  getDetailComboId: () => number | null;
  getDetailCombo: () => Combo | null;
  clearTargetGesture: () => void;
  onTouchStartHandle: (e: TouchEvent) => void;
  onTouchMoveHandle: (e: TouchEvent) => void;
  onTouchEndHandle: (e: TouchEvent) => void;
  onTargetDragStart: (e: DragEvent) => void;
  onTargetDragOver: (e: DragEvent) => void;
  onTargetDragLeave: (e: DragEvent) => void;
  onTargetDrop: (e: DragEvent) => void;
  onToggleTargetActive: (targetId: number, currentlyActive: boolean) => Promise<void> | void;
  onDeleteTarget: (targetId: number) => Promise<void> | void;
  onChangePriority: (targetId: number, delta: number) => Promise<void> | void;
  onResetCooldown: (targetId: number) => Promise<void> | void;
  onTestTarget: (targetId: number, modelRowId: number | null, e: Event) => Promise<void> | void;
  refreshComboDetail: () => Promise<void>;
}

export function renderTargetRow(
  target: ComboTargetWithModel,
  showWeight: boolean,
  deps: ComboTargetRowDeps,
): TemplateResult {
  const detailComboId = deps.getDetailComboId();
  const detailCombo = deps.getDetailCombo();
  const {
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
  } = deps;
  const isSub = target.sub_combo_id != null;
  const isDecisionMode = detailCombo?.priority_mode === "decision";
  const cdBadge = target.in_cooldown ? html` <span class="badge badge-cooldown">⏸</span>` : html``;
  const inactBadge = (target.provider_active === false || target.active === false) ? html` <span class="badge badge-inactive">⏸ inactive</span>` : html``;
  const reserveBadge = target.reserve ? html` <span class="badge" title="Reserve target: excluded from LKGP/dynamic promotion and kept at the tail">🛡 reserve</span>` : html``;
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
        <strong class="subcombo-name">${target.sub_combo_name ?? "#" + target.sub_combo_id}</strong>${reserveBadge}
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
          class="small ${target.reserve ? "primary" : ""}"
          title=${target.reserve ? "Unmark reserve (allow dynamic/LKGP promotion)" : "Mark as reserve (keep at tail, exclude from LKGP)"}
          @click=${async (e: Event) => {
            if (detailComboId == null) return;
            const btn = e.currentTarget as HTMLButtonElement;
            if (btn.disabled) return;
            btn.disabled = true;
            const next = !target.reserve;
            try {
              await api(`/combos/${detailComboId}/targets/${target.id}`, {
                method: "PATCH",
                body: JSON.stringify({ reserve: next }),
              });
              target.reserve = next;
              await refreshComboDetail();
            } catch (err) {
              showToast(err instanceof Error ? err.message : String(err), "error");
            } finally {
              btn.disabled = false;
              requestUpdate();
            }
          }}>🛡</button>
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
  const modelCell = html`${target.model_display_name || target.model_id || "missing"}${cdBadge}${inactBadge}${reserveBadge}${missingBadge}${descTag}`;
  const providerCell = html`<a href="#/providers/${encodeURIComponent(target.provider_id)}">${target.provider_id}</a>`;

  // Render accounts selector or display
  let accountCell: TemplateResult;
  if (target.sub_combo_id != null) {
    accountCell = html`—`;
  } else {
    const provAccounts = (state.accounts || []).filter((a) => a.provider_id === target.provider_id);
    if (provAccounts.length === 0) {
      accountCell = target.selected_accounts == null ? html`<em>${t("combos.target.rotate")}</em>` : html`None (skipped)`;
    } else {
      const isOpen = openAccountMenuTargetId === target.id;
      const selected = target.selected_accounts ?? null;
      const visibleSelected = provAccounts.filter((acc) => selected === null || selected.includes(acc.id));
      const isAllSelected = visibleSelected.length === provAccounts.length;
      const saving = savingAccountTargets.has(target.id);
      let label = t("combos.target.rotate");
      if (selected !== null) {
        if (visibleSelected.length === 0) {
          label = "None (skipped)";
        } else if (visibleSelected.length === 1 && visibleSelected[0]) {
          label = visibleSelected[0].label || `#${visibleSelected[0].id}`;
        } else if (isAllSelected) {
          label = `All (${provAccounts.length})`;
        } else {
          label = `${visibleSelected.length}/${provAccounts.length} selected`;
        }
      }
      if (target.account_id != null && (selected === null || selected.includes(target.account_id))) {
        const fixed = provAccounts.find((acc) => acc.id === target.account_id);
        label = `🔒 ${fixed?.label || `#${target.account_id}`}`;
      } else if (target.account_id != null) {
        label = "None (skipped)";
      }

      async function saveSelection(next: number[] | null): Promise<void> {
        if (savingAccountTargets.has(target.id)) {
          requestUpdate();
          return;
        }
        savingAccountTargets.add(target.id);
        requestUpdate();
        try {
          await api(`/combos/${detailComboId}/targets/${target.id}`, {
            method: "PATCH",
            body: JSON.stringify({ selected_accounts: next }),
          });
          target.selected_accounts = next;
        } catch (err: unknown) {
          showToast(t("combos.toast.error", { message: err instanceof Error ? err.message : String(err) }), "error");
        } finally {
          savingAccountTargets.delete(target.id);
          requestUpdate();
        }
      }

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
                       .checked=${live(isAllSelected)}
                       ?disabled=${saving}
                       @change=${(e: Event) => saveSelection((e.target as HTMLInputElement).checked ? null : [])}>
                <span>All (${t("combos.target.rotate")})</span>
              </label>
              <div class="target-accounts-divider"></div>
              ${provAccounts.map((acc) => {
                const isChecked = selected === null ? true : selected.includes(acc.id);
                return html`
                  <label class="target-accounts-item">
                    <input type="checkbox"
                           .checked=${live(isChecked)}
                           ?disabled=${saving}
                           @change=${(e: Event) => {
                             const chk = (e.target as HTMLInputElement).checked;
                             const ids = new Set(selected ?? provAccounts.map((a) => a.id));
                             if (chk) ids.add(acc.id);
                             else ids.delete(acc.id);
                             return saveSelection([...ids]);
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
      nativeClaude: target.provider_id === "claude-code",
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
        <button class="small ${target.reserve ? "primary" : ""}" title=${target.reserve ? "Unmark reserve (allow dynamic/LKGP promotion)" : "Mark as reserve (keep at tail, exclude from LKGP)"} @click=${async (e: Event) => {
          if (detailComboId == null) return;
          const btn = e.currentTarget as HTMLButtonElement;
          if (btn.disabled) return;
          btn.disabled = true;
          const next = !target.reserve;
          try {
            await api(`/combos/${detailComboId}/targets/${target.id}`, {
              method: "PATCH",
              body: JSON.stringify({ reserve: next }),
            });
            target.reserve = next;
            await refreshComboDetail();
          } catch (err) {
            showToast(err instanceof Error ? err.message : String(err), "error");
          } finally {
            btn.disabled = false;
            requestUpdate();
          }
        }}>🛡</button>
        <button class="small" title=${target.active !== false ? t("combos.target.deactivate_title") : t("combos.target.activate_title")} @click=${() => onToggleTargetActive(target.id, target.active !== false)}>${target.active !== false ? html`${icons.pause()}` : html`${icons.play()}`}</button>
        <button class="small reorder-btn" title=${t("combos.target.move_up_title")} @click=${() => onChangePriority(target.id, -1)}>${icons.caretUp()}</button>
        <button class="small reorder-btn" title=${t("combos.target.move_down_title")} @click=${() => onChangePriority(target.id, 1)}>${icons.caretDown()}</button>
        ${target.in_cooldown ? html`<button class="small" title=${t("combos.target.reset_cd_title")} @click=${() => onResetCooldown(target.id)}>${icons.refresh()}</button>` : html``}
        <button class="small danger" title=${t("combos.target.remove_title")} @click=${() => onDeleteTarget(target.id)}>${icons.close()}</button>
      </div>
    </td>
  </tr>`;
}
