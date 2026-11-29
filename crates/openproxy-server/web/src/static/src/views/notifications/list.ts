import { html, type TemplateResult, nothing } from "lit-html";
import { repeat } from "lit-html/directives/repeat.js";
import { api } from "../../state/api.js";
import { requestUpdate } from "../../state/reactive.js";
import { showToast } from "../../components/toast.js";
import { t } from "../../i18n/index.js";
import { icons } from "../../lib/icons.js";
import {
  getUnreadCount, setUnreadCount, decrementUnread, refreshUnreadCount,
  markIdsSeen, onNotificationEvent, notificationBody, formatRelativeAgo,
} from "../../state/notifications-store.js";
import type { NotificationRow, NotificationKind } from "../../lib/types/notifications.js";
import {
  KIND_COLOR_VAR, SYSTEM_CODE_CARD_COLOR, SYSTEM_CODE_COLOR_VAR,
  DRAGGABLE_KINDS, DND_MIME, PAGE_LIMIT, isUnread, payloadString,
  payloadProviderId, payloadModelId, type DragPayload,
} from "./shared.js";
import { openOverlay, closeOverlay } from "./dnd-overlay.js";
import { openContextMenu, type ContextMenuItem } from "../../components/context-menu.js";

const FILTER_OPTIONS: ReadonlyArray<{ value: "all" | "unread" | NotificationKind; key: string }> = [
  { value: "all", key: "notifications.filter.all" },
  { value: "unread", key: "notifications.filter.unread" },
  { value: "model_new", key: "notifications.filter.model_new" },
  { value: "model_gone", key: "notifications.filter.model_gone" },
  { value: "model_auto_activated", key: "notifications.filter.model_auto_activated" },
  { value: "system", key: "notifications.filter.system" },
];

let rows: NotificationRow[] = [];
let hasMore = false;
let isLoadingMore = false;
let oldestLoadedId: number | null = null;
let loadError: string | null = null;
let filter: "all" | "unread" | NotificationKind = "all";
let providerFilter: string = "all";
let listGeneration = 0;
let headRequest: Promise<void> | null = null;
let headLoaded = false;
let clearingAll = false;
const removedIds = new Set<number>();

function mergeRows(incoming: NotificationRow[], preferIncoming = false): boolean {
  const byId = new Map(rows.map((row) => [row.id, row]));
  let changed = false;
  for (const row of incoming) {
    if (!removedIds.has(row.id) && (preferIncoming || !byId.has(row.id))) {
      byId.set(row.id, row);
      changed = true;
    }
  }
  if (changed) rows = [...byId.values()].sort((a, b) => b.id - a.id);
  return changed;
}

function matchesFilter(r: NotificationRow): boolean {
  if (filter !== "all") {
    const matchesKind = filter === "unread" ? isUnread(r) : r.kind === filter;
    if (!matchesKind) return false;
  }
  if (providerFilter !== "all") {
    const pId = payloadProviderId(r);
    if (pId !== providerFilter) return false;
  }
  return true;
}

function availableProviders(): string[] {
  const set = new Set<string>();
  for (const r of rows) {
    const pId = payloadProviderId(r);
    if (pId) set.add(pId);
  }
  return Array.from(set).sort();
}

function notificationCardColor(r: NotificationRow): string {
  if (r.kind === "system") {
    const code = payloadString(r.payload, "code");
    if (code && code in SYSTEM_CODE_CARD_COLOR) return SYSTEM_CODE_CARD_COLOR[code] ?? "var(--color-text-muted, #6b7280)";
  }
  return KIND_COLOR_VAR[r.kind] ?? "var(--color-text-muted, #6b7280)";
}

function notificationIcon(r: NotificationRow): TemplateResult {
  if (r.kind === "system") {
    const code = payloadString(r.payload, "code");
    if (["discovery_failed", "circuit_open", "account_invalid"].includes(code)) return icons.warning();
    if (["account_key_decrypt_failed", "oauth_expired"].includes(code)) return icons.key();
    return code === "quota_low" ? icons.caretDown() : icons.tag();
  }
  if (r.kind === "model_new") return icons.plus();
  if (r.kind === "model_gone") return icons.close();
  return r.kind === "model_auto_activated" ? icons.lightning() : icons.tag();
}

function notificationIconColorVar(r: NotificationRow): string | null {
  if (r.kind !== "system") return null;
  const code = payloadString(r.payload, "code");
  return code && code in SYSTEM_CODE_COLOR_VAR ? (SYSTEM_CODE_COLOR_VAR[code] ?? null) : null;
}

function notificationKindLabel(r: NotificationRow): string {
  if (r.kind !== "system") return t("notifications.kind." + r.kind);
  const code = payloadString(r.payload, "code");
  if (!code) return t("notifications.kind.system");
  const key = `notifications.code.${code}`;
  const rendered = t(key);
  return rendered === key ? t("notifications.kind.system") : rendered;
}

/** Reconcile the newest page without resetting filters or the older-page cursor. */
export function refreshNotificationHead(): Promise<void> {
  if (headRequest) return headRequest;
  if (clearingAll) return Promise.resolve();
  const generation = listGeneration;
  headRequest = (async () => {
    try {
      const raw = await api(`/notifications?limit=${PAGE_LIMIT}`);
      if (generation !== listGeneration || clearingAll) return;
      if (!Array.isArray(raw)) throw new Error("Invalid notifications response");
      const page = raw as NotificationRow[];
      // The initial page has authoritative read/archive fields, but must not erase WS-only rows.
      const changed = mergeRows(page, !headLoaded);
      const needsRender = changed || !headLoaded || loadError !== null;
      if (oldestLoadedId === null) oldestLoadedId = page.at(-1)?.id ?? null;
      if (!headLoaded) hasMore = page.length >= PAGE_LIMIT;
      headLoaded = true;
      markIdsSeen(page.map((row) => row.id));
      loadError = null;
      if (needsRender) requestUpdate();
    } catch (e: unknown) {
      if (generation === listGeneration && !headLoaded && rows.length === 0) {
        loadError = e instanceof Error ? e.message : String(e);
        requestUpdate();
      }
    } finally {
      if (generation === listGeneration) headRequest = null;
    }
  })();
  return headRequest;
}

async function loadMore(): Promise<void> {
  if (isLoadingMore || !hasMore) return;
  const generation = listGeneration;
  isLoadingMore = true; requestUpdate();
  try {
    const q = oldestLoadedId !== null ? `/notifications?limit=${PAGE_LIMIT}&before_id=${oldestLoadedId}` : `/notifications?limit=${PAGE_LIMIT}`;
    const raw = await api(q);
    if (generation !== listGeneration || clearingAll) return;
    if (Array.isArray(raw)) {
      const next = raw as NotificationRow[];
      if (next.length > 0 && next[0]) {
        const nextMin = next.reduce((min, r) => Math.min(min, r.id), next[0].id);
        oldestLoadedId = oldestLoadedId !== null ? Math.min(oldestLoadedId, nextMin) : nextMin;
        mergeRows(next);
        markIdsSeen(next.map((r) => r.id));
      }
      hasMore = next.length >= PAGE_LIMIT;
    } else { hasMore = false; }
  } catch { /* retain */ } finally {
    if (generation === listGeneration) { isLoadingMore = false; requestUpdate(); }
  }
}

export async function markAsRead(id: number): Promise<void> {
  try {
    await api(`/notifications/${id}/read`, { method: "POST" });
    const r = rows.find((x) => x.id === id);
    if (r && r.read_at === null) { r.read_at = new Date().toISOString(); decrementUnread(1); requestUpdate(); }
    void refreshUnreadCount();
  } catch (e: unknown) { showToast("Error: " + (e instanceof Error ? e.message : String(e)), "error"); }
}

async function markAllRead(): Promise<void> {
  try {
    await api("/notifications/read-all", { method: "POST" });
    const now = new Date().toISOString();
    for (const r of rows) { if (r.read_at === null) r.read_at = now; }
    setUnreadCount(0); requestUpdate(); void refreshUnreadCount();
  } catch (e: unknown) { showToast("Error: " + (e instanceof Error ? e.message : String(e)), "error"); }
}

async function archiveAll(): Promise<void> {
  if (clearingAll) return;
  const generation = ++listGeneration;
  const snapshot = rows;
  headRequest = null; isLoadingMore = false;
  clearingAll = true;
  for (const row of snapshot) removedIds.add(row.id);
  rows = []; setUnreadCount(0); requestUpdate();
  try {
    await api("/notifications/archive-all", { method: "POST" });
    if (generation === listGeneration) {
      headLoaded = false; hasMore = false; oldestLoadedId = null;
    }
  }
  catch (e: unknown) {
    if (generation === listGeneration) {
      for (const row of snapshot) removedIds.delete(row.id);
      mergeRows(snapshot);
      requestUpdate();
    }
    showToast("Error: " + (e instanceof Error ? e.message : String(e)), "error");
  } finally {
    if (generation === listGeneration) {
      clearingAll = false;
      void refreshNotificationHead();
    }
    void refreshUnreadCount();
  }
}

async function removeRow(id: number, mutate: () => Promise<unknown>, errorMessage: (e: unknown) => string): Promise<void> {
  const row = rows.find((x) => x.id === id);
  if (!row) return;
  const generation = listGeneration;
  const wasUnread = isUnread(row);
  removedIds.add(id);
  rows = rows.filter((x) => x.id !== id);
  if (wasUnread) decrementUnread(1);
  requestUpdate();
  if (hasMore && !isLoadingMore && (rows.length < 10 || (filter !== "all" && rows.filter(matchesFilter).length === 0))) void loadMore();
  try { await mutate(); }
  catch (e: unknown) {
    if (generation === listGeneration) {
      removedIds.delete(id);
      mergeRows([row]);
      if (wasUnread) setUnreadCount(getUnreadCount() + 1);
      requestUpdate();
    }
    showToast(errorMessage(e), "error");
  } finally { void refreshUnreadCount(); }
}

async function archive(id: number): Promise<void> {
  await removeRow(id, () => api(`/notifications/${id}/archive`, { method: "POST" }),
    (e) => "Error: " + (e instanceof Error ? e.message : String(e)));
}

let pendingDndOpen: ReturnType<typeof setTimeout> | null = null;
function scheduleDndOverlay(payload: DragPayload): void {
  if (pendingDndOpen) clearTimeout(pendingDndOpen);
  pendingDndOpen = setTimeout(() => { pendingDndOpen = null; openOverlay(payload, false); }, 0);
}
function cancelPendingDndOverlay(): void {
  if (pendingDndOpen) { clearTimeout(pendingDndOpen); pendingDndOpen = null; }
}

export function isRowDraggable(r: NotificationRow): boolean {
  return DRAGGABLE_KINDS.has(r.kind) && !!payloadModelId(r) && !!payloadProviderId(r);
}

function isDeletable(r: NotificationRow): boolean {
  return r.kind !== "model_new" && r.kind !== "model_gone" && r.kind !== "model_auto_activated";
}

async function onDelete(r: NotificationRow): Promise<void> {
  if (!isDeletable(r)) return;
  await removeRow(r.id, () => api(`/notifications/${r.id}`, { method: "DELETE" }),
    () => t("notifications.error.delete_failed"));
}

function openNotificationMenu(r: NotificationRow, x: number, y: number): void {
  const pId = payloadProviderId(r);
  const mId = payloadModelId(r);
  const unread = isUnread(r);
  const draggable = isRowDraggable(r);
  const deletable = isDeletable(r);

  const items: (ContextMenuItem | "separator")[] = [];

  if (pId) {
    items.push({
      action: "view_provider",
      label: t("notifications.action.view_provider"),
      run: () => {
        void markAsRead(r.id);
        location.hash = "#/providers/" + encodeURIComponent(pId);
      },
    });
  }

  if (draggable && pId && mId) {
    items.push({
      action: "add_to_combo",
      label: t("notifications.action.add_to_combo"),
      run: () => openOverlay({ notification_id: r.id, provider_id: pId, model_id: mId }, true),
    });
  }

  if (unread) {
    items.push({
      action: "mark_read",
      label: t("notifications.action.mark_read"),
      run: () => { void markAsRead(r.id); },
    });
  }

  if (items.length > 0) {
    items.push("separator");
  }

  items.push({
    action: "dismiss",
    label: t("notifications.action.dismiss"),
    danger: true,
    run: () => { void archive(r.id); },
  });

  if (deletable) {
    items.push({
      action: "delete",
      label: t("notifications.action.delete"),
      danger: true,
      shortcut: "Supr",
      run: () => { void onDelete(r); },
    });
  }

  openContextMenu({ x, y, items });
}

function renderRow(r: NotificationRow): TemplateResult {
  const icon = notificationIcon(r);
  const iconColorVar = notificationIconColorVar(r);
  const cardColor = notificationCardColor(r);
  const body = notificationBody(r);
  const ago = formatRelativeAgo(r.created_at);
  const unread = isUnread(r);
  const draggable = isRowDraggable(r);
  const deletable = isDeletable(r);
  // Long messages (URLs, JSON payloads, upstream error dumps) get a two-line clamp instead of a
  // single ellipsised line, so the failure reason stays readable on touch devices where the
  // `title` tooltip is unavailable.
  const longBody = body.length > 96 || /https?:\/\/|[{}\[\]]/.test(body);
  const rowClasses = "notification-card" + (unread ? " unread" : "") + (draggable ? " draggable" : "") + (longBody ? " notification-card--long" : "");
  const rowStyle = `--card-accent: ${cardColor};${iconColorVar ? ` --icon-color: ${iconColorVar};` : ""}`;
  const pId = payloadProviderId(r);
  const mId = payloadModelId(r);

  const dragStart = draggable ? (e: DragEvent) => {
    if (!pId || !mId) return;
    const payload: DragPayload = { notification_id: r.id, provider_id: pId, model_id: mId };
    if (e.dataTransfer) { e.dataTransfer.setData(DND_MIME, JSON.stringify(payload)); e.dataTransfer.setData("text/plain", mId); e.dataTransfer.effectAllowed = "copy"; }
    scheduleDndOverlay(payload);
  } : null;

  return html`<div
      class=${rowClasses}
      data-id=${String(r.id)}
      style=${rowStyle}
      role="listitem"
      draggable=${draggable ? "true" : "false"}
      tabindex="0"
      @dragstart=${dragStart}
      @dragend=${draggable ? () => { cancelPendingDndOverlay(); closeOverlay(); } : null}
      @contextmenu=${(e: MouseEvent) => {
        e.preventDefault();
        openNotificationMenu(r, e.clientX, e.clientY);
      }}
      @keydown=${(e: KeyboardEvent) => {
        if (e.key === "Delete" || e.key === "Backspace") {
          e.preventDefault();
          if (deletable) void onDelete(r);
          else void archive(r.id);
        }
      }}
    >
    <div class="notification-card-icon" style=${rowStyle} aria-hidden="true">${icon}</div>
    <div class="notification-card-body">
      <div class=${"notification-card-text" + (longBody ? " notification-card-text--wrap" : "")} title=${body}>${body}</div>
      <div class="notification-card-meta">
        <span class="notification-card-kind">${notificationKindLabel(r)}</span>
        ${ago ? html`<span class="notification-card-ago">${ago}</span>` : nothing}
        ${unread ? html`<span class="notification-card-unread-dot" title=${t("common.unread")} aria-label=${t("common.unread")}></span>` : nothing}
      </div>
    </div>
    <div class="notification-card-actions">
      ${pId ? html`<button class="small notification-qa" title=${t("notifications.action.view_provider")} aria-label=${t("notifications.action.view_provider")} @click=${() => { void markAsRead(r.id); location.hash = "#/providers/" + encodeURIComponent(pId); }}>${icons.eye()}</button>` : nothing}
      ${DRAGGABLE_KINDS.has(r.kind) && pId && mId ? html`<button class="small notification-qa" title=${t("notifications.action.add_to_combo")} aria-label=${t("notifications.action.add_to_combo")} @click=${() => openOverlay({ notification_id: r.id, provider_id: pId, model_id: mId }, true)}>${icons.plus()}</button>` : nothing}
      ${unread ? html`<button class="small notification-qa" title=${t("notifications.action.mark_read")} aria-label=${t("notifications.action.mark_read")} @click=${() => { void markAsRead(r.id); }}>${icons.check()}</button>` : nothing}
      <button class="small danger notification-qa" title=${t("notifications.action.dismiss")} aria-label=${t("notifications.action.dismiss")} @click=${() => { void archive(r.id); }}>${icons.close()}</button>
      ${deletable ? html`<button class="small danger notification-qa" title=${t("notifications.action.delete")} aria-label=${t("notifications.action.delete")} @click=${() => { void onDelete(r); }}>${icons.trash()}</button>` : nothing}
    </div>
  </div>`;
}

function renderHeader(): TemplateResult {
  const unread = getUnreadCount();
  const providers = availableProviders();
  return html`<div class="page-header">
    <div class="page-header-title">
      <h2 class="view-identity">${t("notifications.title")}</h2>
      <span class="badge ${unread > 0 ? "badge-error" : "badge-info"}">${unread > 0 ? t("notifications.unread_count", { count: unread }) : t("notifications.no_unread")}</span>
    </div>
    <div class="actions">
      <select class="notification-kind-filter notification-filter" @change=${(e: Event) => { filter = (e.target as HTMLSelectElement).value as typeof filter; requestUpdate(); if (hasMore && !isLoadingMore && rows.filter(matchesFilter).length === 0) void loadMore(); }}>
        ${FILTER_OPTIONS.map((o) => html`<option value=${o.value} ?selected=${o.value === filter}>${t(o.key)}</option>`)}
      </select>
      <select class="notification-provider-filter notification-filter" @change=${(e: Event) => { providerFilter = (e.target as HTMLSelectElement).value; requestUpdate(); if (hasMore && !isLoadingMore && rows.filter(matchesFilter).length === 0) void loadMore(); }}>
        <option value="all" ?selected=${providerFilter === "all"}>${t("notifications.filter.all_providers")}</option>
        ${providers.map((p) => html`<option value=${p} ?selected=${providerFilter === p}>${p}</option>`)}
      </select>
      <button class="small" ?disabled=${unread === 0} @click=${() => { void markAllRead(); }}>${t("notifications.mark_all_read")}</button>
      <button class="small danger" ?disabled=${clearingAll || rows.length === 0} @click=${() => { void archiveAll(); }}>${t("notifications.clear_all")}</button>
    </div>
  </div>`;
}

function renderList(): TemplateResult {
  if (loadError) return html`<div class="banner banner-error">${loadError}</div>`;
  const filtered = rows.filter(matchesFilter);
  if (rows.length === 0) {
    return html`<div class="notification-empty"><div class="notification-empty-icon" aria-hidden="true">${isLoadingMore ? "" : "🔔"}</div><p>${isLoadingMore ? t("common.loading") : t("notifications.no_notifications")}</p></div>`;
  }
  const anyUnread = rows.some(isUnread);
  const noUnread = (!anyUnread && filter !== "all") ? html`<div class="notification-no-unread-hint">${t("notifications.no_unread")}</div>` : nothing;
  if (filtered.length === 0) {
    return html`${noUnread}<div class="notification-empty"><div class="notification-empty-icon" aria-hidden="true">${icons.search()}</div><p>${t("common.empty")}</p>${hasMore ? html`<button class="small" ?disabled=${isLoadingMore} @click=${() => { void loadMore(); }}>${isLoadingMore ? t("common.loading") : t("notifications.load_more")}</button>` : nothing}</div>`;
  }
  return html`${noUnread}<div class="notification-list" role="list">${repeat(filtered, (row) => row.id, renderRow)}</div>${hasMore ? html`<div style="display:flex;justify-content:center;margin:var(--space-4, 1rem) 0;"><button class="small" ?disabled=${isLoadingMore} @click=${() => { void loadMore(); }}>${isLoadingMore ? t("common.loading") : t("notifications.load_more")}</button></div>` : nothing}`;
}

export function renderView(): TemplateResult { return html`${renderHeader()}${renderList()}`; }
export function resetListState(): void {
  listGeneration++;
  headRequest = null; headLoaded = false; clearingAll = false; removedIds.clear();
  rows = []; loadError = null; filter = "all"; providerFilter = "all";
  hasMore = false; isLoadingMore = false; oldestLoadedId = null;
}
export function hasUnread(): boolean { return rows.some((r) => r.read_at === null && r.archived_at === null); }

export function subscribeNotificationEvents(): () => void {
  return onNotificationEvent((evt: import("../../lib/types/notifications.js").NotificationEvent) => {
    const row: NotificationRow = { id: evt.id, kind: evt.kind, payload: evt.payload, read_at: null, archived_at: null, created_at: evt.created_at, dedup_key: null, provider_id: null };
    if (removedIds.has(row.id) || rows.some((r) => r.id === row.id)) return;
    mergeRows([row]);
    loadError = null;
    requestUpdate();
  });
}


export async function markAllReadOnClose(): Promise<void> {
  try { await api("/notifications/read-all", { method: "POST" }); setUnreadCount(0); void refreshUnreadCount(); } catch { /* swallow */ }
}
