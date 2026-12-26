// @vitest-environment jsdom
/**
 * Pages an agent showed with `html_render` (ADR-277): what the frame calls
 * them, the script the daemon puts in them, and the rules both sides keep.
 */
import { readFileSync } from "node:fs";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { ToolCall } from "@/gen";

vi.mock("@/lib/store/appStore", () => ({
  threadTarget: (id: string) => ({
    key: "desk",
    threadId: id,
    client: { onEvent: () => () => {} },
  }),
  resolvedTheme: () => "light",
  useApp: () => "light",
  sendMessage: vi.fn(async () => "sent"),
}));

import { AppRequestError, setAppSenderForTests } from "./api";
import { APP_DEFAULT_HEIGHT, APP_MAX_HEIGHT, APP_MIN_HEIGHT } from "./bridge";
import { APP_SANDBOX, appContentSecurityPolicy } from "./document";
import McpAppFrame from "./McpAppFrame";
import { pageTitle } from "./page";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const daemon = (file: string) =>
  readFileSync(`${process.cwd()}/../../crates/rein-daemon/src/html_tools/${file}`, "utf8");

const call: ToolCall = {
  tool_call_id: "call_1",
  name: "mcp__rein__rein__html_render",
  status: "completed",
  summary: "",
  input: null,
  output: null,
  started_at: "2026-12-01T00:00:00.000Z",
  completed_at: "2026-12-01T00:00:01.000Z",
  mcp_app: {
    server: "rein",
    server_id: "rein",
    tool: "html_render",
    resource_uri: "ui://rein/html/0001",
    arguments: {},
    result: { structuredContent: { title: "Sales by month" } },
  },
};

let root: Root | null = null;
async function render(): Promise<HTMLElement> {
  const container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root?.render(<McpAppFrame threadId="thr_1" toolCall={call} />);
  });
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 20));
  });
  return container;
}

afterEach(() => {
  act(() => root?.unmount());
  root = null;
  document.body.innerHTML = "";
  setAppSenderForTests(null);
  vi.restoreAllMocks();
});

describe("a page in the thread", () => {
  it("is known by its title, in a frame with no origin, features or network", async () => {
    setAppSenderForTests(async () => ({
      type: "mcp_app_document",
      document: {
        resource_uri: "ui://rein/html/0001",
        html: "<p>page</p>",
        offset: 0,
        next_offset: null,
        total_bytes: 11,
        digest: "d",
        csp: { connect_domains: [], resource_domains: [], frame_domains: [], base_uri_domains: [] },
        permissions: {
          camera: false,
          microphone: false,
          geolocation: false,
          clipboard_write: false,
        },
      },
    }));
    const frame = (await render()).querySelector("iframe");
    expect(frame?.title).toBe("Sales by month");
    expect(frame?.getAttribute("sandbox")).toBe("allow-scripts allow-forms");
    expect(frame?.getAttribute("allow")).toBeNull();
    expect(frame?.getAttribute("srcdoc")).toContain("connect-src 'none'");
  });

  it("says quietly that the computer no longer keeps it", async () => {
    setAppSenderForTests(async () => {
      throw new AppRequestError("gone", "gone");
    });
    const view = await render();
    expect(view.textContent).toContain("“Sales by month” is no longer on this thread’s computer");
    expect(view.querySelector("button")).toBeNull();
  });

  it("never takes a server's app for a page", () => {
    const app = call.mcp_app;
    if (!app) throw new Error("no app");
    expect(pageTitle(app)).toBe("Sales by month");
    expect(pageTitle({ ...app, result: null })).toBe("");
    expect(pageTitle({ ...app, server_id: "srv_1#a" })).toBeNull();
  });
});

describe("the preflight and the thread", () => {
  it("run a page under the same policy, sandbox and heights", () => {
    const rules = daemon("document.rs");
    expect(/PAGE_CSP: &str = "([^"]+)"/.exec(rules)?.[1]).toBe(appContentSecurityPolicy(null));
    expect(/PAGE_SANDBOX: &str = "([^"]+)"/.exec(rules)?.[1]).toBe(APP_SANDBOX);
    const browser = daemon("browser.rs");
    const height = (name: string) =>
      Number(new RegExp(`const ${name}: u32 = (\\d+)`).exec(browser)?.[1]);
    expect(height("START_HEIGHT")).toBe(APP_DEFAULT_HEIGHT);
    expect(height("MIN_HEIGHT")).toBe(APP_MIN_HEIGHT);
    expect(height("MAX_HEIGHT")).toBe(APP_MAX_HEIGHT);
  });
});

describe("the page's script", () => {
  /** Runs `frame.js` in a frame of its own; `sent` is what the host hears. */
  function start(body: string) {
    const element = document.createElement("iframe");
    document.body.appendChild(element);
    const inner = element.contentWindow as (Window & typeof globalThis) | null;
    if (!inner) throw new Error("no frame");
    inner.document.body.innerHTML = `<style id="rein-page">html{}</style>${body}`;
    const sent: { id?: string; method: string; params: Record<string, unknown> }[] = [];
    // Not `window`: vitest's is a copy, and the frame's parent is jsdom's own.
    const host = inner.parent;
    vi.spyOn(host, "postMessage").mockImplementation(((message: never) => {
      sent.push(message);
    }) as never);
    const script = daemon("frame.js").split("\n").join(" ");
    new Function("window", "document", `(${script})(function(){return {width:300,height:450};});`)(
      inner,
      inner.document,
    );
    const hear = (data: unknown, source: unknown = host) => {
      const event = new inner.MessageEvent("message", { data });
      Object.defineProperty(event, "source", { value: source });
      inner.dispatchEvent(event);
    };
    return { inner, sent, hear };
  }

  it("says hello, takes rein's colours and ignores values that are not", () => {
    const { inner, sent, hear } = start("");
    expect(sent[0]).toMatchObject({ id: "rein-page-init", method: "ui/initialize" });
    const context = {
      theme: "dark",
      styles: { variables: { "--color-accent": "red", "--bad": "red;} body{display:none" } },
    };
    const reply = { jsonrpc: "2.0", id: "rein-page-init", result: { hostContext: context } };
    hear(reply, inner);
    expect(inner.document.documentElement.getAttribute("data-theme")).toBeNull();
    hear(reply);
    expect(inner.document.documentElement.getAttribute("data-theme")).toBe("dark");
    const sheet = inner.document.getElementById("rein-page")?.textContent;
    expect(sheet).toBe("html{}:root{--color-accent:red;}");
    expect(sent.some((message) => message.method === "ui/notifications/initialized")).toBe(true);
  });

  it("hands web links to the host and follows none itself", () => {
    const { inner, sent } = start(
      '<a id="web" href="https://example.com/a">x</a><a id="file" href="other.html">y</a>',
    );
    for (const id of ["web", "file"]) {
      const click = new inner.MouseEvent("click", { bubbles: true, cancelable: true });
      inner.document.getElementById(id)?.dispatchEvent(click);
      expect(click.defaultPrevented).toBe(true);
    }
    const links = sent.filter((message) => message.method === "ui/open-link");
    expect(links).toHaveLength(1);
    expect(links[0]?.params).toEqual({ url: "https://example.com/a" });
  });
});
