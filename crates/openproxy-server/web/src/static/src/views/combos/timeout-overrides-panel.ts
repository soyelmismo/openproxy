// views/combos/timeout-overrides-panel.ts — per-combo phased timeout editor
// on the combo detail page.
//
// GET /admin/api/combos/{id} carries `timeout_overrides` on the combo itself,
// so the panel hydrates from the detail load instead of issuing a second read.
// Nothing is written until the operator presses Save: PATCH replaces the whole
// object, and an all-blank draft becomes `null`, which the API reads as
// "remove every override". A malformed stored value renders an error with
// Retry and no editable fields, so a save can never replace a value the panel
// did not actually understand.

import { html, type TemplateResult } from "lit-html";
import { api } from "../../state/api.js";
import { requestUpdate } from "../../state/reactive.js";
import { showToast } from "../../components/toast.js";
import { t } from "../../i18n/index.js";
import {
  buildTimeoutOverrides,
  draftFromTimeoutOverrides,
  emptyTimeoutDraft,
  parseTimeoutOverrides,
  type TimeoutDraft,
  type TimeoutField,
  type TimeoutIssue,
} from "./timeout-overrides-draft.js";

/** Minimal shape the panel reads from GET /admin/api/combos/{id}. The value
 *  stays `unknown` here so the parser — not the transport type — decides
 *  whether it is safe to render. */
export interface TimeoutOverridesComboSource {
  id: number;
  timeout_overrides?: unknown;
}

interface ReadyPanel {
  status: "ready";
  comboId: number;
  draft: TimeoutDraft;
  issues: TimeoutIssue[];
  saving: boolean;
  saveError: string | null;
}

type PanelState =
  | { status: "idle" }
  | { status: "loading"; comboId: number }
  | { status: "error"; comboId: number; message: string }
  | ReadyPanel;

let panel: PanelState = { status: "idle" };
let loadToken = 0;

/** Test-only reset: the panel is module-scoped, like the combo detail state. */
export function _resetTimeoutOverridesPanelForTests(): void {
  panel = { status: "idle" };
  loadToken += 1;
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

function readyPanel(comboId: number, overrides: unknown): ReadyPanel {
  const value = parseTimeoutOverrides(overrides);
  return {
    status: "ready",
    comboId,
    draft: draftFromTimeoutOverrides(value),
    issues: [],
    saving: false,
    saveError: null,
  };
}

function fieldLabel(field: TimeoutField): string {
  switch (field) {
    case "connect_ms":
      return t("combos.detail.timeouts.connect");
    case "request_send_ms":
      return t("combos.detail.timeouts.request_send");
    case "ttft_ms":
      return t("combos.detail.timeouts.ttft");
    case "idle_chunk_ms":
      return t("combos.detail.timeouts.idle_chunk");
    case "total_ms":
      return t("combos.detail.timeouts.total");
    case "rotation_budget_ms":
      return t("combos.detail.timeouts.rotation_budget");
  }
}

function fieldHint(field: TimeoutField): string {
  switch (field) {
    case "connect_ms":
      return t("combos.detail.timeouts.field_hint_connect");
    case "request_send_ms":
      return t("combos.detail.timeouts.field_hint_request_send");
    case "ttft_ms":
      return t("combos.detail.timeouts.field_hint_ttft");
    case "idle_chunk_ms":
      return t("combos.detail.timeouts.field_hint_idle_chunk");
    case "total_ms":
      return t("combos.detail.timeouts.field_hint_total");
    case "rotation_budget_ms":
      return t("combos.detail.timeouts.field_hint_rotation_budget");
  }
}

/** Hydrate the editor from the combo detail payload. Synchronous: the value
 *  already travelled with GET /admin/api/combos/{id}. */
export function loadComboTimeoutOverrides(
  combo: TimeoutOverridesComboSource,
): void {
  loadToken += 1;
  try {
    panel = readyPanel(combo.id, combo.timeout_overrides);
  } catch (err: unknown) {
    panel = { status: "error", comboId: combo.id, message: errorText(err) };
  }
  requestUpdate();
}

/** Re-read the combo after a malformed stored value. Only the Retry action
 *  uses this; the normal path hydrates from the detail load. */
export async function reloadComboTimeoutOverrides(comboId: number): Promise<void> {
  const token = ++loadToken;
  panel = { status: "loading", comboId };
  requestUpdate();
  try {
    const raw = await api(`/combos/${comboId}`);
    if (token !== loadToken) return;
    if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
      throw new Error("invalid combo response");
    }
    panel = readyPanel(comboId, (raw as Record<string, unknown>)["timeout_overrides"]);
  } catch (err: unknown) {
    if (token !== loadToken) return;
    panel = { status: "error", comboId, message: errorText(err) };
  }
  requestUpdate();
}

function renderLoading(): TemplateResult {
  return html`<section class="combo-timeout-panel is-loading" aria-busy="true">
    <div class="combo-timeout-head">
      <span class="combo-schedule-label">${t("combos.detail.timeouts")}</span>
      <span class="muted" role="status">${t("combos.detail.timeouts.loading")}</span>
    </div>
  </section>`;
}

function renderLoadError(comboId: number, message: string): TemplateResult {
  return html`<section class="combo-timeout-panel is-error" role="alert">
    <div class="combo-timeout-head">
      <span class="combo-schedule-label">${t("combos.detail.timeouts")}</span>
      <div class="combo-timeout-actions">
        <button type="button" class="small" data-action="retry-timeouts"
          @click=${() => void reloadComboTimeoutOverrides(comboId)}>
          ${t("combos.detail.timeouts.retry")}
        </button>
      </div>
    </div>
    <p class="combo-timeout-error">${t("combos.detail.timeouts.load_error", { message })}</p>
  </section>`;
}

function renderField(
  field: TimeoutField,
  value: string,
  issues: TimeoutIssue[],
): TemplateResult {
  const invalid = issues.some((issue) => issue.field === field);
  const id = `combo-timeout-${field}`;
  return html`<label class="combo-timeout-field" for=${id}>
    <span><abbr title=${fieldHint(field)}>${fieldLabel(field)}</abbr></span>
    <input
      id=${id}
      type="text"
      inputmode="numeric"
      ?disabled=${panel.status === "ready" && panel.saving}
      data-field=${field}
      .value=${value}
      placeholder=${field === "rotation_budget_ms"
        ? t("combos.detail.timeouts.off")
        : t("combos.detail.timeouts.inherit")}
      aria-invalid=${invalid ? "true" : "false"}
      title=${fieldHint(field)}
      @input=${(e: Event) => onTimeoutInput(field, e)}
    />
  </label>`;
}

function onTimeoutInput(field: TimeoutField, e: Event): void {
  if (panel.status !== "ready" || panel.saving) return;
  panel.draft[field] = (e.target as HTMLInputElement).value;
  // Drop this field's validation error. Re-render only when it had one, so
  // the caret stays put during ordinary typing and aria-invalid is cleared
  // through lit (mutating a lit-managed attribute directly desyncs its part).
  const hadIssue = panel.issues.some((issue) => issue.field === field);
  panel.issues = panel.issues.filter((issue) => issue.field !== field);
  if (hadIssue) requestUpdate();
}

function issueMessage(issue: TimeoutIssue): string {
  const reason = issue.code === "too_large"
    ? t("combos.detail.timeouts.error_too_large")
    : t("combos.detail.timeouts.error_positive");
  return `${fieldLabel(issue.field)}: ${reason}`;
}

function focusFirstInvalid(): void {
  document
    .querySelector<HTMLElement>('.combo-timeout-panel [aria-invalid="true"]')
    ?.focus();
}

function clearDraft(state: ReadyPanel): void {
  if (panel !== state || state.saving) return;
  state.draft = emptyTimeoutDraft();
  state.issues = [];
  state.saveError = null;
  requestUpdate();
}

async function saveTimeoutOverrides(state: ReadyPanel): Promise<void> {
  if (panel !== state || state.saving) return;
  const result = buildTimeoutOverrides(state.draft);
  state.issues = result.issues;
  state.saveError = null;
  if (result.issues.length > 0) {
    requestUpdate();
    queueMicrotask(focusFirstInvalid);
    return;
  }

  state.saving = true;
  requestUpdate();
  try {
    await api(`/combos/${state.comboId}`, {
      method: "PATCH",
      body: JSON.stringify({ timeout_overrides: result.value }),
    });
    if (panel !== state) return;
    state.draft = draftFromTimeoutOverrides(result.value);
    state.issues = [];
    state.saving = false;
    state.saveError = null;
    showToast(
      result.value
        ? t("combos.detail.timeouts.saved")
        : t("combos.detail.timeouts.reset"),
      "success",
    );
    requestUpdate();
  } catch (err: unknown) {
    if (panel !== state) return;
    state.saving = false;
    state.saveError = errorText(err);
    showToast(
      t("combos.detail.timeouts.save_error", { message: state.saveError }),
      "error",
    );
    requestUpdate();
  }
}

function renderReady(state: ReadyPanel): TemplateResult {
  return html`<section class="combo-timeout-panel"
      aria-labelledby=${`combo-timeout-title-${state.comboId}`}>
    <div class="combo-timeout-head">
      <span class="combo-schedule-label" id=${`combo-timeout-title-${state.comboId}`}>
        ${t("combos.detail.timeouts")}
      </span>
      <span class="muted">${t("combos.detail.timeouts.hint")}</span>
      <div class="combo-timeout-actions">
        <button type="button" class="small" data-action="clear-timeouts"
          title=${t("combos.detail.timeouts.clear_hint")}
          ?disabled=${state.saving} @click=${() => clearDraft(state)}>
          ${t("combos.detail.timeouts.clear")}
        </button>
        <button type="button" class="small primary" data-action="save-timeouts"
          ?disabled=${state.saving} @click=${() => void saveTimeoutOverrides(state)}>
          ${state.saving
            ? t("combos.detail.timeouts.saving")
            : t("combos.detail.timeouts.save")}
        </button>
      </div>
    </div>
    <div class="combo-timeout-grid">
      ${renderField("connect_ms", state.draft.connect_ms, state.issues)}
      ${renderField("request_send_ms", state.draft.request_send_ms, state.issues)}
      ${renderField("ttft_ms", state.draft.ttft_ms, state.issues)}
      ${renderField("idle_chunk_ms", state.draft.idle_chunk_ms, state.issues)}
      ${renderField("total_ms", state.draft.total_ms, state.issues)}
      ${renderField("rotation_budget_ms", state.draft.rotation_budget_ms, state.issues)}
    </div>
    ${state.saveError
      ? html`<p class="combo-timeout-error" role="alert">
          ${t("combos.detail.timeouts.save_error", { message: state.saveError })}
        </p>`
      : html``}
    ${state.issues.length > 0
      ? html`<ul class="combo-timeout-errors" role="alert">
          ${state.issues.map((issue) => html`<li>${issueMessage(issue)}</li>`)}
        </ul>`
      : html``}
    <p class="cw-hint">${t("combos.detail.timeouts.help")}</p>
  </section>`;
}

/** Render the panel for one combo. The value arrives with the combo detail
 *  load, so an idle state only means `loadComboTimeoutOverrides` has not run
 *  yet. */
export function renderTimeoutOverridesPanel(comboId: number): TemplateResult {
  if (panel.status === "idle" || panel.comboId !== comboId || panel.status === "loading") {
    return renderLoading();
  }
  if (panel.status === "error") return renderLoadError(panel.comboId, panel.message);
  return renderReady(panel);
}
