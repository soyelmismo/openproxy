import { showToast, type ToastType } from "../components/toast.js";

// lib/clipboard.ts — centralized clipboard write with an HTTP fallback.
//
// In secure contexts we use `navigator.clipboard.writeText`. On plain HTTP (e.g. LAN dashboard
// access) the modern API is unavailable or throws, so we fall back to a hidden `<textarea>` +
// `document.execCommand("copy")`. Throws on final failure so the caller can show a toast/modal.
export async function copyToClipboard(text: string): Promise<void> {
  if (typeof navigator !== "undefined" && navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
    try {
      await navigator.clipboard.writeText(text);
      return;
    } catch {
      // Fall through to the legacy fallback below.
    }
  }
  const ta: HTMLTextAreaElement = document.createElement("textarea");
  ta.value = text;
  ta.style.position = "fixed";
  ta.style.left = "-9999px";
  ta.setAttribute("readonly", "");
  document.body.appendChild(ta);
  ta.select();
  try {
    const ok: boolean = document.execCommand("copy");
    if (!ok) throw new Error("execCommand returned false");
  } finally {
    document.body.removeChild(ta);
  }
}

export interface CopyWithToastOpts {
  /** Message displayed on success (default: `"Copied"`). */
  successMessage?: string;
  /** Toast kind on success (default: `"info"`). */
  kind?: ToastType;
  /** Optional message displayed on failure (default: `"Copy failed — please copy manually"`). */
  errorMessage?: string;
}

/** Copy `text` using the centralized fallback chain and show a toast notification. */
export function copyWithToast(
  text: string,
  opts: CopyWithToastOpts | string = {},
): void {
  const resolved: CopyWithToastOpts = typeof opts === "string"
    ? { successMessage: opts }
    : opts;
  const successMessage = resolved.successMessage ?? "Copied";
  const kind = resolved.kind ?? "info";
  const errorMessage = resolved.errorMessage ?? "Copy failed — please copy manually";
  void copyToClipboard(text)
    .then(() => showToast(successMessage, kind))
    .catch(() => showToast(errorMessage, "error"));
}
