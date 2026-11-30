import { describe, expect, it } from "vitest";
import { safeHttpUrl, safeOAuthUrl } from "./url.js";

describe("safeHttpUrl", () => {
  it("accepts http and https URLs and trims surrounding whitespace", () => {
    expect(safeHttpUrl("https://example.com/path?a=1#h")).toBe("https://example.com/path?a=1#h");
    expect(safeHttpUrl("  http://example.com/img.png  ")).toBe("http://example.com/img.png");
  });

  it("rejects javascript, data, vbscript, file, and relative URLs", () => {
    expect(safeHttpUrl("javascript:alert(1)")).toBeNull();
    expect(safeHttpUrl("  JaVaScRiPt:alert(1)")).toBeNull();
    expect(safeHttpUrl("java\tscript:alert(1)")).toBeNull();
    expect(safeHttpUrl("\u0001javascript:alert(1)")).toBeNull();
    expect(safeHttpUrl("data:text/html,<script>alert(1)</script>")).toBeNull();
    expect(safeHttpUrl("vbscript:msgbox(1)")).toBeNull();
    expect(safeHttpUrl("file:///etc/passwd")).toBeNull();
    expect(safeHttpUrl("/admin/api/keys")).toBeNull();
    expect(safeHttpUrl("")).toBeNull();
    expect(safeHttpUrl(null)).toBeNull();
  });
});

describe("safeOAuthUrl", () => {
  it("accepts https URLs for any host", () => {
    expect(safeOAuthUrl("https://auth.example.com/oauth/authorize")).toBe(
      "https://auth.example.com/oauth/authorize",
    );
  });

  it("accepts http URLs only for loopback hosts", () => {
    expect(safeOAuthUrl("http://localhost:18432/auth")).toBe("http://localhost:18432/auth");
    expect(safeOAuthUrl("http://127.0.0.1:8080/oauth")).toBe("http://127.0.0.1:8080/oauth");
    expect(safeOAuthUrl("http://[::1]:8080/oauth")).toBe("http://[::1]:8080/oauth");
  });

  it("rejects non-loopback http URLs and dangerous schemes", () => {
    expect(safeOAuthUrl("http://auth.example.com/oauth")).toBeNull();
    expect(safeOAuthUrl("http://localhost.evil.com/oauth")).toBeNull();
    expect(safeOAuthUrl("http://127.0.0.1@evil.com/oauth")).toBeNull();
    expect(safeOAuthUrl("javascript:alert(1)")).toBeNull();
    expect(safeOAuthUrl("java\tscript:alert(1)")).toBeNull();
    expect(safeOAuthUrl("data:text/html,hi")).toBeNull();
    expect(safeOAuthUrl("")).toBeNull();
    expect(safeOAuthUrl(undefined)).toBeNull();
  });
});
