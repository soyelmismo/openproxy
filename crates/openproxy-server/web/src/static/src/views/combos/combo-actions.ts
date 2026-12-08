import { api } from "../../state/api.js";
import { state, type ComboTestResult } from "../../state/index.js";
import { showToast } from "../../components/toast.js";
import { flashButton } from "../../lib/ui-utils.js";
import { showConfirm, showPrompt } from "../../lib/show-confirm.js";
import { t } from "../../i18n/index.js";
import { requestUpdate } from "../../state/reactive.js";
import type { Combo, ComboTargetWithModel } from "../../lib/types/api.js";

export interface ComboActionsDeps {
  getDetailComboId: () => number | null;
  getDetailCombo: () => Combo | null;
  getDetailTargets: () => ComboTargetWithModel[];
  clearDetailSelection: () => void;
  setDetailComboId: (id: number) => void;
  setDetailTargets: (targets: ComboTargetWithModel[]) => void;
  orderedTargets: () => ComboTargetWithModel[];
  executeTargetReorder: (draggedId: number, dropTargetId: number) => Promise<void>;
  refreshComboDetail: () => Promise<void>;
}

export async function testSelectedComboTarget(comboId: number, targetId: number): Promise<ComboTestResult> {
  const results = await api(`/combos/${comboId}/test-all?target_id=${targetId}`, { method: "POST" }) as ComboTestResult[];
  const previous = (state.comboTestResults[comboId] ?? []).filter((r) => r.target_id !== targetId);
  const first = results[0] ?? {
    target_id: targetId, provider_id: "", status: 0, elapsed_ms: null, error_msg: null, skipped: true,
  };
  state.comboTestResults[comboId] = [...previous, first, ...results.slice(1)];
  return first;
}

export function createComboActions(deps: ComboActionsDeps) {
  async function onRenameCombo(): Promise<void> {
    const detailCombo = deps.getDetailCombo();
    const detailComboId = deps.getDetailComboId();
    if (!detailCombo || !detailComboId) return;
    const currentName = detailCombo.name;
    const newName = await showPrompt(
      t("combos.detail.rename_title", { defaultValue: "Rename combo" }),
      t("combos.detail.rename_prompt", { defaultValue: "New combo name:" }),
      currentName
    );
    if (!newName || newName === currentName) return;
    try {
      await api("/combos/" + deps.getDetailComboId(), {
        method: "PATCH",
        body: JSON.stringify({ name: newName }),
      });
      detailCombo.name = newName;
      const item = (state.combos || []).find((c) => c.id === deps.getDetailComboId());
      if (item) item.name = newName;
      showToast(t("combos.detail.renamed_toast", { name: newName, defaultValue: `Combo renamed to "${newName}"` }), "success");
      requestUpdate();
    } catch (err: unknown) {
      showToast(t("combos.toast.error", { message: err instanceof Error ? err.message : String(err) }), "error");
    }
  }

  async function onDeleteCombo(): Promise<void> {
    const detailComboId = deps.getDetailComboId();
    const detailCombo = deps.getDetailCombo();
    if (!detailComboId || !(await showConfirm({ title: t("combos.confirm.delete_title"), message: t("combos.confirm.delete_message", { name: detailCombo?.name ?? String(detailComboId) }), danger: true, confirmLabel: t("combos.confirm.delete_btn") }))) return;
    try { await api(`/combos/${deps.getDetailComboId()}`, { method: "DELETE" }); location.hash = "#/combos"; }
    catch (err: unknown) { showToast(t("combos.toast.error", { message: err instanceof Error ? err.message : String(err) }), "error"); }
  }

  async function onCloneCombo(): Promise<void> {
    const detailComboId = deps.getDetailComboId();
    const detailCombo = deps.getDetailCombo();
    if (!detailComboId) return;
    try {
      const res = await api(`/combos/${deps.getDetailComboId()}/clone`, {
        method: "POST",
        body: JSON.stringify({}),
      }) as { id: number };
      showToast(`Cloned combo "${detailCombo?.name || deps.getDetailComboId()}"`, "success");
      location.hash = `#/combos/${res.id}`;
    } catch (err: unknown) {
      showToast(t("combos.toast.error", { message: err instanceof Error ? err.message : String(err) }), "error");
    }
  }

  async function onToggleTargetActive(targetId: number, currentActive: boolean): Promise<void> {
    try {
      await api(`/combos/${deps.getDetailComboId()}/targets/${targetId}`, { method: "PATCH", body: JSON.stringify({ active: !currentActive }) });
      const tgt = deps.getDetailTargets().find((t) => t.id === targetId);
      if (tgt) tgt.active = !currentActive;
      requestUpdate();
    } catch (err: unknown) { showToast(t("combos.toast.error", { message: err instanceof Error ? err.message : String(err) }), "error"); }
  }

  async function onDeleteTarget(targetId: number): Promise<void> {
    if (!(await showConfirm({ title: t("combos.confirm.remove_title"), message: t("combos.confirm.remove_message"), danger: true, confirmLabel: t("combos.confirm.remove_btn") }))) return;
    try {
      await api(`/combos/${deps.getDetailComboId()}/targets/${targetId}`, { method: "DELETE" });
      deps.setDetailTargets(deps.getDetailTargets().filter((t) => t.id !== targetId));
      requestUpdate();
    } catch (err: unknown) { showToast(t("combos.toast.error", { message: err instanceof Error ? err.message : String(err) }), "error"); }
  }

  function onChangePriority(targetId: number, delta: number): void {
    const ordered = deps.orderedTargets();
    const from = ordered.findIndex(target => target.id === targetId);
    const destination = from < 0 ? undefined : ordered[from + delta];
    if (destination) void deps.executeTargetReorder(targetId, destination.id);
  }

  async function onResetCooldown(targetId: number): Promise<void> {
    try {
      await api(`/combos/${deps.getDetailComboId()}/targets/${targetId}/clear-cooldown`, { method: "POST" });
      const t = deps.getDetailTargets().find((x) => x.id === targetId);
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
      const cid = deps.getDetailComboId();
      if (cid == null) return;
      const res = await testSelectedComboTarget(cid, targetId);
      if (btn) {
        const ok = res.status >= 200 && res.status < 300;
        flashButton(btn, res.skipped ? "—" : ok ? "✓" : `✗ ${res.status || "net"}`, ok ? "#a6e3a1" : "#f38ba8");
      }
      requestUpdate();
    } catch (err: unknown) {
      if (btn) flashButton(btn, "✗", "#f38ba8");
      showToast(t("combos.target.test_failed", { message: err instanceof Error ? err.message : String(err) }), "error");
    } finally {
      if (btn) setTimeout(() => { btn.disabled = false; btn.textContent = oldText || t("combos.target.test_btn"); }, 1500);
    }
  }



  return {
    onRenameCombo,
    onDeleteCombo,
    onCloneCombo,
    onToggleTargetActive,
    onDeleteTarget,
    onChangePriority,
    onResetCooldown,
    onTestTarget,
  };
}
