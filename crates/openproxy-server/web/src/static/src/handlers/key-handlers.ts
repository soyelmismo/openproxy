// handlers/key-handlers.ts — API key CRUD: create, edit, regen,
// revoke, delete, toggle expiry, build body. The create/edit
// modal is rendered here with lit-html. The form is submitted via
// a direct `@submit` handler (closure-captured `wrapper`).
//
// Per spec §3 + §13.8 we do not attach to `window.*`. Functions
// are exported and registered in handlers/registry.ts.
//
// Migrated to lit-html: the create/edit modal is rendered into a
// wrapper `<div>` under `#modal-root` via `render()`. All
// `data-action` attributes have been replaced with direct
// `@click` / `@submit` / `@change` handlers; lit-html auto-escapes
// the model id / label / scopes so we no longer call `escapeHtml` /
// `escapeAttr`.

import { state } from "../state/index.js";
import { api } from "../state/api.js";
import { fetchKeysWithKind } from "../lib/keys-api.js";
import { clearToken, isCurrentSessionKey } from "../state/auth.js";
import { html, render, type TemplateResult } from "lit-html";
import { showPlaintextKey } from "../components/key-display.js";
import {
  renderAllowedModelsChips,
  renderBlacklistedModelsChips,
  getAvailableProviders,
} from "../components/model-picker.js";
import type { Provider, ApiKeyId, Combo, Model } from "../lib/types/api.js";
import { requestUpdate } from "../state/reactive.js";
import { showToast } from "../components/toast.js";
import { ensureModalRoot, showApiError } from "../lib/ui-utils.js";
import { showConfirm } from "../lib/show-confirm.js";
import { mutateAndRefresh } from "../lib/mutate.js";
import { beginButtonBusy, resolveBusyButton } from "../lib/button-busy.js";

interface KeyRow {
  id: ApiKeyId;
  label?: string | null;
  scopes?: string[];
  allowed_models?: string[] | null;
  allowed_combos?: number[] | null;
  blacklisted_providers?: string[] | null;
  allowed_providers?: string[] | null;
  blacklisted_models?: string[] | null;
  only_whitelisted?: boolean;
  zdr?: boolean;
  tier_id?: number | null;
  expires_at?: string | null;
}

/** Custom dollar caps for a planless key (payments build). */
export interface KeyQuotaCaps {
  weekly_usd_cap: number | null;
  five_hour_usd_cap: number | null;
}

/** GET /keys/:id/quota state the editor needs: whose caps are these. */
export interface KeyQuotaState {
  /** Linked plan, if any — its tier owns the caps and the inputs lock. */
  tier_id?: number | null;
  /** Effective caps (plan's or the key's own custom ones). */
  caps?: KeyQuotaCaps | null;
  /** Quota state unavailable: lock the fieldset so a save cannot silently
   *  clear caps the editor could not read. */
  locked?: boolean;
}

interface KeyBody {
  label: string | null;
  scopes: string[];
  allowed_models?: string[] | null;
  allowed_combos?: number[] | null;
  only_whitelisted?: boolean;
  blacklisted_providers: string[] | null;
  blacklisted_models: string[] | null;
  expires_at: string | null;
  zdr: boolean;
  /** Plan link: number = link+apply, null = detach. Absent = no-op. */
  tier_id?: number | null;
  /** Custom caps: object = upsert, null = clear. Absent = no-op (locked by a plan). */
  quota?: KeyQuotaCaps | null;
}

/** Minimal tier row the plan picker needs. */
export interface TierOption {
  id: number;
  name: string;
  price_usd: number | null;
  credit_usd: number | null;
  ttl_days: number;
}

interface KeyPlaintextResponse {
  plaintext: string;
  key: { label?: string | null; key_prefix?: string | null };
}

function formatExpiryAmount(iso: string): string {
  if (!iso) return "";
  const ms = new Date(iso).getTime() - new Date().getTime();
  if (!isFinite(ms) || ms < 0) return "";
  const days = Math.floor(ms / (1000 * 60 * 60 * 24));
  if (days >= 365) return String(Math.floor(days / 365));
  if (days >= 30) return String(Math.floor(days / 30));
  return String(Math.max(1, days));
}

function onAddBlacklistProvider(e: Event): void {
  const select = e.target as HTMLSelectElement | null;
  if (!select || !select.value) return;
  const prov = select.value;
  const input = document.querySelector<HTMLInputElement>('input[name="blacklisted_providers"]');
  if (input) {
    const current = input.value.split(",").map((s) => s.trim()).filter(Boolean);
    if (!current.includes(prov)) {
      current.push(prov);
      input.value = current.join(", ");
    }
  }
  select.value = "";
}

export function addCustomAllowedModel(): void {
  const customInput = document.getElementById("key-allowed-models-custom") as HTMLInputElement | null;
  if (!customInput || customInput.disabled || customInput.closest("fieldset")?.disabled || !customInput.value.trim()) return;
  const pattern = customInput.value.trim();
  const hidden = document.querySelector<HTMLInputElement>('input[name="allowed_models"]');
  if (hidden) {
    const current = hidden.value.split(",").map((s) => s.trim()).filter(Boolean);
    if (!current.includes(pattern)) {
      current.push(pattern);
      hidden.value = current.join(",");
    }
  }
  customInput.value = "";
  renderAllowedModelsChips();
}

export function addCustomBlacklistedModel(): void {
  const customInput = document.getElementById("key-bl-models-custom") as HTMLInputElement | null;
  if (!customInput || !customInput.value.trim()) return;
  const pattern = customInput.value.trim();
  const hidden = document.querySelector<HTMLInputElement>('input[name="blacklisted_models"]');
  if (hidden) {
    const current = hidden.value.split(",").map((s) => s.trim()).filter(Boolean);
    if (!current.includes(pattern)) {
      current.push(pattern);
      hidden.value = current.join(",");
    }
  }
  customInput.value = "";
  renderBlacklistedModelsChips();
}

export function keyFormTemplate({ mode, key, tiers, quota, wrapper, inline = false, onSubmit, onCancel }: {
  mode: "create" | "edit";
  key?: KeyRow;
  /** Sellable plans for the picker (the tier owns access + caps). */
  tiers: TierOption[];
  /** GET /keys/:id/quota state (payments build): linked tier + effective caps. */
  quota?: KeyQuotaState | undefined;
  wrapper: HTMLElement;
  inline?: boolean;
  onSubmit?: (e: Event) => void;
  onCancel?: () => void;
}): TemplateResult {
  const isEdit = mode === "edit" && key;
  const labelVal = isEdit ? (key!.label || "") : "";
  const scopes: string[] = isEdit ? (key!.scopes || []) : ["chat"];
  const zdrVal = isEdit ? Boolean(key!.zdr) : false;
  const onlyWhitelistedVal = isEdit ? Boolean(key!.only_whitelisted) : false;
  const allowedEntries: string[] = [];
  if (isEdit) {
    const seenAllowed = new Set<string>();
    const pushAllowed = (entry: string): void => {
      if (entry && !seenAllowed.has(entry)) {
        seenAllowed.add(entry);
        allowedEntries.push(entry);
      }
    };
    if (Array.isArray(key!.allowed_models)) {
      for (const m of key!.allowed_models) pushAllowed(m);
    }
    if (Array.isArray(key!.allowed_combos)) {
      const comboById = new Map<number, string>();
      for (const c of state.combos || []) comboById.set(c.id, c.name);
      for (const cid of key!.allowed_combos) {
        const name = comboById.get(cid);
        pushAllowed(name ? `combo:${name}` : `combo:#${cid}`);
      }
    }
  }
  const allowedUnifiedVal = allowedEntries.join(",");
  const blProvidersVal = isEdit && Array.isArray(key!.blacklisted_providers)
    ? key!.blacklisted_providers.join(", ")
    : "";
  let blModelsVal = "";
  if (isEdit && Array.isArray(key!.blacklisted_models)) {
    blModelsVal = key!.blacklisted_models.join(",");
  }
  const availableProviders = getAvailableProviders();
  const currentTierId = isEdit
    ? (quota?.tier_id ?? key!.tier_id ?? null)
    : null;
  const safeKey: KeyRow = key || { id: 0 };
  const title = isEdit ? `Edit API key #${safeKey.id}` : "Create API key";
  const submitLabel = isEdit ? "Save" : "Create key";
  const expiresAt = isEdit ? key!.expires_at : null;
  const expiryAmountVal = (isEdit && expiresAt) ? formatExpiryAmount(expiresAt) : "";
  // Dollar caps: a linked plan owns them, so the inputs render locked with
  // the plan's caps as read-only context. An unavailable quota state also
  // locks (a save must not clear caps it could not read). Planless keys
  // with known state edit freely.
  const planOwnsCaps = currentTierId != null;
  const capsLocked = planOwnsCaps || quota?.locked === true;
  const accessLocked = __OP_PAYMENTS__ && capsLocked;
  const capVal = (window: "weekly_usd_cap" | "five_hour_usd_cap"): string => {
    const v = quota?.caps?.[window];
    return (v != null && isFinite(v)) ? String(v) : "";
  };
  const weeklyCapVal = isEdit ? capVal("weekly_usd_cap") : "";
  const fiveHourCapVal = isEdit ? capVal("five_hour_usd_cap") : "";
  const lockedByFetch = quota?.locked === true;
  const whitelistHintText = (planOwns: boolean, fetchLocked: boolean): string => {
    if (!__OP_PAYMENTS__) return "Models & combos · empty = unrestricted";
    if (planOwns) return "Access comes from the linked plan — detach it to customize";
    if (fetchLocked) return "Access unavailable right now — reload before editing";
    return "Models & combos · empty = unrestricted";
  };
  const onTierChange = (e: Event): void => {
    const sel = e.target as HTMLSelectElement;
    const formRoot = sel.closest("form");
    const planOwns = sel.value !== "" && sel.value !== "0";
    const fetchLocked = lockedByFetch && sel.value === "";
    const isLocked = planOwns || fetchLocked;
    const fields = (formRoot?.querySelector<HTMLFieldSetElement>("#key-quota-fields")
      ?? document.getElementById("key-quota-fields")) as HTMLFieldSetElement | null;
    if (fields) {
      fields.disabled = isLocked;
      const hint = formRoot?.querySelector("#key-quota-hint") ?? document.getElementById("key-quota-hint");
      if (hint) {
        hint.textContent = planOwns
          ? "Caps come from the selected plan"
          : fetchLocked
            ? "Caps unavailable right now"
            : "Custom dollar caps · empty = none";
      }
    }
    const whitelistFields = (formRoot?.querySelector<HTMLFieldSetElement>("#key-whitelist-fields")
      ?? document.getElementById("key-whitelist-fields")) as HTMLFieldSetElement | null;
    if (whitelistFields) {
      whitelistFields.disabled = __OP_PAYMENTS__ && isLocked;
      const whitelistHint = formRoot?.querySelector("#key-whitelist-hint")
        ?? document.getElementById("key-whitelist-hint");
      if (whitelistHint) whitelistHint.textContent = whitelistHintText(planOwns, fetchLocked);
    }
  };
  const submitHandler = (e: Event): void => {
    e.preventDefault();
    if (onSubmit) { onSubmit(e); return; }
    if (isEdit) void updateKey(safeKey.id as number, e, wrapper);
    else void createKey(e, wrapper);
  };
  const cancel = (): void => { if (onCancel) onCancel(); else wrapper.remove(); };
  return html`
    <div class=${inline ? "key-properties-form key-form" : "modal-bg"}
         @click=${(e: Event) => { if (!inline && e.target === e.currentTarget) cancel(); }}>
      <div class=${inline ? "key-properties-content key-form-inline" : "modal modal-key-editor"}>
        ${inline ? html`` : html`<div class="modal-header">
          <h2>${title}</h2>
          <button type="button" class="close-btn" @click=${cancel} aria-label="Close">&times;</button>
        </div>`}
        <form class="key-form" @submit=${submitHandler}>
          <div class=${inline ? "key-properties-fields key-form-body" : "modal-body key-form-body"}>
            <section class="key-form-section" aria-labelledby="key-section-identity">
              <div class="key-form-section-head">
                ${inline
                  ? html`<h2 class="key-form-section-title" id="key-section-identity">Identity</h2>`
                  : html`<h3 class="key-form-section-title" id="key-section-identity">Identity</h3>`}
                <p class="key-form-section-hint">Name and lifetime</p>
              </div>
              <div class="key-form-grid key-form-grid--identity">
                <div class="field">
                  <label for="key-label">Label</label>
                  <input id="key-label" name="label" type="text" placeholder="my-app" .value=${labelVal} required>
                </div>
                <div class="field">
                  <label for="key-expires-amount">Expires in</label>
                  <div class="expiry-row">
                    <input id="key-expires-amount" type="number" name="expires_amount" min="1" max="999" placeholder="30"
                           .value=${expiryAmountVal}
                           ?disabled=${!isEdit || !expiresAt}>
                    <select name="expires_unit" @change=${toggleExpiryAmount}>
                      <option value="days" ?selected=${!!(isEdit && expiresAt)}>days</option>
                      <option value="months" ?selected=${!isEdit || !expiresAt}>months</option>
                      <option value="years">years</option>
                      <option value="never" ?selected=${!isEdit || !expiresAt}>never</option>
                    </select>
                  </div>
                </div>
              </div>
            </section>
            <section class="key-form-section" aria-labelledby="key-section-scopes">
              <div class="key-form-section-head">
                ${inline
                  ? html`<h2 class="key-form-section-title" id="key-section-scopes">Scopes</h2>`
                  : html`<h3 class="key-form-section-title" id="key-section-scopes">Scopes</h3>`}
                <p class="key-form-section-hint">At least one</p>
              </div>
              <div class="scopes-list" role="group" aria-labelledby="key-section-scopes">
                <label class="scope-card" title="Can use /v1/chat/completions">
                  <input type="checkbox" name="scopes" value="chat" .checked=${scopes.includes("chat")}>
                  <span class="scope-name">chat</span>
                  <span class="scope-desc">Chat completions</span>
                </label>
                <label class="scope-card" title="Can open the dashboard: analytics of this key's own data, read-only (no manage, no logs)">
                  <input type="checkbox" name="scopes" value="analytics" .checked=${scopes.includes("analytics")}>
                  <span class="scope-name">analytics</span>
                  <span class="scope-desc">Dashboard · read-only</span>
                </label>
                <label class="scope-card" title="Can use /admin/* (CRUD providers, accounts, etc.)">
                  <input type="checkbox" name="scopes" value="manage" .checked=${scopes.includes("manage")}>
                  <span class="scope-name">manage</span>
                  <span class="scope-desc">Admin CRUD</span>
                </label>
              </div>
            </section>
            <section class="key-form-section" aria-labelledby="key-section-privacy">
              <div class="key-form-section-head">
                ${inline
                  ? html`<h2 class="key-form-section-title" id="key-section-privacy">Privacy</h2>`
                  : html`<h3 class="key-form-section-title" id="key-section-privacy">Privacy</h3>`}
                <p class="key-form-section-hint">Zero Data Retention</p>
              </div>
              <div class="scopes-list" role="group" aria-labelledby="key-section-privacy">
                <label class="scope-card" title="Log recording omits payloads and headers (metadata only for analytics) and zeroizes in-memory buffers">
                  <input type="checkbox" name="zdr" .checked=${zdrVal}>
                  <span class="scope-name">ZDR (Zero Data Retention)</span>
                  <span class="scope-desc">No payload/header logging (analytics metadata only) · zeroizes memory buffers</span>
                </label>
              </div>
            </section>
            <section class="key-form-section" aria-labelledby="key-section-plan">
              <div class="key-form-section-head">
                ${inline
                  ? html`<h2 class="key-form-section-title" id="key-section-plan">Plan</h2>`
                  : html`<h3 class="key-form-section-title" id="key-section-plan">Plan</h3>`}
                ${__OP_PAYMENTS__
                  ? html`<p class="key-form-section-hint" id="key-quota-hint">${capsLocked
                    ? (planOwnsCaps ? "Caps come from the linked plan" : "Caps unavailable right now")
                    : "Custom dollar caps · empty = none"}</p>`
                  : html`<p class="key-form-section-hint">The tier owns model access and caps</p>`}
              </div>
              <div class="key-form-grid key-form-grid--access">
                ${__OP_PAYMENTS__ ? html`
                <div class="field">
                  <div class="key-form-field-head">
                    <span class="field-label">Plan (tier)</span>
                    <span class="key-form-field-note">re-shapes the key</span>
                  </div>
                  <select name="tier_id" @change=${onTierChange}>
                    <option value="" ?selected=${currentTierId == null}>— keep current —</option>
                    <option value="0">detach plan</option>
                    ${tiers.map((tr) => html`
                      <option value=${tr.id} ?selected=${currentTierId === tr.id}>
                        ${tr.name}${tr.price_usd != null ? ` — pay $${tr.price_usd}` : " — draft"}${tr.credit_usd != null ? ` → $${tr.credit_usd}` : ""} · ${tr.ttl_days}d
                      </option>`)}
                  </select>
                </div>
                <fieldset class="key-quota-fields" id="key-quota-fields" ?disabled=${capsLocked}
                          title=${capsLocked
                            ? (planOwnsCaps
                              ? "The linked plan owns the dollar caps; detach it to set custom ones"
                              : "Dollar caps could not be loaded; reload before editing them")
                            : "Optional spend limits this key can never exceed"}>
                  <div class="key-form-grid key-form-grid--quota">
                    <div class="field">
                      <div class="key-form-field-head">
                        <span class="field-label">Weekly cap ($)</span>
                        <span class="key-form-field-note">Mon 00:00 UTC</span>
                      </div>
                      <input id="key-quota-weekly" name="quota_weekly" type="number" min="0.01" step="0.01"
                             placeholder="no cap" .value=${weeklyCapVal}>
                    </div>
                    <div class="field">
                      <div class="key-form-field-head">
                        <span class="field-label">5h window cap ($)</span>
                        <span class="key-form-field-note">first request opens</span>
                      </div>
                      <input id="key-quota-five-hour" name="quota_five_hour" type="number" min="0.01" step="0.01"
                             placeholder="no cap" .value=${fiveHourCapVal}>
                    </div>
                  </div>
                </fieldset>` : ''}
              </div>
            </section>
            <section class="key-form-section" aria-labelledby="key-section-restrictions">
              <div class="key-form-section-head">
                ${inline
                  ? html`<h2 class="key-form-section-title" id="key-section-restrictions">Restrictions</h2>`
                  : html`<h3 class="key-form-section-title" id="key-section-restrictions">Restrictions</h3>`}
                <p class="key-form-section-hint">Optional · comma-separated</p>
              </div>
              <fieldset class="key-whitelist-fields" id="key-whitelist-fields" ?disabled=${accessLocked}>
                <p class="key-whitelist-hint" id="key-whitelist-hint">${whitelistHintText(planOwnsCaps, lockedByFetch)}</p>
                <div class="field key-form-field--wide">
                  <div class="key-form-field-head">
                    <span class="field-label">Allowed models &amp; combos</span>
                    <span class="key-form-field-note">wildcards ok</span>
                  </div>
                  <div class="model-picker-display" id="model-picker-display"></div>
                  <input type="hidden" name="allowed_models" .value=${allowedUnifiedVal}>
                  <div class="key-form-inline-row">
                    <input id="key-allowed-models-custom" placeholder="gpt-4*, combo:my-combo">
                    <button type="button" class="small" @click=${addCustomAllowedModel}>+ Add</button>
                  </div>
                </div>
                <label class="scope-card key-form-toggle" title="When enabled, ONLY the listed models and combos are allowed; everything else is denied">
                  <input type="checkbox" name="only_whitelisted" .checked=${onlyWhitelistedVal}>
                  <span class="scope-name">Strict whitelist only</span>
                  <span class="scope-desc">Allow only listed models &amp; combos (deny everything else)</span>
                </label>
              </fieldset>
              <div class="key-form-grid key-form-grid--restrictions">
                <div class="field">
                  <div class="key-form-field-head">
                    <span class="field-label">Blocked providers</span>
                    <span class="key-form-field-note">empty = none</span>
                  </div>
                  <select id="quick-bl-provider-select" aria-label="Add provider to the blocklist" @change=${onAddBlacklistProvider}>
                    <option value="">Block provider…</option>
                    ${availableProviders.map((p) => html`<option value="${p}">${p}</option>`)}
                  </select>
                  <input id="key-bl-providers" name="blacklisted_providers" type="text" placeholder="openai, groq" .value=${blProvidersVal}>
                </div>
                <div class="field key-form-field--wide">
                  <div class="key-form-field-head">
                    <span class="field-label">Blocked model patterns</span>
                    <span class="key-form-field-note">wildcards ok</span>
                  </div>
                  <div class="model-picker-display" id="blacklisted-models-display"></div>
                  <input type="hidden" name="blacklisted_models" .value=${blModelsVal}>
                  <div class="key-form-inline-row">
                    <input id="key-bl-models-custom" placeholder="gpt-4*, *-preview">
                    <button type="button" class="small" @click=${addCustomBlacklistedModel}>+ Add</button>
                  </div>
                </div>
              </div>
            </section>
          </div>
          <div class=${inline ? "key-properties-footer" : "modal-footer"}>
            <button type="button" @click=${cancel}>Cancel</button>
            <button type="submit" class="primary">${submitLabel}</button>
          </div>
        </form>
      </div>
    </div>
  `;
}

export async function showCreateKey(): Promise<void> {
  const needsProviders = !state.providers || state.providers.length === 0;
  const needsCombos = !state.combos || state.combos.length === 0;
  const needsModels = !state.models || state.models.length === 0;
  const [providers, combos, models, tiers] = await Promise.all([
    needsProviders ? api("/providers") as Promise<Provider[]> : Promise.resolve(state.providers),
    needsCombos ? api("/combos").catch(() => []) as Promise<Combo[]> : Promise.resolve(state.combos),
    needsModels ? api("/models").catch(() => []) as Promise<Model[]> : Promise.resolve(state.models),
    __OP_PAYMENTS__
      ? api("/credits/tiers").catch(() => []) as Promise<TierOption[]>
      : Promise.resolve([] as TierOption[]),
  ]);
  if (needsProviders) state.providers = providers;
  if (needsCombos) state.combos = combos;
  if (needsModels) state.models = models;
  const wrapper = document.createElement("div");
  ensureModalRoot().appendChild(wrapper);
  render(keyFormTemplate({ mode: "create", tiers, wrapper }), wrapper);
  renderAllowedModelsChips();
  renderBlacklistedModelsChips();
}

export async function showEditKey(id: number): Promise<void> {
  location.hash = `#/keys/${id}`;
}

// Closes the key form modal. The optional first arg is the legacy
// `data-arg1="self"` placeholder; the second arg is the DOM event
// from the central data-action shim. Both are now unused — we
// remove any key-form modal-bg in the DOM.
export function closeKeyForm(_selfPlaceholder?: string, e?: Event | null): void {
  const target = e && e.target ? e.target : null;
  const modalBg = target instanceof Element ? target.closest(".modal-bg") : null;
  if (modalBg) {
    const wrapper = modalBg.parentElement;
    modalBg.remove();
    if (wrapper && wrapper.children.length === 0 && wrapper.parentElement?.id === "modal-root") wrapper.remove();
  } else {
    // Fallback: remove all key-form modals (should only be one).
    document.querySelectorAll(".modal-bg").forEach((el) => {
      if (el.querySelector("form")) el.remove();
    });
  }
  const picker = document.getElementById("model-picker-modal");
  if (picker) picker.style.display = "none";
}

export function toggleExpiryAmount(e: Event | null): void {
  const target = e && e.target ? e.target : null;
  if (!(target instanceof HTMLElement)) return;
  const select = target as HTMLSelectElement;
  const row = select.parentElement;
  if (!row) return;
  const amount = row.querySelector('input[name="expires_amount"]') as HTMLInputElement | null;
  if (!amount) return;
  amount.disabled = select.value === "never";
  if (select.value === "never") amount.value = "";
}

function calculateExpiry(amount: string, unit: string): string | null {
  if (unit === "never" || !amount) return null;
  const n = parseInt(amount, 10);
  if (!Number.isFinite(n) || n <= 0) return null;
  const now = new Date();
  if (unit === "days") now.setDate(now.getDate() + n);
  else if (unit === "months") now.setMonth(now.getMonth() + n);
  else if (unit === "years") now.setFullYear(now.getFullYear() + n);
  else return null;
  return now.toISOString();
}

/** Read a `keyForm` from the DOM and produce the JSON body sent to
 *  `/admin/keys` (POST) or `/admin/keys/:id` (PATCH).
 *
 *  Three-state encoding for the blacklist fields mirrors the Rust
 *  PATCH semantics:
 *   - empty input  → `null`     (don't touch the list)
 *   - " "          → `[]`       (explicitly clear every entry)
 *   - non-empty    → trimmed list of distinct entries
 *
 *  `calculateExpiry("never", ...)` returns `null` (clear the expiry)
 *  while any non-empty amount coerces to an ISO-8601 timestamp in
 *  the future. Empty amount → `null` (defensive).
 *
 *  Returns `null` when validation fails (no scopes selected). The
 *  caller is expected to surface the error via `showToast` and bail.
 *
 *  Pure w.r.t. the global DOM (only reads the form) and `Intl`/Date;
 *  no network calls. Exported for direct unit testing in
 *  `key-handlers.test.ts`. */
export function buildKeyBodyFromForm(form: HTMLFormElement): KeyBody | null {
  const scopes: string[] = Array.from(form.querySelectorAll<HTMLInputElement>('input[name="scopes"]:checked'))
    .map((input) => input.value);
  if (scopes.length === 0) { showToast("Pick at least one scope.", "error"); return null; }
  const blProvidersEl = form.querySelector<HTMLInputElement>('input[name="blacklisted_providers"]');
  const blProvidersStr = blProvidersEl ? blProvidersEl.value.trim() : "";
  let blacklistedProviders: string[] | null = null;
  if (blProvidersStr) {
    blacklistedProviders = blProvidersStr.split(",").map((s) => s.trim()).filter(Boolean);
  }
  const blModelsEl = form.querySelector<HTMLInputElement>('input[name="blacklisted_models"]');
  const blModelsStr = blModelsEl ? blModelsEl.value.trim() : "";
  let blacklistedModels: string[] | null = null;
  if (blModelsStr) {
    blacklistedModels = blModelsStr.split(",").map((s) => s.trim()).filter(Boolean);
  }
  const amountEl = form.querySelector<HTMLInputElement>('input[name="expires_amount"]');
  const unitEl = form.querySelector<HTMLSelectElement>('select[name="expires_unit"]');
  const amount = amountEl ? amountEl.value : "";
  const unit = unitEl ? unitEl.value : "never";
  const expiresAt = calculateExpiry(amount, unit);
  const labelEl = form.querySelector<HTMLInputElement>('input[name="label"]');
  const labelRaw = labelEl ? labelEl.value : "";
  const label: string | null = (labelRaw || "").trim() || null;
  const zdrEl = form.querySelector<HTMLInputElement>('input[name="zdr"]');
  const zdr = Boolean(zdrEl?.checked);
  // Plan link tri-state: "" (keep) = absent; "0" = detach; an id = link + apply.
  const tierEl = form.querySelector<HTMLSelectElement>('select[name="tier_id"]');
  let tierId: number | null | undefined;
  if (tierEl) {
    if (tierEl.value === "0") tierId = null;
    else if (tierEl.value !== "") tierId = parseInt(tierEl.value, 10);
  }
  // Dollar caps tri-state: only when the form carries an ENABLED quota
  // fieldset (payments build and no plan owning the caps). Both empty →
  // `null` (clear/unlimited); any filled value → caps object. A disabled
  // fieldset (linked plan) or an absent one (non-payments DOM) omits the
  // field entirely so the backend treats it as a no-op.
  const quotaFields = form.querySelector<HTMLFieldSetElement>("#key-quota-fields");
  let quota: KeyQuotaCaps | null | undefined;
  if (quotaFields && !quotaFields.disabled) {
    const readCap = (name: string): number | null | "invalid" => {
      const raw = quotaFields.querySelector<HTMLInputElement>(`input[name="${name}"]`)?.value.trim() ?? "";
      if (!raw) return null;
      const n = Number(raw);
      return (Number.isFinite(n) && n > 0) ? n : "invalid";
    };
    const weekly = readCap("quota_weekly");
    const fiveHour = readCap("quota_five_hour");
    if (weekly === "invalid" || fiveHour === "invalid") {
      showToast("Dollar caps must be positive numbers.", "error");
      return null;
    }
    quota = (weekly === null && fiveHour === null)
      ? null
      : { weekly_usd_cap: weekly, five_hour_usd_cap: fiveHour };
  }
  const whitelistFields = form.querySelector<HTMLFieldSetElement>("#key-whitelist-fields");
  let whitelist: { allowed_models: string[] | null; allowed_combos: number[] | null; only_whitelisted: boolean } | undefined;
  if (whitelistFields && !whitelistFields.disabled) {
    const allowedRaw = whitelistFields.querySelector<HTMLInputElement>('input[name="allowed_models"]')?.value.trim() ?? "";
    const entries = Array.from(new Set(allowedRaw.split(",").map((s) => s.trim()).filter(Boolean)));
    const allowedModels: string[] = [];
    const comboNames: string[] = [];
    for (const entry of entries) {
      if (/^combo:/i.test(entry)) {
        const name = entry.slice("combo:".length).trim();
        if (!name) { showToast("Combo name cannot be empty.", "error"); return null; }
        comboNames.push(name);
      } else {
        allowedModels.push(entry);
      }
    }
    const comboByName = new Map<string, number>();
    for (const c of state.combos || []) comboByName.set(c.name, c.id);
    const allowedCombosSet = new Set<number>();
    for (const name of comboNames) {
      const idMatch = /^#(\d+)$/.exec(name);
      if (idMatch && Number(idMatch[1]) > 0) {
        allowedCombosSet.add(Number(idMatch[1]));
        continue;
      }
      const comboId = comboByName.get(name);
      if (comboId === undefined) { showToast(`Unknown combo: ${name}`, "error"); return null; }
      allowedCombosSet.add(comboId);
    }
    const allowedCombos = Array.from(allowedCombosSet);
    const onlyWhitelisted = Boolean(whitelistFields.querySelector<HTMLInputElement>('input[name="only_whitelisted"]')?.checked);
    whitelist = {
      allowed_models: allowedModels.length > 0 ? allowedModels : null,
      allowed_combos: allowedCombos.length > 0 ? allowedCombos : null,
      only_whitelisted: onlyWhitelisted,
    };
  }
  const body: KeyBody = {
    label,
    scopes,
    blacklisted_providers: blacklistedProviders,
    blacklisted_models: blacklistedModels,
    expires_at: expiresAt,
    zdr,
  };
  if (tierId !== undefined) body.tier_id = tierId;
  if (quota !== undefined) body.quota = quota;
  if (whitelist !== undefined) {
    body.allowed_models = whitelist.allowed_models;
    body.allowed_combos = whitelist.allowed_combos;
    body.only_whitelisted = whitelist.only_whitelisted;
  }
  return body;
}

export async function createKey(e: Event, wrapper?: HTMLElement): Promise<void> {
  const target = e.target;
  if (!(target instanceof HTMLFormElement)) return;
  const body = buildKeyBodyFromForm(target);
  if (!body) return;
  // Create has no prior quota to clear: an explicit null is a pure no-op on
  // payments builds and trips the non-payments server's reject-guard, so an
  // untouched fieldset omits the field entirely.
  if (body.quota === null) delete body.quota;
  const busy = beginButtonBusy(resolveBusyButton(e), { label: "Creating…" });
  try {
    const result = await api("/keys", { method: "POST", body: JSON.stringify(body) }) as KeyPlaintextResponse;
    if (wrapper) wrapper.remove();
    else closeKeyForm("self", e);
    // Show the one-time secret first: a failed list refetch must never
    // delay or drop the only plaintext display. Same refresh pattern
    // as updateKey (plaintext-modal flows stay inline, see regenerateKey).
    showPlaintextKey(result.plaintext, result.key);
    state.apiKeys = await fetchKeysWithKind() as typeof state.apiKeys;
    requestUpdate();
  } catch (err: unknown) {
    showApiError(err, "Error");
  } finally {
    busy.release();
  }
}

export async function updateKey(id: number, e: Event, wrapper?: HTMLElement): Promise<void> {
  const target = e.target;
  if (!(target instanceof HTMLFormElement)) return;
  const body = buildKeyBodyFromForm(target);
  if (!body) return;
  const busy = beginButtonBusy(resolveBusyButton(e), { label: "Saving…" });
  try {
    await api("/keys/" + id, { method: "PATCH", body: JSON.stringify(body) });
    if (wrapper) wrapper.remove();
    else closeKeyForm("self", e);
    state.apiKeys = await fetchKeysWithKind() as typeof state.apiKeys;
    requestUpdate();
  } catch (err: unknown) {
    showApiError(err, "Error");
  } finally {
    busy.release();
  }
}

export async function regenerateKey(id: number, label: string | null): Promise<void> {
  const display = label || ("#" + id);
  if (!(await showConfirm({
    title: "Regenerate key",
    message: `Regenerate key "${display}"?\n\nThe current key will be invalidated immediately. You'll get a new plaintext key.`,
    danger: true,
    confirmLabel: "Regenerate",
  }))) return;
  const isSelf = isCurrentSessionKey(id);
  try {
    const result = await api(`/keys/${id}/regenerate`, { method: "POST" }) as KeyPlaintextResponse;
    if (isSelf) {
      clearToken();
    }
    showPlaintextKey(result.plaintext, result.key, () => {
      if (isSelf) {
        location.hash = "#/login";
      }
    });
  } catch (e: unknown) {
    showApiError(e, "Error");
  }
}

export async function revokeKey(id: number, label: string | null): Promise<void> {
  const display = label || ("#" + id);
  if (!(await showConfirm({
    title: "Revoke key",
    message: `Revoke key "${display}"?\n\nThe key will be deactivated immediately. Any client using it will get 401 errors. You can re-enable it later by editing the row.`,
    danger: true,
    confirmLabel: "Revoke",
  }))) return;
  const isSelf = isCurrentSessionKey(id);
  await mutateAndRefresh({
    apiCall: async () => {
      await api(`/keys/${id}/revoke`, { method: "POST" });
      if (isSelf) {
        clearToken();
        location.hash = "#/login";
        return;
      }
      state.apiKeys = await fetchKeysWithKind() as typeof state.apiKeys;
    },
  });
  if (isSelf) {
    clearToken();
    location.hash = "#/login";
  }
}

export function viewKeyUsage(id: number): void {
  location.hash = `#/keys/${id}/usage`;
}

export async function deleteKey(id: number, label: string | null): Promise<void> {
  const display = label || ("#" + id);
  if (!(await showConfirm({
    title: "Delete key",
    message: `Delete key "${display}"?\n\nThis is irreversible. Historical usage rows will keep the api_key_id but the key row itself will be gone.`,
    danger: true,
    confirmLabel: "Delete",
  }))) return;
  const isSelf = isCurrentSessionKey(id);
  await mutateAndRefresh({
    apiCall: async () => {
      await api(`/keys/${id}`, { method: "DELETE" });
      if (isSelf) {
        clearToken();
        location.hash = "#/login";
        return;
      }
      state.apiKeys = (state.apiKeys || []).filter((k) => (k as { id: number }).id !== id);
    },
  });
  if (isSelf) {
    clearToken();
    location.hash = "#/login";
  }
}
