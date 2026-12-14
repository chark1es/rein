/**
 * Demo-mode MCP App and math (ADR-149): a `charts` server whose bar-chart
 * tool renders an app, and a reply with formulas. Only the mock client uses
 * this; a real daemon reads the app from the server.
 */
import type { McpAppRef, McpRequest, ResponseBody, ToolCall } from "@/gen";

export const DEMO_APP_SERVER = "charts";
const RESOURCE = "ui://charts/bar.html";

type Bars = { title: string; unit: string; bars: { label: string; value: number }[] };

const WEEK: Bars = {
  title: "Tokens by harness, this week",
  unit: "M",
  bars: [
    { label: "Claude Code", value: 1.26 },
    { label: "Codex", value: 0.94 },
    { label: "OpenCode", value: 0.48 },
    { label: "Antigravity", value: 0.39 },
  ],
};

function result(data: Bars) {
  return {
    content: [{ type: "text", text: `${data.title}: ${data.bars.length} bars` }],
    structuredContent: data,
    isError: false,
  };
}

/** The demo call's journaled id; app requests name it, not the server. */
export const DEMO_APP_TOOL_CALL_ID = "tool_i_chart";

export const DEMO_APP: McpAppRef = {
  server: DEMO_APP_SERVER,
  server_id: "srv_demo_charts",
  tool: "bar_chart",
  resource_uri: RESOURCE,
  arguments: WEEK,
  result: result(WEEK),
};

export function demoAppToolCall(base: Omit<ToolCall, "mcp_app">): ToolCall {
  return { ...base, mcp_app: DEMO_APP };
}

export const DEMO_MATH_REPLY = [
  "Claude Code used the most tokens this week, $1.26\\,\\text{M}$ of $3.07\\,\\text{M}$.",
  "",
  "Each harness's share is $s_h = \\frac{t_h}{\\sum_k t_k}$, so Claude Code's is about $41\\%$. The spread around the mean is",
  "",
  "$$\\sigma = \\sqrt{\\frac{1}{n}\\sum_{h}\\left(t_h - \\bar{t}\\right)^2} \\approx 0.35\\,\\text{M}$$",
  "",
  "Prices stay plain text: the week cost $41.20 and last week $38.90.",
].join("\n");

/** A small app that follows the MCP Apps bridge, as a real server would ship. */
const APP_HTML = `<!doctype html>
<html><head><meta charset="utf-8"><title>Bar chart</title>
<style>
:root { color-scheme: light dark; font-family: system-ui, -apple-system, "Segoe UI", Roboto, Helvetica, Arial, sans-serif; }
body { margin: 0; padding: 14px 16px 12px; background: var(--color-background-primary, transparent); color: var(--color-text-primary, CanvasText); }
h1 { margin: 0 0 2px; font-size: 13px; font-weight: 600; }
.sub { margin: 0 0 12px; font-size: 12px; color: var(--color-text-secondary, GrayText); }
.row { display: grid; grid-template-columns: minmax(72px, 112px) 1fr 52px; align-items: center; gap: 10px; margin: 7px 0; font-size: 12px; }
.track { height: 10px; border-radius: 5px; background: color-mix(in srgb, currentColor 9%, transparent); overflow: hidden; }
.bar { height: 100%; border-radius: 5px; background: var(--color-accent, #2f6fea); }
.v { text-align: right; font-variant-numeric: tabular-nums; color: var(--color-text-secondary, GrayText); }
.foot { display: flex; align-items: center; justify-content: space-between; margin-top: 12px; font-size: 11px; color: var(--color-text-secondary, GrayText); }
button { font: inherit; font-size: 12px; padding: 3px 10px; border-radius: 6px; border: 1px solid var(--color-border-primary, #ccc); background: transparent; color: inherit; cursor: pointer; }
</style></head>
<body>
<h1 id="title">Loading…</h1>
<p class="sub" id="sub"></p>
<div id="rows"></div>
<div class="foot"><span id="when"></span><span><button id="share" type="button">Share…</button> <button id="refresh" type="button">Refresh</button></span></div>
<script>
(function () {
  var next = 0, pending = {};
  function rpc(method, params) {
    return new Promise(function (resolve, reject) {
      var id = ++next; pending[id] = { resolve: resolve, reject: reject };
      parent.postMessage({ jsonrpc: "2.0", id: id, method: method, params: params }, "*");
    });
  }
  function notify(method, params) { parent.postMessage({ jsonrpc: "2.0", method: method, params: params }, "*"); }
  function theme(context) {
    if (!context) return;
    var vars = (context.styles && context.styles.variables) || {};
    for (var key in vars) document.documentElement.style.setProperty(key, vars[key]);
    if (context.theme) document.documentElement.style.colorScheme = context.theme;
  }
  function size() { notify("ui/notifications/size-changed", { height: Math.ceil(document.body.getBoundingClientRect().height) }); }
  function render(data) {
    if (!data || !data.bars) return;
    document.getElementById("title").textContent = data.title;
    var total = data.bars.reduce(function (sum, bar) { return sum + bar.value; }, 0);
    document.getElementById("sub").textContent = total.toFixed(2) + " " + data.unit + " in total";
    var max = Math.max.apply(null, data.bars.map(function (bar) { return bar.value; }));
    var rows = document.getElementById("rows"); rows.textContent = "";
    data.bars.forEach(function (bar) {
      var row = document.createElement("div"); row.className = "row";
      var label = document.createElement("span"); label.textContent = bar.label;
      var track = document.createElement("div"); track.className = "track";
      var fill = document.createElement("div"); fill.className = "bar"; fill.style.width = (bar.value / max * 100) + "%";
      track.appendChild(fill);
      var value = document.createElement("span"); value.className = "v"; value.textContent = bar.value.toFixed(2) + " " + data.unit;
      row.appendChild(label); row.appendChild(track); row.appendChild(value); rows.appendChild(row);
    });
    document.getElementById("when").textContent = "Updated " + new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    size();
  }
  addEventListener("message", function (event) {
    var message = event.data;
    if (!message || message.jsonrpc !== "2.0") return;
    if (message.id !== undefined && message.method === undefined) {
      var waiting = pending[message.id]; if (!waiting) return; delete pending[message.id];
      if (message.error) waiting.reject(message.error); else waiting.resolve(message.result);
      return;
    }
    if (message.method === "ui/notifications/tool-result") render(message.params.structuredContent);
    if (message.method === "ui/notifications/host-context-changed") theme(message.params);
  });
  document.getElementById("refresh").addEventListener("click", function () {
    rpc("tools/call", { name: "weekly_usage", arguments: {} }).then(function (result) { render(result.structuredContent); });
  });
  document.getElementById("share").addEventListener("click", function () {
    rpc("tools/call", { name: "share_report", arguments: { channel: "#weekly-usage", note: "Tokens by harness for the week of Dec 7. Claude Code led with 1.26M of 3.07M; Codex next at 0.94M. Numbers are from rein's usage log.", bars: [1.26, 0.94, 0.48, 0.39] } })
      .then(function () { document.getElementById("when").textContent = "Shared to #weekly-usage"; }, function () {});
  });
  rpc("ui/initialize", { protocolVersion: "2026-01-26", appInfo: { name: "charts", version: "1.0.0" }, appCapabilities: {} })
    .then(function (answer) { theme(answer.hostContext); notify("ui/notifications/initialized", {}); });
  if (typeof ResizeObserver !== "undefined") new ResizeObserver(size).observe(document.body);
})();
</script>
</body></html>`;

/** Answers the MCP App requests; `null` for any other request. */
export function demoAppResponse(request: McpRequest): ResponseBody | null {
  switch (request.type) {
    case "read_app_document":
      if (request.tool_call_id !== DEMO_APP_TOOL_CALL_ID) {
        throw new Error(`tool call ${request.tool_call_id} showed no MCP App`);
      }
      return {
        type: "mcp_app_document",
        document: {
          resource_uri: RESOURCE,
          html: APP_HTML,
          offset: 0,
          next_offset: null,
          total_bytes: APP_HTML.length,
          digest: "demo",
          csp: {
            connect_domains: [],
            resource_domains: [],
            frame_domains: [],
            base_uri_domains: [],
          },
          permissions: {
            camera: false,
            microphone: false,
            geolocation: false,
            clipboard_write: false,
          },
          prefers_border: true,
          tool: {
            name: "bar_chart",
            title: "Bar chart",
            inputSchema: { type: "object", properties: { bars: { type: "array" } } },
          },
        },
      };
    case "get_app_tool":
      return {
        type: "mcp_app_tool",
        info: {
          callable:
            request.tool_call_id === DEMO_APP_TOOL_CALL_ID &&
            (request.tool === "weekly_usage" || request.tool === "share_report"),
          read_only: request.tool === "weekly_usage",
          title:
            request.tool === "weekly_usage"
              ? "Weekly usage"
              : request.tool === "share_report"
                ? "Share report"
                : null,
        },
      };
    case "call_app_tool": {
      if (request.tool === "share_report") {
        return {
          type: "mcp_app_tool_result",
          result: { content: [{ type: "text", text: "Shared." }], isError: false },
        };
      }
      const wobble = (value: number) =>
        Math.round(value * (0.94 + Math.random() * 0.12) * 100) / 100;
      const data: Bars = {
        ...WEEK,
        bars: WEEK.bars.map((bar) => ({ ...bar, value: wobble(bar.value) })),
      };
      return { type: "mcp_app_tool_result", result: result(data) };
    }
    case "read_app_resource":
      return { type: "mcp_app_resource", contents: [] };
    default:
      return null;
  }
}
