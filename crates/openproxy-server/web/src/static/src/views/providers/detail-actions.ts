// views/providers/detail-actions.ts — Provider mutation/action handlers for `detail.ts`.

import { state } from '../../state/index.js';
import { api } from '../../state/api.js';
import { requestUpdate } from '../../state/reactive.js';
import { showToast } from '../../components/toast.js';
import { showApiError } from '../../lib/ui-utils.js';
import { showConfirm, showPrompt } from '../../lib/show-confirm.js';
import { beginButtonBusy, resolveBusyButton } from '../../lib/button-busy.js';
import { patchProviderAndRefresh } from './shared.js';
import {
  editProviderEndpointPrompt,
  editProviderHeadersPrompt,
} from '../../handlers/provider-handlers/index.js';

export async function onRenameProvider(
  providerId: string,
  currentName: string,
): Promise<void> {
  const newName = await showPrompt(
    `Rename provider "${providerId}"`,
    'New provider name:',
    currentName,
  );
  if (newName == null) return;
  const trimmed = newName.trim();
  if (trimmed === '') {
    showToast('Name cannot be empty', 'error');
    return;
  }
  if (trimmed === currentName) return;
  const collision = state.providers.find(
    (p) => p.id !== providerId && p.name === trimmed,
  );
  if (collision) {
    if (
      !(await showConfirm({
        title: 'Name collision',
        message: `A provider with this name already exists (${collision.id}). Use this name anyway?`,
        confirmLabel: 'Use anyway',
      }))
    )
      return;
  }
  await patchProviderAndRefresh(providerId, { name: trimmed });
}

export async function onEditBaseUrl(
  providerId: string,
  currentBaseUrl: string,
): Promise<void> {
  await editProviderEndpointPrompt(providerId, currentBaseUrl);
  requestUpdate();
}

export async function onEditHeaders(
  providerId: string,
  currentHeadersJson: string | null | undefined,
): Promise<void> {
  await editProviderHeadersPrompt(providerId, currentHeadersJson);
  requestUpdate();
}

export async function onChangeProviderFormat(
  providerId: string,
  e: Event,
): Promise<void> {
  const target = e.target instanceof HTMLSelectElement ? e.target : null;
  if (!target) return;
  const newFormat = target.value;
  await patchProviderAndRefresh(
    providerId,
    { format: newFormat },
    {
      toast: `Provider format updated to ${newFormat}`,
      errorLabel: 'Error updating provider format',
    },
  );
}

export async function onCycleStreamMode(
  providerId: string,
  currentMode: string | undefined,
): Promise<void> {
  const modes: Array<'auto' | 'unary' | 'streaming'> = ['auto', 'unary', 'streaming'];
  const cur = currentMode || 'auto';
  const idx = modes.indexOf(cur as 'auto' | 'unary' | 'streaming');
  const nextMode = modes[(idx + 1) % modes.length];
  const label = nextMode === 'unary'
    ? 'unary (forced non-streaming)'
    : nextMode === 'streaming'
      ? 'streaming (forced SSE)'
      : 'auto';
  await patchProviderAndRefresh(
    providerId,
    { stream_mode: nextMode },
    {
      toast: `Stream mode set to ${label}`,
      errorLabel: 'Error updating stream mode',
    },
  );
}

export function getProviderTtlOptions(format: string, providerId: string): Array<{ value: string; label: string }> {
  // Provider-specific allowed prompt cache TTL options based on official API documentation
  const isAnthropicFamily = format === 'anthropic' || providerId === 'claude-code';
  const isResponsesFamily = format === 'responses' || providerId === 'codex';

  if (isAnthropicFamily) {
    return [
      { value: 'auto', label: 'auto (default / 5m)' },
      { value: '5m', label: '5m (ephemeral standard)' },
      { value: '1h', label: '1h (extended cache beta)' },
    ];
  }

  if (isResponsesFamily) {
    return [
      { value: 'auto', label: 'auto (default / 5-10m)' },
      { value: '12h', label: '12h (Responses API extended)' },
    ];
  }

  // Other providers (e.g. Gemini, Antigravity, OpenCode, OpenAI standard)
  return [
    { value: 'auto', label: 'auto (default)' },
  ];
}

export async function onChangePromptCacheTtl(
  providerId: string,
  newTtl: string,
): Promise<void> {
  await patchProviderAndRefresh(
    providerId,
    { prompt_cache_ttl: newTtl },
    {
      toast: `Prompt cache TTL set to ${newTtl}`,
      errorLabel: 'Error updating prompt cache TTL',
    },
  );
}

export async function onToggleAllowLoopback(
  providerId: string,
  next: boolean,
): Promise<void> {
  if (next) {
    const ok = await showConfirm({
      title: 'Allow loopback upstream',
      message:
        `Allow provider "${providerId}" to dial loopback / private upstreams?\n\n` +
        `Only enable this for local development backends on this host ` +
        `(127.0.0.1, 10.x, 192.168.x). It widens the SSRF dial surface ` +
        `for this provider only.`,
      danger: true,
      confirmLabel: 'Allow loopback',
    });
    if (!ok) return;
  }
  await patchProviderAndRefresh(
    providerId,
    { allow_loopback: next },
    {
      toast: `Loopback upstreams ${next ? 'allowed for' : 'blocked for'} ${providerId}`,
      errorLabel: 'Error updating allow_loopback',
    },
  );
}

export async function onTogglePredictiveRateLimit(
  providerId: string,
  next: boolean,
): Promise<void> {
  if (!next) {
    const ok = await showConfirm({
      title: 'Disable rate limiter',
      message:
        `Disable the rate-limit machinery for provider "${providerId}"?\n\n` +
        `Predictive skipping and account rate-limit parking stop for this ` +
        `provider: upstream 429s keep hitting it until the upstream itself ` +
        `throttles. Useful when an upstream edge limiter keeps re-arming ` +
        `the parked window on every retry.`,
      danger: true,
      confirmLabel: 'Disable rate limiter',
    });
    if (!ok) return;
  }
  await patchProviderAndRefresh(
    providerId,
    { predictive_rate_limit_enabled: next },
    {
      toast: `Rate limiter ${next ? 'enabled' : 'disabled'} for ${providerId}`,
      errorLabel: 'Error updating predictive_rate_limit_enabled',
    },
  );
}

export async function onToggleSanitizeErrors(
  providerId: string,
  next: boolean,
): Promise<void> {
  if (!next) {
    const ok = await showConfirm({
      title: 'Show raw upstream errors?',
      message:
        `Disable error masking for provider "${providerId}"?\n\n` +
        `Upstream 4xx/5xx responses reach the client with their original ` +
        `message: provider name, quota windows and retry detail included. ` +
        `Buyers routing through this provider will see the raw upstream.`,
      danger: true,
      confirmLabel: 'Show raw errors',
    });
    if (!ok) return;
  }
  await patchProviderAndRefresh(
    providerId,
    { sanitize_errors: next },
    {
      toast: `Error masking ${next ? 'enabled' : 'disabled'} for ${providerId}`,
      errorLabel: 'Error updating sanitize_errors',
    },
  );
}

export async function onResetRateLimits(
  providerId: string,
  e: Event | null,
): Promise<void> {
  const busy = beginButtonBusy(resolveBusyButton(e), { label: 'Resetting...' });
  try {
    const res = (await api(
      '/providers/' + encodeURIComponent(providerId) + '/reset-rate-limits',
      { method: 'POST' },
    )) as { cleared_accounts?: number };
    showToast(
      `Rate limits reset for ${providerId} (${res?.cleared_accounts ?? 0} account(s) unparked)`,
      'success',
    );
    state.providers = (await api('/providers')) as typeof state.providers;
    requestUpdate();
  } catch (err: unknown) {
    showApiError(err, 'Error resetting rate limits');
  } finally {
    busy.release();
  }
}

export async function onRefreshProvider(
  providerId: string,
  e: Event | null,
): Promise<void> {
  const busy = beginButtonBusy(resolveBusyButton(e), { label: 'Refreshing...' });
  try {
    const result = (await api(
      '/providers/' + encodeURIComponent(providerId) + '/refresh',
      { method: 'POST' },
    )) as { models_refreshed?: number; new_model_ids?: string[] } | null;
    const n: number =
      result && typeof result.models_refreshed === 'number'
        ? result.models_refreshed
        : 0;
    if (n === 0) {
      showToast(`Nothing to refresh for ${providerId}.`, 'info');
    }
    state.providers = (await api('/providers')) as typeof state.providers;
    state.models = (await api(
      '/models?provider_id=' + encodeURIComponent(providerId),
    )) as typeof state.models;
    state.modelsComplete = false;
    requestUpdate();
  } catch (err: unknown) {
    showApiError(err, 'Error');
  } finally {
    busy.release();
  }
}

export async function onToggleProviderActive(
  providerId: string,
  newActive: boolean,
): Promise<void> {
  if (!newActive) {
    const ok = await showConfirm({
      title: 'Deactivate provider',
      message:
        `Deactivate provider "${providerId}"?\n\n` +
        `Its accounts and models will be preserved, but it won't be ` +
        `usable in combos until you reactivate it.`,
      danger: true,
      confirmLabel: 'Deactivate',
    });
    if (!ok) return;
  }
  try {
    await api('/providers/' + encodeURIComponent(providerId) + '/active', {
      method: 'POST',
      body: JSON.stringify({ active: newActive }),
    });
    state.providers = (await api('/providers')) as typeof state.providers;
    requestUpdate();
  } catch (err: unknown) {
    showApiError(err, 'Error');
  }
}

export async function onConfirmDeleteProvider(providerId: string): Promise<void> {
  const typed = await showPrompt(
    'Delete provider',
    `Type the provider ID to confirm deletion: ${providerId}`,
  );
  if (typed !== providerId) {
    if (typed != null)
      showToast(
        `Provider id "${typed}" does not match. Nothing was deleted.`,
        'error',
      );
    return;
  }
  if (
    !(await showConfirm({
      title: 'Really delete?',
      message: `Really delete ${providerId}? This cascades to all its accounts and models.`,
      danger: true,
      confirmLabel: 'Delete',
    }))
  )
    return;
  try {
    await api('/providers/' + encodeURIComponent(providerId), {
      method: 'DELETE',
    });
    state.providers = state.providers.filter((p) => p.id !== providerId);
    state.models = state.models.filter((m) => m.provider_id !== providerId);
    state.accounts = state.accounts.filter((a) => a.provider_id !== providerId);
    location.hash = '#/providers';
  } catch (err: unknown) {
    showApiError(err, 'Cannot delete');
  }
}

