import { html, render, type TemplateResult } from "lit-html";
import { showToast } from "../components/toast.js";

export function ensureModalRoot(): HTMLElement {
  let root = document.getElementById("modal-root");
  if (!root) {
    root = document.createElement("div");
    root.id = "modal-root";
    root.style.cssText = "position:relative;z-index:1000;";
    document.body.appendChild(root);
  }
  return root;
}

export function flashButton(btn: HTMLButtonElement | null, text: string, color: string): void {
  if (!btn) return;
  btn.textContent = text;
  btn.style.background = color;
  setTimeout(() => { btn.style.background = ""; }, 1500);
}

export function showApiError(err: unknown, prefix: string = "Error"): void {
  const msg = err instanceof Error ? err.message : String(err);
  showToast(`${prefix}: ${msg}`, "error");
}

export interface FormModalOptions {
  id: string;
  title: string;
  body: TemplateResult;
  submitLabel: string;
  cancelLabel?: string;
  onSubmit: (e: Event, wrapper: HTMLElement) => void;
}

/** Mount a standard form modal into `#modal-root` with backdrop-click and close-button dismissal. */
export function openFormModal(opts: FormModalOptions): HTMLElement {
  const wrapper = document.createElement("div");
  ensureModalRoot().appendChild(wrapper);
  render(
    html`
      <div
        class="modal-bg"
        id=${opts.id}
        @click=${(e: Event) => {
          if (e.target === e.currentTarget) wrapper.remove();
        }}
      >
        <div class="modal">
          <div class="modal-header">
            <h2>${opts.title}</h2>
            <button
              type="button"
              class="close-btn"
              @click=${() => wrapper.remove()}
              aria-label="Close"
            >
              &times;
            </button>
          </div>
          <form
            @submit=${(e: Event) => {
              e.preventDefault();
              opts.onSubmit(e, wrapper);
            }}
          >
            <div class="modal-body">${opts.body}</div>
            <div class="modal-footer">
              <button type="button" @click=${() => wrapper.remove()}>
                ${opts.cancelLabel ?? "Cancel"}
              </button>
              <button type="submit" class="primary">${opts.submitLabel}</button>
            </div>
          </form>
        </div>
      </div>
    `,
    wrapper,
  );
  return wrapper;
}
