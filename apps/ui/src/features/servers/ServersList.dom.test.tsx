// @vitest-environment jsdom

import { act, type ReactElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { LocalServersView, ThreadSummary } from "@/gen";
import { closePreview, getState, openPreview, useApp } from "@/lib/store/appStore";
import { PreviewPanel } from "../preview/PreviewPanel";
import { SERVER_FRAME_SANDBOX } from "./ServerPage";
import { ServersList } from "./ServersList";
import { resetServersStore, type ServersState } from "./serversStore";

const client = vi.hoisted(() => {
  const state = {
    sameComputer: true,
    transport: "direct",
    /** Whether the computer answers a watch (with 5173 listed, tunnel on). */
    answers: false,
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
              tunnel: "available",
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
const shell = vi.hoisted(() => ({ present: false, next: 60000, listens: 0 }));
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
        stop: async () => undefined,
      }) ||
      null,
  };
});

/** Lets lazy parts and pending answers land. */
const settle = () =>
  act(async () => {
    for (let step = 0; step < 5; step += 1) await new Promise((resolve) => setTimeout(resolve, 0));
  });

function render(element: ReactElement): HTMLElement {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  act(() => root.render(element));
  roots.push(root);
  return container;
}

let roots: Root[] = [];

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  client.sameComputer = true;
  client.transport = "direct";
  client.answers = false;
  shell.present = false;
  closePreview();
});

afterEach(() => {
  act(() => {
    for (const root of roots) root.unmount();
  });
  roots = [];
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
    const thread = { thread_id: "t1", workspace_path: "/w", host: "h" } as ThreadSummary;
    const container = render(
      <PreviewPanel
        thread={thread}
        path="localhost:5173"
        server={{ port: 5173, url: "http://127.0.0.1:54321/", via: "tunnel" }}
      />,
    );
    await settle();
    const frame = container.querySelector("iframe");
    expect(frame?.getAttribute("src")).toBe("http://127.0.0.1:54321/");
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
    await settle();
    expect(container.querySelector("iframe")?.getAttribute("src")).toBe(stale.url);
    const listens = shell.listens;
    act(() => button(container, "Reload preview")?.click());
    await settle();
    // Reload started a forward again and moved the page to it.
    expect(shell.listens).toBe(listens + 1);
    const url = getState().ui.preview?.server?.url;
    expect(url).toMatch(/^http:\/\/127\.0\.0\.1:6\d{4}\/$/);
    expect(container.querySelector("iframe")?.getAttribute("src")).toBe(url);
    // A second Reload reuses the live forward.
    act(() => button(container, "Reload preview")?.click());
    await settle();
    expect(shell.listens).toBe(listens + 1);
    expect(getState().ui.preview?.server?.url).toBe(url);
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
