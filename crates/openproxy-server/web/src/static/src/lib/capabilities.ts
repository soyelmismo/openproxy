/**
 * lib/capabilities.ts — Shared parser for model `capabilities_json` payloads.
 */

export type CapabilityKey =
  | "unary"
  | "stream"
  | "vision"
  | "tools"
  | "reasoning"
  | "thinking"
  | "json"
  | "attach"
  | "decisions";

export function parseCapabilityKeys(json: string | null | undefined | object): CapabilityKey[] {
  if (json == null) return [];
  let caps: unknown;
  if (typeof json === "string") {
    try {
      caps = JSON.parse(json) as unknown;
    } catch {
      return [];
    }
  } else {
    caps = json;
  }
  if (!caps || typeof caps !== "object") return [];
  const c = caps as Record<string, unknown>;
  const keys: CapabilityKey[] = [];
  if (c["streaming"] === false) keys.push("unary");
  if (c["streaming"] === true) keys.push("stream");
  if (c["vision"]) keys.push("vision");
  if (c["tool_calling"]) keys.push("tools");
  if (c["reasoning"]) keys.push("reasoning");
  if (c["thinking"]) keys.push("thinking");
  if (c["structured_output"]) keys.push("json");
  if (c["attachment"]) keys.push("attach");
  if (c["decisions"]) keys.push("decisions");
  return keys;
}
