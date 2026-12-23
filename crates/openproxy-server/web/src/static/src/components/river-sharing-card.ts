// components/river-sharing-card.ts — River Pilot data-sharing consent card.
//
// River's free hosted offer refuses every inference call with
// `sharing_required` until the account owner accepts data sharing. Signing in
// with OAuth does not turn it on. This card shows the service's own wording
// (`GET /admin/api/oauth/river-pilot/sharing?account_id=N`) and sends the
// owner's answer (`PUT` with `{account_id, enabled}`). It never answers on its
// own: the Accept button is the only path to `enabled: true`.

import { html, nothing, type TemplateResult } from 'lit-html';
import { ref } from 'lit-html/directives/ref.js';
import { api } from '../state/api.js';
import { requestUpdate } from '../state/reactive.js';
import { showToast } from './toast.js';
import { showApiError } from '../lib/ui-utils.js';
import { icons } from '../lib/icons.js';
import { t } from '../i18n/index.js';
import type { Account, Provider } from '../lib/types/api.js';

export const SHARING_PROVIDER_ID = 'river-pilot';

export interface SharingStateResponse {
  account_id: number;
  provider: string;
  offered: boolean;
  required?: boolean | null;
  enabled: boolean;
  version?: unknown;
  epoch?: string | null;
  account?: string | null;
  email?: string | null;
  title: string;
  disclosure: string;
  policy_url?: string | null;
  offer?: unknown;
  revision?: number;
  answerable?: boolean;
  /** River moved underneath the user: the state is the new one, nothing was sent. */
  changed?: boolean;
}

interface CacheEntry {
  status: 'loading' | 'ready' | 'error' | 'stale';
  data?: SharingStateResponse;
  error?: string;
  pending?: boolean;
}

const cache = new Map<number, { entry: CacheEntry; loadGen: number }>();

/** Drop cached sharing state (tests / after re-auth). */
export function clearRiverSharingCache(): void {
  cache.clear();
}

/** Forget one account's state, e.g. after the account is deleted or re-signed-in. */
export function forgetRiverSharing(accountId: number): void {
  cache.delete(accountId);
}

export function riverSharingEligible(provider: Provider, account: Account): boolean {
  return (
    provider.id === SHARING_PROVIDER_ID &&
    account.provider_id === provider.id &&
    account.auth_type === 'oauth'
  );
}

async function loadSharing(accountId: number, force = false): Promise<void> {
  const current = cache.get(accountId);
  if (current && !force && current.entry.status !== 'error' && current.entry.status !== 'stale') {
    return;
  }
  // A generation token per account: a slow answer that lands after a newer
  // retry must not overwrite the newer state.
  const gen = (current?.loadGen ?? 0) + 1;
  cache.set(accountId, { entry: { status: 'loading', ...(current?.entry.pending ? { pending: true } : {}) }, loadGen: gen });
  try {
    const data = (await api(
      `/oauth/${SHARING_PROVIDER_ID}/sharing?account_id=${encodeURIComponent(String(accountId))}`,
    )) as SharingStateResponse;
    if (cache.get(accountId)?.loadGen !== gen) return;
    cache.set(accountId, { entry: { status: 'ready', data }, loadGen: gen });
  } catch (err: unknown) {
    if (cache.get(accountId)?.loadGen !== gen) return;
    cache.set(accountId, {
      entry: { status: 'error', error: err instanceof Error ? err.message : String(err) },
      loadGen: gen,
    });
  }
  requestUpdate();
}

async function answerSharing(accountId: number, enabled: boolean): Promise<void> {
  const stored = cache.get(accountId);
  const entry = stored?.entry;
  if (!entry || entry.pending) return;
  const shown = entry.data;
  if (!shown) return;
  // The answer names the state the user was shown (version, epoch, account):
  // River and this proxy both refuse an answer to a state the user never saw.
  const payload: Record<string, unknown> = {
    account_id: accountId,
    enabled,
    version: shown.version,
  };
  if (shown.epoch != null) payload['epoch'] = shown.epoch;
  if (shown.account != null) payload['account'] = shown.account;
  cache.set(accountId, { entry: { ...entry, pending: true }, loadGen: stored!.loadGen });
  requestUpdate();
  try {
    const data = (await api(`/oauth/${SHARING_PROVIDER_ID}/sharing`, {
      method: 'PUT',
      body: JSON.stringify(payload),
    })) as SharingStateResponse;
    cache.set(accountId, { entry: { status: 'ready', data }, loadGen: stored!.loadGen });
    if (data.changed) {
      // River moved since the user looked: show the new wording; nothing was
      // sent and nothing is re-sent on its own.
      showToast(t('providers.sharing.toast.changed'), 'warning');
    } else if (data.enabled !== enabled) {
      // River answered 200 but did not take the change; never claim it did.
      showToast(t('providers.sharing.toast.not_applied'), 'warning');
    } else {
      showToast(
        enabled
          ? t('providers.sharing.toast.accepted')
          : t('providers.sharing.toast.declined'),
        'success',
      );
    }
  } catch (err: unknown) {
    cache.set(accountId, { entry: { ...entry, pending: false }, loadGen: stored!.loadGen });
    showApiError(err, t('providers.sharing.error'));
  }
  requestUpdate();
}

function hasVersion(version: unknown): boolean {
  if (typeof version === 'number') return Number.isFinite(version);
  return typeof version === 'string' && version.trim().length > 0;
}

function safePolicyUrl(url: string | null | undefined): string | null {
  if (!url) return null;
  return url.startsWith('https://') ? url : null;
}

function renderStatus(accountId: number, data: SharingStateResponse): TemplateResult {
  const pending = cache.get(accountId)?.entry.pending === true;
  if (data.enabled) {
    // Turning off stays reachable even if River no longer offers sharing: the
    // answer only needs the version of the state that is on.
    return html`<button
      type="button"
      class="small"
      ?disabled=${pending || !hasVersion(data.version)}
      @click=${() => void answerSharing(accountId, false)}>
      ${t('providers.sharing.turn_off')}
    </button>`;
  }
  if (!data.offered || data.answerable === false) {
    return html`<span class="empty-text">${t('providers.sharing.not_offered')}</span>`;
  }
  return html`<button
    type="button"
    class="small primary"
    ?disabled=${pending}
    @click=${() => void answerSharing(accountId, true)}>
    ${icons.check()} ${t('providers.sharing.accept')}
  </button>`;
}

export function renderRiverSharingCard(provider: Provider, account: Account): TemplateResult | typeof nothing {
  if (!riverSharingEligible(provider, account)) return nothing;
  const accountId = account.id;
  const stored = cache.get(accountId);
  const entry = stored?.entry;
  const onMounted = (el: Element | undefined): void => {
    if (!el || cache.has(accountId)) return;
    void loadSharing(accountId);
  };
  if (!entry || entry.status === 'loading' || entry.status === 'stale') {
    return html`<div class="river-sharing-card" data-account=${String(accountId)} ${ref(onMounted)}>
      <div class="river-sharing-header">
        <strong>${t('providers.sharing.title')}</strong>
        <span class="empty-text">${t('providers.sharing.loading')}</span>
      </div>
    </div>`;
  }
  if (entry.status === 'error' || !entry.data) {
    return html`<div class="river-sharing-card" data-account=${String(accountId)}>
      <div class="river-sharing-header">
        <strong>${t('providers.sharing.title')}</strong>
        <span class="empty-text">${t('providers.sharing.unavailable')}</span>
        <button type="button" class="small" ?disabled=${entry.pending === true}
          @click=${() => {
            if (cache.get(accountId)?.entry.pending) return;
            cache.delete(accountId);
            void loadSharing(accountId);
            requestUpdate();
          }}>${icons.refresh()} ${t('providers.sharing.retry')}</button>
      </div>
    </div>`;
  }
  const data = entry.data;
  const policy = safePolicyUrl(data.policy_url);
  return html`<div
    class="river-sharing-card ${data.enabled ? 'enabled' : 'disabled'}"
    data-account=${String(accountId)}
    data-enabled=${String(data.enabled)}>
    <div class="river-sharing-header">
      <strong>${data.title || t('providers.sharing.title')}</strong>
      <span class="chip ${data.enabled ? 'river-sharing-on' : 'river-sharing-off'}">
        ${data.enabled ? t('providers.sharing.status_on') : t('providers.sharing.status_off')}
      </span>
    </div>
    ${data.disclosure ? html`<p class="river-sharing-disclosure">${data.disclosure}</p>` : nothing}
    ${policy
      ? html`<p class="river-sharing-policy">
          <a href=${policy} target="_blank" rel="noopener noreferrer">${t('providers.sharing.policy_link')}</a>
        </p>`
      : nothing}
    <div class="river-sharing-actions">${renderStatus(accountId, data)}</div>
  </div>`;
}
