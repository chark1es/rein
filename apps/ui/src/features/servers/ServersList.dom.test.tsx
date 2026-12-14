// @vitest-environment jsdom

import { act, type ReactElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { LocalServersView, ThreadSummary } from "@/gen";
import { closePreview, getState } from "@/lib/store/appStore";
import { PreviewPanel } from "../preview/PreviewPanel";
import { SERVER_FRAME_SANDBOX } from "./ServerPage";
import { ServersList } from "./ServersList";
import type { ServersState } from "./serversStore";

const client = vi.hoisted(() => ({
  sameComputer: true,
  transport: "direct",
}));

vi.mock("@/lib/store/appStore", async (original) => {
  const actual = await original<typeof import("@/lib/store/appStore")>();
  return {
    ...actual,
    getClient: () => ({
      get sameComputer() {
        return client.sameComputer;
      },
      get isMock() {
        return client.transport === "mock";
      },
      localServers: false,
      // A server page keeps its thread's list watched (ADR-139); this
      // client never answers.
      onReady: () => () => undefined,
      request: () => new Promise(() => undefined),
    }),
  };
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
  closePreview();
});

afterEach(() => {
  act(() => {
    for (const root of roots) root.unmount();
  });
  roots = [];
  document.body.innerHTML = "";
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

describe("PreviewPanel with a server", () => {
  it("frames the server on its own origin, never the app's", () => {
    const thread = { thread_id: "t1", workspace_path: "/w", host: "h" } as ThreadSummary;
    const container = render(
      <PreviewPanel
        thread={thread}
        path="localhost:5173"
        server={{ port: 5173, url: "http://127.0.0.1:54321/", via: "tunnel" }}
      />,
    );
    const frame = container.querySelector("iframe");
    expect(frame?.getAttribute("src")).toBe("http://127.0.0.1:54321/");
    expect(frame?.getAttribute("sandbox")).toBe(SERVER_FRAME_SANDBOX);
    expect(frame?.getAttribute("sandbox")).not.toContain("allow-top-navigation");
    expect(container.textContent).toContain("localhost:5173");
    expect(container.textContent).toContain("through the preview tunnel");
  });

  it("names the tunnel only for a forwarded page, and not in the phone's narrow bar", () => {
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
});
