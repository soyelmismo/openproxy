// views/providers/detail.ts — `renderProviderDetail()`, the provider detail view.
// Owns the detail header (rename, endpoint, sync, toggle, delete); OAuth and
// connections live in oauth.ts, models in models.ts / models-row.ts /
// models-bulk.ts / custom-model.ts, UI state in shared.ts.

import { html, nothing, type TemplateResult } from 'lit-html';
import { state } from '../../state/index.js';
import { requestUpdate } from '../../state/reactive.js';
import { icons } from '../../lib/icons.js';
import {
  onRenameProvider,
  onEditBaseUrl,
  onEditHeaders,
  onChangeProviderFormat,
  onCycleStreamMode,
  getProviderTtlOptions,
  onChangePromptCacheTtl,
  onToggleAllowLoopback,
  onTogglePredictiveRateLimit,
  onToggleSanitizeErrors,
  onResetRateLimits,
  onRefreshProvider,
  onToggleProviderActive,
  onConfirmDeleteProvider,
} from './detail-actions.js';
import type { Provider } from '../../lib/types/api.js';
import { FALLBACK_PROVIDER_FORMATS } from '../../lib/types/common.js';
import {
  detailProviderId,
  loadError,
  renderProviderIcon,
  getProviderUi,
  setProviderUi,
  type ProviderDetailTab,
} from './shared.js';
import { renderConnectionsSection } from './oauth.js';
import { renderModelsSection, renderProviderModelSettings } from './models.js';
import { t } from '../../i18n/index.js';

let openTtlMenuProviderId: string | null = null;
let openTtlMenuPos: { top: number; left: number } | null = null;

if (typeof window !== 'undefined') {
  window.addEventListener('click', () => {
    if (openTtlMenuProviderId !== null) {
      openTtlMenuProviderId = null;
      openTtlMenuPos = null;
      requestUpdate();
    }
  });
  window.addEventListener('keydown', (e: KeyboardEvent) => {
    if (e.key === 'Escape' && openTtlMenuProviderId !== null) {
      openTtlMenuProviderId = null;
      openTtlMenuPos = null;
      requestUpdate();
    }
  });
}



export function getHeadersChipLabel(raw?: string | null): string {
  if (!raw || !raw.trim()) return '';
  if (raw.trim() === '***redacted***') return 'headers (configured)';
  try {
    const parsed = JSON.parse(raw);
    if (typeof parsed === 'object' && parsed !== null && !Array.isArray(parsed)) {
      return `headers (${Object.keys(parsed).length})`;
    }
  } catch {
    // fallback for non-JSON or masked strings
  }
  return 'headers (configured)';
}

export function getHeadersChipTitle(raw?: string | null): string {
  if (!raw || !raw.trim()) return '';
  if (raw.trim() === '***redacted***') return 'Extra headers configured (redacted for security)';
  return raw;
}

export function renderDetailHeader(provider: Provider): TemplateResult {
  const isDeletable = provider.metadata?.deletable ?? true;
  return html`
    <div class="cx-config-toolbar" title="Provider controls and model sync settings">
      <div class="cx-config-controls">
        <select
          class="provider-format-select"
          title="Provider schema / protocol (OpenAI Chat Completions, Responses, Anthropic Messages, Gemini, etc.)"
          aria-label="Provider format"
          .value=${provider.format}
          @change=${(e: Event) => onChangeProviderFormat(provider.id, e)}
        >
          ${(state.formats?.provider_formats ?? FALLBACK_PROVIDER_FORMATS).map(
            (fmt) => html`<option value=${fmt.id} title=${fmt.description} ?selected=${provider.format === fmt.id}>${fmt.id}</option>`
          )}
        </select>
        <span
          class="editable meta-link"
          role="button"
          tabindex="0"
          title="Click to edit endpoint (base URL)"
          @click=${() => onEditBaseUrl(provider.id, provider.base_url)}
          @keydown=${(e: KeyboardEvent) => {
            if (e.key === 'Enter' || e.key === ' ') {
              e.preventDefault();
              void onEditBaseUrl(provider.id, provider.base_url);
            }
          }}
        >${provider.base_url}</span>
        <small class="editable" title="Click to edit endpoint (base URL)" aria-hidden="true" style="cursor: pointer;" @click=${() => onEditBaseUrl(provider.id, provider.base_url)}>${icons.pencil()}</small>
        <span
          class=${'chip stream-chip' + (provider.stream_mode === 'unary' ? ' warn' : provider.stream_mode === 'streaming' ? ' combo-chip' : '')}
          role="button"
          tabindex="0"
          title="Stream mode: auto, unary (forced non-streaming), streaming (forced SSE). Click to cycle."
          style="cursor: pointer;"
          @click=${() => onCycleStreamMode(provider.id, provider.stream_mode)}
          @keydown=${(e: KeyboardEvent) => {
            if (e.key === 'Enter' || e.key === ' ') {
              e.preventDefault();
              void onCycleStreamMode(provider.id, provider.stream_mode);
            }
          }}
        >
          stream: ${provider.stream_mode || 'auto'}
        </span>
        <span
          class=${'chip ttl-chip' + (provider.prompt_cache_ttl && provider.prompt_cache_ttl !== 'auto' ? ' combo-chip' : '')}
          role="button"
          tabindex="0"
          aria-haspopup="listbox"
          aria-expanded=${openTtlMenuProviderId === provider.id ? 'true' : 'false'}
          title="Prompt cache TTL: click to change"
          style="display: inline-flex; align-items: center; gap: 4px; padding: 2px 8px; cursor: pointer; position: relative;"
          @click=${(e: MouseEvent) => {
            e.stopPropagation();
            if (openTtlMenuProviderId === provider.id) {
              openTtlMenuProviderId = null;
              openTtlMenuPos = null;
            } else {
              openTtlMenuProviderId = provider.id;
              const el = e.currentTarget as HTMLElement;
              const rect = el.getBoundingClientRect();
              const menuWidth = 200;
              const menuMaxHeight = 160;
              const margin = 8;

              let left = rect.left;
              if (left + menuWidth > window.innerWidth - margin) {
                left = Math.max(margin, window.innerWidth - menuWidth - margin);
              }

              let top = rect.bottom + 4;
              if (top + menuMaxHeight > window.innerHeight - margin) {
                const spaceAbove = rect.top - margin;
                if (spaceAbove > 100) {
                  top = Math.max(margin, rect.top - menuMaxHeight - 4);
                }
              }
              openTtlMenuPos = { top, left };
            }
            requestUpdate();
          }}
          @keydown=${(e: KeyboardEvent) => {
            if (e.key === 'Enter' || e.key === ' ') {
              e.preventDefault();
              (e.currentTarget as HTMLElement).click();
            }
          }}
        >
          cache: ${provider.prompt_cache_ttl || 'auto'}
          <small style="opacity: 0.7; font-size: 0.7em;">▾</small>
        </span>
        ${openTtlMenuProviderId === provider.id && openTtlMenuPos
          ? html`
            <div
              class="target-accounts-backdrop"
              @click=${(e: Event) => {
                e.stopPropagation();
                openTtlMenuProviderId = null;
                openTtlMenuPos = null;
                requestUpdate();
              }}
            ></div>
            <div
              class="target-accounts-menu"
              style="top:${openTtlMenuPos.top}px; left:${openTtlMenuPos.left}px; width: 220px;"
              @click=${(e: Event) => e.stopPropagation()}
            >
              ${getProviderTtlOptions(provider.format, provider.id).map(
                (opt) => html`
                  <div
                    class="target-accounts-item"
                    style="padding: 6px 12px; cursor: pointer; display: flex; align-items: center; justify-content: space-between; font-weight: ${(provider.prompt_cache_ttl || 'auto') === opt.value ? '600' : 'normal'}; background: ${(provider.prompt_cache_ttl || 'auto') === opt.value ? 'var(--color-surface-hover, rgba(255,255,255,0.06))' : 'transparent'};"
                    @click=${() => {
                      openTtlMenuProviderId = null;
                      openTtlMenuPos = null;
                      void onChangePromptCacheTtl(provider.id, opt.value);
                    }}
                  >
                    <span>${opt.label}</span>
                    ${(provider.prompt_cache_ttl || 'auto') === opt.value ? html`<span style="color: var(--color-primary, #38bdf8)">✓</span>` : html``}
                  </div>
                `
              )}
            </div>
          `
          : html``}
        <label
          class="chip loopback-chip${provider.allow_loopback ? ' combo-chip' : ''}"
          title="Allow loopback / private upstreams (SSRF opt-in per provider). Only for local development backends on this host."
          style="display: inline-flex; align-items: center; gap: 5px; cursor: pointer; padding: 2px 8px;"
        >
          <input
            type="checkbox"
            class="loopback-toggle"
            .checked=${provider.allow_loopback === true}
            @change=${(e: Event) => {
              const target = e.target instanceof HTMLInputElement ? e.target : null;
              if (!target) return;
              void onToggleAllowLoopback(provider.id, target.checked);
            }}
          />
          loopback
        </label>
        <label
          class="chip loopback-chip${provider.predictive_rate_limit_enabled === false ? '' : ' combo-chip'}"
          title="Rate-limit machinery (predictive limiter + account rate_limited_until parking) for this provider. Default ON. Turn OFF when an upstream edge limiter keeps re-arming the parked window."
          style="display: inline-flex; align-items: center; gap: 5px; cursor: pointer; padding: 2px 8px;"
        >
          <input
            type="checkbox"
            class="loopback-toggle"
            .checked=${provider.predictive_rate_limit_enabled !== false}
            @change=${(e: Event) => {
              const target = e.target instanceof HTMLInputElement ? e.target : null;
              if (!target) return;
              void onTogglePredictiveRateLimit(provider.id, target.checked);
            }}
          />
          rate limiter
        </label>
        <label
          class="chip loopback-chip${provider.sanitize_errors === false ? '' : ' combo-chip'}"
          title="Mask upstream errors for this provider. Default ON: any upstream 4xx/5xx is reduced to a generic class before it reaches the client; the real cause stays in usage, logs and traces. Turn OFF to expose raw upstream errors (debugging)."
          style="display: inline-flex; align-items: center; gap: 5px; cursor: pointer; padding: 2px 8px;"
        >
          <input
            type="checkbox"
            class="loopback-toggle"
            .checked=${provider.sanitize_errors !== false}
            @change=${(e: Event) => {
              const target = e.target instanceof HTMLInputElement ? e.target : null;
              if (!target) return;
              void onToggleSanitizeErrors(provider.id, target.checked);
            }}
          />
          mask errors
        </label>
        ${provider.rate_limited_until_max
          ? html`<span
              class="chip headers-chip"
              title=${'Accounts parked until ' +
                provider.rate_limited_until_max +
                ' — use Reset Rate Limits to clear.'}
              style="cursor: default; color: var(--color-danger, #ef4444); border-color: var(--color-danger, #ef4444);"
              >⛔ parked</span
            >`
          : html``}
        ${provider.extra_headers_json
          ? html`<span class="chip headers-chip" title=${getHeadersChipTitle(provider.extra_headers_json)} style="cursor: pointer;" @click=${() => onEditHeaders(provider.id, provider.extra_headers_json)}>${getHeadersChipLabel(provider.extra_headers_json)}</span>`
          : html``}
      </div>
      <div class="cx-toolbar-actions provider-detail-actions">
        <button @click=${() => onCycleStreamMode(provider.id, provider.stream_mode)} title="Cycle stream mode: auto -> unary -> streaming">
          ${icons.lightning()} Stream: ${provider.stream_mode || 'auto'}
        </button>
        <button @click=${() => onEditBaseUrl(provider.id, provider.base_url)}>${icons.pencil()} Endpoint</button>
        <button @click=${() => onEditHeaders(provider.id, provider.extra_headers_json)}>${icons.pencil()} Headers</button>
        <button @click=${(e: Event) => onRefreshProvider(provider.id, e)}>${icons.refresh()} Sync Models</button>
        <button
          @click=${(e: Event) => onResetRateLimits(provider.id, e)}
          title="Clear parked rate-limit windows for this provider's accounts and reset the predictive limiter"
        >
          ${icons.refresh()} Reset Rate Limits
        </button>
        <button class="primary" @click=${() => onToggleProviderActive(provider.id, !provider.active)}>
          ${provider.active ? 'Deactivate' : 'Activate'}
        </button>
        ${!isDeletable
          ? html`<button class="locked" disabled title="Built-in providers cannot be deleted. Deactivate them instead.">${icons.key()} Delete</button>`
          : html`<button class="danger" @click=${() => onConfirmDeleteProvider(provider.id)}>Delete</button>`}
      </div>
    </div>
  `;
}


function selectDetailTab(providerId: string, tab: ProviderDetailTab): void {
  setProviderUi(providerId, { ...getProviderUi(providerId), tab });
  openTtlMenuProviderId = null;
  openTtlMenuPos = null;
  requestUpdate();
}

function onTabKeydown(event: KeyboardEvent, providerId: string): void {
  const tabs = ['accounts', 'models', 'config'] as const;
  const current = tabs.indexOf(getProviderUi(providerId).tab ?? 'accounts');
  let next: number;
  switch (event.key) {
    case 'ArrowRight': next = (current + 1) % tabs.length; break;
    case 'ArrowLeft': next = (current + tabs.length - 1) % tabs.length; break;
    case 'Home': next = 0; break;
    case 'End': next = tabs.length - 1; break;
    default: return;
  }
  event.preventDefault();
  selectDetailTab(providerId, tabs[next]!);
  const tablist = (event.currentTarget as HTMLElement).parentElement;
  tablist?.querySelectorAll<HTMLButtonElement>('[role="tab"]')[next]?.focus();
}

export function renderProviderDetail(): TemplateResult {
  if (loadError) {
    return html`<div class="banner banner-error">${loadError}</div>`;
  }
  if (!detailProviderId) return html`<div class="loading">Loading...</div>`;
  const provider = (state.providers || []).find(
    (p) => p.id === detailProviderId,
  );
  if (!provider) {
    if ((state.providers || []).length === 0) {
      return html`<div class="loading">Loading provider...</div>`;
    }
    return html`<div class="banner banner-error">Provider ${detailProviderId} not found. <a href="#/providers">← Back</a></div>`;
  }
  const ui = getProviderUi(provider.id);
  const tab = ui.tab ?? 'accounts';
  const belongsToProvider = (row: { provider_id: string }): boolean => row.provider_id === provider.id;
  const countRows = (rows: readonly { provider_id: string }[]): number =>
    rows.reduce((count, row) => count + Number(belongsToProvider(row)), 0);
  const accounts = tab === 'accounts' ? state.accounts.filter(belongsToProvider) : null;
  const providerModels = tab === 'models' ? state.models.filter(belongsToProvider) : null;
  const tabs: Array<{ id: ProviderDetailTab; label: string; count?: number }> = [
    { id: 'accounts', label: t('providers.detail.tabs.accounts'), count: accounts?.length ?? countRows(state.accounts) },
    { id: 'models', label: t('providers.detail.tabs.models'), count: providerModels?.length ?? countRows(state.models) },
    { id: 'config', label: t('providers.detail.tabs.config') },
  ];
  const content = accounts ? renderConnectionsSection(provider, accounts)
    : providerModels ? renderModelsSection(provider, providerModels, ui)
    : html`<div class="provider-config">${renderDetailHeader(provider)}${renderProviderModelSettings(provider)}</div>`;
  return html`
    <div class="provider-detail-view">
      <div class="cx-detail-topbar">
        <a href="#/providers" class="back-link cx-back-link">← ${t('providers.detail.back')}</a>
        <header class="cx-provider-summary">
          <div class="provider-icon" data-format=${provider.format}>${renderProviderIcon(provider)}</div>
          <div class="cx-provider-summary-info">
            <h2>
              <span
                class="editable"
                role="button"
                tabindex="0"
                title="Click to rename"
                @click=${() => onRenameProvider(provider.id, provider.name)}
                @keydown=${(e: KeyboardEvent) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    void onRenameProvider(provider.id, provider.name);
                  }
                }}
              >${provider.name}</span>
            </h2>
            <div class="cx-provider-summary-meta"><code>${provider.id}</code><span>${provider.format}</span><span>${provider.auth_type}</span>
              ${provider.active ? html`` : html`<span class="chip inactive-chip">${t('providers.list.card.inactive_suffix')}</span>`}
            </div>
          </div>
        </header>
      </div>
      <div class="provider-detail-tabs cx-tabs" role="tablist" aria-label=${provider.name}>
        ${tabs.map(item => html`<button type="button" role="tab"
          id=${`provider-${provider.id}-tab-${item.id}`}
          aria-controls=${`provider-${provider.id}-panel-${item.id}`}
          aria-selected=${tab === item.id} tabindex=${tab === item.id ? 0 : -1}
          @click=${() => selectDetailTab(provider.id, item.id)}
          @keydown=${(e: KeyboardEvent) => onTabKeydown(e, provider.id)}
        >${item.label}${item.count !== undefined ? html` <span class="tab-count">${item.count}</span>` : html``}</button>`)}
      </div>
      ${tabs.map(item => html`<div class="provider-detail-panel" role="tabpanel" tabindex="0"
        id=${`provider-${provider.id}-panel-${item.id}`}
        aria-labelledby=${`provider-${provider.id}-tab-${item.id}`} ?hidden=${tab !== item.id}>
        ${item.id === tab ? content : nothing}
      </div>`)}
    </div>
  `;
}
