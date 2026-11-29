import { html, type TemplateResult } from "lit-html";
import { formatJson } from "./json-prune.js";

function record(value: unknown): Record<string, unknown> | null {
  return value != null && typeof value === "object" && !Array.isArray(value)
    ? value as Record<string, unknown> : null;
}

export function isSystemOneRequest(body: Record<string, unknown>, endpointKind?: string): boolean {
  return Object.hasOwn(body, "questions") && (Object.hasOwn(body, "state")
    || endpointKind === "systemone" || endpointKind === "decision");
}

export function isSystemOneResponse(body: unknown): body is Record<string, unknown> {
  const value = record(body);
  return value != null && record(value["answers"]) != null;
}

/** A readable field tree for structured state and additional provider fields. */
function valueView(value: unknown, depth = 0): TemplateResult {
  if (typeof value === "string") {
    return value === "" ? html`<span class="muted">Empty text</span>` : html`<div class="decision-log-text">${value}</div>`;
  }
  const obj = record(value);
  if (Array.isArray(value) || obj != null) {
    if (depth >= 4) return html`<pre class="decision-log-text">${formatJson(value)}</pre>`;
    if (Array.isArray(value)) {
      return value.length ? html`<ol class="decision-log-list">${value.map(item => html`<li>${valueView(item, depth + 1)}</li>`)}</ol>`
        : html`<span class="muted">Empty list</span>`;
    }
    const entries = Object.entries(obj ?? {});
    return entries.length ? fields(entries, depth + 1) : html`<span class="muted">Empty object</span>`;
  }
  return html`<code>${String(value)}</code>`;
}

function fields(entries: [string, unknown][], depth = 0): TemplateResult {
  return html`<dl class="decision-log-fields">${entries.map(([key, value]) => html`
    <div><dt>${key}</dt><dd>${valueView(value, depth)}</dd></div>
  `)}</dl>`;
}

function extraFields(body: Record<string, unknown>, known: string[]): TemplateResult | null {
  const extra = Object.entries(body).filter(([key]) => !known.includes(key));
  return extra.length ? html`<details class="decision-log-extra">
    <summary>Additional fields (${extra.length})</summary>${fields(extra)}
  </details>` : null;
}

function card(title: string, type: string | null, content: TemplateResult): TemplateResult {
  return html`<article class="decision-log-card">
    <header><h5>${title}</h5>${type != null ? html`<span class="log-type-tag decision-log-type">${type}</span>` : null}</header>
    ${content}
  </article>`;
}

function criteriaView(type: string, criteria: unknown, shorthand: boolean): TemplateResult {
  const obj = record(criteria);
  if (type === "choice" && obj != null) return fields(Object.entries(obj));
  if (type === "noul" && obj != null) {
    return fields(Object.entries(obj).map(([key, value]) => [
      key === "true" || key === "true_description" ? "True" : key === "false" || key === "false_description" ? "False" : key,
      value,
    ]));
  }
  if (type === "choice" && shorthand && Array.isArray(criteria)) {
    return html`<ul class="decision-log-list">${criteria.map(option => html`<li>${valueView(option)}</li>`)}</ul>`;
  }
  return valueView(criteria);
}

function questionCard(id: string, value: unknown): TemplateResult {
  const question = record(value);
  if (question == null) return card(id, null, valueView(value));
  const type = typeof question["type"] === "string" ? question["type"] : "choice";
  const criteria = question["criteria"] ?? question["options"];
  const shorthand = question["criteria"] == null && question["options"] != null;
  return card(id, type, html`
    ${question["instructions"] != null && question["instructions"] !== "" ? html`
      <div><h6>Instructions</h6>${valueView(question["instructions"])}</div>` : null}
    ${criteria != null ? html`<div>
      <h6>${type === "choice" ? "Options" : type === "score" ? "Ordered criteria" : "Criteria"}</h6>
      ${criteriaView(type, criteria, shorthand)}
    </div>` : null}
    ${extraFields(question, ["type", "instructions", shorthand ? "options" : "criteria"])}
  `);
}

function raw(title: string, body: unknown): TemplateResult {
  return html`<details class="log-detail-collapsible decision-log-raw">
    <summary>${title}</summary>
    <pre class="json-viewer log-detail-collapsible-body">${formatJson(body)}</pre>
  </details>`;
}

export function renderSystemOneRequest(body: Record<string, unknown>): TemplateResult {
  const questions = record(body["questions"]);
  const entries = Object.entries(questions ?? {});
  return html`<div class="decision-log">
    ${body["model"] != null ? card("Requested model", null, valueView(body["model"])) : null}
    ${Object.hasOwn(body, "state") ? card("State", null, valueView(body["state"])) : null}
    <h5 class="decision-log-heading">Questions (${entries.length})</h5>
    ${questions == null ? card("Recorded questions", null, valueView(body["questions"]))
      : entries.length ? entries.map(([id, value]) => questionCard(id, value))
        : html`<p class="muted">No questions in request.</p>`}
    ${extraFields(body, ["model", "state", "questions"])}
    ${raw("Raw request body", body)}
  </div>`;
}

const percent = new Intl.NumberFormat(undefined, { style: "percent", maximumFractionDigits: 2 });

function fraction(label: string, value: unknown): TemplateResult {
  const valid = typeof value === "number" && value >= 0 && value <= 1;
  return html`<div class="decision-log-fraction">
    <div class="decision-log-fraction-label"><span>${label}</span><strong>${valid ? percent.format(value) : valueView(value)}</strong></div>
    ${valid ? html`<div class="quota-bar-track" role="meter" aria-label=${label}
      aria-valuemin="0" aria-valuemax="1" aria-valuenow=${value} aria-valuetext=${percent.format(value)}>
      <div class="quota-bar-fill" style="width: ${value * 100}%"></div>
    </div>` : null}
  </div>`;
}

function answerCard(id: string, value: unknown): TemplateResult {
  const answer = record(value);
  if (answer == null) return card(id, null, valueView(value));
  const probabilities = record(answer["probabilities"]);
  const legend = record(answer["legend"]);
  const type = typeof answer["type"] === "string" ? answer["type"]
    : answer["score"] != null ? "score" : answer["noul"] != null ? "noul" : answer["choice"] != null ? "choice" : null;
  const results: [string, unknown][] = [
    ["Selected option", answer["choice"]], ["Score", answer["score"]], ["Noul", answer["noul"]], ["Response", answer["response"]],
  ];
  return card(id, type, html`
    <dl class="decision-log-fields decision-log-results">
      ${results.filter(([, result]) => result != null).map(([label, result]) => html`
        <div><dt>${label}</dt><dd>${valueView(result)}</dd></div>`)}
    </dl>
    ${answer["confidence"] != null ? fraction("Confidence", answer["confidence"]) : null}
    ${answer["probabilities"] != null ? html`<div class="decision-log-group"><h6>Probabilities</h6>
      ${probabilities != null && Object.keys(probabilities).length
        ? Object.entries(probabilities).map(([option, probability]) => fraction(option, probability))
        : valueView(answer["probabilities"])}
    </div>` : null}
    ${answer["legend"] != null ? html`<div><h6>Legend</h6>
      ${legend != null && Object.keys(legend).length ? fields(Object.entries(legend)) : valueView(answer["legend"])}
    </div>` : null}
    ${extraFields(answer, ["type", "choice", "score", "noul", "response", "confidence", "probabilities", "legend"])}
  `);
}

function usageView(value: unknown): TemplateResult {
  const usage = record(value);
  if (usage == null || !Object.keys(usage).length) return valueView(value);
  const labels = new Map([["input_tokens", "Input tokens"], ["output_tokens", "Output tokens"], ["total_tokens", "Total tokens"]]);
  return fields(Object.entries(usage).map(([key, count]) => [labels.get(key) ?? key, count]));
}

export function renderSystemOneResponse(body: Record<string, unknown>): TemplateResult {
  const entries = Object.entries(record(body["answers"]) ?? {});
  return html`<div class="decision-log">
    ${body["model"] != null ? card("Response model", null, valueView(body["model"])) : null}
    <h5 class="decision-log-heading">Answers (${entries.length})</h5>
    ${entries.length ? entries.map(([id, value]) => answerCard(id, value))
      : html`<p class="muted">No answers in response.</p>`}
    ${body["usage"] != null ? card("Token usage", null, usageView(body["usage"])) : null}
    ${extraFields(body, ["model", "answers", "usage"])}
    ${raw("Raw response", body)}
  </div>`;
}
