// Integrated API key properties. Reuses the same form/payload contract as creation.
import { html, render } from "lit-html";
import { api } from "../state/api.js";
import { state } from "../state/index.js";
import { mountView, requestUpdate } from "../state/reactive.js";
import { keyFormTemplate, buildKeyBodyFromForm, type KeyQuotaState, type TierOption } from "../handlers/key-handlers.js";
import { renderAllowedModelsChips, renderBlacklistedModelsChips } from "../components/model-picker.js";
import { showToast } from "../components/toast.js";
import { t } from "../i18n/index.js";
import type { ApiKey, Combo, Model, Provider } from "../lib/types/api.js";

/** GET /keys/:id/quota wire shape (payments build only). */
interface KeyQuotaResponse {
  api_key_id: number;
  tier_id?: number | null;
  caps?: KeyQuotaState["caps"];
  enabled?: boolean;
}

export async function mountKeyDetail(
  id: number,
  target?: HTMLElement | null,
): Promise<() => void> {
  const container = target ?? document.getElementById("main");
  if (!container || !container.isConnected) return () => {};
  let disposed = false;
  let saving = false;
  let cleanup = (): void => {};
  render(html`<p role="status">${t("workspace.loading")}</p>`, container);
  try {
    const [loaded, tiers, quotaRes] = await Promise.all([
      api(`/keys/${id}`) as Promise<ApiKey>,
      // Payments-only endpoint; a disabled build shows no tier selector.
      __OP_PAYMENTS__
        ? api("/credits/tiers").catch(() => []) as Promise<TierOption[]>
        : Promise.resolve([] as TierOption[]),
      // Whose caps does this key carry: a linked tier or its own custom ones.
      // A failed fetch yields a LOCKED state: the save must not clear caps it
      // could not read.
      __OP_PAYMENTS__
        ? api(`/keys/${id}/quota`).catch(() => null) as Promise<KeyQuotaResponse | null>
        : Promise.resolve(null),
      state.providers.length ? Promise.resolve() : api("/providers").then(providers => { state.providers = providers as Provider[]; }),
      state.combos.length ? Promise.resolve() : api("/combos").then(combos => { state.combos = combos as Combo[]; }).catch(() => {}),
      state.models.length ? Promise.resolve() : api("/models").then(models => { state.models = models as Model[]; }).catch(() => {}),
    ]);
    if (disposed || !container.isConnected) return () => {};
    let key = loaded;
    let quota: KeyQuotaState | undefined = quotaRes
      ? { tier_id: quotaRes.tier_id ?? null, caps: quotaRes.caps ?? null }
      : { locked: true };
    let expiryBaseline: string[] = [];
    const expiryValues = (form: HTMLFormElement): string[] => [
      (form.elements.namedItem("expires_amount") as HTMLInputElement | null)?.value ?? "",
      (form.elements.namedItem("expires_unit") as HTMLSelectElement | null)?.value ?? "",
    ];
    const status = (): string => t(key.revoked_at ? "keys.list.status.revoked" : key.is_active ? "keys.list.status.active" : "keys.list.status.inactive");
    // Compact one-line dates keep the summary strip to a single row; the full
    // timestamp stays available on hover via `title`.
    const shortDate = (iso?: string | null): string => iso
      ? new Date(iso).toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" })
      : "—";
    const fullDate = (iso?: string | null): string => iso ? new Date(iso).toLocaleString() : "";
    const statusClass = key.revoked_at ? "is-revoked" : key.is_active ? "is-active" : "is-inactive";
    const save = async (event: Event): Promise<void> => {
      const form = event.target;
      if (!(form instanceof HTMLFormElement) || saving || disposed || !container.isConnected) return;
      const body = buildKeyBodyFromForm(form);
      if (!body) return;
      // Opening an existing key must not round or extend its absolute expiry.
      if (expiryValues(form).every((v, i) => v === expiryBaseline[i])) body.expires_at = key.expires_at;
      saving = true;
      const submit = form.querySelector<HTMLButtonElement>('button[type="submit"]');
      if (submit) submit.disabled = true;
      try {
        await api(`/keys/${id}`, { method: "PATCH", body: JSON.stringify(body) });
        const [updated, updatedQuota] = await Promise.all([
          api(`/keys/${id}`) as Promise<ApiKey>,
          __OP_PAYMENTS__
            ? api(`/keys/${id}/quota`).catch(() => null) as Promise<KeyQuotaResponse | null>
            : Promise.resolve(null),
        ]);
        if (disposed || !container.isConnected) return;
        key = updated;
        if (__OP_PAYMENTS__) {
          quota = updatedQuota
            ? { tier_id: updatedQuota.tier_id ?? null, caps: updatedQuota.caps ?? null }
            : { locked: true };
        }
        expiryBaseline = expiryValues(form);
        state.apiKeys = state.apiKeys.map(row => row.id === key.id ? key : row);
        showToast(t("keys.detail.saved"), "success");
        requestUpdate();
        queueMicrotask(() => {
          if (!disposed && container.isConnected) {
            expiryBaseline = expiryValues(form);
            renderAllowedModelsChips();
            renderBlacklistedModelsChips();
          }
        });
      } catch (error: unknown) {
        if (!disposed && container.isConnected) showToast(error instanceof Error ? error.message : String(error), "error");
      } finally {
        saving = false;
        if (submit) submit.disabled = false;
      }
    };
    cleanup = mountView(container, () => html`<section class="key-detail">
      <header class="cx-key-header">
        <a href="#/keys" class="back-link cx-back-link">${t("keys.detail.back")}</a>
        <h1 title=${t("keys.detail.subtitle")} aria-description=${t("keys.detail.subtitle")}>${key.label || `#${key.id}`}</h1>
        <a class="btn cx-key-usage" href=${`#/keys/${id}/usage`}>${t("keys.list.btn.usage")}</a>
      </header>
      <dl class="cx-key-summary">
        <div class="cx-key-stat cx-key-stat--prefix"><dt>${t("keys.detail.prefix")}</dt><dd><code>${key.key_prefix || "—"}</code></dd></div>
        <div class=${`cx-key-stat cx-key-stat--status ${statusClass}`}><dt>${t("keys.detail.status")}</dt><dd>${status()}</dd></div>
        <div class="cx-key-stat" title=${t("keys.list.zdr.tooltip")}><dt>${t("keys.detail.zdr")}</dt><dd>${key.zdr ? html`<span class="chip zdr-chip">${t("keys.detail.zdr.on")}</span>` : t("keys.detail.zdr.off")}</dd></div>
        <div class="cx-key-stat"><dt>${t("keys.detail.created")}</dt><dd title=${fullDate(key.created_at)}>${shortDate(key.created_at)}</dd></div>
        <div class="cx-key-stat"><dt>${t("keys.detail.last_used")}</dt><dd title=${fullDate(key.last_used_at)}>${shortDate(key.last_used_at)}</dd></div>
      </dl>
      ${keyFormTemplate({ mode: "edit", key, tiers, quota, wrapper: container, inline: true, onSubmit: event => { void save(event); }, onCancel: () => { location.hash = "#/keys"; } })}
    </section>`);
    renderAllowedModelsChips();
    renderBlacklistedModelsChips();
    const form = container.querySelector("form");
    if (form) expiryBaseline = expiryValues(form);
  } catch (error: unknown) {
    if (!disposed && container.isConnected) render(html`<div class="banner banner-error" role="alert">${error instanceof Error ? error.message : String(error)}</div><a href="#/keys">${t("keys.detail.back")}</a>`, container);
  }
  return () => { disposed = true; cleanup(); };
}
