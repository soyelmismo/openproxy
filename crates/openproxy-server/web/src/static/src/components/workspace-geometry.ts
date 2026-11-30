// Grid geometry, seam detection, and drop-ghost overlay helpers for `workspace.ts`.
import {
  GRID, clampRect, planDrop,
  type DropPlan, type Rect, type Tile, type WorkspaceState,
} from "../state/workspace.js";

/* Keep in sync with workspace.css: the grid's padding and its 6x6 gap. */
export const WS_PAD = 6;
export const WS_GAP = 8;

let ghostEl: HTMLElement | null = null;

export function gridMetrics(): { colW: number; rowH: number } | null {
  const grid = document.querySelector<HTMLElement>(".workspace-grid");
  if (!grid || grid.clientWidth <= 0 || grid.clientHeight <= 0) return null;
  return {
    colW: (grid.clientWidth - WS_PAD * 2 - WS_GAP * (GRID.cols - 1)) / GRID.cols,
    rowH: (grid.clientHeight - WS_PAD * 2 - WS_GAP * (GRID.rows - 1)) / GRID.rows,
  };
}

/** Tile floors in real pixels: a panel below either floor is unusable, so
 *  ghosts and commits snap up to the smallest span that clears both floors. */
const MIN_TILE_W = 220;
const MIN_TILE_H = 120;

export function minSpans(): { w: number; h: number } {
  const m = gridMetrics();
  if (!m) return { w: 2, h: 2 };
  return {
    w: Math.min(GRID.cols, Math.max(1, Math.ceil((MIN_TILE_W + WS_GAP) / (m.colW + WS_GAP)))),
    h: Math.min(GRID.rows, Math.max(1, Math.ceil((MIN_TILE_H + WS_GAP) / (m.rowH + WS_GAP)))),
  };
}

/** A plan is only show-able when every panel it leaves on canvas clears the
 *  real pixel floors: the dropped tile itself and every carved neighbour. */
export function planUsable(plan: DropPlan | null, min: { w: number; h: number }, withRect = false): plan is DropPlan {
  if (!plan) return false;
  if (withRect && (plan.rect.w < min.w || plan.rect.h < min.h)) return false;
  for (const r of plan.carves.values()) {
    if (r.w < min.w || r.h < min.h) return false;
  }
  return true;
}

export function cellFromPoint(x: number, y: number): { cx: number; cy: number } | null {
  const grid = document.querySelector<HTMLElement>(".workspace-grid");
  const m = gridMetrics();
  if (!grid || !m) return null;
  const box = grid.getBoundingClientRect();
  if (x < box.left || x > box.right || y < box.top || y > box.bottom) return null;
  const cx = Math.floor((x - box.left - WS_PAD) / (m.colW + WS_GAP));
  const cy = Math.floor((y - box.top - WS_PAD) / (m.rowH + WS_GAP));
  return { cx: Math.min(GRID.cols - 1, Math.max(0, cx)), cy: Math.min(GRID.rows - 1, Math.max(0, cy)) };
}

export function tileAtPoint(ws: WorkspaceState | null, x: number, y: number): Tile | null {
  if (!ws) return null;
  const id = document.elementFromPoint(x, y)?.closest<HTMLElement>(".workspace-tile")?.dataset["panel"];
  return id ? ws.tiles.find(tile => tile.id === id) ?? null : null;
}

/** Is the pointer on the seam between two panels? Returns the pair when both sides hold a tile. */
export function seamBetween(ws: WorkspaceState | null, x: number, y: number): { a: Tile; b: Tile } | null {
  if (!ws) return null;
  const cell = cellFromPoint(x, y);
  const grid = document.querySelector<HTMLElement>(".workspace-grid");
  const m = gridMetrics();
  if (!cell || !grid || !m) return null;
  const box = grid.getBoundingClientRect();
  const left = box.left + WS_PAD + cell.cx * (m.colW + WS_GAP);
  const top = box.top + WS_PAD + cell.cy * (m.rowH + WS_GAP);
  const at = (cx: number, cy: number): Tile | null => {
    if (cx < 0 || cy < 0 || cx >= GRID.cols || cy >= GRID.rows) return null;
    return ws.tiles.find(t =>
      t.rect.x <= cx && cx < t.rect.x + t.rect.w && t.rect.y <= cy && cy < t.rect.y + t.rect.h) ?? null;
  };
  const pairs: [Tile | null, Tile | null][] = [];
  if (x - left <= 10) pairs.push([at(cell.cx - 1, cell.cy), at(cell.cx, cell.cy)]);
  if (left + m.colW - x <= 10) pairs.push([at(cell.cx, cell.cy), at(cell.cx + 1, cell.cy)]);
  if (y - top <= 10) pairs.push([at(cell.cx, cell.cy - 1), at(cell.cx, cell.cy)]);
  if (top + m.rowH - y <= 10) pairs.push([at(cell.cx, cell.cy), at(cell.cx, cell.cy + 1)]);
  for (const [a, b] of pairs) if (a && b && a.id !== b.id) return { a, b };
  return null;
}

/** Candidate placements across a seam. Returns null when no slide clears the pixel floors. */
export function seamPlan(
  ws: WorkspaceState | null,
  seam: { a: Tile; b: Tile },
  size: { w: number; h: number },
  cell: { cx: number; cy: number },
  draggedId = "spawn-probe",
): Rect | null {
  if (!ws) return null;
  const min = minSpans();
  const vertical = seam.a.rect.x !== seam.b.rect.x;
  const bx = vertical ? Math.max(seam.a.rect.x, seam.b.rect.x) : 0;
  const by = vertical ? 0 : Math.max(seam.a.rect.y, seam.b.rect.y);
  const seen = new Set<string>();
  let best: { rect: Rect; score: number } | null = null;
  for (let i = 0; i <= size.w + size.h; i++) {
    const start = vertical ? bx - i : by - i;
    const rect = clampRect(vertical
      ? { x: start, y: cell.cy - Math.floor((size.h - 1) / 2), w: size.w, h: size.h }
      : { x: cell.cx - Math.floor((size.w - 1) / 2), y: start, w: size.w, h: size.h });
    const key = `${rect.x},${rect.y},${rect.w},${rect.h}`;
    if (seen.has(key)) continue;
    seen.add(key);
    const plan = planDrop(ws.tiles, draggedId, rect, { noMoves: true });
    if (!planUsable(plan, min, true)) continue;
    const ra = plan.carves.get(seam.a.id) ?? seam.a.rect;
    const rb = plan.carves.get(seam.b.id) ?? seam.b.rect;
    const asym = Math.abs(ra.w * ra.h - rb.w * rb.h);
    const kept = Math.min(...[...plan.carves.values()].map(r => r.w * r.h), 999);
    const dist = vertical ? Math.abs(rect.x - cell.cx) : Math.abs(rect.y - cell.cy);
    const score = -asym * 100 + kept * 10 - dist;
    if (!best || score > best.score) best = { rect: plan.rect, score };
  }
  return best?.rect ?? null;
}

/** The live drop preview: a translucent rect gliding across the canvas. */
export function showGhost(rect: Rect, mode: "move" | "swap" | "load" | "free" | "full"): void {
  const grid = document.querySelector<HTMLElement>(".workspace-grid");
  if (!grid) return;
  if (!ghostEl || !ghostEl.isConnected || ghostEl.parentElement !== grid) {
    ghostEl?.remove();
    ghostEl = document.createElement("div");
    ghostEl.className = "workspace-drop-ghost";
    ghostEl.setAttribute("aria-hidden", "true");
    ghostEl.style.transition = "none";
    grid.appendChild(ghostEl);
    requestAnimationFrame(() => { if (ghostEl) ghostEl.style.transition = ""; });
  }
  const m = gridMetrics();
  if (!m) return;
  ghostEl.classList.remove("mode-move", "mode-swap", "mode-load", "mode-free", "mode-full");
  ghostEl.classList.add(`mode-${mode}`);
  ghostEl.style.left = `${Math.round(WS_PAD + rect.x * (m.colW + WS_GAP))}px`;
  ghostEl.style.top = `${Math.round(WS_PAD + rect.y * (m.rowH + WS_GAP))}px`;
  ghostEl.style.width = `${Math.round(rect.w * m.colW + (rect.w - 1) * WS_GAP)}px`;
  ghostEl.style.height = `${Math.round(rect.h * m.rowH + (rect.h - 1) * WS_GAP)}px`;
}

export function hideGhost(): void {
  ghostEl?.remove();
  ghostEl = null;
}

/** The tile whose CENTRAL region contains the pointer, for direct rect swap. */
export function swapTargetAt(ws: WorkspaceState | null, x: number, y: number, draggedId: string): Tile | null {
  if (!ws) return null;
  const el = document.elementFromPoint(x, y)?.closest<HTMLElement>(".workspace-tile[data-panel]");
  const id = el?.dataset["panel"];
  if (!id || id === draggedId) return null;
  const tile = ws.tiles.find(t => t.id === id);
  if (!tile || !el) return null;
  const b = el.getBoundingClientRect();
  if (b.width <= 0 || b.height <= 0) return null;
  const rx = (x - b.left) / b.width, ry = (y - b.top) / b.height;
  return rx >= 0.25 && rx <= 0.75 && ry >= 0.25 && ry <= 0.75 ? tile : null;
}
