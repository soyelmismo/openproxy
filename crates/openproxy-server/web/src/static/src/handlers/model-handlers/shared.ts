// handlers/model-handlers/shared.ts — shared single-model test execution used by
// both `testModel` (row.ts) and `bulkTestSelected` (bulk.ts).

import { html, render } from "lit-html";
import { api } from "../../state/api.js";
import { statusPillClass } from "../../lib/constants.js";
import { flashButton } from "../../lib/ui-utils.js";
import { beginButtonBusy } from "../../lib/button-busy.js";

export interface ModelTestResult {
  row_id?: number;
  status: number;
  elapsed_ms: number;
}

export interface RunSingleModelTestOpts {
  /** Custom error handler (e.g. toast in single test vs console.error in bulk). */
  onError?: (err: unknown) => void;
  /** Distinguish HTTP status 0 ("✗ net") from other non-2xx statuses. */
  labelNetworkZero?: boolean;
}

/** Run `POST /models/:rowId/test`, patch the `.last-test-cell` pill in place,
 *  and flash/restore the row's test button. Always releases the busy lock. */
export async function runSingleModelTest(
  rowId: number | string,
  btn: HTMLButtonElement | null,
  opts: RunSingleModelTestOpts = {},
): Promise<void> {
  const originalHtml = btn ? btn.innerHTML : "";
  const busy = beginButtonBusy(btn, { label: "Testing…" });
  let flash: { text: string; color: string } | null = null;
  try {
    const result = (await api(`/models/${rowId}/test`, { method: "POST" })) as ModelTestResult;
    const rid = result.row_id ?? rowId;
    const row = document.getElementById(`model-row-${rid}`);
    if (row) {
      const cell = row.querySelector(".last-test-cell");
      if (cell instanceof HTMLElement) {
        render(
          html`<span class="status-pill ${statusPillClass(result.status)}">${result.status}</span> <small>${result.elapsed_ms}ms</small>`,
          cell,
        );
      }
    }
    if (result.status >= 200 && result.status < 300) {
      flash = { text: "✓", color: "#a6e3a1" };
    } else if (opts.labelNetworkZero && result.status === 0) {
      flash = { text: "✗ net", color: "#f38ba8" };
    } else {
      flash = { text: "✗ " + result.status, color: "#f38ba8" };
    }
  } catch (err: unknown) {
    flash = { text: "✗", color: "#f38ba8" };
    opts.onError?.(err);
  } finally {
    busy.release();
    if (flash && btn) {
      flashButton(btn, flash.text, flash.color);
      btn.disabled = true;
      setTimeout(() => {
        btn.disabled = false;
        if (btn.isConnected) btn.innerHTML = originalHtml;
      }, 1500);
    }
  }
}
