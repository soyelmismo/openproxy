import {
  overlaps,
  routeMeta,
  setTileRect,
  type Tile,
  type WorkspaceState,
} from "../state/workspace.js";

export interface SeamDeps {
  getWorkspace: () => WorkspaceState | null;
  gridMetrics: () => { colW: number; rowH: number } | null;
  minSpans: () => { w: number; h: number };
  wsPad: number;
  wsGap: number;
  paint: () => void;
  changed: () => void;
}

/** Shared-boundary resize: for every pair of neighbours that share an edge
 *  segment, a thin handle lives ON the seam; dragging it moves the border so
 *  one panel grows while the other shrinks by the same amount. Nothing else
 *  moves: the handle clamps at the pixel floors and at any third tile. */
type Seam = { a: Tile; b: Tile; vertical: boolean; s0: number; s1: number };
function seamList(workspace: WorkspaceState | null): Seam[] {
  if (!workspace || workspace.maximized) return [];
  const out: Seam[] = [];
  const tiles = workspace.tiles;
  for (let i = 0; i < tiles.length; i++) {
    for (let j = i + 1; j < tiles.length; j++) {
      const a = tiles[i]!, b = tiles[j]!;
      if (a.rect.x + a.rect.w === b.rect.x || b.rect.x + b.rect.w === a.rect.x) {
        const s0 = Math.max(a.rect.y, b.rect.y), s1 = Math.min(a.rect.y + a.rect.h, b.rect.y + b.rect.h);
        if (s1 > s0) { out.push({ a, b, vertical: true, s0, s1 }); continue; }
      }
      if (a.rect.y + a.rect.h === b.rect.y || b.rect.y + b.rect.h === a.rect.y) {
        const s0 = Math.max(a.rect.x, b.rect.x), s1 = Math.min(a.rect.x + a.rect.w, b.rect.x + b.rect.w);
        if (s1 > s0) out.push({ a, b, vertical: false, s0, s1 });
      }
    }
  }
  return out;
}
export function paintSeams(root: HTMLElement, deps: SeamDeps): void {
  const { gridMetrics, minSpans, wsPad: WS_PAD, wsGap: WS_GAP, paint, changed } = deps;
  const workspace = deps.getWorkspace();
  root.querySelectorAll(".workspace-seam").forEach(el => el.remove());
  const grid = root.querySelector<HTMLElement>(".workspace-grid");
  const m = gridMetrics();
  if (!grid || !m || !workspace || workspace.maximized) return;
  for (const seam of seamList(workspace)) {
    const vertical = seam.vertical;
    const leftT = vertical
      ? (seam.a.rect.x + seam.a.rect.w === seam.b.rect.x ? seam.a : seam.b)
      : (seam.a.rect.y + seam.a.rect.h === seam.b.rect.y ? seam.a : seam.b);
    const rightT = leftT === seam.a ? seam.b : seam.a;
    const el = document.createElement("div");
    el.className = "workspace-seam " + (vertical ? "seam-v" : "seam-h");
    el.dataset["a"] = leftT.id;
    el.dataset["b"] = rightT.id;
    el.tabIndex = 0;
    el.setAttribute("role", "separator");
    el.setAttribute("aria-orientation", vertical ? "vertical" : "horizontal");
    el.setAttribute("aria-label", `Resize ${routeMeta(leftT.route).label} and ${routeMeta(rightT.route).label} panels`);
    const borderCell = vertical ? rightT.rect.x : rightT.rect.y;
    const place = (d: number): void => {
      if (vertical) {
        el.style.left = `${Math.round(WS_PAD + (borderCell + d) * (m.colW + WS_GAP) - WS_GAP / 2 - 4)}px`;
        el.style.top = `${Math.round(WS_PAD + seam.s0 * (m.rowH + WS_GAP))}px`;
        el.style.width = "9px";
        el.style.height = `${Math.round(Math.max((seam.s1 - seam.s0) * m.rowH + (seam.s1 - seam.s0 - 1) * WS_GAP, 28))}px`;
      } else {
        el.style.top = `${Math.round(WS_PAD + (borderCell + d) * (m.rowH + WS_GAP) - WS_GAP / 2 - 4)}px`;
        el.style.left = `${Math.round(WS_PAD + seam.s0 * (m.colW + WS_GAP))}px`;
        el.style.height = "9px";
        el.style.width = `${Math.round(Math.max((seam.s1 - seam.s0) * m.colW + (seam.s1 - seam.s0 - 1) * WS_GAP, 28))}px`;
      }
    };
    place(0);
    el.addEventListener("pointerdown", (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      el.setPointerCapture(ev.pointerId);
      const start = vertical ? ev.clientX : ev.clientY;
      const aW0 = vertical ? leftT.rect.w : leftT.rect.h;
      const b0 = vertical ? rightT.rect.x : rightT.rect.y;
      const bW0 = vertical ? rightT.rect.w : rightT.rect.h;
      const min = minSpans();
      const step = vertical ? m.colW + WS_GAP : m.rowH + WS_GAP;
      let last = 0;
      const valid = (d: number): boolean => {
        if (d === 0) return true;
        const aW = aW0 + d, bW = bW0 - d;
        if (aW < min.w || bW < min.w) return false;
        const ra = vertical ? { ...leftT.rect, w: aW } : { ...leftT.rect, h: aW };
        const rb = vertical ? { ...rightT.rect, x: b0 + d, w: bW } : { ...rightT.rect, y: b0 + d, h: bW };
        const wsNow = deps.getWorkspace();
        if (!wsNow) return false;
        for (const t of wsNow.tiles) {
          if (t.id === leftT.id || t.id === rightT.id) continue;
          if (overlaps(t.rect, ra) || overlaps(t.rect, rb)) return false;
        }
        return true;
      };
      const preview = (d: number): void => {
        const aEl = grid.querySelector<HTMLElement>(`.workspace-tile[data-panel="${leftT.id}"]`);
        const bEl = grid.querySelector<HTMLElement>(`.workspace-tile[data-panel="${rightT.id}"]`);
        if (aEl) aEl.style.gridArea = vertical
          ? `${leftT.rect.y + 1} / ${leftT.rect.x + 1} / span ${leftT.rect.h} / span ${aW0 + d}`
          : `${leftT.rect.y + 1} / ${leftT.rect.x + 1} / span ${aW0 + d} / span ${leftT.rect.w}`;
        if (bEl) bEl.style.gridArea = vertical
          ? `${rightT.rect.y + 1} / ${b0 + d + 1} / span ${rightT.rect.h} / span ${bW0 - d}`
          : `${b0 + d + 1} / ${rightT.rect.x + 1} / span ${bW0 - d} / span ${rightT.rect.w}`;
        place(d);
      };
      const onMove = (e: PointerEvent): void => {
        const want = Math.round(((vertical ? e.clientX : e.clientY) - start) / step);
        let d = want;
        while (d !== 0 && !valid(d)) d -= Math.sign(want) || 1;
        if (valid(d)) { last = d; preview(d); }
      };
      const finish = (): void => {
        el.removeEventListener("pointermove", onMove);
        el.removeEventListener("pointerup", finish);
        el.removeEventListener("pointercancel", finish);
        const wsNow = deps.getWorkspace();
        if (!wsNow || last === 0) { paint(); return; }
        setTileRect(wsNow, leftT.id, vertical
          ? { ...leftT.rect, w: aW0 + last }
          : { ...leftT.rect, h: aW0 + last });
        setTileRect(wsNow, rightT.id, vertical
          ? { ...rightT.rect, x: b0 + last, w: bW0 - last }
          : { ...rightT.rect, y: b0 + last, h: bW0 - last });
        changed();
      };
      el.addEventListener("pointermove", onMove);
      el.addEventListener("pointerup", finish);
      el.addEventListener("pointercancel", finish);
    });
    el.addEventListener("keydown", (ev) => {
      const delta = ev.key === "ArrowRight" || ev.key === "ArrowDown" ? 1 : ev.key === "ArrowLeft" || ev.key === "ArrowUp" ? -1 : 0;
      const wsNow = deps.getWorkspace();
      if (!delta || !wsNow) return;
      ev.preventDefault();
      const vertical = seam.vertical;
      const aW0 = vertical ? leftT.rect.w : leftT.rect.h;
      const b0 = vertical ? rightT.rect.x : rightT.rect.y;
      const bW0 = vertical ? rightT.rect.w : rightT.rect.h;
      const min = minSpans();
      const aW = aW0 + delta, bW = bW0 - delta;
      if (aW < min.w || bW < min.w) return;
      setTileRect(wsNow, leftT.id, vertical ? { ...leftT.rect, w: aW } : { ...leftT.rect, h: aW });
      setTileRect(wsNow, rightT.id, vertical ? { ...rightT.rect, x: b0 + delta, w: bW } : { ...rightT.rect, y: b0 + delta, h: bW });
      changed();
    });
    grid.appendChild(el);
  }
}
