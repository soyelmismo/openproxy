import type { TemplateResult } from "lit-html";
import { state } from "../../state/index.js";
import { api } from "../../state/api.js";
import { showToast } from "../../components/toast.js";
import { OAuthLogin } from "../oauth-handlers.js";
import { subscribeOAuthCode } from "../oauth-code-listener.js";
import { safeOAuthUrl } from "../../lib/url.js";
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
  let devicePollInterval: ReturnType<typeof setInterval> | null = null;
  let oauthBc: BroadcastChannel | null = null;
  let oauthCleanupListeners: (() => void) | null = null;

  const stop = (): void => {
    if (devicePollInterval) {
      clearInterval(devicePollInterval);
      devicePollInterval = null;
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

      status = "captcha_waiting";
      requestRender();

      // Ensure AliyunCaptcha script is loaded
      if (typeof (window as unknown as { initAliyunCaptcha?: unknown }).initAliyunCaptcha !== "function") {
        await new Promise<void>((resolve, reject) => {
          const script = document.createElement("script");
          script.src = "https://o.alicdn.com/captcha-frontend/aliyunCaptcha/AliyunCaptcha.js";
          script.onload = () => resolve();
          script.onerror = () => reject(new Error("Failed to load Aliyun Captcha SDK"));
          document.head.appendChild(script);
        });
      }

      (window as unknown as { AliyunCaptchaConfig?: { region: string; prefix: string } }).AliyunCaptchaConfig = {
        region: captchaData.region || "ga",
        prefix: captchaData.prefix || "sq51tr",
      };

      await new Promise<void>((resolve, reject) => {
        let initialized = false;
        const initFn = (window as unknown as {
          initAliyunCaptcha: (opts: Record<string, unknown>) => void;
        }).initAliyunCaptcha;

        if (typeof initFn !== "function") {
          reject(new Error("initAliyunCaptcha is not available"));
          return;
        }

        initFn({
          SceneId: captchaData.scene_id || "18vhnjxl",
          mode: "popup",
          element: "#captcha-element",
          button: "#captcha-trigger",
          slideStyle: { width: 320, height: 40 },
          language: "cn",
          captchaVerifyCallback: (verifyValue: unknown) => {
            return new Promise((resolveCaptcha) => {
              (async () => {
                try {
                  status = "submitting";
                  requestRender();
                  const authState = Math.random().toString(36).substring(2);
                  const verifyResp = (await api("/oauth/autoclaw/verify-captcha", {
                    method: "POST",
                    body: JSON.stringify({
                      verify_param: verifyValue,
                      state: authState,
                    }),
                  })) as {
                    code?: number;
                    msg?: string;
                    data?: { oauth_url?: string };
                  };

                  if (verifyResp?.code !== 0 || !verifyResp?.data?.oauth_url) {
                    resolveCaptcha({ captchaResult: false, bizResult: false });
                    throw new Error(verifyResp?.msg || "Captcha verification failed on server");
                  }

                  resolveCaptcha({ captchaResult: true, bizResult: true });

                  const oauthUrl = verifyResp.data.oauth_url;
                  currentAuthUrl = oauthUrl;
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
                  resolve();
                } catch (err: unknown) {
                  resolveCaptcha({ captchaResult: false, bizResult: false });
                  const msg = err instanceof Error ? err.message : String(err);
                  error = msg;
                  status = "idle";
                  requestRender();
                  reject(err);
                }
              })();
            });
          },
          getInstance: (_instance: unknown) => {
            initialized = true;
            // En modo popup de Aliyun, el disparador se activa programáticamente
            setTimeout(() => {
              const trigger = document.getElementById("captcha-trigger");
              if (trigger) {
                trigger.click();
              }
            }, 50);
          },
          onError: () => {
            if (!initialized) reject(new Error("Aliyun Captcha SDK initialization error"));
          },
        });
      });
    } catch (err: unknown) {
      if (isClosed()) return;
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
      )) as {
        error?: string;
        device_code?: string;
        verification_uri?: string;
        verification_uri_complete?: string;
        user_code?: string;
      };
      if (resp.error) throw new Error(resp.error);

      deviceInfo = {
        verificationUri:
          resp.verification_uri_complete || resp.verification_uri || "",
        userCode: resp.user_code || "",
        deviceCode: resp.device_code || "",
      };
      status = "device_polling";
      requestRender();

      devicePollInterval = setInterval(async () => {
        try {
          const pollPayload: Record<string, unknown> = {
            device_code: resp.device_code,
          };
          if (accountId != null) {
            pollPayload["account_id"] = accountId;
          }
          const pollResp = (await api(
            `/oauth/${encodeURIComponent(providerId)}/device-poll`,
            {
              method: "POST",
              body: JSON.stringify(pollPayload),
            },
          )) as { status?: string };

          if (pollResp.status === "complete" || pollResp.status === "ok") {
            stop();
            showToast(
              accountId != null
                ? `Re-authenticated account #${accountId}`
                : `Logged in with ${provider?.name || providerId}`,
              "success",
            );
            state.accounts = (await api("/accounts")) as typeof state.accounts;
            onSuccess();
          } else if (pollResp.status === "expired") {
            stop();
            status = "idle";
            error = "Device code expired. Please try again.";
            requestRender();
          }
        } catch {
          // Keep polling until timeout, cancel, or modal close.
        }
      }, 5000);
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
    let code: string | null = null;
    let callbackState: string | null = null;
    let parsedAsUrl = false;
    try {
      const url = new URL(input);
      parsedAsUrl = true;
      code =
        url.searchParams.get("code") ||
        url.searchParams.get("apiKey") ||
        url.searchParams.get("token") ||
        url.searchParams.get("key");
      callbackState =
        url.searchParams.get("state") || url.hash.replace(/^#/, "") || null;
    } catch {
      // Not a full URL — treat as a raw key or fragment.
    }

    // A URL that parsed but carried no code-like parameter (e.g. an
    // *authorize* URL pasted instead of the callback URL) is rejected here —
    // the raw-input heuristics below would otherwise ship the whole URL to
    // the token endpoint as the code.
    if (!code && !parsedAsUrl) {
      const keyMatch = input.match(
        /(cmd_[a-zA-Z0-9_-]+|user_[a-zA-Z0-9_-]+)/,
      );
      if (keyMatch) {
        code = keyMatch[1] ?? null;
      } else if (
        input.startsWith("cmd_") ||
        input.startsWith("user_") ||
        input.length >= 16
      ) {
        const parts = input.split("#", 2);
        code = parts[0] || null;
        callbackState = parts[1] || null;
      }
    }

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
