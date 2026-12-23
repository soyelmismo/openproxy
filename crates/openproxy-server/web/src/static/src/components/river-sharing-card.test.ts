import { describe, it, expect, afterEach, beforeEach, vi } from "vitest";
import { render } from "lit-html";
import * as apiModule from "../state/api.js";
import type { Account, Provider } from "../lib/types/api.js";
import {
  clearRiverSharingCache,
  renderRiverSharingCard,
} from "./river-sharing-card.js";

vi.mock("../i18n/index.js", async () => {
  const en = (await import("../i18n/en.json")).default as Record<string, string>;
  return { t: (key: string) => en[key] ?? key };
});
vi.mock("../state/reactive.js", () => ({ requestUpdate: vi.fn() }));
vi.mock("./toast.js", () => ({ showToast: vi.fn() }));

function makeProvider(overrides: Partial<Provider> = {}): Provider {
  return { id: "river-pilot", name: "River", format: "openai", auth_type: "oauth", active: true, ...overrides } as Provider;
}

function makeAccount(overrides: Partial<Account> = {}): Account {
  return {
    id: 42,
    provider_id: "river-pilot",
    auth_type: "oauth",
    label: "River account",
    active: true,
    ...overrides,
  } as Account;
}

beforeEach(() => clearRiverSharingCache());
afterEach(() => {
  document.body.innerHTML = "";
  vi.restoreAllMocks();
});

const offeredState = {
  account_id: 42,
  provider: "river-pilot",
  offered: true,
  enabled: false,
  version: 3,
  title: "Share usage data with River",
  disclosure: "Prompts and responses are shared to unlock free hosted models.",
  policy_url: "https://river.example/terms",
  answerable: true,
};

async function mountAndLoad(state: unknown): Promise<HTMLElement> {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const spy = vi.spyOn(apiModule, "api").mockResolvedValue(state);
  render(renderRiverSharingCard(makeProvider(), makeAccount()), container);
  // The ref directive loads after first render; wait a tick for the promise.
  await new Promise((r) => setTimeout(r, 10));
  expect(spy).toHaveBeenCalledWith("/oauth/river-pilot/sharing?account_id=42");
  // Redraw with the loaded cache entry.
  render(renderRiverSharingCard(makeProvider(), makeAccount()), container);
  return container;
}

describe("renderRiverSharingCard", () => {
  it("is only shown for OAuth accounts of river-pilot", () => {
    const container = document.createElement("div");
    render(renderRiverSharingCard(makeProvider(), makeAccount({ auth_type: "bearer" })), container);
    expect(container.textContent).toBe("");
    render(renderRiverSharingCard(makeProvider({ id: "codex" }), makeAccount()), container);
    expect(container.textContent).toBe("");
  });

  it("shows River's own wording and an Accept button when offered and off", async () => {
    const container = await mountAndLoad(offeredState);
    expect(container.textContent).toContain("Share usage data with River");
    expect(container.textContent).toContain("Prompts and responses are shared");
    expect(container.textContent).toContain("Off");
    const link = container.querySelector("a");
    expect(link?.getAttribute("href")).toBe("https://river.example/terms");
    const button = container.querySelector("button.primary");
    expect(button?.textContent).toContain("Accept data sharing");
  });

  it("never offers Accept when River does not offer sharing", async () => {
    const container = await mountAndLoad({
      ...offeredState,
      offered: false,
      answerable: false,
      title: "",
    });
    expect(container.querySelector("button.primary")).toBeNull();
    expect(container.textContent).toContain("does not offer data sharing");
  });

  it("only sends enabled:true on the Accept click, then reflects the new state", async () => {
    const container = await mountAndLoad(offeredState);
    const api = vi.spyOn(apiModule, "api").mockResolvedValueOnce({
      ...offeredState,
      enabled: true,
    });
    (container.querySelector("button.primary") as HTMLButtonElement).click();
    await new Promise((r) => setTimeout(r, 10));
    const puts = api.mock.calls.filter(([, opts]) => (opts as { method?: string } | undefined)?.method === "PUT");
    expect(puts).toHaveLength(1);
    // The only PUT is the user's Accept; nothing enables sharing implicitly,
    // and the answer names the state the user was shown.
    expect(JSON.parse(String((puts[0]?.[1] as { body?: string }).body))).toEqual({
      account_id: 42,
      enabled: true,
      version: 3,
    });
  });

  it("shows a Turn off button when sharing is already enabled", async () => {
    const container = await mountAndLoad({ ...offeredState, enabled: true });
    expect(container.querySelector("button.primary")).toBeNull();
    expect(container.textContent).toContain("Turn off data sharing");
  });

  it("rejects a non-https policy URL rather than linking it", async () => {
    const container = await mountAndLoad({ ...offeredState, policy_url: "javascript:alert(1)" });
    expect(container.querySelector("a")).toBeNull();
  });
});
