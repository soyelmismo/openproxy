import type { TemplateResult } from "lit-html";
import { state } from "../../state/index.js";
import { api } from "../../state/api.js";
import { showToast } from "../../components/toast.js";
import { OAuthLogin } from "../oauth-handlers.js";
import { subscribeOAuthCode } from "../oauth-code-listener.js";
import {
  startDeviceCodePoller,
  type DeviceCodePollerHandle,
  type DeviceCodeStartResponse,
} from "../oauth-device-poller.js";
import { safeOAuthUrl } from "../../lib/url.js";
import { parseOAuthManualCallback } from "../../lib/oauth-callback.js";
import type { Provider } from "../../lib/types/api.js";
import {
  renderOAuthContent,
  renderOAuthFooterActions,
  type OAuthTabStatus,
  type OAuthViewProps,
} from "./oauth-tab-view.js";

export type { OAuthTabStatus };

export interface OAuthTabContext {
  providerId: string;
  provider: Provider | undefined;
  accountId?: number | undefined;
  hasPkce: boolean;
  hasDeviceCode: boolean;
  onSuccess: () => void;
  requestRender: () => void;
  isClosed: () => boolean;
}

export interface OAuthTabHandler {
  status: OAuthTabStatus;
  manualCallbackUrl: string;
  isSubmitting: boolean;
  stop: () => void;
  resetToIdle: () => void;
  renderTab: () => TemplateResult;
  renderFooterActions: (onCancel: () => void) => TemplateResult;
  submitManualCallback: () => Promise<void>;
}

export function createOAuthTabHandler(ctx: OAuthTabContext): OAuthTabHandler {
  const {
    providerId,
    provider,
    accountId,
    hasPkce,
    hasDeviceCode,
    onSuccess,
    requestRender,
    isClosed,
  } = ctx;

  let status: OAuthTabStatus = "idle";
  let error: string | null = null;
  let deviceInfo: {
    verificationUri: string;
    userCode: string;
    deviceCode: string;
  } | null = null;
  let manualAuthData: {
    authorizationUrl: string;
    redirectUri: string;
    codeVerifier: string;
    state?: string | null;
  } | null = null;
  let manualCallbackUrl = "";
  let currentAuthUrl = "";
  let captchaFrameUrl: string | null = null;
  let captchaCleanupListener: (() => void) | null = null;
  let devicePoller: DeviceCodePollerHandle | null = null;
  let oauthBc: BroadcastChannel | null = null;
  let oauthCleanupListeners: (() => void) | null = null;

  const stop = (): void => {
    if (devicePoller) {
      devicePoller.stop();
      devicePoller = null;
    }
    if (oauthBc) {
      try {
        oauthBc.close();
      } catch {}
      oauthBc = null;
    }
    if (oauthCleanupListeners) {
      oauthCleanupListeners();
      oauthCleanupListeners = null;
    }
    if (captchaCleanupListener) {
      captchaCleanupListener();
      captchaCleanupListener = null;
    }
    captchaFrameUrl = null;
    OAuthLogin.cancelOAuth();
  };

  const resetToIdle = (): void => {
    stop();
    status = "idle";
    error = null;
    deviceInfo = null;
    manualAuthData = null;
    manualCallbackUrl = "";
    currentAuthUrl = "";
    requestRender();
  };

  const setupAutoCallbackDetection = (): void => {
    const bc =
      typeof BroadcastChannel !== "undefined"
        ? new BroadcastChannel("openproxy_oauth")
        : null;
    oauthBc = bc;
    const unsubscribe = subscribeOAuthCode(
      (code) => {
        manualCallbackUrl = code;
        void submitManualCallback();
      },
      bc,
    );
    oauthCleanupListeners = () => {
      unsubscribe();
      if (bc) {
        try {
          bc.close();
        } catch {}
      }
    };
  };

  const runPkcePopup = async (
    authUrl: string,
    redirectUri: string,
    codeVerifier: string,
    authState?: string | null,
  ): Promise<void> => {
    const safeAuthUrl = safeOAuthUrl(authUrl);
    if (!safeAuthUrl) {
      throw new Error("Invalid OAuth authorization URL");
    }
    const popup = window.open(
      safeAuthUrl,
      "oauth popup",
      "width=600,height=700,top=100,left=100",
    );
    const bc =
      typeof BroadcastChannel !== "undefined"
        ? new BroadcastChannel("openproxy_oauth")
        : null;
    oauthBc = bc;

    try {
      const code: string = await new Promise((resolve, reject) => {
        let timer: ReturnType<typeof setTimeout> | null = null;
        const cleanup = () => {
          if (timer) clearTimeout(timer);
          unsubscribe();
          if (bc) {
            try {
              bc.close();
            } catch {}
          }
          oauthCleanupListeners = null;
        };
        oauthCleanupListeners = cleanup;

        const onCode = (receivedCode: string) => {
          cleanup();
          try {
            popup?.close();
          } catch {}
          resolve(receivedCode);
        };

        const unsubscribe = subscribeOAuthCode(onCode, bc, true);
        timer = setTimeout(() => {
          cleanup();
          reject(new Error("OAuth authorization timed out"));
        }, 300000);
      });

      status = "submitting";
      requestRender();

      const exchangePayload: Record<string, unknown> = {
        code,
        redirect_uri: redirectUri,
        code_verifier: codeVerifier,
        state: authState,
      };
      if (accountId != null) {
        exchangePayload["account_id"] = accountId;
      }
      const exchangeResp = (await api(
        `/oauth/${encodeURIComponent(providerId)}/exchange`,
        {
          method: "POST",
          body: JSON.stringify(exchangePayload),
        },
      )) as { error?: string };

      if (exchangeResp.error) throw new Error(exchangeResp.error);

      stop();
      showToast(
        accountId != null
          ? `Re-authenticated account #${accountId}`
          : `Logged in with ${provider?.name || providerId}`,
        "success",
      );
      state.accounts = (await api("/accounts")) as typeof state.accounts;
      onSuccess();
    } catch (err: unknown) {
      if (isClosed()) return;
      status = "idle";
      error = err instanceof Error ? err.message : String(err);
      requestRender();
    }
  };

  const generateCaptchaNonce = (): string => {
    if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
      return crypto.randomUUID();
    }
    return Math.random().toString(36).slice(2) + Date.now().toString(36);
  };

  const startZaiCaptchaFlow = async (): Promise<void> => {
    stop();
    error = null;
    status = "submitting";
    requestRender();
    try {
      const configResp = (await api("/oauth/autoclaw/captcha-config")) as {
        code?: number;
        data?: {
          enabled?: boolean;
          region?: string;
          prefix?: string;
          scene_id?: string;
        };
      };

      const captchaData = configResp?.data;
      if (!captchaData?.enabled) {
        throw new Error("Captcha is not enabled or configuration failed to load");
      }

      const nonce = generateCaptchaNonce();
      const frameParams = new URLSearchParams({
        region: captchaData.region || "ga",
        prefix: captchaData.prefix || "sq51tr",
        scene_id: captchaData.scene_id || "18vhnjxl",
        nonce,
      });
      captchaFrameUrl = `/admin/zai-captcha.html?${frameParams.toString()}`;
      status = "captcha_waiting";
      requestRender();

      await new Promise<void>((resolve, reject) => {
        let settled = false;
        const finish = (err?: unknown): void => {
          if (settled) return;
          settled = true;
          if (captchaCleanupListener) {
            captchaCleanupListener();
            captchaCleanupListener = null;
          }
          captchaFrameUrl = null;
          if (err !== undefined) {
            reject(err);
          } else {
            resolve();
          }
        };

        const onMessage = (event: MessageEvent): void => {
          const frame = document.getElementById("zai-captcha-frame") as HTMLIFrameElement | null;
          if (!frame || event.source !== frame.contentWindow) return;
          const data = event.data as {
            type?: string;
            nonce?: string;
            verifyParam?: unknown;
            message?: string;
          } | null;
          if (!data || data.nonce !== nonce) return;

          if (data.type === "zai_captcha_error") {
            finish(new Error(data.message || "Aliyun Captcha SDK initialization error"));
            return;
          }

          if (data.type === "zai_captcha_verify") {
            void (async () => {
              try {
                status = "submitting";
                requestRender();
                const authState = generateCaptchaNonce();
                const verifyResp = (await api("/oauth/autoclaw/verify-captcha", {
                  method: "POST",
                  body: JSON.stringify({
                    verify_param: data.verifyParam,
                    state: authState,
                  }),
                })) as {
                  code?: number;
                  msg?: string;
                  data?: { oauth_url?: string };
                };

                if (verifyResp?.code !== 0 || !verifyResp?.data?.oauth_url) {
                  frame.contentWindow?.postMessage(
                    { type: "zai_captcha_result", nonce, ok: false },
                    "*",
                  );
                  throw new Error(verifyResp?.msg || "Captcha verification failed on server");
                }

                frame.contentWindow?.postMessage(
                  { type: "zai_captcha_result", nonce, ok: true },
                  "*",
                );

                const oauthUrl = verifyResp.data.oauth_url;
                currentAuthUrl = oauthUrl;
                const forceManual =
                  (window as Window & typeof globalThis & { force_manual?: boolean })
                    .force_manual === true;
                const isLocal =
                  !forceManual &&
                  (window.location.hostname === "localhost" ||
                    window.location.hostname === "127.0.0.1");

                finish();

                if (isLocal) {
                  status = "authorizing_popup";
                  requestRender();
                  await runPkcePopup(
                    oauthUrl,
                    "http://localhost:18432/auth/callback-zai",
                    "",
                    authState,
                  );
                } else {
                  manualAuthData = {
                    authorizationUrl: oauthUrl,
                    redirectUri: "http://localhost:18432/auth/callback-zai",
                    codeVerifier: "",
                    state: authState,
                  };
                  const safeManualOAuthUrl = safeOAuthUrl(oauthUrl);
                  if (!safeManualOAuthUrl) throw new Error("Invalid OAuth authorization URL");
                  status = "manual_paste";
                  window.open(safeManualOAuthUrl, "_blank", "noopener,noreferrer");
                  setupAutoCallbackDetection();
                  requestRender();
                }
              } catch (err: unknown) {
                if (isClosed()) return;
                error = err instanceof Error ? err.message : String(err);
                status = "idle";
                requestRender();
                finish(err);
              }
            })();
          }
        };

        window.addEventListener("message", onMessage);
        captchaCleanupListener = () => {
          window.removeEventListener("message", onMessage);
          if (!settled) {
            settled = true;
            resolve();
          }
        };
      });
    } catch (err: unknown) {
      if (isClosed()) return;
      captchaFrameUrl = null;
      status = "idle";
      error = err instanceof Error ? err.message : String(err);
      requestRender();
    }
  };

  const startPkceFlow = async (): Promise<void> => {
    if (providerId === "zai") {
      await startZaiCaptchaFlow();
      return;
    }
    stop();
    error = null;
    status = "submitting";
    requestRender();
    try {
      const resp = (await api(
        `/oauth/${encodeURIComponent(providerId)}/authorize`,
      )) as {
        error?: string;
        authorization_url?: string;
        redirect_uri?: string;
        code_verifier?: string;
        state?: string | null;
      };
      if (resp.error) throw new Error(resp.error);
      const authUrl = resp.authorization_url || "";
      currentAuthUrl = authUrl;
      const forceManual =
        (window as Window & typeof globalThis & { force_manual?: boolean })
          .force_manual === true;
      const isLocal =
        !forceManual &&
        (window.location.hostname === "localhost" ||
          window.location.hostname === "127.0.0.1");

      if (isLocal) {
        status = "authorizing_popup";
        requestRender();
        await runPkcePopup(
          authUrl,
          resp.redirect_uri || "",
          resp.code_verifier || "",
          resp.state ?? null,
        );
      } else {
        manualAuthData = {
          authorizationUrl: authUrl,
          redirectUri: resp.redirect_uri || "",
          codeVerifier: resp.code_verifier || "",
          state: resp.state ?? null,
        };
        const safeManualUrl = safeOAuthUrl(authUrl);
        if (!safeManualUrl) throw new Error("Invalid OAuth authorization URL");
        status = "manual_paste";
        window.open(safeManualUrl, "_blank", "noopener,noreferrer");
        setupAutoCallbackDetection();
        requestRender();
      }
    } catch (err: unknown) {
      if (isClosed()) return;
      status = "idle";
      error = err instanceof Error ? err.message : String(err);
      requestRender();
    }
  };

  const startDeviceCodeFlow = async (): Promise<void> => {
    stop();
    error = null;
    status = "submitting";
    requestRender();
    try {
      const resp = (await api(
        `/oauth/${encodeURIComponent(providerId)}/device-code`,
        { method: "POST" },
      )) as DeviceCodeStartResponse;
      if (resp.error) throw new Error(resp.error);

      deviceInfo = {
        verificationUri:
          resp.verification_uri_complete || resp.verification_uri || "",
        userCode: resp.user_code || "",
        deviceCode: resp.device_code || "",
      };
      status = "device_polling";
      requestRender();

      devicePoller = startDeviceCodePoller({
        providerId,
        deviceCode: resp.device_code,
        accountId,
        onComplete: async () => {
          stop();
          showToast(
            accountId != null
              ? `Re-authenticated account #${accountId}`
              : `Logged in with ${provider?.name || providerId}`,
            "success",
          );
          state.accounts = (await api("/accounts")) as typeof state.accounts;
          onSuccess();
        },
        onExpired: () => {
          stop();
          status = "idle";
          error = "Device code expired. Please try again.";
          requestRender();
        },
      });
    } catch (err: unknown) {
      if (isClosed()) return;
      status = "idle";
      error = err instanceof Error ? err.message : String(err);
      requestRender();
    }
  };

  const startManualPasteFlow = async (): Promise<void> => {
    stop();
    error = null;
    status = "submitting";
    requestRender();
    try {
      const resp = (await api(
        `/oauth/${encodeURIComponent(providerId)}/authorize`,
      )) as {
        error?: string;
        authorization_url?: string;
        redirect_uri?: string;
        code_verifier?: string;
        state?: string | null;
      };
      if (resp.error) throw new Error(resp.error);
      const authUrl = resp.authorization_url || "";
      manualAuthData = {
        authorizationUrl: authUrl,
        redirectUri: resp.redirect_uri || "",
        codeVerifier: resp.code_verifier || "",
        state: resp.state ?? null,
      };
      const safeManualUrl = safeOAuthUrl(authUrl);
      if (!safeManualUrl) throw new Error("Invalid OAuth authorization URL");
      status = "manual_paste";
      window.open(safeManualUrl, "_blank", "noopener,noreferrer");
      setupAutoCallbackDetection();
      requestRender();
    } catch (err: unknown) {
      if (isClosed()) return;
      status = "idle";
      error = err instanceof Error ? err.message : String(err);
      requestRender();
    }
  };

  const submitManualCallback = async (): Promise<void> => {
    const input = manualCallbackUrl.trim();
    if (!manualAuthData) {
      showToast("No OAuth flow in progress", "error");
      return;
    }
    if (!input) {
      showToast("Please paste the callback URL or API key", "error");
      return;
    }
    const { code, state: callbackState } = parseOAuthManualCallback(input);

    if (!code) {
      showToast(
        "No authorization code found. Copy the API key or code from the callback page and paste it here.",
        "error",
      );
      return;
    }

    error = null;
    status = "submitting";
    requestRender();

    try {
      const exchangePayload: Record<string, unknown> = {
        code,
        redirect_uri: manualAuthData.redirectUri,
        code_verifier: manualAuthData.codeVerifier,
        state: callbackState || manualAuthData.state,
      };
      if (accountId != null) {
        exchangePayload["account_id"] = accountId;
      }
      const exchangeResp = (await api(
        `/oauth/${encodeURIComponent(providerId)}/exchange`,
        {
          method: "POST",
          body: JSON.stringify(exchangePayload),
        },
      )) as { error?: string };

      if (exchangeResp.error) throw new Error(exchangeResp.error);

      stop();
      showToast(
        accountId != null
          ? `Re-authenticated account #${accountId}`
          : `Logged in with ${provider?.name || providerId}`,
        "success",
      );
      state.accounts = (await api("/accounts")) as typeof state.accounts;
      onSuccess();
    } catch (err: unknown) {
      if (isClosed()) return;
      status = "manual_paste";
      error = err instanceof Error ? err.message : String(err);
      requestRender();
    }
  };

  const getViewProps = (): OAuthViewProps => ({
    status,
    error,
    provider,
    providerId,
    accountId,
    isReauth: accountId != null,
    hasPkce,
    hasDeviceCode,
    deviceInfo,
    manualAuthData,
    manualCallbackUrl,
    currentAuthUrl,
    captchaFrameUrl,
    onStartPkce: () => void startPkceFlow(),
    onStartDeviceCode: () => void startDeviceCodeFlow(),
    onStartManualPaste: () => void startManualPasteFlow(),
    onSubmitManualCallback: () => void submitManualCallback(),
    onManualCallbackInput: (val: string) => {
      manualCallbackUrl = val;
      requestRender();
    },
    onResetToIdle: () => resetToIdle(),
  });

  return {
    get status() {
      return status;
    },
    get manualCallbackUrl() {
      return manualCallbackUrl;
    },
    set manualCallbackUrl(val: string) {
      manualCallbackUrl = val;
    },
    get isSubmitting() {
      return status === "submitting";
    },
    stop,
    resetToIdle,
    renderTab: () => renderOAuthContent(getViewProps()),
    renderFooterActions: (onCancel: () => void) =>
      renderOAuthFooterActions(getViewProps(), onCancel),
    submitManualCallback,
  };
}
