/**
 * The document an MCP App runs in, and the frame around it (ADR-149).
 *
 * The frame is `sandbox="allow-scripts allow-forms"` with no
 * `allow-same-origin`: the app gets an opaque origin, so it cannot read rein,
 * its storage or its cookies, and no `allow-popups` or top navigation. The
 * document starts with a trusted prefix: our doctype, a CSP that allows only
 * the origins the app declared (no network at all when it declared none),
 * and a small script that tells the host the app started and when it leaves
 * its page. The app's own HTML follows; its leading doctype is dropped.
 *
 * In the desktop and phone shells the document is served from the
 * `rein-preview` origin, whose header policy (`connect-src https:` and so on)
 * applies too: a policy can only narrow another.
 */
import type { McpAppCsp, McpAppPermissions } from "@/gen";

export const APP_SANDBOX = "allow-scripts allow-forms";

/** Messages the trusted bootstrap sends; the app cannot be them, only fake them. */
export const APP_BOOTED = "rein:mcp-app-booted";
export const APP_LEAVING = "rein:mcp-app-leaving";

/** Only scheme-qualified origins, as the daemon already filtered them. */
const ORIGIN = /^(?:https?|wss?):\/\/(?:\*\.)?[a-z0-9-]+(?:\.[a-z0-9-]+)*(?::\d{1,5})?$/i;

function origins(list: readonly string[] | undefined): string[] {
  return (list ?? []).filter((origin) => ORIGIN.test(origin)).slice(0, 32);
}

/**
 * The app's policy. Undeclared origins, `'self'` included, are blocked: the
 * frame's own origin is rein's preview origin, which must not answer an app.
 */
export function appContentSecurityPolicy(csp: McpAppCsp | null | undefined): string {
  const resources = origins(csp?.resource_domains).join(" ");
  const connect = origins(csp?.connect_domains);
  const frames = origins(csp?.frame_domains).join(" ");
  const base = origins(csp?.base_uri_domains);
  const join = (...parts: string[]) => parts.filter(Boolean).join(" ");
  return [
    "default-src 'none'",
    join("script-src 'unsafe-inline'", resources),
    join("style-src 'unsafe-inline'", resources),
    join("img-src data: blob:", resources),
    join("font-src data:", resources),
    join("media-src data: blob:", resources),
    `connect-src ${connect.length > 0 ? connect.join(" ") : "'none'"}`,
    join("frame-src blob:", frames),
    "object-src 'none'",
    `base-uri ${base.length > 0 ? base.join(" ") : "'none'"}`,
    "form-action 'none'",
  ].join("; ");
}

function escapeAttribute(value: string): string {
  return value.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;");
}

/**
 * The trusted script that runs before the app. It sets the colour scheme the
 * app first paints with, reports that scripts run (a WebView that blocks
 * inline scripts never sends it), and reports leaving the page: a page the
 * app navigates to must not inherit the bridge.
 */
function bootstrap(theme: "light" | "dark"): string {
  return `<script>(function(){var parent=window.parent,post=parent.postMessage.bind(parent),on=window.addEventListener.bind(window);try{var meta=document.createElement("meta");meta.name="color-scheme";meta.content=${JSON.stringify(theme)};document.head.appendChild(meta);}catch(e){}post({type:${JSON.stringify(APP_BOOTED)}},"*");on("pagehide",function(){post({type:${JSON.stringify(APP_LEAVING)}},"*");},true);})();</script>`;
}

/** Removes one leading doctype (behind whitespace only), if there is one. */
function stripLeadingDoctype(html: string): string {
  const match = /^﻿?\s*<!doctype\b[^>]*>/i.exec(html);
  return match ? html.slice(match[0].length) : html;
}

/**
 * The full document: the trusted prefix, then the app. Nothing scans the
 * app's HTML for where its head ends, so it cannot put bytes ahead of the
 * policy.
 */
export function buildAppDocument(
  html: string,
  csp: McpAppCsp | null | undefined,
  theme: "light" | "dark",
): string {
  const policy = `<meta http-equiv="Content-Security-Policy" content="${escapeAttribute(
    appContentSecurityPolicy(csp),
  )}">`;
  return `<!doctype html>${policy}${bootstrap(theme)}${stripLeadingDoctype(html)}`;
}

/** The `allow` attribute for the device features the app asked for. */
export function appAllowAttribute(permissions: McpAppPermissions | null | undefined): string {
  const features: string[] = [];
  if (permissions?.camera) features.push("camera");
  if (permissions?.microphone) features.push("microphone");
  if (permissions?.geolocation) features.push("geolocation");
  if (permissions?.clipboard_write) features.push("clipboard-write");
  return features.join("; ");
}
