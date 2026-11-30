import { describe, expect, it } from "vitest";
import { parseCapabilityKeys } from "./capabilities.js";

describe("parseCapabilityKeys", () => {
  it("parses all capability flags from a JSON string with streaming: true", () => {
    const raw = JSON.stringify({
      streaming: true,
      vision: true,
      tool_calling: true,
      reasoning: true,
      thinking: true,
      structured_output: true,
      attachment: true,
      decisions: true,
    });
    expect(parseCapabilityKeys(raw)).toEqual([
      "stream",
      "vision",
      "tools",
      "reasoning",
      "thinking",
      "json",
      "attach",
      "decisions",
    ]);
  });

  it("maps streaming: false to unary and accepts a pre-parsed object", () => {
    expect(parseCapabilityKeys({ streaming: false, vision: true })).toEqual([
      "unary",
      "vision",
    ]);
  });

  it("omits streaming keys when streaming is absent or non-boolean", () => {
    expect(parseCapabilityKeys({ streaming: "yes", reasoning: true })).toEqual(["reasoning"]);
    expect(parseCapabilityKeys({})).toEqual([]);
  });

  it("returns an empty array for null, undefined, malformed JSON, or non-objects", () => {
    expect(parseCapabilityKeys(null)).toEqual([]);
    expect(parseCapabilityKeys(undefined)).toEqual([]);
    expect(parseCapabilityKeys("{bad json")).toEqual([]);
    expect(parseCapabilityKeys("null")).toEqual([]);
    expect(parseCapabilityKeys("42")).toEqual([]);
  });
});
