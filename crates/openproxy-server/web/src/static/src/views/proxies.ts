import { copyWithToast } from "../lib/clipboard.js";
// views/proxies.ts — Free proxies management view.

import { html, type TemplateResult } from 'lit-html';
import { live } from 'lit-html/directives/live.js';
import { state } from "../state/index.js";
import { requestUpdate } from "../state/reactive.js";
import { createView } from "../lib/view-utils.js";
import { icons } from "../lib/icons.js";
import {
  syncProxies,
  testProxy,
  testAllProxies,
  getProxyTestUrl,
  updateProxyTestUrl,
  getProxyPoolLimit,
  updateProxyPoolLimit,
  validateProxyPoolLimit,
  PROXY_POOL_LIMIT_MIN,
  PROXY_POOL_LIMIT_MAX,
  deleteProxy,
  showAddCustomProxy,
  reloadProxies,
} from "../handlers/proxy-handlers.js";
import { t } from "../i18n/index.js";
import { showConfirm } from "../lib/show-confirm.js";
import { showToast } from "../components/toast.js";
import { renderDataGrid, type GridColumn } from "../components/data-grid.js";
import type { FreeProxy } from "../lib/types/api.js";

let filterSearch = "";
let filterSource = "";
let filterStatus = "";
let filterProtocol = "";
let isSyncing = false;
let loadError: string | null = null;
let currentPage = 1;
let searchDebounceTimer: ReturnType<typeof setTimeout> | null = null;
let proxyTestUrl = "https://cloudflare.com/cdn-cgi/trace";
let isSavingTestUrl = false;
let proxyPoolLimit = 5000;
let proxyPoolLimitInput = "5000";
let isSavingPoolLimit = false;
let poolLimitError: string | null = null;

interface ProxyQueryParams {
  limit: number;
  offset: number;
  search?: string;
  source?: string;
  status?: string;
  protocol?: string;
  [key: string]: string | number | undefined;
}

function fetchFilteredProxies(): void {
  const queryParams: ProxyQueryParams = {
    limit: 50,
    offset: (currentPage - 1) * 50,
  };
  if (filterSearch) queryParams.search = filterSearch;
  if (filterSource) queryParams.source = filterSource;
  if (filterStatus) queryParams.status = filterStatus;
  if (filterProtocol) queryParams.protocol = filterProtocol;

  void reloadProxies(queryParams);
}

function onSearchInput(e: Event): void {
  const target = e.target as HTMLInputElement;
  filterSearch = target.value.trim();
  currentPage = 1;
  if (searchDebounceTimer) clearTimeout(searchDebounceTimer);
  searchDebounceTimer = setTimeout(() => {
    fetchFilteredProxies();
  }, 300);
}

function onSourceChange(e: Event): void {
  const target = e.target as HTMLSelectElement;
  filterSource = target.value;
  currentPage = 1;
  fetchFilteredProxies();
}

function onStatusChange(e: Event): void {
  const target = e.target as HTMLSelectElement;
  filterStatus = target.value;
  currentPage = 1;
  fetchFilteredProxies();
}

function onProtocolChange(e: Event): void {
  const target = e.target as HTMLSelectElement;
  filterProtocol = target.value;
  currentPage = 1;
  fetchFilteredProxies();
}

async function triggerSync(): Promise<void> {
  isSyncing = true;
  requestUpdate();
  try {
    await syncProxies();
  } finally {
    isSyncing = false;
    fetchFilteredProxies();
  }
}

async function onBulkDeleteProxies(picked: FreeProxy[]): Promise<void> {
  if (picked.length === 0) return;
  if (!(await showConfirm({
    title: t("proxies.bulk.delete_confirm_title", { n: picked.length }),
    message: t("proxies.bulk.delete_confirm_message", { list: picked.map((p) => `${p.host}:${p.port}`).join(", ") }),
    danger: true,
    confirmLabel: t("common.delete"),
  }))) return;

  const failed: string[] = [];
  for (const p of picked) {
    try {
      await deleteProxy(p.id);
    } catch {
      failed.push(`${p.host}:${p.port}`);
    }
  }
  if (failed.length > 0) {
    showToast(t("proxies.bulk.partial_error", { list: failed.join(", ") }), "error");
  }
  fetchFilteredProxies();
}

function formatTimeAgo(isoString: string | null): string {
  if (!isoString) return t("proxies.table.never_validated");
  const date = new Date(isoString);
  const now = new Date();
  const diffMs = now.getTime() - date.getTime();
  if (diffMs < 0) return t("proxies.list.time.just_now");
  const diffSecs = Math.floor(diffMs / 1000);
  if (diffSecs < 60) return t("proxies.list.time.seconds", { count: diffSecs });
  const diffMins = Math.floor(diffSecs / 60);
  if (diffMins < 60) return t("proxies.list.time.minutes", { count: diffMins });
  const diffHours = Math.floor(diffMins / 60);
  if (diffHours < 24) return t("proxies.list.time.hours", { count: diffHours });
  const diffDays = Math.floor(diffHours / 24);
  return t("proxies.list.time.days", { count: diffDays });
}

function renderPageHeader(isSyncing: boolean, syncBtnLabel: string): TemplateResult {
  return html`
    <div class="cx-toolbar cx-proxies-toolbar" title=${t("proxies.subtitle")} aria-description=${t("proxies.subtitle")}>
      <h2 class="view-identity">${t("proxies.title")}</h2>
      <details class="cx-details cx-proxies-testurl">
        <summary title=${t("proxies.subtitle")}>
          ${icons.target()}
          <span class="cx-details-label">Test URL</span>
        </summary>
        <div class="cx-details-panel">
          <label class="sr-only" for="proxy-test-url">${t("proxies.list.test_url_placeholder")}</label>
          <input
            id="proxy-test-url"
            type="text"
            .value=${proxyTestUrl}
            @change=${async (e: Event) => {
              proxyTestUrl = (e.target as HTMLInputElement).value;
              isSavingTestUrl = true;
              requestUpdate();
              try {
                await updateProxyTestUrl(proxyTestUrl);
              } finally {
                isSavingTestUrl = false;
                requestUpdate();
              }
            }}
            placeholder=${t("proxies.list.test_url_placeholder")}
          />
          ${isSavingTestUrl ? html`<span class="spinner"></span>` : ""}
        </div>
      </details>
      <details class="cx-details cx-proxies-limit">
        <summary title=${t("proxies.limit.label")}>
          <span class="cx-details-label">${t("proxies.limit.label")}: ${proxyPoolLimit}</span>
        </summary>
        <div class="cx-details-panel">
          <label class="sr-only" for="proxy-pool-limit">${t("proxies.limit.label")}</label>
          <input
            id="proxy-pool-limit"
            type="number"
            min=${PROXY_POOL_LIMIT_MIN}
            max=${PROXY_POOL_LIMIT_MAX}
            .value=${proxyPoolLimitInput}
            @input=${(e: Event) => {
              proxyPoolLimitInput = (e.target as HTMLInputElement).value;
              poolLimitError = null;
              requestUpdate();
            }}
          />
          <button
            type="button"
            class="secondary small"
            ?disabled=${isSavingPoolLimit}
            @click=${async () => {
              const parsed = validateProxyPoolLimit(proxyPoolLimitInput);
              if (parsed === null) {
                poolLimitError = t("proxies.limit.invalid");
                requestUpdate();
                return;
              }
              isSavingPoolLimit = true;
              poolLimitError = null;
              requestUpdate();
              try {
                proxyPoolLimit = await updateProxyPoolLimit(parsed);
                proxyPoolLimitInput = String(proxyPoolLimit);
              } finally {
                isSavingPoolLimit = false;
                requestUpdate();
              }
            }}
          >
            ${isSavingPoolLimit ? html`<span class="spinner"></span>` : t("proxies.limit.save")}
          </button>
          ${poolLimitError ? html`<span class="cx-field-error">${poolLimitError}</span>` : ""}
        </div>
      </details>
      <div class="cx-toolbar-actions">
        <button class="primary" ?disabled=${isSyncing} @click=${triggerSync} title=${syncBtnLabel} aria-label=${syncBtnLabel}>
          ${isSyncing ? html`<span class="spinner"></span>` : icons.refresh()}
          <span class="cx-btn-label">${syncBtnLabel}</span>
        </button>
        <button class="secondary" @click=${() => void testAllProxies()} title=${t("proxies.btn.test_all")} aria-label=${t("proxies.btn.test_all")}>
          ${icons.flask()}<span class="cx-btn-label">${t("proxies.btn.test_all")}</span>
        </button>
        <button class="secondary" @click=${showAddCustomProxy} title=${t("proxies.btn.add")} aria-label=${t("proxies.btn.add")}>
          ${icons.plus()}<span class="cx-btn-label">${t("proxies.btn.add")}</span>
        </button>
      </div>
    </div>
  `;
}

function renderKpisDashboard(total: number, alive: number, dead: number, unknown: number, avgLatency: number | null): TemplateResult {
  return html`
    <div class="cx-kpi-strip">
      <div class="cx-kpi">
        <span class="cx-kpi-label">${t("proxies.kpi.total")}</span>
        <span class="cx-kpi-value">${total}</span>
      </div>
      <div class="cx-kpi cx-kpi-success">
        <span class="cx-kpi-label">${t("proxies.kpi.alive")}</span>
        <span class="cx-kpi-value">${alive}</span>
      </div>
      <div class="cx-kpi cx-kpi-error">
        <span class="cx-kpi-label">${t("proxies.kpi.dead")}</span>
        <span class="cx-kpi-value">${dead}</span>
      </div>
      <div class="cx-kpi">
        <span class="cx-kpi-label">${t("proxies.kpi.unknown")}</span>
        <span class="cx-kpi-value">${unknown}</span>
      </div>
      <div class="cx-kpi">
        <span class="cx-kpi-label">${t("proxies.kpi.avg_latency")}</span>
        <span class="cx-kpi-value">${avgLatency !== null ? html`${avgLatency} <small>${t("proxies.list.avg_latency_unit")}</small>` : "—"}</span>
      </div>
    </div>
  `;
}

function renderFilterBar(search: string, protocol: string, source: string, status: string, uniqueProtocols: string[], uniqueSources: string[]): TemplateResult {
  const hasFilters = Boolean(search || protocol || source || status);
  return html`
    <div class="cx-filterbar">
      <input
        class="cx-filter-search"
        type="search"
        .value=${search}
        placeholder=${t("proxies.filter.search_placeholder")}
        aria-label=${t("proxies.filter.search_placeholder")}
        @input=${onSearchInput}
      />
      <div class="cx-filter-selects">
        <select aria-label=${t("proxies.filter.all_protocols")} @change=${onProtocolChange} .value=${live(protocol)}>
          <option value="" ?selected=${protocol === ""}>${t("proxies.filter.all_protocols")}</option>
          ${uniqueProtocols.map((p: string) => html`<option value=${p} ?selected=${protocol === p}>${p.toUpperCase()}</option>`)}
        </select>
        <select aria-label=${t("proxies.filter.all_sources")} @change=${onSourceChange} .value=${live(source)}>
          <option value="" ?selected=${source === ""}>${t("proxies.filter.all_sources")}</option>
          ${uniqueSources.map((s: string) => html`<option value=${s} ?selected=${source === s}>${s}</option>`)}
        </select>
        <select aria-label=${t("proxies.filter.all_statuses")} @change=${onStatusChange} .value=${live(status)}>
          <option value="" ?selected=${status === ""}>${t("proxies.filter.all_statuses")}</option>
          <option value="unknown" ?selected=${status === "unknown"}>${t("proxies.status.unknown")}</option>
          <option value="alive" ?selected=${status === "alive"}>${t("proxies.status.alive")}</option>
          <option value="dead" ?selected=${status === "dead"}>${t("proxies.status.dead")}</option>
        </select>
        ${hasFilters ? html`
          <button type="button" class="secondary small" @click=${() => {
            if (searchDebounceTimer) clearTimeout(searchDebounceTimer);
            filterSearch = "";
            filterProtocol = "";
            filterSource = "";
            filterStatus = "";
            currentPage = 1;
            fetchFilteredProxies();
          }}>Reset</button>
        ` : ""}
      </div>
    </div>
  `;
}

function formatProxyStatus(p: FreeProxy) {
  const isAlive = p.status === "alive";
  const isDead = p.status === "dead";
  const statusLabel = isAlive
    ? t("proxies.list.status.alive")
    : (isDead ? t("proxies.list.status.dead") : (t(`proxies.status.${p.status}`) || p.status.toUpperCase()));
  const dotClass = isAlive ? "on" : (isDead ? "off" : "unknown");
  return { statusLabel, dotClass };
}

function renderProxiesList(proxies: FreeProxy[], error: string | null, page: number, hasPrevPage: boolean, hasNextPage: boolean): TemplateResult {
  if (error) {
    return html`<div class="banner banner-error">${error}</div>`;
  }
  if (proxies.length === 0) {
    return html`<p class="empty">${t("common.empty")}</p>`;
  }

  const columns: GridColumn<FreeProxy>[] = [
    {
      key: "host",
      label: t("proxies.table.col_host"),
      min: 120,
      elastic: true,
      render: (p) => html`<strong class="proxy-host-text">${p.host}</strong>`,
    },
    {
      key: "port",
      label: t("proxies.table.col_port"),
      max: 80,
      render: (p) => html`<code class="proxy-port-num">${p.port}</code>`,
    },
    {
      key: "type",
      label: t("proxies.table.col_type"),
      max: 90,
      fold: 5,
      render: (p) => html`<span class="chip chip-protocol">${p.type.toUpperCase()}</span>`,
    },
    {
      key: "source",
      label: t("proxies.table.col_source"),
      max: 150,
      fold: 4,
      render: (p) => html`<span class="badge proxy-source-badge" title=${p.source}>${p.source}</span>`,
    },
    {
      key: "status",
      label: t("proxies.table.col_status"),
      render: (p) => {
        const { statusLabel, dotClass } = formatProxyStatus(p);
        return html`<span class="dg-dot ${dotClass}" title=${statusLabel} aria-label=${statusLabel}></span>`;
      },
    },
    {
      key: "country",
      label: t("proxies.table.col_country"),
      max: 80,
      fold: 3,
      render: (p) => html`<code class="proxy-country-chip">${p.country_code || "XX"}</code>`,
    },
    {
      key: "latency",
      label: t("proxies.table.col_latency"),
      max: 100,
      fold: 2,
      render: (p) => {
        if (p.latency_ms == null) return html`<span class="dg-dim">—</span>`;
        let cls = "";
        if (p.latency_ms < 300) cls = "latency-low";
        else if (p.latency_ms < 800) cls = "latency-medium";
        else cls = "latency-high";
        return html`<span class="${cls} dg-mono">${p.latency_ms} ${t("proxies.list.latency_unit")}</span>`;
      },
    },
    {
      key: "last_validated",
      label: t("proxies.table.col_last_val"),
      max: 120,
      fold: 1,
      render: (p) => html`<span class="dg-dim">${formatTimeAgo(p.last_validated)}</span>`,
    },
  ];

  return html`
    ${renderDataGrid<FreeProxy>({
      id: "proxies-grid",
      className: "proxies-table",
      columns,
      rows: proxies,
      rowKey: (p) => p.id,
      rowClass: (p) => p.status === "alive" ? "alive" : (p.status === "dead" ? "dead" : "unknown"),
      emptyMessage: t("common.empty"),
      quickActions: () => [
        { action: "test", title: t("proxies.list.col.test"), icon: icons.flask() },
        { action: "delete", title: t("common.delete"), icon: icons.trash(), danger: true },
      ],
      menuItems: () => [
        { action: "test", label: t("proxies.list.col.test"), shortcut: "T" },
        { action: "copy_endpoint", label: t("grid.menu.copy_endpoint") || "Copy host:port", shortcut: "C" },
        { separator: true },
        { action: "delete", label: t("common.delete"), shortcut: "Supr", danger: true },
      ],
      onAction: (p, action) => {
        switch (action) {
          case "test": return void testProxy(p.id);
          case "copy_endpoint": {
            copyWithToast(`${p.host}:${p.port}`, t("grid.toast.copied"));
            return;
          }
          case "delete": return void deleteProxy(p.id);
        }
      },
      bulkActions: [
        {
          key: "delete",
          label: t("common.delete"),
          danger: true,
          run: (picked) => void onBulkDeleteProxies(picked),
        },
      ],
      bulkCountLabel: (n) => t("grid.bulk.selected", { n }),
      __refresh: () => requestUpdate(),
    })}
    <div class="pagination" style="display: flex; justify-content: space-between; align-items: center; margin: 1.5rem 0;">
      <span>${t("proxies.list.pagination.page", { page })}</span>
      <div style="display: flex; gap: 0.5rem;">
        <button class="secondary small" ?disabled=${!hasPrevPage} @click=${() => { if (hasPrevPage) { currentPage--; fetchFilteredProxies(); } }}>
          ${t("proxies.list.pagination.previous")}
        </button>
        <button class="secondary small" ?disabled=${!hasNextPage} @click=${() => { if (hasNextPage) { currentPage++; fetchFilteredProxies(); } }}>
          ${t("proxies.list.pagination.next")}
        </button>
      </div>
    </div>
  `;
}

function renderProxies(): TemplateResult {
  const proxies = (state.proxies as FreeProxy[]) || [];
  const summary = state.proxySummary || {
    total: 0,
    alive: 0,
    dead: 0,
    unknown: 0,
    avg_latency_ms: null,
    sources: [],
    protocols: [],
  };

  const total = summary.total;
  const alive = summary.alive;
  const dead = summary.dead;
  const unknown = summary.unknown ?? Math.max(0, total - alive - dead);
  const avgLatency = summary.avg_latency_ms;
  const uniqueSources = summary.sources || [];
  const uniqueProtocols = summary.protocols || [];

  const syncBtnLabel = isSyncing ? t("proxies.list.btn.sync_progress") : t("proxies.btn.sync");
  const hasPrevPage = currentPage > 1;
  const hasNextPage = proxies.length === 50;

  return html`
    ${renderPageHeader(isSyncing, syncBtnLabel)}
    <!-- KPIs dashboard -->
    ${renderKpisDashboard(total, alive, dead, unknown, avgLatency)}
    <!-- Filter toolbar -->
    ${renderFilterBar(filterSearch, filterProtocol, filterSource, filterStatus, uniqueProtocols, uniqueSources)}
    <!-- Proxies list -->
    ${renderProxiesList(proxies, loadError, currentPage, hasPrevPage, hasNextPage)}
  `;
}

export async function mountProxies(
  target?: HTMLElement | null | string,
): Promise<(() => void) | void> {
  const container = (target instanceof HTMLElement) ? target : document.getElementById("main");
  loadError = null;
  currentPage = 1;
  [proxyTestUrl, proxyPoolLimit] = await Promise.all([getProxyTestUrl(), getProxyPoolLimit()]);
  proxyPoolLimitInput = String(proxyPoolLimit);
  poolLimitError = null;
  if (container && !container.isConnected) return;
  return createView(
    renderProxies,
    async () => { fetchFilteredProxies(); },
    (msg) => { loadError = msg; },
    container,
  );
}
