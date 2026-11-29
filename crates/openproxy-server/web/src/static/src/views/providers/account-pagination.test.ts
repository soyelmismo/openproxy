import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { loadLang } from '../../i18n/index.js';
import { state } from '../../state/index.js';
import { api } from '../../state/api.js';
import { mountView, requestUpdate } from '../../state/reactive.js';
import type { Account, Provider } from '../../lib/types/api.js';
import { renderProviderDetail } from './detail.js';
import { getProviderUi, setDetailProviderId, setProviderUi } from './shared.js';

vi.mock('../../state/api.js', () => ({ api: vi.fn() }));

const total = 101;
const providerId = 'large-provider';
const provider = {
  id: providerId, name: 'Large provider', base_url: '', auth_type: 'bearer', format: 'openai', active: true,
} as Provider;
const account = (id: number, provider_id = providerId): Account => ({
  id, provider_id, label: `Account ${id}`, priority: id, auth_type: 'bearer', active: true,
  health_status: 'healthy', oauth_provider_specific: null, extra_config_json: null,
} as Account);

beforeAll(async () => {
  vi.stubGlobal('fetch', async () => Response.json({
    'providers.detail.entry.priority': 'Priority {{index}}',
    'providers.detail.entry.rename_label': 'Rename {{name}}',
  }));
  await loadLang('en');
  vi.unstubAllGlobals();
});

let dispose: (() => void) | undefined;
function setup(): HTMLElement {
  state.providers = [provider];
  state.accounts = [...Array.from({ length: total }, (_, i) => account(i + 1)), account(1000, 'other')];
  setDetailProviderId(providerId);
  const root = document.createElement('main');
  document.body.append(root);
  const unmount = mountView(root, renderProviderDetail);
  dispose = () => { unmount(); root.remove(); };
  return root;
}

function rowIds(root: HTMLElement): number[] {
  return Array.from(root.querySelectorAll('[data-drag-id]'), row => Number(row.getAttribute('data-drag-id')));
}

async function selectPage(root: HTMLElement, page: number): Promise<void> {
  const input = root.querySelector<HTMLInputElement>('input[aria-label="Account page"]')!;
  input.value = String(page);
  input.dispatchEvent(new Event('change', { bubbles: true }));
  await Promise.resolve();
}

afterEach(() => {
  dispose?.();
  setDetailProviderId(null);
  state.providers = [];
  state.accounts = [];
  state.providerDetail = {};
  vi.mocked(api).mockReset();
});

describe('provider account pagination', () => {
  it('bounds rows, keeps other panels unmounted, and preserves the provider-specific page', async () => {
    const root = setup();
    expect(rowIds(root)).toEqual(Array.from({ length: 25 }, (_, i) => i + 1));
    expect(root.querySelector('.models-list, .provider-config')).toBeNull();
    expect(root.querySelector('h3')?.textContent).toBe('Connections (101)');
    await selectPage(root, 5);
    expect(rowIds(root)).toEqual([101]);
    const row = root.querySelector('[role="listitem"]');
    expect(row?.getAttribute('aria-posinset')).toBe('101');
    expect(row?.querySelector('.account-priority')?.textContent).toBe('Priority 101');
    expect(root.querySelector('button[title="Update API key"]')).not.toBeNull();

    root.querySelector<HTMLButtonElement>('[id$="-tab-models"]')!.click();
    await Promise.resolve();
    expect(rowIds(root)).toEqual([]);
    expect(root.querySelector('.models-list')).not.toBeNull();
    root.querySelector<HTMLButtonElement>('[id$="-tab-accounts"]')!.click();
    await Promise.resolve();
    expect(rowIds(root)).toEqual([101]);
    expect(getProviderUi('other').accountPage).toBe(1);

    state.accounts = state.accounts.filter(a => a.id !== 101);
    requestUpdate();
    await Promise.resolve();
    expect(rowIds(root)).toHaveLength(25);
    expect(rowIds(root).at(-1)).toBe(100);
    expect(getProviderUi(providerId).accountPage).toBe(4);
  });

  it('keeps rename, pause, and health bound to the correct account after switching tabs', async () => {
    const root = setup();
    vi.mocked(api).mockResolvedValue({});
    await selectPage(root, 5);
    for (const tab of ['models', 'config', 'accounts']) {
      root.querySelector<HTMLButtonElement>(`[id$="-tab-${tab}"]`)!.click();
      await Promise.resolve();
    }
    expect(rowIds(root)).toEqual([101]);
    const row = root.querySelector('[data-drag-id="101"]')!;
    row.querySelector<HTMLButtonElement>('.account-name-button')!.click();
    const editor = row.querySelector<HTMLInputElement>('.account-name-input')!;
    editor.value = 'Renamed';
    editor.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    row.querySelector<HTMLButtonElement>('.account-pause')!.click();
    const health = row.querySelector<HTMLSelectElement>('.account-health-select')!;
    health.value = 'degraded';
    health.dispatchEvent(new Event('change', { bubbles: true }));

    expect(api).toHaveBeenCalledWith('/accounts/101/label', {
      method: 'PATCH', body: JSON.stringify({ label: 'Renamed' }),
    });
    expect(api).toHaveBeenCalledWith('/accounts/101/active', {
      method: 'POST', body: JSON.stringify({ active: false }),
    });
    expect(api).toHaveBeenCalledWith('/accounts/101/health', {
      method: 'POST', body: JSON.stringify({ health: 'degraded' }),
    });
    await vi.waitFor(() => {
      expect(row.querySelector('.account-name-button')?.getAttribute('aria-label')).toBe('Rename Renamed');
      expect(row.querySelector('.account-pause')?.getAttribute('aria-pressed')).toBe('true');
      expect(health.getAttribute('data-health')).toBe('degraded');
    });
  });

  it('moves across a page boundary by keyboard and sends the complete provider order', async () => {
    const root = setup();
    vi.mocked(api).mockImplementation(async route => route === '/accounts' ? state.accounts : {});
    setProviderUi(providerId, { ...getProviderUi(providerId), page: 7 });
    await selectPage(root, 2);
    const handle = root.querySelector<HTMLButtonElement>('[data-drag-id="26"] .account-drag-handle')!;
    handle.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true }));
    await vi.waitFor(() => expect(root.querySelector('[data-drag-id="26"] .account-drag-handle')).toBe(document.activeElement));

    const ids = Array.from({ length: total }, (_, i) => i + 1);
    ids.splice(24, 2, 26, 25);
    expect(api).toHaveBeenCalledWith('/accounts/reorder', {
      method: 'POST', body: JSON.stringify({ provider_id: providerId, account_ids: ids }),
    });
    expect(rowIds(root)).toEqual(ids.slice(0, 25));
    expect(state.accounts).toHaveLength(total + 1);
    expect(state.accounts.some(a => a.id === 1000)).toBe(true);
    expect(getProviderUi(providerId)).toMatchObject({ accountPage: 1, page: 7 });
  });
});
