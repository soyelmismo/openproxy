import { html, render, nothing, type TemplateResult } from "lit-html";
import { live } from "lit-html/directives/live.js";
import { repeat } from "lit-html/directives/repeat.js";
import type { Account, Provider } from "../../lib/types/api.js";
import { api } from "../../state/api.js";
import { beginButtonBusy } from "../../lib/button-busy.js";
import { flashButton } from "../../lib/ui-utils.js";
import { createModelSearch, normalizeModelQuery, type ModelWithFallbacks } from "./add-target-search.js";

const PAGE_SIZE = 30;
const SEARCH_DELAY_MS = 120;

type Draft = { account: string; priority: string; description: string };

async function testModel(rowId: number, e: Event): Promise<void> {
  e.preventDefault();
  e.stopPropagation();
  const btn = e.currentTarget as HTMLButtonElement;
  const originalHtml = btn.innerHTML;
  const busy = beginButtonBusy(btn, { label: "Testing…" });
  let ok = false;
  try {
    const result = await api(`/models/${rowId}/test`, { method: "POST" }) as { status: number };
    ok = result.status >= 200 && result.status < 300;
  } catch {
    // Transport failures receive the same feedback as a failing model test.
  } finally {
    busy.release();
    flashButton(btn, ok ? "OK" : "ERR", ok ? "var(--color-success)" : "var(--color-error)");
    btn.disabled = true;
    setTimeout(() => {
      btn.disabled = false;
      if (btn.isConnected) btn.innerHTML = originalHtml;
    }, 3000);
  }
}

export class AddTargetModelPicker {
  private readonly search: ReturnType<typeof createModelSearch>;
  private readonly accountsByProvider = new Map<string, Account[]>();
  private readonly selected = new Map<number, ModelWithFallbacks>();
  private readonly drafts = new Map<number, Draft>();
  private results: ModelWithFallbacks[];
  private offset = 0;
  private appliedQuery = "";
  private pendingQuery = "";
  private timer: ReturnType<typeof setTimeout> | undefined;
  private nextPriority: number;

  constructor(
    private readonly list: HTMLElement,
    private readonly pager: HTMLElement,
    private readonly onSelectionChange: () => void,
    models: ModelWithFallbacks[],
    providers: Provider[],
    accounts: Account[],
    excludedRows: ReadonlySet<number>,
    private readonly initialPriority: number,
  ) {
    this.search = createModelSearch(models, excludedRows, providers);
    this.results = this.search("");
    this.nextPriority = initialPriority;
    for (const account of accounts) {
      const group = this.accountsByProvider.get(account.provider_id);
      if (group) group.push(account);
      else this.accountsByProvider.set(account.provider_id, [account]);
    }
    this.renderPage();
  }

  get count(): number { return this.selected.size; }

  queueSearch(query: string): void {
    const normalized = normalizeModelQuery(query);
    if (normalized === this.pendingQuery) return;
    this.cancelSearch();
    this.pendingQuery = normalized;
    if (this.pendingQuery !== this.appliedQuery) {
      this.timer = setTimeout(() => {
        if (this.list.isConnected) this.applySearch();
      }, SEARCH_DELAY_MS);
    }
  }

  cancelSearch(): void {
    clearTimeout(this.timer);
    this.timer = undefined;
  }

  selectPage(): void {
    // A click before the debounce expires must act on the query the user sees.
    this.applySearch();
    for (const model of this.page()) this.select(model);
    this.updateSelection();
  }

  deselectAll(): void {
    this.selected.clear();
    this.nextPriority = this.initialPriority;
    this.updateSelection();
  }

  setChecked(rowId: number, checked: boolean): void {
    if (!checked) {
      this.selected.delete(rowId);
      if (!this.selected.size) this.nextPriority = this.initialPriority;
    } else {
      const model = this.page().find((m) => m.row_id === rowId);
      if (model) this.select(model);
    }
    this.updateSelection();
  }

  targetBodies() {
    return Array.from(this.selected.values(), (model, i) => {
      const draft = this.drafts.get(model.row_id);
      return {
        provider_id: model.provider_id,
        account_id: Number.parseInt(draft?.account ?? "", 10) || null,
        model_row_id: model.row_id,
        sub_combo_id: null,
        priority_order: Number.parseInt(draft?.priority ?? "", 10) || this.initialPriority + i,
        description: draft?.description.trim() || null,
      };
    });
  }

  private select(model: ModelWithFallbacks): void {
    const rowId = model.row_id;
    if (this.selected.has(rowId)) return;
    const draft = this.drafts.get(rowId);
    if (draft) {
      this.drafts.set(rowId, { ...draft, priority: String(this.nextPriority++) });
    } else {
      this.drafts.set(rowId, { account: "", priority: String(this.nextPriority++), description: "" });
    }
    this.selected.set(rowId, model);
  }

  private page(): ModelWithFallbacks[] {
    return this.results.slice(this.offset, this.offset + PAGE_SIZE);
  }

  private applySearch(): boolean {
    this.cancelSearch();
    if (this.pendingQuery === this.appliedQuery) return false;
    this.appliedQuery = this.pendingQuery;
    this.results = this.search(this.appliedQuery);
    this.offset = 0;
    this.list.scrollTop = 0;
    this.renderPage();
    return true;
  }

  private movePage(direction: -1 | 1): void {
    if (this.applySearch()) return;
    const next = this.offset + direction * PAGE_SIZE;
    if (next < 0 || next >= this.results.length) return;
    this.offset = next;
    this.list.scrollTop = 0;
    this.renderPage();
    // Keep keyboard focus in the pager when the active navigation button becomes disabled.
    if (document.activeElement === document.body) this.pager.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus();
  }

  private updateSelection(): void {
    this.renderPage();
    this.onSelectionChange();
  }

  private controls(model: ModelWithFallbacks, draft: Draft): TemplateResult {
    const rowId = model.row_id;
    const accounts = this.accountsByProvider.get(model.provider_id) ?? [];
    const edit = (key: keyof Draft) => (e: Event) => {
      draft[key] = (e.currentTarget as HTMLInputElement | HTMLSelectElement).value;
    };
    return html`
      <div class="model-checkbox-controls" style="display: flex">
        <select class="target-per-model-account" name="target_account_${rowId}" data-model-row=${rowId}
                title="Account (rotate if blank)" @change=${edit("account")}>
          <option value="" ?selected=${draft.account === ""}>— rotate —</option>
          ${accounts.map((a) => html`<option value=${a.id} ?selected=${draft.account === String(a.id)}>${a.provider_id}/${a.label || a.email || String(a.id)}</option>`)}
        </select>
        <input class="target-per-model-priority" name="target_priority_${rowId}" data-model-row=${rowId}
               type="number" min="1" step="1" .value=${live(draft.priority)} @input=${edit("priority")}
               title="Priority (lower = preferred)">
        <input class="target-per-model-description cw-input" name="target_description_${rowId}" data-model-row=${rowId}
               type="text" .value=${live(draft.description)} @input=${edit("description")}
               placeholder="Routing description (optional)..." title="Semantic routing criteria / description for decision mode">
      </div>`;
  }

  private row(model: ModelWithFallbacks): TemplateResult {
    const rowId = model.row_id;
    const upstreamId = model.model_id || model.id;
    const checked = this.selected.has(rowId);
    const draft = checked ? this.drafts.get(rowId) : undefined;
    return html`
      <div class="model-checkbox-item">
        <label class="model-checkbox-main">
          <input type="checkbox" name="model_row_ids" value=${rowId} .checked=${live(checked)}
                 @change=${(e: Event) => this.setChecked(rowId, (e.currentTarget as HTMLInputElement).checked)}>
          <span class="model-checkbox-id">${String(upstreamId)}${model.display_name ? ` — ${model.display_name}` : ""}</span>
          <button type="button" class="small model-test-btn" title="Test this model"
                  @click=${(e: Event) => void testModel(rowId, e)}>Test</button>
        </label>
        ${draft ? this.controls(model, draft) : nothing}
      </div>`;
  }

  private renderPage(): void {
    const groups = new Map<string, ModelWithFallbacks[]>();
    for (const model of this.page()) {
      const group = groups.get(model.provider_id);
      if (group) group.push(model);
      else groups.set(model.provider_id, [model]);
    }
    const total = this.results.length;
    render(repeat(groups, ([provider]) => provider, ([provider, models]) => html`
      <section class="model-checkbox-group windowed-group" data-group-id=${provider}>
        <div class="model-checkbox-group-header">${provider}</div>
        <div class="windowed-group-items">${repeat(models, (model) => model.row_id, (model) => this.row(model))}</div>
      </section>`), this.list);
    const end = Math.min(this.offset + PAGE_SIZE, total);
    render(html`
      <p class="model-checkbox-empty" role="status">${total
        ? `Showing ${this.offset + 1}–${end} of ${total} models.`
        : "No active models match your search."}</p>
      ${total > PAGE_SIZE ? html`<div class="windowed-group-tail">
        <button type="button" class="link windowed-more" ?disabled=${this.offset === 0}
                @click=${() => this.movePage(-1)}>Previous</button>
        <button type="button" class="link windowed-more" ?disabled=${end === total}
                @click=${() => this.movePage(1)}>Show more</button>
      </div>` : nothing}`, this.pager);
  }
}
