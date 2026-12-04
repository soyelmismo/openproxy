// handlers/proxy-handlers.test.ts — unit tests for buildCustomProxyBodyFromForm(),
// the pure form→JSON builder extracted from `createCustomProxy`.
// `country_code` semantics under test: blank → `null` (significant, since "" would deserialize as
// Some("")) and lowercased → uppercased (ISO-3166 alpha-2 is canonically upper).

import { describe, it, expect, beforeEach } from "vitest";
import { buildCustomProxyBodyFromForm, validateProxyPoolLimit } from "./proxy-handlers.js";

function makeProxyForm(fields: {
  host?: string;
  port?: string;
  type?: string;
  countryCode?: string;
} = {}): HTMLFormElement {
  const form = document.createElement("form");
  document.body.appendChild(form);

  const input = (name: string, value: string, type = "text"): void => {
    const i = document.createElement("input");
    i.name = name;
    i.type = type;
    i.value = value;
    form.appendChild(i);
  };
  const sel = (name: string, value: string): void => {
    const s = document.createElement("select");
    s.name = name;
    const opt = document.createElement("option");
    opt.value = value;
    s.appendChild(opt);
    s.value = value;
    form.appendChild(s);
  };
  input("host", fields.host ?? "");
  input("port", fields.port ?? "8080", "number");
  sel("type", fields.type ?? "http");
  if (fields.countryCode !== undefined) input("country_code", fields.countryCode);
  return form;
}

describe("buildCustomProxyBodyFromForm", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
  });

  it("returns a fully-populated body for a typical custom-proxy submission", () => {
    const form = makeProxyForm({
      host: "1.2.3.4",
      port: "8080",
      type: "http",
      countryCode: "US",
    });
    expect(buildCustomProxyBodyFromForm(form)).toEqual({
      host: "1.2.3.4",
      port: 8080,
      type: "http",
      country_code: "US",
    });
  });

  it("uppercases a lowercase country code", () => {
    const form = makeProxyForm({ countryCode: "de" });
    expect(buildCustomProxyBodyFromForm(form).country_code).toBe("DE");
  });

  it("encodes blank country_code as null (not empty string)", () => {
    const form = makeProxyForm({ countryCode: "" });
    expect(buildCustomProxyBodyFromForm(form).country_code).toBeNull();
  });

  it("omits the country_code key entirely when the input is missing from the DOM", () => {
    const form = makeProxyForm();
    expect(buildCustomProxyBodyFromForm(form).country_code).toBeNull();
  });

  it("defaults the proxy type to 'http' when missing", () => {
    const minimal = document.createElement("form");
    document.body.appendChild(minimal);
    const host = document.createElement("input"); host.name = "host"; host.value = "x"; minimal.appendChild(host);
    const port = document.createElement("input"); port.name = "port"; port.value = "8080"; port.type = "number"; minimal.appendChild(port);
    expect(buildCustomProxyBodyFromForm(minimal).type).toBe("http");
  });

  it("parses port as a number (not a string)", () => {
    const form = makeProxyForm({ port: "3128" });
    expect(buildCustomProxyBodyFromForm(form).port).toBe(3128);
  });
});
describe("validateProxyPoolLimit", () => {
  it("accepts integers in [100, 1000000] and rejects out-of-range or decimals", () => {
    expect(validateProxyPoolLimit("100")).toBe(100);
    expect(validateProxyPoolLimit("50000")).toBe(50000);
    expect(validateProxyPoolLimit(1_000_000)).toBe(1_000_000);
    expect(validateProxyPoolLimit("99")).toBeNull();
    expect(validateProxyPoolLimit("1000001")).toBeNull();
    expect(validateProxyPoolLimit("5000.5")).toBeNull();
    expect(validateProxyPoolLimit("abc")).toBeNull();
  });
});
