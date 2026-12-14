// @vitest-environment jsdom

import { act, type ReactElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { LocalServersView, ThreadSummary } from "@/gen";
import { closePreview, getState, openPreview, useApp } from "@/lib/store/appStore";
import { PreviewPanel } from "../preview/PreviewPanel";
import type { ReinClient } from "@/lib/client/client";
import {
  openForwardKeys,
  planFor,
  RETIRE_MS,
  serverPreview,
  stopAllForwards,
} from "./openServer";
import { SERVER_FRAME_SANDBOX } from "./ServerPage";
import { ServersList } from "./ServersList";
import { resetServersStore, type ServersState } from "./serversStore";

const client = vi.hoisted(() => {
  const state = {
    sameComputer: true,
    transport: "direct",
    /** Whether the computer answers a watch (with 5173 listed). */
    answers: false,
    tunnel: "available" as "available" | "turned_off",
  };
  const none = () => () => undefined;
  const fake = {
    get sameComputer() {
      return state.sameComputer;
    },
    get isMock() {
      return state.transport === "mock";
    },
    get localServers() {
      return state.answers;
    },
    onReady: none,
    onStop: none,
    onTunnelClosed: none,
    onBinary: none,
    onSessionEnd: none,
    sendBinary: () => undefined,
    // A forwarded page keeps its thread's list watched (ADR-158).
    request: (body: { request: { type: string; thread_id?: string | null } }) =>
      state.answers && body.request.type === "watch" && body.request.thread_id
        ? Promise.resolve({
            type: "local_servers",
            view: {
              thread_id: body.request.thread_id,
              servers: [
                {
                  port: 5173,
                  all_interfaces: false,
                  process_name: "node",
                  pid: 42,
                  source: { kind: "agent" },
                },
              ],
              discovery: "on",
              tunnel: state.tunnel,
            },
          })
        : new Promise(() => undefined),
  };
  return Object.assign(state, { fake });
});

vi.mock("@/lib/store/appStore", async (original) => {
  const actual = await original<typeof import("@/lib/store/appStore")>();
  return { ...actual, getClient: () => client.fake };
});

// A shell, when `present`, that listens on a new local port for each forward.
const shell = vi.hoisted(() => ({ present: false, next: 60000, listens: 0, stops: 0 }));
vi.mock("@/lib/platform/portForward", async (original) => {
  const actual = await original<typeof import("@/lib/platform/portForward")>();
  return {
    ...actual,
    shellForwardBridge: () =>
      (shell.present && {
        listen: async () => {
          shell.listens += 1;
          return { forward: shell.listens, port: shell.next++ };
        },
        next: () => new Promise(() => undefined),
        write: async () => undefined,
        credit: async () => undefined,
        eof: async () => undefined,
        close: async () => undefined,
        stop: async () => {
          shell.stops += 1;
        },
      }) ||
      null,
  };
});

/** Lets lazy parts and pending answers land. */
const settle = () =>
  act(async () => {
    for (let step = 0; step < 5; step += 1) {
      if (vi.isFakeTimers()) await vi.advanceTimersByTimeAsync(0);
      else await new Promise((resolve) => setTimeout(resolve, 0));
    }
  });

function mount(element: ReactElement): { container: HTMLElement; root: Root } {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  act(() => root.render(element));
  roots.push(root);
  return { container, root };
}

function render(element: ReactElement): HTMLElement {
  return mount(element).container;
}

/** Every address a frame in `container` points at, as it changes. */
function frameSources(container: HTMLElement): string[] {
  const seen: string[] = [];
  const note = () => {
    const src = container.querySelector("iframe")?.getAttribute("src");
    if (src && seen.at(-1) !== src) seen.push(src);
  };
  note();
  new MutationObserver(note).observe(container, {
    subtree: true,
    childList: true,
    attributes: true,
    attributeFilter: ["src"],
  });
  return seen;
}

let roots: Root[] = [];

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  client.sameComputer = true;
  client.transport = "direct";
  client.answers = false;
  client.tunnel = "available";
  shell.present = false;
  shell.next = 60000;
  shell.listens = 0;
  shell.stops = 0;
  closePreview();
});

afterEach(() => {
  vi.useRealTimers();
  act(() => {
    for (const root of roots) root.unmount();
  });
  roots = [];
  // Forwards outlive a test's views; each test starts without any.
  stopAllForwards(client.fake as unknown as ReinClient);
  document.body.innerHTML = "";
  resetServersStore();
});

function ready(patch: Partial<LocalServersView> = {}): ServersState {
  return {
    status: "ready",
    error: null,
    view: {
      thread_id: "t1",
      servers: [
        {
          port: 5173,
          all_interfaces: false,
          process_name: "node",
          pid: 42,
          source: { kind: "agent" },
        },
      ],
      discovery: "on",
      tunnel: "available",
      ...patch,
    },
  };
}

const button = (container: HTMLElement, label: string) =>
  [...container.querySelectorAll("button")].find(
    (element) => element.getAttribute("aria-label") === label || element.textContent === label,
  ) as HTMLButtonElement | undefined;

describe("ServersList", () => {
  it("lists a server and opens it as localhost on the same computer", async () => {
    const container = render(<ServersList threadId="t1" state={ready()} />);
    expect(container.textContent).toContain("localhost:5173");
    expect(container.textContent).toContain("node");
    expect(container.textContent).toContain("started by the agent");
    const open = button(container, "Open localhost:5173 in the preview");
    expect(open?.disabled).toBe(false);
    await act(async () => {
      open?.click();
    });
    const preview = getState().ui.preview;
    expect(preview?.threadId).toBe("t1");
    expect(preview?.path).toBe("localhost:5173");
    expect(preview?.server).toEqual({ port: 5173, url: "http://localhost:5173/", via: "local" });
  });

  it("says why a server on another computer cannot open in a plain browser", () => {
    client.sameComputer = false;
    client.transport = "encrypted";
    const container = render(<ServersList threadId="t1" state={ready()} />);
    expect(container.textContent).toContain("can’t forward a port");
    expect(button(container, "Open localhost:5173 in the preview")?.disabled).toBe(true);
  });

  it("names the switch when the tunnel is off on that computer", () => {
    client.sameComputer = false;
    client.transport = "encrypted";
    const container = render(<ServersList threadId="t1" state={ready({ tunnel: "turned_off" })} />);
    expect(container.textContent).toContain("preview tunnel is off");
  });

  it("explains an empty list and an older computer", () => {
    expect(
      render(<ServersList threadId="t1" state={ready({ servers: [] })} />).textContent,
    ).toContain("No servers running");
    expect(
      render(
        <ServersList threadId="t1" state={{ status: "unsupported", view: null, error: null }} />,
      ).textContent,
    ).toContain("Update rein on this computer");
  });
});

/** The panel as the app shows it: following the store's open preview. */
function Live({ thread }: { thread: ThreadSummary }) {
  const preview = useApp((state) => state.ui.preview);
  return (
    <PreviewPanel thread={thread} path={preview?.path ?? null} server={preview?.server ?? null} />
  );
}

describe("PreviewPanel with a server", () => {
  it("frames the server on its own origin, never the app's", async () => {
    client.sameComputer = false;
    client.answers = true;
    shell.present = true;
    const thread = { thread_id: "t1", workspace_path: "/w", host: "h" } as ThreadSummary;
    openPreview("localhost:5173", "t1", {
      port: 5173,
      url: "http://127.0.0.1:54321/",
      via: "tunnel",
    });
    const container = render(<Live thread={thread} />);
    await settle();
    const frame = container.querySelector("iframe");
    expect(frame?.getAttribute("src")).toBe("http://127.0.0.1:60000/");
    expect(frame?.getAttribute("sandbox")).toBe(SERVER_FRAME_SANDBOX);
    expect(frame?.getAttribute("sandbox")).not.toContain("allow-top-navigation");
    expect(container.textContent).toContain("localhost:5173");
    expect(container.textContent).toContain("through the preview tunnel");
  });

  it("names the tunnel only for a forwarded page, and not in the phone's narrow bar", async () => {
    const thread = { thread_id: "t1", workspace_path: "/w", host: "h" } as ThreadSummary;
    const demo = render(
      <PreviewPanel
        thread={thread}
        path="localhost:5173"
        server={{ port: 5173, url: "http://localhost:5173/", via: "demo" }}
      />,
    );
    expect(demo.textContent).not.toContain("through the preview tunnel");
    const phone = render(
      <PreviewPanel
        thread={thread}
        path="localhost:5173"
        server={{ port: 5173, url: "http://127.0.0.1:54321/", via: "tunnel" }}
        variant="phone"
      />,
    );
    expect(phone.textContent).toContain("localhost:5173");
    expect(phone.textContent).not.toContain("through the preview tunnel");
  });

  it("reloads a forwarded page through a live forward after its old one stopped", async () => {
    client.sameComputer = false;
    client.answers = true;
    shell.present = true;
    const thread = { thread_id: "t1", workspace_path: "/w", host: "h" } as ThreadSummary;
    // The page's forward on 54321 stopped while its server restarted.
    const stale = { port: 5173, url: "http://127.0.0.1:54321/", via: "tunnel" } as const;
    openPreview("localhost:5173", "t1", stale);
    const container = render(<Live thread={thread} />);
    const sources = frameSources(container);
    await settle();
    // Mounting started a forward again and moved the page to it, without
    // ever loading the old address.
    expect(shell.listens).toBe(1);
    const url = getState().ui.preview?.server?.url;
    expect(url).toBe("http://127.0.0.1:60000/");
    expect(sources).toEqual([url]);
    // Reload reuses the live forward.
    act(() => button(container, "Reload preview")?.click());
    await settle();
    expect(shell.listens).toBe(1);
    expect(getState().ui.preview?.server?.url).toBe(url);
    expect(container.querySelector("iframe")?.getAttribute("src")).toBe(url);
  });

  it("opens a live forward when the page shows again after its forward retired", async () => {
    vi.useFakeTimers();
    client.sameComputer = false;
    client.answers = true;
    shell.present = true;
    const thread = { thread_id: "t1", workspace_path: "/w", host: "h" } as ThreadSummary;
    openPreview("localhost:5173", "t1", { port: 5173, url: "http://127.0.0.1:1/", via: "tunnel" });
    const first = mount(<Live thread={thread} />);
    await settle();
    const before = getState().ui.preview?.server?.url;
    expect(before).toBe("http://127.0.0.1:60000/");
    expect(first.container.querySelector("iframe")?.getAttribute("src")).toBe(before);

    // The phone sheet closes (or another tab or thread comes to the front):
    // nothing shows the page, and its forward retires.
    act(() => first.root.unmount());
    await act(() => vi.advanceTimersByTimeAsync(RETIRE_MS + 500));
    expect(shell.stops).toBe(1);
    expect(getState().ui.preview?.server?.url).toBe(before);

    // The shell hands the freed local port to another server's forward.
    shell.next = 60000;
    const fake = client.fake as unknown as ReinClient;
    const plan = planFor(fake, ready().view as LocalServersView);
    const other = await act(() => serverPreview(fake, "t1", { port: 3000 }, plan));
    expect(other.url).toBe(before);

    // The page shows again: it waits for a live forward of its own and never
    // loads the old address, which now serves the other server.
    const again = mount(<Live thread={thread} />);
    const sources = frameSources(again.container);
    expect(again.container.querySelector("iframe")).toBeNull();
    expect(again.container.querySelector("[aria-busy='true']")).not.toBeNull();
    await settle();
    const after = getState().ui.preview?.server?.url;
    expect(after).toBe("http://127.0.0.1:60001/");
    expect(sources).toEqual([after]);

    // It holds that forward while it shows; the other server's, which no
    // view shows, retires.
    await act(() => vi.advanceTimersByTimeAsync(RETIRE_MS * 3));
    expect(openForwardKeys(fake)).toEqual(["t1|5173"]);
  });

  it("says why a forwarded page cannot open while the tunnel is off", async () => {
    client.sameComputer = false;
    shell.present = true;
    const thread = { thread_id: "t1", workspace_path: "/w", host: "h" } as ThreadSummary;
    client.answers = true;
    client.tunnel = "turned_off";
    openPreview("localhost:5173", "t1", { port: 5173, url: "http://127.0.0.1:1/", via: "tunnel" });
    const container = render(<Live thread={thread} />);
    await settle();
    expect(container.querySelector("iframe")).toBeNull();
    expect(container.textContent).toContain("preview tunnel is off");
    expect(shell.listens).toBe(0);
  });
});

describe("PreviewPanel with nothing open", () => {
  it("points the phone at messages and servers, not the desktop's Files tab", async () => {
    const thread = { thread_id: null, workspace_path: "/w", host: "h" } as unknown as ThreadSummary;
    const phone = render(<PreviewPanel thread={thread} path={null} variant="phone" />);
    expect(phone.textContent).toContain("Tap an HTML file in a message");
    expect(phone.textContent).not.toContain("in Files");
    const panel = render(<PreviewPanel thread={thread} path={null} />);
    expect(panel.textContent).toContain("Choose an HTML file in Files");
  });
});
