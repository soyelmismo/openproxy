import { describe, expect, it } from "vitest";
import { planUsable } from "./workspace-geometry.js";
import type { DropPlan, Rect } from "../state/workspace.js";

function makePlan(rect: Rect, carves: Array<[string, Rect]> = []): DropPlan {
  return {
    rect,
    moves: new Map(),
    carves: new Map(carves),
  };
}

describe("planUsable", () => {
  it("returns false for null plans", () => {
    expect(planUsable(null, { w: 2, h: 2 })).toBe(false);
  });

  it("allows a plan when all carved neighbours clear the minimum span floors", () => {
    const plan = makePlan({ x: 0, y: 0, w: 3, h: 6 }, [
      ["tile-a", { x: 3, y: 0, w: 3, h: 6 }],
    ]);
    expect(planUsable(plan, { w: 2, h: 2 }, true)).toBe(true);
  });

  it("rejects a plan when any carved neighbour falls below min width or height", () => {
    const narrowCarve = makePlan({ x: 0, y: 0, w: 5, h: 6 }, [
      ["tile-a", { x: 5, y: 0, w: 1, h: 6 }],
    ]);
    expect(planUsable(narrowCarve, { w: 2, h: 2 })).toBe(false);

    const shortCarve = makePlan({ x: 0, y: 0, w: 6, h: 5 }, [
      ["tile-b", { x: 0, y: 5, w: 6, h: 1 }],
    ]);
    expect(planUsable(shortCarve, { w: 2, h: 2 })).toBe(false);
  });

  it("enforces min spans on plan.rect only when withRect is true", () => {
    const smallRect = makePlan({ x: 0, y: 0, w: 1, h: 6 }, [
      ["tile-a", { x: 1, y: 0, w: 5, h: 6 }],
    ]);
    expect(planUsable(smallRect, { w: 2, h: 2 }, false)).toBe(true);
    expect(planUsable(smallRect, { w: 2, h: 2 }, true)).toBe(false);
  });
});
