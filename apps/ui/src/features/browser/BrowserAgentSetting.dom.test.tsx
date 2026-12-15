// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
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
  };
}

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => daemon.device,
  onClientChange: () => () => undefined,
}));

import { ensureNamespaces } from "@/lib/i18n";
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
});
