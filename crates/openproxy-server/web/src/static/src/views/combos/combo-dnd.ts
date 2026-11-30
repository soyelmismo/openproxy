import { requestUpdate } from "../../state/reactive.js";
import { t } from "../../i18n/index.js";
import { api } from "../../state/api.js";
import { showToast } from "../../components/toast.js";
import { hasDraggedModel, parseDraggedModelFromEvent, setDraggedModel, type DraggedModelPayload } from "../../lib/drag-model.js";
import type { ComboTargetWithModel } from "../../lib/types/api.js";

export interface ComboDndDeps {
  getDetailComboId: () => number | null;
  getDetailTargets: () => ComboTargetWithModel[];
  setDetailTargets: (targets: ComboTargetWithModel[]) => void;
  refreshComboDetail: () => Promise<void>;
}

export function createComboDnd(deps: ComboDndDeps) {
  const pendingReorders = new Set<number>();
  type TargetGesture = { id: number; row: HTMLElement; over: HTMLElement | null; touch: boolean };
  let targetGesture: TargetGesture | null = null;
  let externalDropRow: HTMLElement | null = null;
  let externalDropPos: "before" | "after" | null = null;
  let externalDropEmpty = false;

  function orderedTargets(): ComboTargetWithModel[] {
    return [...deps.getDetailTargets()].sort((a, b) => a.priority_order - b.priority_order);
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
    if ((() => { const cid = deps.getDetailComboId(); return cid == null || pendingReorders.has(cid); })()) return false;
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
    const comboId = deps.getDetailComboId();
    if (comboId == null || pendingReorders.has(comboId) || draggedId === dropTargetId) return;
    const previous = deps.getDetailTargets();
    const ordered = orderedTargets();
    const from = ordered.findIndex(target => target.id === draggedId);
    const to = ordered.findIndex(target => target.id === dropTargetId);
    if (from < 0 || to < 0 || new Set(ordered.map(target => target.id)).size !== ordered.length) return;
    ordered.splice(to, 0, ordered.splice(from, 1)[0]!);
    // The server assigns 1-based positions in the submitted complete order.
    const optimistic = ordered.map((target, i) => ({ ...target, priority_order: i + 1 }));
    pendingReorders.add(comboId);
    deps.setDetailTargets(optimistic);
    requestUpdate();
    try {
      await api(`/combos/${comboId}/targets/reorder`, { method: "POST", body: JSON.stringify({ target_ids: optimistic.map(target => target.id) }) });
      if (deps.getDetailComboId() === comboId) showToast(t("combos.toast.target_priority_updated"), "success");
    } catch (err: unknown) {
      if (deps.getDetailComboId() !== comboId) return;
      if (deps.getDetailTargets() === optimistic) {
        // Keep edits to the target objects that completed while the POST was pending.
        const oldPriority = new Map(previous.map(target => [target.id, target.priority_order]));
        deps.setDetailTargets(optimistic.map(target => ({ ...target, priority_order: oldPriority.get(target.id)! })));
        requestUpdate();
      }
      showToast(t("combos.toast.reorder_failed", { message: err instanceof Error ? err.message : String(err) }), "error");
      // Resync after a stale order or an ambiguous network failure, without
      // overwriting a newer mount or target-list mutation.
      const snapshot = deps.getDetailTargets();
      try {
        const fresh = await api(`/combos/${comboId}/targets`) as ComboTargetWithModel[];
        if (deps.getDetailComboId() === comboId && deps.getDetailTargets() === snapshot) { deps.setDetailTargets(fresh); requestUpdate(); }
      } catch { /* The rollback is already visible. */ }
    } finally {
      pendingReorders.delete(comboId);
    }
  }

  async function addDroppedModelAtPosition(
    payload: DraggedModelPayload,
    insertIndex: number | null,
  ): Promise<void> {
    const comboId = deps.getDetailComboId();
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

      await deps.refreshComboDetail();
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


  return {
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
  };
}
