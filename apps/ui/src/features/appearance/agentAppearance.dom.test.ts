// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { AppAppearanceChange, AppAppearanceResult, ClientRequest } from "@/gen";
import type { AppAppearanceCall, ReinClient } from "@/lib/client/client";

/** The connected computers, who hears a hello, and the last toast. */
const app = vi.hoisted(() => ({
  clients: new Map<string, unknown>(),
  /** The app's own client while no computer is in front, and whether it is online. */
  front: null as unknown,
  online: false,
  ready: new Set<(key: string) => void>(),
  toast: null as { action?: { onClick: () => void }; onDismiss?: () => void } | null,
}));

vi.mock("@/lib/store/appStore", async (original) => {
  const actual = await original<typeof import("@/lib/store/appStore")>();
  return {
    ...actual,
    getState: () => {
      const state = actual.getState();
      const status = app.online ? "online" : "offline";
      return { ...state, focus: null, connection: { ...state.connection, status } };
    },
    clientFor: (key: string | null) => (key === null ? app.front : app.clients.get(key)) ?? null,
    connectedMachines: () => [...app.clients.keys()],
    onMachineReady: (listener: (key: string) => void) => {
      app.ready.add(listener);
      return () => app.ready.delete(listener);
    },
    pushToast: (input: typeof app.toast) => {
      app.toast = input;
      return "toast";
    },
  };
});

import { getThreadSettings, reloadThreadSettings } from "@/features/threads/settings";
import { getState, setTheme } from "@/lib/store/appStore";
import {
  getAppearance,
  reloadAppearance,
  setCustomCss,
  setCustomTheme,
  setPalette,
} from "@/lib/theme/appearance";
import { getThreadRowLayout, reloadThreadRowLayout } from "@/lib/threadRowLayout";
import { answerAppearance, startAgentAppearance } from "./agentAppearance";

// jsdom has none, and the system scheme asks it.
window.matchMedia ??= (() => ({ matches: false })) as unknown as typeof window.matchMedia;

const HARBOUR = {
  name: "Harbour",
  light: { bg: "#f7f9fb", side: "#eaf0f4", fg: "#14222e", accent: "#1f6fd1" },
  dark: { bg: "#111a22", side: "#0c1319", fg: "#e3ebf2", accent: "#3b82e6" },
};

const update = (change: AppAppearanceChange, preview = false) =>
  answerAppearance({ op: "update", change, preview });

function view(result: AppAppearanceResult) {
  if (result.result !== "ok") throw new Error(result.message);
  return result.view;
}

function reset() {
  app.toast?.onDismiss?.();
  app.toast = null;
  app.clients.clear();
  app.front = null;
  app.online = false;
  window.localStorage.clear();
  setTheme("system");
  window.localStorage.clear();
  reloadAppearance();
  reloadThreadRowLayout();
  reloadThreadSettings();
}

beforeEach(reset);
afterEach(() => {
  vi.restoreAllMocks();
  reset();
});

describe("agents and this app's look", () => {
  it("reads the look, and says custom CSS is on without showing it", async () => {
    setCustomCss("p { color: teal; }");
    const result = await answerAppearance({ op: "read" });
    expect(view(result)).toMatchObject({
      scheme: "system",
      theme: "quiet",
      custom_theme: null,
      custom_css_on: true,
      sidebar: { project: true, pull_request: true, working_section: true },
      low_contrast: [],
    });
    expect(JSON.stringify(result)).not.toContain("teal");
  });

  it("changes only what it is told, with the settings' own storage", async () => {
    await update({ theme: "paper", scheme: "dark", sidebar: { branch: false } });
    expect(getAppearance().palette).toBe("paper");
    expect(getState().ui.theme).toBe("dark");
    expect(getThreadRowLayout()).toMatchObject({ project: true, branch: false });
    expect(getThreadSettings().groupByProject).toBe(false);
    // A reload finds the same.
    reloadAppearance();
    reloadThreadRowLayout();
    expect(getAppearance().palette).toBe("paper");
    expect(getThreadRowLayout().branch).toBe(false);
  });

  it("previews without saving, showing or offering Undo", async () => {
    const result = await update({ custom_theme: HARBOUR }, true);
    expect(view(result)).toMatchObject({ theme: "custom", custom_theme: HARBOUR });
    expect(getAppearance()).toMatchObject({ palette: "quiet", custom: null });
    expect(app.toast).toBeNull();
  });

  it("names the mode whose text cannot be read", async () => {
    const light = { bg: "#ffffff", side: "#101010", fg: "#222222", accent: "#1f6fd1" };
    const result = await update({ custom_theme: { ...HARBOUR, light } }, true);
    expect(view(result).low_contrast).toEqual(["light"]);
  });

  it("refuses a colour that is not one, and a theme that is not there", async () => {
    const bad = { ...HARBOUR, light: { ...HARBOUR.light, bg: "url(https://example.com)" } };
    expect((await update({ custom_theme: bad })).result).toBe("err");
    expect((await update({ theme: "custom" })).result).toBe("err");
    expect((await update({ theme: "neon" as "quiet" })).result).toBe("err");
    expect(getAppearance()).toMatchObject({ palette: "quiet", custom: null });
  });

  it("undoes several changes at once, the person's own theme included", async () => {
    setCustomTheme({ ...HARBOUR, name: "Mine" });
    setPalette("graphite");
    await update({ custom_theme: HARBOUR });
    await update({ sidebar: { provider: false, group_by_project: true } });
    app.toast?.action?.onClick();
    expect(getAppearance()).toMatchObject({ palette: "graphite", custom: { name: "Mine" } });
    expect(getThreadRowLayout().provider).toBe(true);
    expect(getThreadSettings().groupByProject).toBe(false);
  });

  it("keeps what the person changed after the agent", async () => {
    await update({ theme: "paper", scheme: "dark" });
    setPalette("contrast");
    app.toast?.action?.onClick();
    expect(getAppearance().palette).toBe("contrast");
    expect(getState().ui.theme).toBe("system");
  });

  it("keeps what the person changed between two of the agent's changes", async () => {
    await update({ theme: "paper" });
    setPalette("contrast");
    await update({ sidebar: { branch: false } });
    app.toast?.action?.onClick();
    expect(getAppearance().palette).toBe("contrast");
    expect(getThreadRowLayout().branch).toBe(true);
  });

  it("raises nothing when nothing changes", async () => {
    await update({ theme: "quiet" });
    expect(app.toast).toBeNull();
  });
});

/** A computer's client: what it was sent, and a way to call the app. */
function computer(supported: boolean) {
  const sent: Extract<ClientRequest, { type: "app_appearance" }>["request"][] = [];
  const calls = new Set<(call: AppAppearanceCall) => void>();
  const stops = new Set<() => void>();
  const client = {
    appAppearance: supported,
    request: async (body: ClientRequest) => {
      if (body.type === "app_appearance") sent.push(body.request);
      return { type: "ack" };
    },
    onAppAppearanceCall: (listener: (call: AppAppearanceCall) => void) => {
      calls.add(listener);
      return () => calls.delete(listener);
    },
    onStop: (listener: () => void) => {
      stops.add(listener);
      return () => stops.delete(listener);
    },
  };
  return {
    client: client as unknown as ReinClient,
    sent,
    calls,
    stop: () => {
      for (const listener of [...stops]) listener();
    },
  };
}

describe("offering this app to agents", () => {
  it("offers itself to every computer that knows how, and again in front", async () => {
    const near = computer(true);
    const old = computer(false);
    app.clients.set("near", near.client).set("old", old.client);
    vi.spyOn(document, "hasFocus").mockReturnValue(false);
    const stop = startAgentAppearance();
    expect(near.sent).toEqual([{ type: "host", active: false, version: 1 }]);
    expect(old.sent).toEqual([]);

    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    window.dispatchEvent(new Event("focus"));
    expect(near.sent.at(-1)).toEqual({ type: "host", active: true, version: 1 });

    // A new hello offers again, without listening twice.
    for (const listener of app.ready) listener("near");
    expect(near.sent).toHaveLength(3);
    expect(near.calls.size).toBe(1);

    for (const listener of near.calls) listener({ callId: 9, op: { op: "read" } });
    await vi.waitFor(() =>
      expect(near.sent.at(-1)).toMatchObject({
        type: "reply",
        call_id: 9,
        result: { result: "ok" },
      }),
    );

    near.stop();
    expect(near.calls.size).toBe(0);
    stop();
    expect(app.ready.size).toBe(0);
  });

  it("offers itself to this device's own computer while none is in front", () => {
    const own = computer(true);
    const other = computer(true);
    app.front = own.client;
    app.online = true;
    app.clients.set("machine:B", other.client);
    const stop = startAgentAppearance();
    expect(own.sent).toHaveLength(1);
    expect(own.calls.size).toBe(1);
    expect(other.sent).toHaveLength(1);

    // Its hello is announced as `local`, which names no kept client.
    for (const listener of app.ready) listener("local");
    expect(own.sent).toHaveLength(2);
    expect(own.calls.size).toBe(1);
    // Another computer's hello is that computer's alone.
    for (const listener of app.ready) listener("machine:B");
    expect(own.sent).toHaveLength(2);
    expect(other.sent).toHaveLength(2);

    stop();
    expect(own.calls.size).toBe(0);
    expect(other.calls.size).toBe(0);
  });

  it("meets this device's own computer on its hello, and again after a stop", () => {
    const own = computer(true);
    app.front = own.client;
    const stop = startAgentAppearance();
    // Not connected yet: nothing to offer to, and nothing left listening.
    expect(own.sent).toEqual([]);
    expect(own.calls.size).toBe(0);

    app.online = true;
    for (const listener of app.ready) listener("local");
    expect(own.sent).toHaveLength(1);
    expect(own.calls.size).toBe(1);

    own.stop();
    expect(own.calls.size).toBe(0);
    for (const listener of app.ready) listener("local");
    expect(own.sent).toHaveLength(2);
    expect(own.calls.size).toBe(1);
    stop();
    expect(own.calls.size).toBe(0);
  });
});
