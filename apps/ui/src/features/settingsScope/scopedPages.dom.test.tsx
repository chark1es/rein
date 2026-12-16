// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { AutoResumePolicy, ThreadLifecycleSettings } from "@/gen";

type Sent = { type: string; [key: string]: unknown };

/**
 * Two connected computers, atlas in front and orion behind it, each with its
 * own client. `getClient()` is the front's: a Settings page that used it for
 * orion would show up here.
 */
const fake = vi.hoisted(() => {
  const state = {
    focus: "atlas",
    machines: { atlas: { name: "atlas" }, orion: { name: "orion" } } as Record<
      string,
      { name: string }
    >,
    online: { atlas: true, orion: true } as Record<string, boolean>,
  };
  const listeners = new Set<() => void>();
  const clients: Record<string, { sent: Sent[]; request: (body: Sent) => Promise<unknown> }> = {};
  const getClient = vi.fn(() => clients.atlas);
  return { state, listeners, clients, getClient };
});

vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  const { useSyncExternalStore } = await import("react");
  const slice = (key: string) =>
    key in fake.state.online
      ? {
          connection: { status: fake.state.online[key] ? "online" : "offline" },
          threadLifecycle: 4,
          continueAfterRestart: true,
          daemonMachineId: null,
        }
      : undefined;
  return {
    ...actual,
    getClient: fake.getClient,
    clientFor: (key: string) => (fake.state.online[key] ? fake.clients[key] : null),
    sliceFor: (key: string) => slice(key),
    connectedMachines: () => Object.keys(fake.state.online),
    getState: () => fake.state,
    pushToast: () => undefined,
    useApp: <T,>(selector: (state: unknown) => T): T =>
      useSyncExternalStore(
        (listener) => {
          fake.listeners.add(listener);
          return () => fake.listeners.delete(listener);
        },
        () => selector(fake.state),
      ),
  };
});

const { ensureNamespaces } = await import("@/lib/i18n");
await ensureNamespaces(["settings", "common", "shell", "secrets"]);
const { SecretsSettings } = await import("@/features/secrets/SecretsSettings");
const { AutoSettleSettings } = await import("@/features/threads/ThreadSettings");
const { AutoResumeSettings } = await import("@/features/usage/AutoResumeSettings");
const { resetScopedResourcesForTests } = await import("./resource");
const { resetSettingsScope, setSettingsScope } = await import("./scope");
const { SettingsScopeBar } = await import("./SettingsScopeBar");

function lifecycle(overrides: Partial<ThreadLifecycleSettings>): ThreadLifecycleSettings {
  return {
    auto_settle_after_days: 7,
    settle_on_merge: true,
    keep_pull_requests: false,
    ...overrides,
  } as ThreadLifecycleSettings;
}

const POLICY: AutoResumePolicy = {
  failover: true,
  max_wait_ms: 6 * 60 * 60_000,
  prompt: "Continue.",
  jitter_ms: 15_000,
};

/** A computer's daemon: answers reads from `stored` and stores what it is sent. */
function daemon(key: string, settings: ThreadLifecycleSettings, hold = false) {
  let stored = settings;
  let policy = { ...POLICY };
  const client = {
    sent: [] as Sent[],
    request: (body: Sent): Promise<unknown> => {
      client.sent.push(body);
      if (hold) return new Promise(() => undefined);
      switch (body.type) {
        case "get_thread_lifecycle_settings":
          return Promise.resolve({ type: "thread_lifecycle_settings", settings: stored });
        case "set_thread_lifecycle_settings":
          stored = body.settings as ThreadLifecycleSettings;
          return Promise.resolve({ type: "thread_lifecycle_settings", settings: stored });
        case "get_limits":
          return Promise.resolve({ type: "limits", report: { policy, limits: [] } });
        case "set_auto_resume_policy":
          policy = body.policy as AutoResumePolicy;
          return Promise.resolve({ type: "ok" });
        case "get_account_limits_settings":
          return Promise.resolve({
            type: "account_limits_settings",
            settings: { refresh_interval: "off" },
            editable: true,
          });
        default:
          return Promise.reject(new Error(body.type));
      }
    },
  };
  fake.clients[key] = client;
  return client;
}

function sets(client: { sent: Sent[] }, type: string) {
  return client.sent.filter((body) => body.type === type);
}

function notify() {
  for (const listener of fake.listeners) listener();
}

beforeEach(() => {
  fake.state.online = { atlas: true, orion: true };
  fake.getClient.mockClear();
  resetScopedResourcesForTests();
  resetSettingsScope();
});

afterEach(() => {
  cleanup();
  act(() => resetSettingsScope());
});

describe("Settings → Threads under the Settings scope", () => {
  it("shows Mixed where the computers differ, and one change reaches both", async () => {
    const atlas = daemon("atlas", lifecycle({ keep_pull_requests: false }));
    const orion = daemon(
      "orion",
      lifecycle({ auto_settle_after_days: 14, keep_pull_requests: true }),
    );
    render(<AutoSettleSettings />);

    const keep = await screen.findByRole("switch", {
      name: /Keep threads with a pull request: Mixed/,
    });
    expect(screen.getAllByText("Mixed").length).toBeGreaterThanOrEqual(2);

    fireEvent.click(keep);
    await waitFor(() => expect(sets(orion, "set_thread_lifecycle_settings")).toHaveLength(1));
    expect(sets(atlas, "set_thread_lifecycle_settings")).toHaveLength(1);
    // Each keeps its own day count; only the switch changed, on both.
    expect(sets(atlas, "set_thread_lifecycle_settings")[0]?.settings).toMatchObject({
      auto_settle_after_days: 7,
      keep_pull_requests: true,
    });
    expect(sets(orion, "set_thread_lifecycle_settings")[0]?.settings).toMatchObject({
      auto_settle_after_days: 14,
      keep_pull_requests: true,
    });
    // The switch agrees now; the day counts still differ, so they stay Mixed.
    await screen.findByRole("switch", { name: "Keep threads with a pull request" });
    expect(screen.getAllByText("Mixed")).toHaveLength(1);
    // Nothing went through the front computer's own client.
    expect(fake.getClient).not.toHaveBeenCalled();
  });

  it("reads and writes only the chosen computer, not the one in front", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({ auto_settle_after_days: 14 }));
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    render(<AutoSettleSettings />);

    const days = (await screen.findByRole("spinbutton", {
      name: "Days before settling",
    })) as HTMLInputElement;
    expect(days.value).toBe("14");
    expect(screen.queryByText("Mixed")).toBeNull();

    fireEvent.change(days, { target: { value: "30" } });
    fireEvent.blur(days);
    await waitFor(() => expect(sets(orion, "set_thread_lifecycle_settings")).toHaveLength(1));
    expect(sets(orion, "set_thread_lifecycle_settings")[0]?.settings).toMatchObject({
      auto_settle_after_days: 30,
    });
    expect(atlas.sent).toEqual([]);
    expect(fake.getClient).not.toHaveBeenCalled();
  });

  it("never shows one computer's values under another's name while it loads", async () => {
    daemon("atlas", lifecycle({ auto_settle_after_days: 7 }));
    // orion has not answered yet.
    daemon("orion", lifecycle({ auto_settle_after_days: 14 }), true);
    act(() => setSettingsScope({ kind: "computer", key: "atlas", name: "atlas" }));
    render(<AutoSettleSettings />);
    const days = (await screen.findByRole("spinbutton", {
      name: "Days before settling",
    })) as HTMLInputElement;
    expect(days.value).toBe("7");

    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    // The very next render has no day field: atlas's 7 is never shown for orion.
    expect(screen.queryByRole("spinbutton", { name: "Days before settling" })).toBeNull();
  });

  it("names a chosen computer that dropped, and draws no controls for it", async () => {
    daemon("atlas", lifecycle({}));
    daemon("orion", lifecycle({}));
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    render(
      <>
        <SettingsScopeBar />
        <AutoSettleSettings />
      </>,
    );
    await screen.findByRole("spinbutton", { name: "Days before settling" });

    act(() => {
      fake.state.online = { atlas: true, orion: false };
      notify();
    });
    expect(screen.getByText(/orion is not reachable/)).toBeTruthy();
    expect(screen.queryByRole("spinbutton", { name: "Days before settling" })).toBeNull();
    expect(screen.queryAllByRole("switch")).toEqual([]);
  });

  it("skips an offline computer under All computers and says so", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    fake.state.online = { atlas: true, orion: false };
    render(
      <>
        <SettingsScopeBar />
        <AutoSettleSettings />
      </>,
    );
    expect(screen.getByText(/orion is not connected/)).toBeTruthy();
    const keep = await screen.findByRole("switch", { name: "Keep threads with a pull request" });
    fireEvent.click(keep);
    await waitFor(() => expect(sets(atlas, "set_thread_lifecycle_settings")).toHaveLength(1));
    expect(orion.sent).toEqual([]);
  });
});

describe("Settings → Auto-resume under the Settings scope", () => {
  it("saves the policy on the chosen computer only", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    render(<AutoResumeSettings />);

    fireEvent.click(await screen.findByRole("button", { name: "Save policy" }));
    await waitFor(() => expect(sets(orion, "set_auto_resume_policy")).toHaveLength(1));
    expect(atlas.sent).toEqual([]);
    expect(fake.getClient).not.toHaveBeenCalled();
  });

  it("saves the policy on every connected computer under All computers", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    render(<AutoResumeSettings />);

    fireEvent.click(await screen.findByRole("button", { name: "Save policy" }));
    await waitFor(() => expect(sets(orion, "set_auto_resume_policy")).toHaveLength(1));
    expect(sets(atlas, "set_auto_resume_policy")).toHaveLength(1);
    // The count read with the policy is never sent back.
    expect(sets(orion, "set_auto_resume_policy")[0]?.policy).not.toHaveProperty("observed");
  });
});

describe("Settings → Secrets, which each computer keeps for itself", () => {
  it("reads the chosen computer's secrets, not the one in front", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    render(<SecretsSettings />);
    await waitFor(() =>
      expect(orion.sent.map((body) => body.type)).toContain("get_secrets_status"),
    );
    expect(atlas.sent).toEqual([]);
    expect(fake.getClient).not.toHaveBeenCalled();
  });
});
