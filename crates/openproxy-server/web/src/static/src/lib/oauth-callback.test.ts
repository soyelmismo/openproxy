import { describe, expect, it } from "vitest";
import { parseOAuthManualCallback } from "./oauth-callback.js";

describe("parseOAuthManualCallback", () => {
  it("extracts code and state from callback URLs", () => {
    expect(
      parseOAuthManualCallback("http://localhost:18432/cb?code=abc123&state=st456"),
    ).toEqual({ code: "abc123", state: "st456" });
    expect(
      parseOAuthManualCallback("https://example.com/cb?apiKey=key_1#frag_state"),
    ).toEqual({ code: "key_1", state: "frag_state" });
  });

  it("rejects parsed URLs without a code parameter", () => {
    expect(
      parseOAuthManualCallback("https://auth.example.com/authorize?client_id=123"),
    ).toEqual({ code: null, state: null });
  });

  it("extracts prefixed keys and raw long codes with optional #state", () => {
    expect(parseOAuthManualCallback("prefix cmd_abc_123 suffix")).toEqual({
      code: "cmd_abc_123",
      state: null,
    });
    expect(parseOAuthManualCallback("raw_code_1234567890#my_state")).toEqual({
      code: "raw_code_1234567890",
      state: "my_state",
    });
  });
});
