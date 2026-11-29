// lib/drag-model.ts — shared drag-and-drop state for dragging a provider model
// into a combo targets list (tiling workspace).

export interface DraggedModelPayload {
  provider_id: string;
  model_row_id: number;
  model_id: string;
  display_name: string | null;
}

export const MODEL_DRAG_MIME = "application/x-openproxy-model";

let activeDraggedModel: DraggedModelPayload | null = null;

export function setDraggedModel(payload: DraggedModelPayload | null): void {
  activeDraggedModel = payload;
}

export function getDraggedModel(): DraggedModelPayload | null {
  return activeDraggedModel;
}

export function parseDraggedModelFromEvent(e: DragEvent): DraggedModelPayload | null {
  if (activeDraggedModel) return activeDraggedModel;
  const raw = e.dataTransfer?.getData(MODEL_DRAG_MIME);
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as Partial<DraggedModelPayload>;
    if (
      typeof parsed.provider_id === "string" &&
      typeof parsed.model_row_id === "number" &&
      typeof parsed.model_id === "string"
    ) {
      return {
        provider_id: parsed.provider_id,
        model_row_id: parsed.model_row_id,
        model_id: parsed.model_id,
        display_name: typeof parsed.display_name === "string" ? parsed.display_name : null,
      };
    }
  } catch {
    // ignore malformed payload
  }
  return null;
}

export function hasDraggedModel(e: DragEvent): boolean {
  if (activeDraggedModel !== null) return true;
  const types = e.dataTransfer?.types;
  if (!types) return false;
  return Array.from(types).includes(MODEL_DRAG_MIME);
}
