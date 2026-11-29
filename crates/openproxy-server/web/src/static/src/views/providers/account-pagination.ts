import { html, type TemplateResult } from 'lit-html';
import { requestUpdate } from '../../state/reactive.js';
import { getProviderUi, setProviderUi } from './shared.js';

export const ACCOUNT_PAGE_SIZE = 25;

export function accountPageFor(providerId: string, total: number): number {
  const ui = getProviderUi(providerId);
  const last = Math.max(1, Math.ceil(total / ACCOUNT_PAGE_SIZE));
  const saved = Number.isSafeInteger(ui.accountPage) ? ui.accountPage : 1;
  const page = Math.min(last, Math.max(1, saved));
  // Don't discard the remembered page before an initially empty cache loads.
  if (total > 0 && page !== ui.accountPage) setProviderUi(providerId, { ...ui, accountPage: page });
  return page;
}

export function setAccountPage(providerId: string, accountPage: number): void {
  setProviderUi(providerId, { ...getProviderUi(providerId), accountPage });
  requestUpdate();
}

export function renderAccountPagination(
  providerId: string,
  total: number,
  page: number,
  offset: number,
): TemplateResult {
  const last = Math.ceil(total / ACCOUNT_PAGE_SIZE);
  return html`<nav class="account-pagination" aria-label="Account pages">
    <button type="button" class="small" aria-disabled=${page === 1}
      @click=${() => { if (page > 1) setAccountPage(providerId, page - 1); }}>← Previous</button>
    <label>Page <input type="number" min="1" max=${last} step="1" .value=${String(page)}
      aria-label="Account page" @change=${(event: Event) => {
        const input = event.currentTarget as HTMLInputElement;
        const next = input.valueAsNumber;
        if (Number.isInteger(next) && next >= 1 && next <= last) setAccountPage(providerId, next);
        else input.value = String(page);
      }} /> of ${last}</label>
    <button type="button" class="small" aria-disabled=${page === last}
      @click=${() => { if (page < last) setAccountPage(providerId, page + 1); }}>Next →</button>
    <span role="status">Accounts ${offset + 1}–${Math.min(offset + ACCOUNT_PAGE_SIZE, total)} of ${total}</span>
  </nav>`;
}
