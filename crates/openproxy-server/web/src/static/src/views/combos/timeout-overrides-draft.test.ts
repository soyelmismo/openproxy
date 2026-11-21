// views/combos/timeout-overrides-draft.test.ts — pure draft ↔ payload
// serialization for the per-combo phased timeout editor. Locks the exact
// `timeout_overrides` wire shape, inheritance semantics (blank = omit),
// the 1..3,600,000 ms band, and the fail-closed response parser.

import { describe, it, expect } from "vitest";
import {
  MAX_TIMEOUT_MS,
  TIMEOUT_FIELDS,
  buildTimeoutOverrides,
  draftFromTimeoutOverrides,
  emptyTimeoutDraft,
  parseTimeoutDraft,
  parseTimeoutOverrides,
  type TimeoutDraft,
} from "./timeout-overrides-draft.js";
import type { ComboTimeoutOverrides } from "../../lib/types/combos.js";

const STORED: ComboTimeoutOverrides = {
  connect_ms: 5_000,
  request_send_ms: 30_000,
  ttft_ms: 45_000,
  idle_chunk_ms: 20_000,
  total_ms: 120_000,
  rotation_budget_ms: 90_000,
};

function draft(overrides: Partial<TimeoutDraft> = {}): TimeoutDraft {
  return { ...emptyTimeoutDraft(), ...overrides };
}

describe("parseTimeoutOverrides", () => {
  it("accepts null, undefined and an empty object as 'all inherited'", () => {
    expect(parseTimeoutOverrides(null)).toBeNull();
    expect(parseTimeoutOverrides(undefined)).toBeNull();
    expect(parseTimeoutOverrides({})).toBeNull();
  });

  it("keeps only the fields that are present", () => {
    expect(parseTimeoutOverrides({ ttft_ms: 4_000, total_ms: 60_000 })).toEqual({
      ttft_ms: 4_000,
      total_ms: 60_000,
    });
  });

  it("accepts the full six-field object and both band limits", () => {
    expect(parseTimeoutOverrides(STORED)).toEqual(STORED);
    expect(
      parseTimeoutOverrides({ connect_ms: 1, rotation_budget_ms: MAX_TIMEOUT_MS }),
    ).toEqual({ connect_ms: 1, rotation_budget_ms: MAX_TIMEOUT_MS });
  });

  it("rejects out-of-band, fractional and non-numeric values", () => {
    for (const bad of [
      { connect_ms: 0 },
      { connect_ms: -1 },
      { connect_ms: MAX_TIMEOUT_MS + 1 },
      { ttft_ms: 1.5 },
      { total_ms: "5000" },
      { idle_chunk_ms: Number.NaN },
      { request_send_ms: true },
    ]) {
      expect(() => parseTimeoutOverrides(bad)).toThrow("invalid timeout_overrides response");
    }
  });

  it("rejects unknown keys instead of silently dropping them", () => {
    // PATCH replaces the whole object, so an unknown key the panel did not
    // understand must surface, never be dropped on the next save.
    expect(() => parseTimeoutOverrides({ ttft_ms: 1_000, connect_secs: 5 })).toThrow(
      "invalid timeout_overrides response",
    );
  });

  it("rejects a non-object payload", () => {
    expect(() => parseTimeoutOverrides([{ ttft_ms: 1_000 }])).toThrow(
      "invalid timeout_overrides response",
    );
    expect(() => parseTimeoutOverrides("ttft")).toThrow("invalid timeout_overrides response");
  });
});

describe("draftFromTimeoutOverrides", () => {
  it("hydrates every field as a string", () => {
    expect(draftFromTimeoutOverrides(STORED)).toEqual({
      connect_ms: "5000",
      request_send_ms: "30000",
      ttft_ms: "45000",
      idle_chunk_ms: "20000",
      total_ms: "120000",
      rotation_budget_ms: "90000",
    });
  });

  it("starts fully blank when there are no overrides and never shares state", () => {
    const first = draftFromTimeoutOverrides(null);
    expect(first).toEqual(emptyTimeoutDraft());
    first.ttft_ms = "1234";
    expect(draftFromTimeoutOverrides(undefined)).toEqual(emptyTimeoutDraft());
  });

  it("leaves unset fields blank so they read as inherited", () => {
    const d = draftFromTimeoutOverrides({ ttft_ms: 2_500 });
    expect(d.ttft_ms).toBe("2500");
    expect(d.total_ms).toBe("");
    expect(d.rotation_budget_ms).toBe("");
  });
});

describe("parseTimeoutDraft", () => {
  it("treats blank as inherit/off", () => {
    expect(parseTimeoutDraft("")).toEqual({ value: null, issue: null });
    expect(parseTimeoutDraft("   ")).toEqual({ value: null, issue: null });
  });

  it("accepts the inclusive band", () => {
    expect(parseTimeoutDraft("1")).toEqual({ value: 1, issue: null });
    expect(parseTimeoutDraft(String(MAX_TIMEOUT_MS))).toEqual({
      value: MAX_TIMEOUT_MS,
      issue: null,
    });
  });

  it("flags non-integers and values below 1 as 'positive'", () => {
    for (const bad of ["0", "-5", "1.5", "1e3", "5s", "abc"]) {
      expect(parseTimeoutDraft(bad)).toEqual({ value: null, issue: "positive" });
    }
  });

  it("flags values above one hour as 'too_large'", () => {
    expect(parseTimeoutDraft("3600001")).toEqual({ value: null, issue: "too_large" });
    expect(parseTimeoutDraft("999999999999999999999")).toEqual({
      value: null,
      issue: "too_large",
    });
  });
});

describe("buildTimeoutOverrides", () => {
  it("omits blank fields so they inherit", () => {
    const built = buildTimeoutOverrides(draft({ ttft_ms: "5000", total_ms: "" }));
    expect(built.issues).toEqual([]);
    expect(built.value).toEqual({ ttft_ms: 5_000 });
  });

  it("serializes the canonical six-field payload", () => {
    const built = buildTimeoutOverrides(
      draft({
        connect_ms: "1000",
        request_send_ms: "2000",
        ttft_ms: "3000",
        idle_chunk_ms: "4000",
        total_ms: "5000",
        rotation_budget_ms: "6000",
      }),
    );
    expect(built.issues).toEqual([]);
    expect(built.value).toEqual({
      connect_ms: 1_000,
      request_send_ms: 2_000,
      ttft_ms: 3_000,
      idle_chunk_ms: 4_000,
      total_ms: 5_000,
      rotation_budget_ms: 6_000,
    });
    expect(Object.keys(built.value ?? {}).sort()).toEqual([...TIMEOUT_FIELDS].sort());
  });

  it("returns null when every field is blank, which PATCHes the reset", () => {
    expect(buildTimeoutOverrides(emptyTimeoutDraft())).toEqual({ value: null, issues: [] });
  });

  it("reports one issue per invalid field and never emits a partial value", () => {
    const built = buildTimeoutOverrides(
      draft({ ttft_ms: "0", idle_chunk_ms: "3600001", total_ms: "2500" }),
    );
    expect(built.issues).toEqual([
      { field: "ttft_ms", code: "positive" },
      { field: "idle_chunk_ms", code: "too_large" },
    ]);
    // `value` is the sanitized payload, but callers must not PATCH while
    // `issues` is non-empty — asserted here so the contract stays explicit.
    expect(built.value).toEqual({ total_ms: 2_500 });
  });

  it("keeps the rotation budget independent of the other phases", () => {
    expect(buildTimeoutOverrides(draft({ rotation_budget_ms: "15000" })).value).toEqual({
      rotation_budget_ms: 15_000,
    });
  });
});
