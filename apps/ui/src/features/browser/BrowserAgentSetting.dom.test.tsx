// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { BrowserAgentSettings, ClientRequest } from "@/gen";

/**
 * One computer, as its daemon behaves: it keeps the setting, and pushes
 * `browser_agent_changed` to every connection that read it.
 */
const daemon = vi.hoisted(() => ({
  on: false,
  watchers: new Set<(settings: BrowserAgentSettings) => void>(),
  /** The device this test renders the switch on. */
  device: null as unknown,
}));

function connect() {
  const listeners = new Set<(settings: BrowserAgentSettings) => void>();
  const hear = (settings: BrowserAgentSettings) => {
    for (const listener of [...listeners]) listener(settings);
  };
  return {
    request: async (body: ClientRequest) => {
      if (body.type !== "browser") throw new Error("not a browser request");
      const request = body.request;
      if (request.type === "get_settings") daemon.watchers.add(hear);
      if (request.type === "set_agent_access") {
        daemon.on = request.enabled;
        for (const watcher of [...daemon.watchers]) watcher({ agent_access: daemon.on });
      }
      return { type: "browser_settings", settings: { agent_access: daemon.on }, editable: true };
    },
    onBrowserAgentChanged: (listener: (settings: BrowserAgentSettings) => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    onReady: () => () => undefined,
  };
}

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => daemon.device,
  onClientChange: () => () => undefined,
}));

import type { ReinClient } from "@/lib/client/client";
import { ensureNamespaces } from "@/lib/i18n";
import { BrowserDaemon } from "@/test/browserDaemon";
import { BrowserAgentSetting } from "./BrowserAgentSetting";

await ensureNamespaces(["settings"]);

const settle = () =>
  act(async () => {
    for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setTimeout(resolve, 0));
  });

const theSwitch = () => screen.getByRole("switch", { name: "Agent browser access" });

beforeEach(() => {
  daemon.on = false;
  daemon.watchers.clear();
});

afterEach(() => {
  cleanup();
});

describe("Labs → Agent browser access", () => {
  it("shows the setting turned on from the phone without reopening Settings", async () => {
    daemon.device = connect();
    render(<BrowserAgentSetting />);
    await settle();
    expect(theSwitch().getAttribute("aria-checked")).toBe("false");
    // The phone turns it on.
    await act(async () => {
      await connect().request({
        type: "browser",
        request: { type: "set_agent_access", enabled: true },
      });
    });
    expect(theSwitch().getAttribute("aria-checked")).toBe("true");
  });

  it("shows another device the setting this desktop turned off", async () => {
    daemon.on = true;
    // The other device (a phone, or a second desktop) has Settings open.
    daemon.device = connect();
    const other = render(<BrowserAgentSetting />).container;
    // This desktop has it open too, on its own connection.
    daemon.device = connect();
    const desktop = render(<BrowserAgentSetting />).container;
    await settle();
    const switchIn = (where: HTMLElement) =>
      within(where).getByRole("switch", { name: "Agent browser access" });
    expect(switchIn(other).getAttribute("aria-checked")).toBe("true");
    await act(async () => {
      fireEvent.click(switchIn(desktop));
    });
    await settle();
    expect(switchIn(desktop).getAttribute("aria-checked")).toBe("false");
    expect(switchIn(other).getAttribute("aria-checked")).toBe("false");
  });

  it("shows a change made on another device while this one was reconnecting, without reopening", async () => {
    const computer = new BrowserDaemon({ agentAccess: false });
    const client: ReinClient = computer.client();
    client.start();
    daemon.device = client;
    render(<BrowserAgentSetting />);
    // Off is also how it looks while loading: wait until it was read.
    await waitFor(() => expect(theSwitch().hasAttribute("data-disabled")).toBe(false));
    expect(theSwitch().getAttribute("aria-checked")).toBe("false");
    const before = computer.live();
    // The socket drops; the phone turns access on before this desktop is back.
    await act(async () => {
      before?.drop();
      computer.setAccess(true);
    });
    // Not inside `act`, which holds back every render until it ends.
    await waitFor(() => expect(theSwitch().getAttribute("aria-checked")).toBe("true"));
    // The new connection hears the next change, too.
    await act(async () => {
      computer.setAccess(false);
    });
    expect(theSwitch().getAttribute("aria-checked")).toBe("false");
    client.stop();
  });

  it("lets scripts be turned on only once browsing is, and follows them too", async () => {
    const computer = new BrowserDaemon({ agentAccess: false });
    const client: ReinClient = computer.client();
    client.start();
    daemon.device = client;
    render(<BrowserAgentSetting />);
    const scripts = () => screen.queryByRole("switch", { name: "Agents can run JavaScript" });
    await vi.waitFor(() => expect(theSwitch().hasAttribute("data-disabled")).toBe(false));
    // In its place from the start, so nothing under it moves, and not usable yet.
    expect(scripts()?.hasAttribute("data-disabled")).toBe(true);
    await act(async () => {
      fireEvent.click(theSwitch());
    });
    // Off until asked for.
    await vi.waitFor(() => expect(scripts()?.hasAttribute("data-disabled")).toBe(false));
    expect(scripts()?.getAttribute("aria-checked")).toBe("false");
    await act(async () => {
      fireEvent.click(scripts() as HTMLElement);
    });
    await vi.waitFor(() => expect(scripts()?.getAttribute("aria-checked")).toBe("true"));
    expect(computer.scripts).toBe(true);
    // Taken back on another device, then off with browsing itself.
    await act(async () => {
      computer.setScripts(false);
    });
    expect(scripts()?.getAttribute("aria-checked")).toBe("false");
    await act(async () => {
      computer.setAccess(false);
    });
    expect(scripts()?.hasAttribute("data-disabled")).toBe(true);
    client.stop();
  });

  it("shows no script switch for a computer that has no such setting", async () => {
    daemon.on = true;
    daemon.device = connect();
    render(<BrowserAgentSetting />);
    await settle();
    expect(theSwitch().getAttribute("aria-checked")).toBe("true");
    expect(screen.getAllByRole("switch")).toHaveLength(1);
  });
});
