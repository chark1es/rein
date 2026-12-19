import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

import {
  APP_DOCUMENT_MESSAGE,
  APP_SANDBOX,
  appAllowAttribute,
  appContentSecurityPolicy,
  buildAppDocument,
} from "./document";

const NONE = { connect_domains: [], resource_domains: [], frame_domains: [], base_uri_domains: [] };

describe("the app's policy", () => {
  it("gives an app that declared nothing no network and no origin of its own", () => {
    const policy = appContentSecurityPolicy(NONE);
    expect(policy).toContain("default-src 'none'");
    expect(policy).toContain("connect-src 'none'");
    expect(policy).toContain("base-uri 'none'");
    expect(policy).toContain("form-action 'none'");
    expect(policy).toContain("object-src 'none'");
    expect(policy).not.toContain("'self'");
    expect(policy).not.toContain("https:");
    expect(policy).toMatch(/script-src 'unsafe-inline'(;|$)/);
  });

  it("allows exactly the declared origins and drops anything else", () => {
    const policy = appContentSecurityPolicy({
      connect_domains: ["https://api.example.com", "'unsafe-eval'", "https://x.test; script-src *"],
      resource_domains: ["https://cdn.example.com"],
      frame_domains: ["https://*.youtube.com"],
      base_uri_domains: [],
    });
    expect(policy).toContain("connect-src https://api.example.com;");
    expect(policy).toContain("script-src 'unsafe-inline' https://cdn.example.com;");
    expect(policy).toContain("img-src data: blob: https://cdn.example.com;");
    expect(policy).toContain("frame-src blob: https://*.youtube.com;");
    expect(policy).not.toContain("unsafe-eval");
    expect(policy).not.toContain("script-src *");
  });
});

describe("the app document", () => {
  it("puts our doctype, policy and bootstrap ahead of the app's bytes", () => {
    const html = buildAppDocument(
      '<!DOCTYPE html><meta http-equiv="Content-Security-Policy" content="default-src *"><p>app</p>',
      NONE,
      "dark",
      "proof-123",
    );
    expect(
      html.startsWith(
        '<!doctype html><meta http-equiv="Content-Security-Policy" content="default-src',
      ),
    ).toBe(true);
    const ours = html.indexOf("connect-src 'none'");
    const bootstrap = html.indexOf(APP_DOCUMENT_MESSAGE);
    const app = html.indexOf("<p>app</p>");
    expect(ours).toBeGreaterThan(0);
    expect(bootstrap).toBeGreaterThan(ours);
    expect(app).toBeGreaterThan(bootstrap);
    // The bootstrap hands the host a private port with this document's proof.
    expect(html).toContain("new MessageChannel()");
    expect(html).toContain('proof:"proof-123"');
    // The app's own doctype is dropped; its policy can only narrow ours.
    expect(html.match(/<!doctype/gi)).toHaveLength(1);
  });

  it("cannot be broken out of by a hostile prefix", () => {
    const html = buildAppDocument("<!--><script>evil()</script>", NONE, "light", "p");
    expect(html.indexOf("<script>evil()")).toBeGreaterThan(html.indexOf("Content-Security-Policy"));
    // A proof cannot close the bootstrap's script either.
    const odd = buildAppDocument("<p>x</p>", NONE, "light", "</script><script>evil()");
    expect(odd).not.toContain("</script><script>evil()");
  });
});

describe("the frame", () => {
  it("is sandboxed without the same origin, popups or top navigation", () => {
    const flags = APP_SANDBOX.split(" ");
    expect(flags).toContain("allow-scripts");
    expect(flags).not.toContain("allow-same-origin");
    expect(flags).not.toContain("allow-popups");
    expect(flags).not.toContain("allow-top-navigation");
  });

  it("asks for only the device features the app declared", () => {
    expect(appAllowAttribute(null)).toBe("");
    expect(
      appAllowAttribute({
        camera: false,
        microphone: true,
        geolocation: false,
        clipboard_write: true,
      }),
    ).toBe("microphone; clipboard-write");
  });

  it("renders with those attributes", () => {
    const source = readFileSync(new URL("./McpAppFrame.tsx", import.meta.url), "utf8");
    expect(source).toMatch(/sandbox=\{APP_SANDBOX\}/);
    expect(source).toMatch(/referrerPolicy="no-referrer"/);
    expect(source).toMatch(/allow=\{appAllowAttribute\(/);
  });
});

describe("its class names", () => {
  it("never reuse the app shell's `.q-app`, a full-height flex row", () => {
    for (const file of ["./McpAppFrame.tsx", "./McpAppSlot.tsx", "../../styles/mcpApps.css"]) {
      const source = readFileSync(new URL(file, import.meta.url), "utf8");
      expect(source, file).not.toMatch(/(^|[\s".])q-app(?![-\w])/m);
    }
  });
});

describe("the lazy boundary", () => {
  it("loads the frame only for a call that carries an app", () => {
    const slot = readFileSync(new URL("./McpAppSlot.tsx", import.meta.url), "utf8");
    // A retryable lazy import (ADR-222): a failed fetch never sticks.
    expect(slot).toMatch(/lazyChunk\(\(\) => import\("\.\/McpAppFrame"\)/);
    expect(slot).not.toMatch(/from "\.\/(McpAppFrame|bridge|document|api)"/);
    expect(slot).toMatch(/if \(!toolCall\.mcp_app\) return null;/);
  });
});
