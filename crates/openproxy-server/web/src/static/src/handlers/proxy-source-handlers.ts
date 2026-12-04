// handlers/proxy-source-handlers.ts — proxy sources CRUD & test handlers.

import { html } from 'lit-html';
import { state } from "../state/index.js";
import { api } from "../state/api.js";
import { requestUpdate } from "../state/reactive.js";
import { showToast } from "../components/toast.js";
import { openFormModal, showApiError } from "../lib/ui-utils.js";
import { showConfirm } from "../lib/show-confirm.js";
import type { CreateProxySourceInput, ProxySource } from "../lib/types/api.js";
import { beginButtonBusy, resolveBusyButton } from "../lib/button-busy.js";

export async function reloadProxySources(): Promise<void> {
  try {
    const sources = (await api("/proxy-sources")) as ProxySource[];
    state.proxySources = sources;
    requestUpdate();
  } catch (err: unknown) {
    console.error("reloadProxySources failed", err);
  }
}

export function showProxySourceModal(existing?: ProxySource): void {
  const isEdit = existing !== undefined;
  const prefix = isEdit ? "edit-source" : "source";
  openFormModal({
    id: isEdit ? "edit-proxy-source-modal" : "add-proxy-source-modal",
    title: isEdit ? "Edit Proxy Source" : "Add Proxy Source",
    submitLabel: isEdit ? "Save Changes" : "Add Source",
    onSubmit: (e, wrapper) => {
      if (existing) {
        void updateProxySource(existing.id, e, wrapper);
      } else {
        void createProxySource(e, wrapper);
      }
    },
    body: html`
      <div class="field">
        <label for="${prefix}-name">Source Name</label>
        <input
          id="${prefix}-name"
          name="name"
          type="text"
          placeholder=${isEdit ? "" : "My Proxy List"}
          .value=${existing?.name ?? ""}
          required
        />
      </div>
      <div class="field">
        <label for="${prefix}-url">URL</label>
        <input
          id="${prefix}-url"
          name="url"
          type="url"
          placeholder=${isEdit ? "" : "https://example.com/proxies.txt"}
          .value=${existing?.url ?? ""}
          required
        />
      </div>
      ${existing?.is_builtin ? "" : html`
        <div class="field">
          <label for="${prefix}-default-protocol">Default Protocol</label>
          <select id="${prefix}-default-protocol" name="default_protocol">
            <option value="" ?selected=${!existing?.default_protocol}>Auto</option>
            <option value="http" ?selected=${existing?.default_protocol === "http"}>HTTP</option>
            <option value="https" ?selected=${existing?.default_protocol === "https"}>HTTPS</option>
            <option value="socks4" ?selected=${existing?.default_protocol === "socks4"}>SOCKS4</option>
            <option value="socks5" ?selected=${existing?.default_protocol === "socks5"}>SOCKS5</option>
          </select>
        </div>
      `}
      <div class="field">
        <label for="${prefix}-priority">Priority</label>
        <input
          id="${prefix}-priority"
          name="priority"
          type="number"
          .value=${String(existing?.priority ?? 0)}
        />
      </div>
      <div class="field checkbox-field">
        <label>
          <input type="checkbox" name="active" .checked=${existing ? existing.active : true} />
          Active
        </label>
      </div>
    `,
  });
}

export function showAddProxySource(): void {
  showProxySourceModal();
}

/** Read the proxy-source form into the JSON body for `POST /admin/proxy-sources` (create) and
 *  `PUT /admin/proxy-sources/:id` (update).
 *
 *  Always-present fields (`name`, `url`) are trimmed; `default_protocol` is canonicalized to a
 *  supported protocol or `null` for Auto; `priority` falls back to `0` when missing or blank;
 *  `active` is a checkbox whose value is the literal `"on"` when ticked.
 *
 *  Pure (form reads + trim/number coercion); exported for `proxy-source-handlers.test.ts`. The
 *  inferred return type is `Name`-like and tests assert against it via `toEqual`. */
export function buildProxySourceBodyFromForm(form: HTMLFormElement): CreateProxySourceInput & { active: boolean } {
  const f = new FormData(form);
  const protocol = (f.get("default_protocol") || "").toString().trim().toLowerCase();
  const defaultProtocol = ["http", "https", "socks4", "socks5"].includes(protocol)
    ? protocol
    : null;
  return {
    name: (f.get("name") || "").toString().trim(),
    url: (f.get("url") || "").toString().trim(),
    default_protocol: defaultProtocol,
    priority: Number(f.get("priority") || 0),
    active: f.get("active") === "on",
  };
}

export async function createProxySource(e: Event, wrapper: HTMLElement): Promise<void> {
  const target = e.target;
  if (!(target instanceof HTMLFormElement)) return;
  const body = buildProxySourceBodyFromForm(target);
  const { name } = body;

  const busy = beginButtonBusy(resolveBusyButton(e), { label: "Adding…" });
  try {
    await api("/proxy-sources", {
      method: "POST",
      body: JSON.stringify(body),
    });
    showToast(`Proxy source '${name}' added`, "success");
    wrapper.remove();
    await reloadProxySources();
  } catch (err: unknown) {
    showApiError(err, "Failed to create proxy source");
  } finally {
    busy.release();
  }
}

export function showEditProxySource(id: string): void {
  const src = state.proxySources.find((s) => s.id === id);
  if (!src) return;
  showProxySourceModal(src);
}

export async function updateProxySource(
  id: string,
  e: Event,
  wrapper: HTMLElement
): Promise<void> {
  const target = e.target;
  if (!(target instanceof HTMLFormElement)) return;
  const body = buildProxySourceBodyFromForm(target);
  const { name } = body;

  const busy = beginButtonBusy(resolveBusyButton(e), { label: "Saving…" });
  try {
    await api(`/proxy-sources/${id}`, {
      method: "PUT",
      body: JSON.stringify(body),
    });
    showToast(`Proxy source '${name}' updated`, "success");
    wrapper.remove();
    await reloadProxySources();
  } catch (err: unknown) {
    showApiError(err, "Failed to update proxy source");
  } finally {
    busy.release();
  }
}

export async function deleteProxySource(id: string): Promise<void> {
  const src = state.proxySources.find((s) => s.id === id);
  const name = src ? src.name : id;
  if (!(await showConfirm({
    title: "Delete proxy source",
    message: `Are you sure you want to delete source '${name}'?`,
    danger: true,
    confirmLabel: "Delete",
  }))) return;
  try {
    await api(`/proxy-sources/${id}`, { method: "DELETE" });
    showToast(`Proxy source '${name}' deleted`, "success");
    await reloadProxySources();
  } catch (err: unknown) {
    showApiError(err, "Failed to delete proxy source");
  }
}

export async function toggleProxySourceActive(id: string, _e?: Event): Promise<void> {
  const src = state.proxySources.find((s) => s.id === id);
  if (!src) return;

  const prevValue = src.active;
  const newValue = !prevValue;
  src.active = newValue;
  requestUpdate();

  try {
    const payload = {
      name: src.name,
      url: src.url,
      default_protocol: src.default_protocol ?? null,
      priority: src.priority,
      active: newValue,
    };
    await api(`/proxy-sources/${id}`, {
      method: "PUT",
      body: JSON.stringify(payload),
    });
    showToast(`Proxy source ${newValue ? 'enabled' : 'disabled'}`, "success");
  } catch (err: unknown) {
    src.active = prevValue;
    requestUpdate();
    showApiError(err, "Failed to toggle proxy source");
  }
}

export async function moveProxySource(id: string, delta: number): Promise<void> {
  const sources = [...state.proxySources];
  const idx = sources.findIndex((s) => s.id === id);
  if (idx < 0) return;
  const newIdx = idx + delta;
  if (newIdx < 0 || newIdx >= sources.length) return;

  const [moved] = sources.splice(idx, 1);
  if (!moved) return;
  sources.splice(newIdx, 0, moved);

  state.proxySources = sources;
  requestUpdate();

  const ids = sources.map((s) => s.id);
  try {
    await api("/proxy-sources/reorder", {
      method: "POST",
      body: JSON.stringify({ ids }),
    });
    await reloadProxySources();
  } catch (err: unknown) {
    showApiError(err, "Failed to reorder proxy sources");
    await reloadProxySources();
  }
}

export async function reorderProxySources(draggedId: string, targetId: string): Promise<void> {
  if (draggedId === targetId) return;
  const sources = [...state.proxySources];
  const fromIdx = sources.findIndex((s) => s.id === draggedId);
  const toIdx = sources.findIndex((s) => s.id === targetId);
  if (fromIdx < 0 || toIdx < 0) return;

  const moved = sources.splice(fromIdx, 1)[0];
  if (!moved) return;
  sources.splice(toIdx, 0, moved);

  // Optimistic update
  state.proxySources = sources;
  requestUpdate();

  const ids = sources.map((s) => s.id);
  try {
    await api("/proxy-sources/reorder", {
      method: "POST",
      body: JSON.stringify({ ids }),
    });
    await reloadProxySources();
  } catch (err: unknown) {
    showApiError(err, "Failed to reorder proxy sources");
    await reloadProxySources();
  }
}

export async function testProxySource(id: string): Promise<void> {
  const src = state.proxySources.find((s) => s.id === id);
  const name = src ? src.name : id;
  try {
    const res = await api(`/proxy-sources/${id}/test`, { method: "POST" });
    const count = (res as { proxy_count?: number }).proxy_count || 0;
    showToast(`Source '${name}' tested: found ${count} proxies`, "success");
  } catch (err: unknown) {
    showApiError(err, `Failed to test proxy source '${name}'`);
  }
}
