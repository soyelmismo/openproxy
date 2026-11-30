/**
 * lib/oauth-callback.ts — Shared parser for manual OAuth callback URLs and pasted codes/keys.
 * Used by both `handlers/oauth-handlers.ts` and `handlers/account-handlers/oauth-tab.ts`.
 */

export interface ParsedOAuthCallback {
  code: string | null;
  state: string | null;
}

export function parseOAuthManualCallback(rawInput: string): ParsedOAuthCallback {
  const input = rawInput.trim();
  let code: string | null = null;
  let state: string | null = null;
  let parsedAsUrl = false;

  try {
    const url = new URL(input);
    parsedAsUrl = true;
    code =
      url.searchParams.get("code") ||
      url.searchParams.get("apiKey") ||
      url.searchParams.get("token") ||
      url.searchParams.get("key");
    state = url.searchParams.get("state") || url.hash.replace(/^#/, "") || null;
  } catch {
    // Not a full URL — treat as a raw key or fragment.
  }

  // A URL that parsed but carried no code-like parameter (e.g. an *authorize*
  // URL pasted instead of the callback URL) is rejected here — the raw-input
  // heuristics below would otherwise ship the whole URL to the token endpoint.
  if (!code && !parsedAsUrl) {
    const keyMatch = input.match(/(cmd_[a-zA-Z0-9_-]+|user_[a-zA-Z0-9_-]+)/);
    if (keyMatch) {
      code = keyMatch[1] ?? null;
    } else if (
      input.startsWith("cmd_") ||
      input.startsWith("user_") ||
      input.length >= 16
    ) {
      const parts = input.split("#", 2);
      code = parts[0] || null;
      state = parts[1] || null;
    }
  }

  return { code, state };
}
