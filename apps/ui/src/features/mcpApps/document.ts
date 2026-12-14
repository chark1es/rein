/**
 * The document an MCP App runs in, and the frame around it (ADR-149).
 *
 * The frame is `sandbox="allow-scripts allow-forms"` with no
 * `allow-same-origin`: the app gets an opaque origin, so it cannot read rein,
 * its storage or its cookies, and no `allow-popups` or top navigation. The
 * document starts with a trusted prefix: our doctype, a CSP that allows only
 * the origins the app declared (no network at all when it declared none),
 * and a bootstrap script that binds the bridge to this one document (see
 * `documentLink.ts`). The app's own HTML follows; its leading doctype is
 * dropped.
 *
 * In the desktop and phone shells the document is served from the
 * `rein-preview` origin as an `mcp-app` document, whose header policy is wide
 * enough for anything this prefix's policy may allow, so the app's declared
 * origins decide there as they do on the web.
 */
import type { McpAppCsp, McpAppPermissions } from "@/gen";

export const APP_SANDBOX = "allow-scripts allow-forms";

/** The trusted bootstrap's first message: it carries the document's port. */
export const APP_DOCUMENT_MESSAGE = "rein:mcp-app-document";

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
 * The trusted script that runs before the app (after T3 Code's
 * `injectMcpAppDocumentBootstrap`).
 *
 * The frame's window outlives its document: a page the app navigates to, or a
 * document it writes over itself, keeps the same window. So the host never
 * answers the window. This script makes a private `MessageChannel`, hands one
 * end to the host with the `proof` only this document knows (it removes
 * itself before the app runs), and:
 * - forwards the host's replies to the app as `message` events from the
 *   parent, as the MCP Apps SDK expects;
 * - answers the host's liveness probe only while this document is still the
 *   one in the frame (`document.open()` drops document listeners even when
 *   the Document object survives, which the check event detects);
 * - closes the port when the page goes away.
 * It also sets the colour scheme the app first paints with.
 */
function bootstrap(theme: "light" | "dark", proof: string): string {
  const safe = (value: string) => JSON.stringify(value).replace(/</g, "\\u003c");
  return `<script>(function(){
var host=window.parent,channel=new MessageChannel(),port=channel.port1,live=true;
var post=port.postMessage.bind(port),close=port.close.bind(port);
var check=new Event("rein-mcp-app-document-check"),confirmed=false;
var checkDocument=document.dispatchEvent.bind(document);
var dispatch=window.dispatchEvent.bind(window);
document.addEventListener(check.type,function(event){if(event===check)confirmed=true;},true);
try{var meta=document.createElement("meta");meta.name="color-scheme";meta.content=${safe(theme)};(document.head||document.documentElement).appendChild(meta);}catch(e){}
if(document.currentScript)document.currentScript.remove();
function stop(){if(!live)return;live=false;post({closed:true});close();}
window.addEventListener("pagehide",function(event){if(event.isTrusted)stop();},true);
port.onmessage=function(event){
var data=event.data;
if(!live||!data)return;
confirmed=false;
checkDocument(check);
if(!confirmed){stop();return;}
if("alive" in data)post({alive:data.alive});
else dispatch(new MessageEvent("message",{data:data.message,origin:data.origin,source:host}));
};
host.postMessage({type:${safe(APP_DOCUMENT_MESSAGE)},proof:${safe(proof)}},"*",[channel.port2]);
})();</script>`;
}

/** A fresh secret for one document's bootstrap. */
export function newDocumentProof(): string {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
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
  proof: string,
): string {
  const policy = `<meta http-equiv="Content-Security-Policy" content="${escapeAttribute(
    appContentSecurityPolicy(csp),
  )}">`;
  return `<!doctype html>${policy}${bootstrap(theme, proof)}${stripLeadingDoctype(html)}`;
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
