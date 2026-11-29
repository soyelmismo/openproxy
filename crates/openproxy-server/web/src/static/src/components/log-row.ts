// components/log-row.ts — single row of the live-logs table (declarative, takes AttemptState).

import { html, nothing, type TemplateResult } from 'lit-html';
import { styleMap } from 'lit-html/directives/style-map.js';
import { formatRequestAge, parseRequestTime, requestGrayscale } from '../lib/request-age.js';
import { formatContext, formatAudioDuration, formatUsageCost } from "../lib/format.js";
import { getStageLabel } from "../lib/constants.js";
import { icons, endpointIcon } from "../lib/icons.js";
import type { AttemptState } from "../state/live-logs-store.js";

function renderLogPhaseHtml(attempt: AttemptState, age: TemplateResult | typeof nothing): TemplateResult {
  const phase = attempt.stage || "started";
  const label = getStageLabel(phase);
  const cls = `log-phase log-phase--${phase}`;
  
  let sublabel = "";
  if (attempt.terminal) {
    sublabel = attempt.row ? `total ${attempt.elapsedMsAtEvent}ms` : `${attempt.elapsedMsAtEvent}ms`;
  } else {
    const liveMs = attempt.elapsedMsAtEvent;
    const displayMs = liveMs;
    
    if (phase === "streaming" && attempt.ttftMs != null) {
      sublabel = `ttft ${attempt.ttftMs}ms`;
    } else if ((phase === "waiting_ttft" || phase === "streaming") && attempt.connectMs != null) {
      sublabel = `connect ${attempt.connectMs}ms`;
    } else {
      sublabel = `${displayMs}ms`;
    }
  }

  return html`<span class="${cls}" title="${label} (${sublabel})"><span class="log-phase-label">${label}${age}</span><span class="log-phase-sub">${sublabel}</span></span>`;
}

function buildLogRowCells(
  attempt: AttemptState,
  visibleColumns: Set<string> | null,
  age: TemplateResult,
  statusClass: string
): TemplateResult[] {
  const cells: TemplateResult[] = [];
  const has = (k: string): boolean => !visibleColumns || visibleColumns.has(k);
  const row = attempt.row;

  if (has("time") && !has("phase")) {
    cells.push(html`<span class="log-time">${age}</span>`);
  }

  if (has("phase")) {
    cells.push(renderLogPhaseHtml(attempt, has("time") ? age : nothing));
  }

  if (has("type")) {
    const rawKind = (attempt.endpointKind || row?.endpoint_kind || "chat").toLowerCase();
    const path = rawKind === "audio"
      ? "/v1/audio/transcriptions"
      : rawKind === "image"
      ? "/v1/images/generations"
      : rawKind === "embedding"
      ? "/v1/embeddings"
      : rawKind === "video"
      ? "/v1/video/generations"
      : rawKind === "systemone" || rawKind === "decision"
      ? "/v1/systemone"
      : "/v1/chat/completions";
    const pii = row?.pii_redacted;
    cells.push(html`<span class="log-type" title="Endpoint: POST ${path} (${rawKind})"><span class="log-type-tag log-type-tag--${rawKind}" title="${rawKind}">${endpointIcon(rawKind)}</span>${pii ? html`<span class="log-type-tag log-type-tag--pii" title="PII Redacted: ${pii}">${icons.eye()}</span>` : ""}</span>`);
  }
  
  if (has("client")) {
    const isSkipped = attempt.stage === "predict_skipped" || attempt.terminalKind === "predict_skipped";
    const isWinner = isSkipped ? false : (row ? row.client_response : (attempt.terminalKind ? attempt.terminalKind === "completed" : true));
    if (isWinner) {
      cells.push(html`<span class="log-client log-client--winner" title="Response delivered to client (winning attempt)"><svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><path d="M3 8.5l3.5 3.5L13 5.5" stroke="currentColor" stroke-width="2" fill="none" stroke-linecap="round" stroke-linejoin="round"/></svg></span>`);
    } else {
      cells.push(html`<span class="log-client log-client--internal" title="Intermediate retry or skipped attempt (not returned to client)"><svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><circle cx="8" cy="8" r="5.5" stroke="currentColor" stroke-width="1.5" fill="none" stroke-dasharray="3 2"/></svg></span>`);
    }
  }
  
  if (has("status")) {
    const isSkipped = attempt.stage === "predict_skipped" || attempt.terminalKind === "predict_skipped";
    const statusText = isSkipped ? "skip" : (attempt.statusCode != null && attempt.statusCode > 0 ? String(attempt.statusCode) : "—");
    cells.push(html`<span class="log-status ${isSkipped ? "log-status--skipped" : ""}"><span class="status-pill ${statusClass}">${statusText}</span></span>`);
  }
  
  if (has("provider")) {
    cells.push(html`<span class="log-provider">${attempt.providerId || ""}</span>`);
  }
  
  if (has("model")) {
    cells.push(html`<span class="log-model">${attempt.upstreamModelId || ""}</span>`);
  }
  
  if (has("tokens")) {
    if (row && row.endpoint_kind === "audio") {
      // STT has no token counts: the billable quantity is the audio duration.
      const dur = formatAudioDuration(row.audio_ms);
      const title = row.audio_ms != null
        ? `Audio duration ${dur} (transcription is billed per hour of audio, not per token)`
        : "Audio duration not reported by the container header or upstream";
      cells.push(html`<span class="log-tokens" title="${title}">${icons.audio ? icons.audio() : ""}${dur}</span>`);
    } else if (row) {
      const ptEst = row.prompt_tokens_estimated ? "≈" : "";
      const ctEst = row.completion_tokens_estimated ? "≈" : "";
      // The cell rounds to `k`; the tooltip keeps the exact counts so a billing
      // question can always be answered to the token.
      const exact = `Prompt ${row.prompt_tokens ?? 0}${row.prompt_tokens_estimated ? " (estimated)" : ""} · `
        + `Completion ${row.completion_tokens ?? 0}${row.completion_tokens_estimated ? " (estimated)" : ""}`;
      const title = (row.prompt_tokens_estimated || row.completion_tokens_estimated)
        ? `${exact} — tokens marked ≈ are estimated (upstream didn't report usage)`
        : `${exact} — tokens reported by upstream`;
      cells.push(html`<span class="log-tokens" title="${title}">${ptEst}${formatContext(row.prompt_tokens)}${icons.arrowDown()} ${ctEst}${formatContext(row.completion_tokens)}${icons.arrowUp()}</span>`);
    } else {
      cells.push(html`<span class="log-tokens">—</span>`);
    }
  }
  
  if (has("latency")) {
    cells.push(html`<span class="log-latency">${attempt.elapsedMsAtEvent}ms</span>`);
  }
  
  if (has("cost")) {
    if (row) {
      const audioNote = row.endpoint_kind === "audio" && row.audio_ms != null
        ? ` · ${formatAudioDuration(row.audio_ms)} de audio`
        : "";
      cells.push(html`<span class="log-cost" title="Cost: ${formatUsageCost(row.cost_usd, true)}${audioNote}">${formatUsageCost(row.cost_usd)}</span>`);
    } else {
      cells.push(html`<span class="log-cost">—</span>`);
    }
  }
  
  if (has("cache")) {
    if (row && row.cached_tokens != null && row.cached_tokens > 0) {
      const promptTokens = row.prompt_tokens ?? 0;
      const pctVal = promptTokens > 0 ? Math.min(100, (row.cached_tokens / promptTokens) * 100) : 0;
      const pctStr = pctVal > 0 && pctVal < 1 ? pctVal.toFixed(1) : Math.round(pctVal).toString();
      cells.push(html`<span class="log-cache" style="color: var(--color-success);" title="${formatContext(row.cached_tokens)} / ${formatContext(promptTokens)} tokens cached by upstream API (${pctVal.toFixed(1)}%)">${icons.target()} ${pctStr}%</span>`);
    } else {
      cells.push(html`<span class="log-cache">—</span>`);
    }
  }
  
  if (has("compression")) {
    const savings = row ? row.compression_savings_pct : null;
    if (savings != null && savings > 0) {
      const pct = savings < 1 ? savings.toFixed(2) : Math.round(savings).toString();
      const tech = row ? row.compression_techniques : "";
      cells.push(html`<span class="log-compression" style="background: rgba(34, 197, 94, 0.1); padding: 2px 6px; border-radius: 4px; font-weight: 500;" title="Local Compression: ${pct}% savings (BPE cl100k_base) — ${tech}">${icons.lightning()} ${pct}%</span>`);
    } else {
      cells.push(html`<span class="log-compression log-compression--none" title="No compression applied (or mode is Off)">—</span>`);
    }
  }
  
  return cells;
}

function buildMobileCardView(
  attempt: AttemptState,
  isPredictSkipped: boolean,
  statusClass: string,
  age: TemplateResult
): TemplateResult {
  const row = attempt.row;
  const statusText = isPredictSkipped
    ? "skip"
    : (attempt.statusCode != null && attempt.statusCode > 0 ? String(attempt.statusCode) : "—");

  const rawKind = (attempt.endpointKind || row?.endpoint_kind || "chat").toLowerCase();
  
  let tokensTitle = "";
  let tokensText = "—";
  if (row && row.endpoint_kind === "audio") {
    tokensText = formatAudioDuration(row.audio_ms);
  } else if (row) {
    const ptEst = row.prompt_tokens_estimated ? "≈" : "";
    const ctEst = row.completion_tokens_estimated ? "≈" : "";
    const pt = row.prompt_tokens != null ? `${ptEst}${formatContext(row.prompt_tokens)}↓` : "—↓";
    const ct = row.completion_tokens != null ? `${ctEst}${formatContext(row.completion_tokens)}↑` : "—↑";
    tokensText = `${pt} ${ct}`;
    tokensTitle = `Prompt ${row.prompt_tokens ?? 0}${row.prompt_tokens_estimated ? " (estimated)" : ""} · `
      + `Completion ${row.completion_tokens ?? 0}${row.completion_tokens_estimated ? " (estimated)" : ""}`;
  }

  const latencyText = `${attempt.elapsedMsAtEvent}ms`;

  const modelProv = `${attempt.providerId ? `${attempt.providerId} / ` : ""}${attempt.upstreamModelId || "—"}`;

  let extraBadge: TemplateResult | null = null;
  if (row && row.cached_tokens != null && row.cached_tokens > 0) {
    const promptTokens = row.prompt_tokens ?? 0;
    const pctVal = promptTokens > 0 ? Math.min(100, (row.cached_tokens / promptTokens) * 100) : 0;
    const pctStr = pctVal > 0 && pctVal < 1 ? pctVal.toFixed(1) : Math.round(pctVal).toString();
    extraBadge = html`<span class="log-cache" style="color: var(--color-success)" title="${formatContext(row.cached_tokens)} / ${formatContext(promptTokens)} tokens cached (${pctVal.toFixed(1)}%)">${icons.target()} ${pctStr}%</span>`;
  } else if (row && row.compression_savings_pct != null && row.compression_savings_pct > 0) {
    const pct = row.compression_savings_pct < 1 ? row.compression_savings_pct.toFixed(2) : Math.round(row.compression_savings_pct).toString();
    extraBadge = html`<span class="log-compression" style="color: var(--color-success)">${icons.lightning()} ${pct}%</span>`;
  } else if (row) {
    extraBadge = html`<span class="log-cost" title="Cost: ${formatUsageCost(row.cost_usd, true)}">${formatUsageCost(row.cost_usd)}</span>`;
  }

  const pii = row?.pii_redacted;

  return html`
    <div class="m-card-view">
      <div class="m-line-1">
        <div class="m-line-left">
          <span class="log-status-badge status-pill ${statusClass}">${statusText}</span>
          <span class="log-type-tag log-type-tag--${rawKind}" title="${rawKind}">${endpointIcon(rawKind)}</span>
          ${pii ? html`<span class="log-type-tag log-type-tag--pii" title="PII Redacted: ${pii}">${icons.eye()}</span>` : ""}
          <span class="log-time-short">${age}</span>
        </div>
        <div class="m-line-right">
          <span class="log-tokens-tag" title="${tokensTitle}">${tokensText}</span>
          <span class="log-latency-tag">${latencyText}</span>
        </div>
      </div>
      <div class="m-line-2">
        <div class="m-line-left">
          <span class="log-model-prov" title="${modelProv}">${modelProv}</span>
        </div>
        <div class="m-line-right">
          ${extraBadge}
        </div>
      </div>
    </div>
  `;
}

export function renderLogRowHtml(
  attempt: AttemptState,
  visibleColumns: Set<string> | null,
  nowMs: number
): TemplateResult {
  if (!attempt.terminal) {
    attempt.elapsedMsAtEvent = Math.max(0, nowMs - attempt.startedAtMs);
  }

  const isPredictSkipped = attempt.stage === "predict_skipped" || attempt.terminalKind === "predict_skipped";
  const processing = !attempt.terminal && !isPredictSkipped;
  const isErrorState = !isPredictSkipped && ((attempt.statusCode != null && attempt.statusCode >= 400) || !!attempt.error || attempt.stage === "failed" || attempt.stage === "cancelled");
  const statusErr = !processing && isErrorState;
  const streaming = !attempt.terminal && !isErrorState && !isPredictSkipped && (attempt.row ? (!!attempt.row.is_streaming && !attempt.row.stream_complete) : (attempt.stage === "streaming"));
  
  const cls = [
    "log-row",
    isPredictSkipped ? "predict-skipped" : (processing ? "processing" : (statusErr ? "error" : "ok")),
    (attempt.row?.race_lost || attempt.stage === "cancelled") ? "loser" : "",
    streaming ? "streaming" : "",
  ].filter(Boolean).join(" ");
  
  const recordedAt = parseRequestTime(attempt.row?.created_at ?? "");
  const fallbackAt = attempt.terminal ? (attempt.updatedAtMs || attempt.startedAtMs) : attempt.startedAtMs;
  const timestamp = Number.isFinite(recordedAt) ? recordedAt : fallbackAt || NaN;
  const ageMs = nowMs - timestamp;
  const iso = Number.isFinite(timestamp) ? new Date(timestamp).toISOString() : nothing;
  const age = html`<time class="log-request-age" datetime=${iso} title=${iso}>${formatRequestAge(ageMs)}</time>`;
  const tint = styleMap({ "--request-grayscale": processing ? "0%" : requestGrayscale(ageMs) });
  const statusClass = isPredictSkipped ? "skipped" : processing ? "" : statusErr ? "err" : "ok";
  const cells = buildLogRowCells(attempt, visibleColumns, age, statusClass);
  const mobileCard = buildMobileCardView(attempt, isPredictSkipped, statusClass, age);
  
  const dataId = attempt.rowId || "";
  const dataAttemptKey = attempt.attemptKey || "";
  
  return html`<button class="${cls}" style=${tint} data-id=${dataId} data-attempt-key=${dataAttemptKey} data-request-id=${attempt.requestId || ""} data-trace-id=${attempt.traceId || ""} aria-label="Open usage detail"><div class="desktop-cells">${cells}</div>${mobileCard}</button>`;
}