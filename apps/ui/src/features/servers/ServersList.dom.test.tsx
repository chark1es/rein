// @vitest-environment jsdom

import { act, type ReactElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import type { LocalServersView, ThreadSummary } from "@/gen";
import { openLocalLink } from "@/lib/browserLinks";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { emitLocalServersFrame } from "@/lib/client/frames";
import { ensureNamespaces } from "@/lib/i18n";
import { closePreview, getState, navigate, openPreview, useApp } from "@/lib/store/appStore";
import { PreviewPanel } from "../preview/PreviewPanel";
import {
  GONE_GRACE_MS,
  openForwardKeys,
  planFor,
  RETIRE_MS,
  serverPreview,
  stopAllForwards,
} from "./openServer";
import { SERVER_FRAME_SANDBOX } from "./ServerPage";
import { ServersList } from "./ServersList";
import { resetServersStore, type ServersState } from "./serversStore";

// The list renders inside the lazily loaded preview pane, which awaits these
// namespaces with its code (docs/performance.md).
await ensureNamespaces(PANE_NAMESPACES.previewPanel);

const client = vi.hoisted(() => {
  const state = {
    sameComputer: true,
    transport: "direct",
    /** Whether the computer answers a watch (with 5173 listed). */
    answers: false,
    /** Whether the computer refuses a watch instead. */
    rejects: false,
    tunnel: "available" as "available" | "turned_off",
    /** Every Stop the list asked for. */
    stops: [] as { thread_id: string | null | undefined; port: number | undefined }[],
    /** Whether the computer refuses a Stop. */
    stopFails: false,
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
    request: (body: { request: { type: string; thread_id?: string | null; port?: number } }) => {
      if (body.request.type === "stop") {
        state.stops.push({ thread_id: body.request.thread_id, port: body.request.port });
        return state.stopFails
          ? Promise.reject(new Error("the server could not be stopped"))
          : Promise.resolve({ type: "ack" });
      }
      return state.rejects && body.request.type === "watch"
        ? Promise.reject(new Error("the computer could not list servers"))
        : state.answers && body.request.type === "watch" && body.request.thread_id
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
          : new Promise(() => undefined);
    },
  };
  return Object.assign(state, { fake });
});

// The system browser: records every address handed to it.
const browser = vi.hoisted(() => ({ opened: [] as string[] }));
vi.mock("@/lib/platform/openExternal", () => ({
  openExternalUrl: async (url: string) => {
    browser.opened.push(url);
  },
}));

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

/** The computer pushes `t1`'s list: 5173 while `listed`, and the tunnel's state. */
function push({
  listed = true,
  tunnel = "available",
}: {
  listed?: boolean;
  tunnel?: LocalServersView["tunnel"];
} = {}) {
  act(() =>
    emitLocalServersFrame(client.fake, {
      thread_id: "t1",
      servers: listed
        ? [
            {
              port: 5173,
              all_interfaces: false,
              process_name: "node",
              pid: 42,
              source: { kind: "agent" },
            },
          ]
        : [],
      discovery: "on",
      tunnel,
    }),
  );
}

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  client.sameComputer = true;
  client.transport = "direct";
  client.answers = false;
  client.rejects = false;
  client.tunnel = "available";
  client.stops = [];
  client.stopFails = false;
  browser.opened = [];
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

  it("offers Stop only where the computer allows it, and asks it to stop that port", async () => {
    const without = render(<ServersList threadId="t1" state={ready()} />);
    expect(button(without, "Stop localhost:5173")).toBeUndefined();
    const container = render(<ServersList threadId="t1" state={ready({ stoppable: true })} />);
    const stop = button(container, "Stop localhost:5173");
    expect(stop?.disabled).toBe(false);
    await act(async () => {
      stop?.click();
    });
    expect(client.stops).toEqual([{ thread_id: "t1", port: 5173 }]);
    // The row stays until the computer reports the server gone.
    expect(container.textContent).toContain("localhost:5173");
    expect(container.querySelector('[role="alert"]')).toBeNull();
  });

  it("says why a Stop failed, and offers it even while the tunnel is off", async () => {
    client.stopFails = true;
    const container = render(
      <ServersList threadId="t1" state={ready({ stoppable: true, tunnel: "turned_off" })} />,
    );
    await act(async () => {
      button(container, "Stop localhost:5173")?.click();
    });
    await settle();
    const words = errorWords(toProtoError(new Error("the server could not be stopped")));
    expect(container.querySelector('[role="alert"]')?.textContent).toContain(words.message);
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
    // Open in browser waits for the tunnel too.
    expect(
      button(container, "Open localhost:5173 in your browser")?.getAttribute("aria-disabled"),
    ).toBe("true");

    // The tunnel comes back on: the page opens a new forward by itself, with
    // no Reload, and never loads the stored address.
    push({ tunnel: "available" });
    await settle();
    expect(shell.listens).toBe(1);
    expect(container.textContent).not.toContain("preview tunnel is off");
    expect(container.querySelector("iframe")?.getAttribute("src")).toBe("http://127.0.0.1:60000/");
    expect(getState().ui.preview?.server?.url).toBe("http://127.0.0.1:60000/");
    expect(
      button(container, "Open localhost:5173 in your browser")?.hasAttribute("aria-disabled"),
    ).toBe(false);
  });

  it("says the list failed when the computer refuses the watch", async () => {
    client.sameComputer = false;
    shell.present = true;
    client.rejects = true;
    const thread = { thread_id: "t1", workspace_path: "/w", host: "h" } as ThreadSummary;
    openPreview("localhost:5173", "t1", { port: 5173, url: "http://127.0.0.1:1/", via: "tunnel" });
    const container = render(<Live thread={thread} />);
    await settle();
    expect(container.querySelector("iframe")).toBeNull();
    const alert = container.querySelector(".q-pv-body [role='alert']");
    const words = errorWords(toProtoError(new Error("the computer could not list servers")));
    expect(alert?.textContent).toContain("localhost:5173");
    expect(alert?.textContent).toContain(words.message);
    expect(shell.listens).toBe(0);
    expect(
      button(container, "Open localhost:5173 in your browser")?.getAttribute("aria-disabled"),
    ).toBe("true");
  });

  it("keeps Open in browser off until the computer has listed the thread's servers", async () => {
    client.sameComputer = false;
    shell.present = true;
    const thread = { thread_id: "t1", workspace_path: "/w", host: "h" } as ThreadSummary;
    openPreview("localhost:5173", "t1", { port: 5173, url: "http://127.0.0.1:1/", via: "tunnel" });
    const container = render(<Live thread={thread} />);
    await settle();
    const open = button(container, "Open localhost:5173 in your browser");
    expect(open?.getAttribute("aria-disabled")).toBe("true");
    act(() => open?.click());
    await settle();
    expect(browser.opened).toEqual([]);
  });

  it("opens the browser on a live forward after a restart that outlasted the grace period", async () => {
    vi.useFakeTimers();
    client.sameComputer = false;
    client.answers = true;
    shell.present = true;
    const thread = { thread_id: "t1", workspace_path: "/w", host: "h" } as ThreadSummary;
    openPreview("localhost:5173", "t1", { port: 5173, url: "http://127.0.0.1:1/", via: "tunnel" });
    const container = render(<Live thread={thread} />);
    await settle();
    const first = getState().ui.preview?.server?.url;
    expect(first).toBe("http://127.0.0.1:60000/");

    // The server stops for longer than the grace period: its forward stops.
    push({ listed: false });
    await act(() => vi.advanceTimersByTimeAsync(GONE_GRACE_MS + 500));
    expect(shell.stops).toBe(1);
    expect(openForwardKeys(client.fake as unknown as ReinClient)).toEqual([]);

    // It restarts on the same port, and Open in browser is pressed without
    // a Reload first: the browser gets a new forward, never the closed port.
    push({ listed: true });
    await settle();
    const open = button(container, "Open localhost:5173 in your browser");
    expect(open?.hasAttribute("aria-disabled")).toBe(false);
    act(() => open?.click());
    await settle();
    expect(shell.listens).toBe(2);
    expect(browser.opened).toEqual(["http://127.0.0.1:60001/"]);
    // The page in the app moves to the live forward too.
    expect(getState().ui.preview?.server?.url).toBe("http://127.0.0.1:60001/");
    expect(container.querySelector("iframe")?.getAttribute("src")).toBe("http://127.0.0.1:60001/");
    // The browser keeps that forward after the page stops showing.
    expect(openForwardKeys(client.fake as unknown as ReinClient)).toEqual(["t1|5173"]);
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

describe("a localhost link clicked in a thread, in the Preview tab", () => {
  const thread = { thread_id: "t1", workspace_path: "/w", host: "h" } as ThreadSummary;
  const frame = (container: HTMLElement) =>
    container.querySelector("iframe")?.getAttribute("src") ?? null;

  beforeEach(() => {
    act(() => navigate({ kind: "thread", threadId: "t1" }));
    client.answers = true;
  });

  it("opens the link's page while the server list is already showing", async () => {
    const container = render(<Live thread={thread} />);
    await settle();
    expect(container.textContent).toContain("localhost:5173");
    expect(frame(container)).toBeNull();
    act(() => {
      openLocalLink("http://localhost:5173/settings?tab=2#top");
    });
    await settle();
    expect(frame(container)).toBe("http://localhost:5173/settings?tab=2#top");
    // Another link: the list shows again and opens that page too.
    act(() => {
      openLocalLink("http://localhost:5173/other");
    });
    await settle();
    expect(frame(container)).toBe("http://localhost:5173/other");
  });

  it("opens the link's page when the list mounts after the click", async () => {
    openLocalLink("http://localhost:5173/settings");
    const container = render(<Live thread={thread} />);
    await settle();
    expect(frame(container)).toBe("http://localhost:5173/settings");
  });

  it("opens an HTTPS link over HTTPS on the same computer", async () => {
    const container = render(<Live thread={thread} />);
    await settle();
    act(() => {
      openLocalLink("https://localhost:5173/a");
    });
    await settle();
    expect(frame(container)).toBe("https://localhost:5173/a");
  });

  it("opens the browser at the page's route on the same computer, over HTTPS", async () => {
    const container = render(<Live thread={thread} />);
    await settle();
    act(() => {
      openLocalLink("https://localhost:5173/a?b=1#c");
    });
    await settle();
    expect(frame(container)).toBe("https://localhost:5173/a?b=1#c");
    act(() => button(container, "Open localhost:5173 in your browser")?.click());
    await settle();
    expect(browser.opened).toEqual(["https://localhost:5173/a?b=1#c"]);
  });

  it("opens the browser at the page's route on a live forward, and keeps the route when the forward changes", async () => {
    vi.useFakeTimers();
    client.sameComputer = false;
    shell.present = true;
    const container = render(<Live thread={thread} />);
    await settle();
    act(() => {
      openLocalLink("http://localhost:5173/settings?tab=2#top");
    });
    await settle();
    expect(frame(container)).toBe("http://127.0.0.1:60000/settings?tab=2#top");
    const open = () => button(container, "Open localhost:5173 in your browser");
    act(() => open()?.click());
    await settle();
    expect(browser.opened).toEqual(["http://127.0.0.1:60000/settings?tab=2#top"]);
    // The server stops past the grace period and starts again: a new forward.
    push({ listed: false });
    await act(() => vi.advanceTimersByTimeAsync(GONE_GRACE_MS + 500));
    push({ listed: true });
    await settle();
    act(() => open()?.click());
    await settle();
    expect(browser.opened.at(-1)).toBe("http://127.0.0.1:60001/settings?tab=2#top");
    // The page in the app moves to the new forward at the same route.
    expect(getState().ui.preview?.server?.route).toBe("/settings?tab=2#top");
    expect(frame(container)).toBe("http://127.0.0.1:60001/settings?tab=2#top");
  });

  it("says another computer's HTTPS link can't open over the tunnel, and opens nothing", async () => {
    client.sameComputer = false;
    shell.present = true;
    const container = render(<Live thread={thread} />);
    await settle();
    act(() => {
      openLocalLink("https://localhost:5173/a");
    });
    await settle();
    expect(frame(container)).toBeNull();
    expect(getState().ui.preview).toBeNull();
    expect(shell.listens).toBe(0);
    expect(container.querySelector("[role='alert']")?.textContent).toContain(
      "https://localhost:5173",
    );
  });

  it("keeps a route that looks like another site's address on the server", async () => {
    const container = render(<Live thread={thread} />);
    await settle();
    for (const [link, page] of [
      ["http://localhost:5173//evil.example/login", "http://localhost:5173//evil.example/login"],
      ["http://localhost:5173/\\evil.example/x", "http://localhost:5173//evil.example/x"],
      [
        "http://localhost:5173/%2F%2Fevil.example/login",
        "http://localhost:5173/%2F%2Fevil.example/login",
      ],
    ] as const) {
      act(() => {
        openLocalLink(link);
      });
      await settle();
      expect(frame(container)).toBe(page);
      expect(new URL(frame(container) ?? "").host).toBe("localhost:5173");
    }
    // A stored route never names another origin either.
    act(() =>
      openPreview("localhost:5173", "t1", {
        port: 5173,
        url: "http://localhost:5173/",
        via: "local",
        route: "//evil.example/login",
      }),
    );
    await settle();
    expect(new URL(frame(container) ?? "").host).toBe("localhost:5173");
  });
});
