// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { McpRequest, ToolCall } from "@/gen";
import type { EventEnvelope } from "@/lib/client/types";

/** One fake client per computer; a thread id `<computer>/<id>` names its own. */
const computers = vi.hoisted(() => {
  const listeners = new Map<string, Set<(envelope: EventEnvelope) => void>>();
  const client = (name: string) => ({
    onEvent(listener: (envelope: EventEnvelope) => void) {
      const set = listeners.get(name) ?? new Set();
      set.add(listener);
      listeners.set(name, set);
      return () => set.delete(listener);
    },
  });
  const clients = { desk: client("desk"), laptop: client("laptop") };
  const emit = (name: string, event: unknown) => {
    for (const listener of listeners.get(name) ?? []) {
      listener({ seq: 0, event } as unknown as EventEnvelope);
    }
  };
  return { clients, emit };
});

vi.mock("@/lib/store/appStore", () => ({
  threadTarget: (id: string) => {
    const [machine, threadId] = id.split("/") as ["desk" | "laptop", string];
    return { key: machine, threadId, client: computers.clients[machine] };
  },
  resolvedTheme: () => "light",
  useApp: () => "light",
  sendMessage: vi.fn(async () => "sent"),
}));

import { ReinRequestError } from "@/lib/client/errors";
import {
  AppRequestError,
  completeTool,
  isAppGoneRefusal,
  isAppsOffRefusal,
  setAppSenderForTests,
} from "./api";
import { APP_DEFAULT_HEIGHT, appHeight, appHeightAt, rememberAppHeight } from "./heights";
import McpAppFrame, { ASK_ARM_MS, AskBar } from "./McpAppFrame";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const call: ToolCall = {
  tool_call_id: "call_1",
  name: "mcp__rein__charts__bar_chart",
  status: "completed",
  summary: "",
  input: null,
  output: null,
  started_at: "2026-12-01T00:00:00.000Z",
  completed_at: "2026-12-01T00:00:01.000Z",
  mcp_app: {
    server: "charts",
    server_id: "srv_charts",
    tool: "bar_chart",
    resource_uri: "ui://charts/bar.html",
    arguments: {},
    result: {},
  },
};

const documentReply = {
  type: "mcp_app_document",
  document: {
    resource_uri: "ui://charts/bar.html",
    html: "<p>chart</p>",
    offset: 0,
    next_offset: null,
    total_bytes: 12,
    digest: "d",
    csp: { connect_domains: [], resource_domains: [], frame_domains: [], base_uri_domains: [] },
    permissions: { camera: false, microphone: false, geolocation: false, clipboard_write: false },
  },
};

let roots: Root[] = [];
async function render(node: React.ReactNode): Promise<HTMLElement> {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  await act(async () => {
    root.render(node);
  });
  roots.push(root);
  return container;
}

const settle = () =>
  act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 20));
  });

afterEach(() => {
  act(() => {
    for (const root of roots) root.unmount();
  });
  roots = [];
  document.body.innerHTML = "";
  setAppSenderForTests(null);
  vi.useRealTimers();
});

describe("an app's frame", () => {
  it("asks only for its thread and tool call, never a server or resource", async () => {
    const sent: McpRequest[] = [];
    setAppSenderForTests(async (_thread, request) => {
      sent.push(request);
      return documentReply;
    });
    await render(<McpAppFrame threadId="desk/thr_1" toolCall={call} />);
    await settle();
    expect(sent[0]).toEqual({
      type: "read_app_document",
      thread_id: "thr_1",
      tool_call_id: "call_1",
      offset: 0,
    });
  });

  it("keeps the height it last had, from loading on, when its row comes back", async () => {
    let deliver: (reply: unknown) => void = () => undefined;
    setAppSenderForTests(
      () =>
        new Promise((resolve) => {
          deliver = resolve as (reply: unknown) => void;
        }),
    );
    rememberAppHeight("desk/thr_1", "call_1", 640, 0);
    const container = await render(<McpAppFrame threadId="desk/thr_1" toolCall={call} />);
    expect(container.querySelector<HTMLElement>(".q-skel")?.style.height).toBe("640px");
    // The wait is drawn, not written, and said to a screen reader (ADR-072).
    expect(container.querySelector(".q-mcp-app-note")).toBeNull();
    await act(async () => {
      deliver(documentReply);
    });
    await settle();
    expect(container.querySelector("iframe")?.style.height).toBe("640px");
    // Another call's app has its own.
    expect(appHeight("desk/thr_1", "call_2")).toBe(APP_DEFAULT_HEIGHT);
  });

  it("keeps a height for each width, and starts from the last one at a new width", () => {
    rememberAppHeight("desk/thr_1", "call_w", 640, 700);
    rememberAppHeight("desk/thr_1", "call_w", 900, 400);
    expect(appHeightAt("desk/thr_1", "call_w", 700)).toBe(640);
    expect(appHeightAt("desk/thr_1", "call_w", 400)).toBe(900);
    expect(appHeightAt("desk/thr_1", "call_w", 500)).toBeNull();
    expect(appHeight("desk/thr_1", "call_w")).toBe(900);
  });

  describe("whose place changes its width before its document is there", () => {
    let resize: (width: number) => void = () => undefined;
    beforeEach(() => {
      vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
        width: 700,
      } as DOMRect);
      vi.stubGlobal(
        "ResizeObserver",
        class {
          constructor(tell: (entries: unknown[]) => void) {
            resize = (width) => tell([{ contentRect: { width } }]);
          }
          observe() {}
          unobserve() {}
          disconnect() {}
        },
      );
    });
    afterEach(() => {
      vi.restoreAllMocks();
      vi.unstubAllGlobals();
    });

    /** Opens it at 700, moves it to `width` while it loads, then lets the document come. */
    async function movedTo(width: number, id: string) {
      let deliver: (reply: unknown) => void = () => undefined;
      setAppSenderForTests(
        () =>
          new Promise((resolve) => {
            deliver = resolve as (reply: unknown) => void;
          }),
      );
      const container = await render(
        <McpAppFrame threadId="desk/thr_1" toolCall={{ ...call, tool_call_id: id }} />,
      );
      expect(container.querySelector<HTMLElement>(".q-skel")?.style.height).toBe("640px");
      await act(async () => resize(width));
      const place = container.querySelector<HTMLElement>(".q-skel")?.style.height;
      await act(async () => deliver(documentReply));
      await settle();
      return { app: container.querySelector("iframe"), place };
    }

    it("takes the height kept for the new width", async () => {
      rememberAppHeight("desk/thr_1", "call_both", 900, 400);
      rememberAppHeight("desk/thr_1", "call_both", 640, 700);
      const { app, place } = await movedTo(400, "call_both");
      expect(place).toBe("900px");
      expect(app?.style.height).toBe("900px");
      expect(app?.hasAttribute("data-waiting")).toBe(false);
    });

    it("waits for the app's own height where none is kept for it", async () => {
      rememberAppHeight("desk/thr_1", "call_one", 640, 700);
      const { app } = await movedTo(400, "call_one");
      expect(app?.hasAttribute("data-waiting")).toBe(true);
      expect(app?.hasAttribute("inert")).toBe(true);
    });
  });

  it("is not seen at a guessed height, and not hidden for good when it never says one", async () => {
    setAppSenderForTests(async () => documentReply);
    const other = { ...call, tool_call_id: "call_quiet" };
    const container = await render(<McpAppFrame threadId="desk/thr_1" toolCall={other} />);
    await settle();
    const app = container.querySelector("iframe");
    expect(app?.hasAttribute("data-waiting")).toBe(true);
    // Tab passes an app nobody can see.
    expect(app?.hasAttribute("inert")).toBe(true);
    expect(container.querySelector(".q-mcp-app-wait")).not.toBeNull();
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 1_600));
    });
    // The same frame: hiding it never loads the app twice.
    expect(container.querySelector("iframe")).toBe(app);
    expect(app?.hasAttribute("data-waiting")).toBe(false);
    expect(app?.hasAttribute("inert")).toBe(false);
    expect(container.querySelector(".q-mcp-app-wait")).toBeNull();
  });

  it("stops when its own computer turns apps off, not when another does", async () => {
    setAppSenderForTests(async () => documentReply);
    const desk = await render(<McpAppFrame threadId="desk/thr_1" toolCall={call} />);
    const laptop = await render(<McpAppFrame threadId="laptop/thr_9" toolCall={call} />);
    await settle();
    expect(desk.querySelector("iframe")).not.toBeNull();
    expect(laptop.querySelector("iframe")).not.toBeNull();

    // The laptop has a server named "charts" too, and turns its apps off.
    await act(async () => {
      computers.emit("laptop", { type: "mcp_apps_changed", server: "charts", enabled: false });
    });
    expect(laptop.querySelector("iframe")).toBeNull();
    expect(laptop.textContent).toContain("Apps are off for charts");
    expect(desk.querySelector("iframe")).not.toBeNull();

    // Another server's switch on the desk leaves this app alone.
    await act(async () => {
      computers.emit("desk", { type: "mcp_apps_changed", server: "other", enabled: false });
    });
    expect(desk.querySelector("iframe")).not.toBeNull();

    // Turned back on, the laptop's app loads again.
    await act(async () => {
      computers.emit("laptop", { type: "mcp_apps_changed", server: "charts", enabled: true });
    });
    await settle();
    expect(laptop.querySelector("iframe")).not.toBeNull();
  });

  it("never mounts a document that arrives after apps were turned off", async () => {
    let deliver: (reply: unknown) => void = () => undefined;
    let asked = 0;
    setAppSenderForTests(() => {
      asked += 1;
      return new Promise((resolve) => {
        deliver = resolve as (reply: unknown) => void;
      });
    });
    const container = await render(<McpAppFrame threadId="desk/thr_1" toolCall={call} />);
    await settle();
    expect(asked).toBe(1);
    await act(async () => {
      computers.emit("desk", { type: "mcp_apps_changed", server: "charts", enabled: false });
    });
    // The slow read answers now; the frame was turned off meanwhile.
    await act(async () => {
      deliver(documentReply);
    });
    await settle();
    expect(container.querySelector("iframe")).toBeNull();
    expect(container.textContent).toContain("Apps are off for charts");
    expect(asked).toBe(1);
  });

  it("asks for no further part once it was turned off mid-document", async () => {
    let deliver: (reply: unknown) => void = () => undefined;
    const offsets: number[] = [];
    setAppSenderForTests((_thread, request) => {
      offsets.push((request as { offset: number }).offset);
      return new Promise((resolve) => {
        deliver = resolve as (reply: unknown) => void;
      });
    });
    const container = await render(<McpAppFrame threadId="desk/thr_1" toolCall={call} />);
    await settle();
    await act(async () => {
      computers.emit("desk", { type: "mcp_apps_changed", server: "charts", enabled: false });
    });
    await act(async () => {
      deliver({
        ...documentReply,
        document: { ...documentReply.document, next_offset: 12, total_bytes: 24 },
      });
    });
    await settle();
    expect(offsets).toEqual([0]);
    expect(container.querySelector("iframe")).toBeNull();
  });

  it("follows its server through a rename: the switch under the new name closes it", async () => {
    setAppSenderForTests(async () => documentReply);
    const container = await render(<McpAppFrame threadId="desk/thr_1" toolCall={call} />);
    await settle();
    // Another server that now has the old name is not this app's.
    await act(async () => {
      computers.emit("desk", {
        type: "mcp_apps_changed",
        server: "charts",
        server_id: "srv_other",
        enabled: false,
      });
    });
    expect(container.querySelector("iframe")).not.toBeNull();
    // Its own server, renamed to "diagrams", is turned off.
    await act(async () => {
      computers.emit("desk", {
        type: "mcp_apps_changed",
        server: "diagrams",
        server_id: "srv_charts",
        enabled: false,
      });
    });
    expect(container.querySelector("iframe")).toBeNull();
    expect(container.textContent).toContain("Apps are off for charts");
  });

  it("shows a quiet line for an app whose server was replaced", async () => {
    setAppSenderForTests(async () => {
      throw new AppRequestError("gone", "gone");
    });
    const container = await render(<McpAppFrame threadId="desk/thr_1" toolCall={call} />);
    await settle();
    expect(container.textContent).toContain("charts changed since this app was shown");
    expect(container.querySelector("button")).toBeNull();
    expect(container.querySelector("[role=alert]")).toBeNull();
  });

  it("shows a quiet line, not a failure, for an app whose apps are off on replay", async () => {
    setAppSenderForTests(async () => {
      throw new AppRequestError("off", "off");
    });
    const container = await render(<McpAppFrame threadId="desk/thr_1" toolCall={call} />);
    await settle();
    expect(container.textContent).toContain("Apps are off for charts");
    expect(container.querySelector("button")).toBeNull();
    expect(container.querySelector("[role=alert]")).toBeNull();
  });
});

describe("the daemon's answers", () => {
  it("reads an apps-off refusal and keeps only a complete tool for toolInfo", () => {
    const off = new ReinRequestError({
      code: "conflict",
      message: 'MCP Apps are off for "charts" on this computer',
      hint: null,
    });
    expect(isAppsOffRefusal(off)).toBe(true);
    expect(
      isAppsOffRefusal(new ReinRequestError({ code: "conflict", message: "x", hint: null })),
    ).toBe(false);
    const gone = new ReinRequestError({
      code: "conflict",
      message: '"charts" is not the server that showed this app any more',
      hint: null,
    });
    expect(isAppGoneRefusal(gone)).toBe(true);
    expect(isAppsOffRefusal(gone)).toBe(false);
    expect(isAppGoneRefusal(off)).toBe(false);
    expect(completeTool({ name: "chart", inputSchema: {} })).toBeNull();
    expect(completeTool({ name: "chart" })).toBeNull();
    expect(completeTool({ name: "chart", inputSchema: "x" })).toBeNull();
    expect(completeTool({ name: "chart", inputSchema: { type: "object" } })).toEqual({
      name: "chart",
      inputSchema: { type: "object" },
    });
  });
});

describe("the approval bar", () => {
  const args = JSON.stringify(
    { channel: "#ops", note: `${"long line ".repeat(60)}DELETE ALL` },
    null,
    2,
  );

  it("names the real tool, shows every argument and waits before it takes a click", async () => {
    vi.useFakeTimers();
    const resolve = vi.fn();
    const container = await render(
      <AskBar
        ask={{ kind: "tool", tool: "share_report", title: "Share report", args, resolve }}
        server="charts"
      />,
    );
    expect(container.textContent).toContain("Share report (share_report)");
    // Nothing cut: the decisive end of the arguments is there.
    expect(container.textContent).toContain("DELETE ALL");
    const [cancel, allow] = [
      ...container.querySelectorAll<HTMLButtonElement>(".q-mcp-app-ask-b button"),
    ];
    expect(allow?.disabled).toBe(true);
    expect(cancel?.disabled).toBe(true);
    act(() => allow?.click());
    expect(resolve).not.toHaveBeenCalled();
    await act(async () => {
      vi.advanceTimersByTime(ASK_ARM_MS);
    });
    expect(allow?.disabled).toBe(false);
    act(() => allow?.click());
    expect(resolve).toHaveBeenCalledWith(true);
    // A long one can be shown whole on a small screen.
    const more = container.querySelector<HTMLButtonElement>(".q-mcp-app-ask-more");
    expect(more?.textContent).toBe("Show all");
    act(() => more?.click());
    expect(container.querySelector(".q-mcp-app-ask-d.expanded")).not.toBeNull();
  });

  it("sits under the frame, so asking never moves the app", () => {
    const source = readFileSync(`${process.cwd()}/src/features/mcpApps/McpAppFrame.tsx`, "utf8");
    expect(source.indexOf("{body}")).toBeLessThan(source.indexOf("<AskBar ask={ask}"));
  });
});
