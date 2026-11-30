// handlers/oauth-device-poller.ts — shared OAuth device-code polling controller
// used by both `handlers/oauth-handlers.ts` and `handlers/account-handlers/oauth-tab.ts`.

import { api } from "../state/api.js";

export interface DeviceCodeStartResponse {
  error?: string;
  device_code?: string;
  verification_uri?: string;
  verification_uri_complete?: string;
  user_code?: string;
}

export interface DeviceCodePollerOptions {
  providerId: string;
  deviceCode: string | undefined;
  accountId?: number | undefined;
  intervalMs?: number;
  onComplete: () => void | Promise<void>;
  onExpired: () => void;
}

export interface DeviceCodePollerHandle {
  stop: () => void;
}

export function startDeviceCodePoller(opts: DeviceCodePollerOptions): DeviceCodePollerHandle {
  const {
    providerId,
    deviceCode,
    accountId,
    intervalMs = 5000,
    onComplete,
    onExpired,
  } = opts;

  let stopped = false;
  let timer: ReturnType<typeof setInterval> | null = null;

  const stop = (): void => {
    stopped = true;
    if (timer !== null) {
      clearInterval(timer);
      timer = null;
    }
  };

  const pollUrl = `/oauth/${encodeURIComponent(providerId)}/device-poll`;
  const payload: Record<string, unknown> = { device_code: deviceCode };
  if (accountId != null) {
    payload["account_id"] = accountId;
  }
  const body = JSON.stringify(payload);

  timer = setInterval(async () => {
    if (stopped) return;
    try {
      const pollResp = (await api(pollUrl, { method: "POST", body })) as { status?: string };
      if (stopped) return;
      if (pollResp.status === "complete" || pollResp.status === "ok") {
        stop();
        await onComplete();
      } else if (pollResp.status === "expired") {
        stop();
        onExpired();
      }
    } catch {
      // Swallow transient poll errors and keep polling until complete, expired, or stopped.
    }
  }, intervalMs);

  return { stop };
}
