// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  AutoResumePolicy,
  ManagedPolicySummary,
  ThreadLifecycleSettings,
  WorktreeSettings as WorktreeValue,
} from "@/gen";
import { renderOpen } from "@/test/computers";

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
    /** A computer whose link is neither up nor given up, over `online`. */
    link: {} as Record<string, { status: string; downSince?: number | null }>,
    // The computer in front's connection, as the store keeps it.
    connection: { status: "online" },
  };
  const listeners = new Set<() => void>();
  const clients: Record<string, { sent: Sent[]; request: (body: Sent) => Promise<unknown> }> = {};
  // The app's own client is the computer in front's, as the store's is.
  const getClient = vi.fn(() => clients[state.focus]);
  const noThreads = {};
  /** Each computer's thread-settings version; 4 settles on a merged pull request. */
  const lifecycle: Record<string, number> = {};
  /** Each managed computer's policy; the object is stable, as the store's own is. */
  const policies: Record<string, ManagedPolicySummary> = {};
  const openThread = vi.fn();
  return { state, listeners, clients, getClient, noThreads, lifecycle, policies, openThread };
});

vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  const { useSyncExternalStore } = await import("react");
  const slice = (key: string) =>
    key in fake.state.online
      ? {
          connection: fake.state.link[key] ?? {
            status: fake.state.online[key] ? "online" : "offline",
          },
          threadLifecycle: fake.lifecycle[key] ?? 4,
          continueAfterRestart: true,
          managedPolicy: fake.policies[key] ?? null,
          daemonMachineId: null,
          localHostId: `host-${key}`,
          // The slice is stable, as the store's own is.
          threads: fake.noThreads,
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
    openThread: fake.openThread,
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
await ensureNamespaces([
  "settings",
  "common",
  "shell",
  "secrets",
  "pullRequests",
  "memory",
  "thread",
]);
const { WorktreeSettings } = await import("@/features/worktrees/WorktreeSettings");
const { ManagedFolderSettings } = await import("@/features/projects/ManagedFolderSettings");
const { SchedulesSettings } = await import("@/features/schedules/SchedulesSettings");
const { MemorySettingsForm } = await import("@/features/memory/MemorySettings");
const { SourceControlSettings } = await import("@/features/source-control/SourceControlSettings");
const { ThreadSettings: TitleSettings } = await import(
  "@/features/text-generation/TextGenerationSettings"
);
const { installPopupStubs } = await import("@/test/popups");
const { resetTextGenerationForTests } = await import(
  "@/features/text-generation/textGenerationStore"
);
const { setSchedulesRequesterForTests } = await import("@/features/schedules/store");
const { ForgeSettings } = await import("@/features/forge/ForgeSettings");
const { createHarnessStore } = await import("@/features/harnesses/harnessStore");
const { resetComputerStoresForTests } = await import("./ScopedPage");
const { SecretsSettings } = await import("@/features/secrets/SecretsSettings");
const { AutoSettleSettings, SuggestionSettings } = await import(
  "@/features/threads/ThreadSettings"
);
const { AutoResumeSettings } = await import("@/features/usage/AutoResumeSettings");
const { PreviewTunnelSetting } = await import("@/features/access/AccessSettings");
const { ProxySettings } = await import("@/features/proxy/ProxySettings");
const { HarnessSettings } = await import("@/features/harnesses/HarnessSettings");
const { resetScopedResourcesForTests } = await import("./resource");
const { beginSettingsVisit, resetSettingsScope, setSettingsScope } = await import("./scope");
const { ScopedPage } = await import("./ScopedPage");
const { SCOPE_GRACE_MS } = await import("./scope");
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
/** What each computer keeps for the other pages: its worktree settings and forge accounts. */
const own = {
  /** Each computer's memory settings, over the defaults. */
  memory: {} as Record<string, Record<string, unknown>>,
  /** Each computer's configured ACP agents. */
  acpAgents: {} as Record<string, unknown[]>,
  /** Computers that answer "this device may not change it" (no admin scope). */
  readOnly: new Set<string>(),
  textGeneration: {} as Record<string, unknown>,
  generators: {} as Record<string, { id: string; name: string; model: string }[]>,
  worktrees: {} as Record<string, WorktreeValue>,
  accounts: {} as Record<string, string[]>,
};

function daemon(key: string, settings: ThreadLifecycleSettings, hold = false) {
  let stored = settings;
  let policy = { ...POLICY };
  let tunnel = true;
  let memory: Record<string, unknown> = {
    enabled: true,
    automatic_retrieval: true,
    core_budget_tokens: 800,
    relevant_budget_tokens: 1000,
    working_retention_days: 7,
    archive_unused_after_days: null,
    review_agent_project_memories: false,
    ...own.memory[key],
  };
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
            editable: !own.readOnly.has(key),
          });
        case "set_account_limits_settings":
          return Promise.resolve({
            type: "account_limits_settings",
            settings: body.settings,
            editable: !own.readOnly.has(key),
          });
        case "local_servers": {
          const inner = body.request as { type: string; enabled?: boolean };
          if (inner.type === "set_tunnel_enabled") tunnel = inner.enabled === true;
          return Promise.resolve({
            type: "preview_tunnel_settings",
            settings: { enabled: tunnel },
            editable: !own.readOnly.has(key),
          });
        }
        case "get_worktree_settings":
          return Promise.resolve({ type: "worktree_settings", settings: own.worktrees[key] });
        case "get_worktree_cleanup":
          return Promise.resolve({
            type: "worktree_cleanup",
            report: {
              checked_at: new Date().toISOString(),
              removed: [],
              kept: [{ path: "/wt/api/a", branch: "rein/a", title: "A", reason: "not_merged" }],
            },
          });
        case "set_worktree_settings":
          own.worktrees[key] = body.settings as (typeof own.worktrees)[string];
          return Promise.resolve({ type: "worktree_settings", settings: own.worktrees[key] });
        case "list_harness_versions":
          return Promise.resolve({
            type: "harness_versions",
            harnesses: [
              {
                harness: key === "orion" ? "opencode" : "claude_code",
                installed: "1.0.0",
                latest: null,
                update_available: false,
                method: null,
                path: null,
              },
            ],
          });
        case "list_acp_agents":
          return Promise.resolve({ type: "acp_agents", agents: own.acpAgents[key] ?? [] });
        case "probe_acp_agent":
          return Promise.resolve({
            type: "acp_agent_probe",
            probe: { id: body.id, installed: true, models: [], modes: [] },
          });
        case "list_harness_models":
          // orion lists two OpenCode models; atlas lists none.
          return Promise.resolve({
            type: "harness_models",
            catalogs:
              key === "orion"
                ? [
                    {
                      harness: "opencode",
                      status: "ready",
                      models: [{ id: "o-one" }, { id: "o-two" }],
                      source: { kind: "harness" },
                      fetched_at: null,
                    },
                  ]
                : [],
          });
        case "get_text_generation_settings":
          return Promise.resolve({
            type: "text_generation_settings",
            settings: own.textGeneration[key],
          });
        case "add_text_generator": {
          const draft = body.generator as { name: string; model: string };
          const added = { id: `tg_${key}_new`, name: draft.name, model: draft.model };
          own.generators[key] = [...(own.generators[key] ?? []), added];
          return Promise.resolve({
            type: "text_generator",
            generator: {
              ...added,
              kind: "open_ai_compatible",
              base_url: "https://example.invalid/v1",
              has_api_key: true,
            },
          });
        }
        case "list_text_generators":
          return Promise.resolve({
            type: "text_generators",
            generators: (own.generators[key] ?? []).map((generator) => ({
              ...generator,
              kind: "open_ai_compatible",
              base_url: "https://example.invalid/v1",
              has_api_key: false,
            })),
          });
        case "test_text_generator":
          return Promise.resolve({
            type: "text_generator_tested",
            report: { ok: true, reply: "A title", latency_ms: 12, error: null },
          });
        case "set_text_generation_settings":
          own.textGeneration[key] = body.settings;
          return Promise.resolve({ type: "text_generation_settings", settings: body.settings });
        case "memory": {
          const inner = body.request as { type: string; update?: Record<string, unknown> };
          if (inner.type === "set_settings") memory = { ...memory, ...inner.update };
          if (inner.type === "get_settings" || inner.type === "set_settings") {
            return Promise.resolve({
              type: "memory_settings",
              settings: {
                settings: memory,
                projects: [],
                editable: !own.readOnly.has(key),
                can_write: true,
              },
            });
          }
          return new Promise(() => undefined);
        }
        case "list_worktrees":
          return Promise.resolve({ type: "worktrees", worktrees: [] });
        case "get_project_settings":
          return Promise.resolve({
            type: "project_settings",
            settings: {
              managed_root: `/home/${key}/rein`,
              default_managed_root: `/home/${key}/rein`,
            },
          });
        case "forge_list_accounts":
          return Promise.resolve({
            type: "forge_accounts",
            accounts: (own.accounts[key] ?? []).map((login) => ({
              account_id: `${key}-${login}`,
              forge: "github",
              base_url: "https://github.com",
              username: login,
              display_name: null,
              scopes: [],
              source: "pat",
              created_at: "2026-01-01T00:00:00Z",
            })),
            capabilities: [],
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
  fake.state.link = {};
  fake.getClient.mockClear();
  resetScopedResourcesForTests();
  resetComputerStoresForTests();
  // The computer in front's generators are the app's own list (Voice's too).
  resetTextGenerationForTests();
  resetSettingsScope();
  own.worktrees = {
    atlas: { location: "~/wt-atlas", branch_prefix: "rein/" },
    orion: { location: "/srv/worktrees", branch_prefix: "orion/" },
  };
  own.accounts = { atlas: ["ada"], orion: ["orion-bot"] };
  own.generators = {};
  own.readOnly = new Set();
  own.acpAgents = {};
  own.memory = {};
  for (const key of Object.keys(fake.lifecycle)) delete fake.lifecycle[key];
  for (const key of Object.keys(fake.policies)) delete fake.policies[key];
  const title = { mode: "coding_agent", harness: null, generator_id: null, model: null };
  own.textGeneration = {
    atlas: {
      title,
      source_control: {
        mode: "coding_agent",
        harness: null,
        generator_id: null,
        model: null,
        instructions: null,
      },
    },
    orion: {
      title,
      source_control: {
        mode: "text_generator",
        harness: null,
        generator_id: "tg_orion",
        model: "tiny",
        instructions: null,
      },
    },
  };
});

afterEach(() => {
  cleanup();
  act(() => resetSettingsScope());
});

describe("computers under All computers", () => {
  it("opens the computer in front, folds the others, and keeps an opened one's draft", async () => {
    daemon("atlas", lifecycle({}));
    daemon("orion", lifecycle({}));
    render(<WorktreeSettings />);
    const header = (name: string) =>
      within(screen.getByRole("region", { name })).getByRole("button", { name: new RegExp(name) });
    expect(header("atlas").getAttribute("aria-expanded")).toBe("true");
    expect(header("orion").getAttribute("aria-expanded")).toBe("false");
    // Folded and never opened: nothing of orion's is mounted.
    const orion = screen.getByRole("region", { name: "orion" });
    expect(orion.querySelector("input")).toBeNull();
    fireEvent.click(header("orion"));
    const field = await waitFor(() => {
      const input = orion.querySelector("input:not(:disabled)");
      expect(input).not.toBeNull();
      return input as HTMLInputElement;
    });
    fireEvent.change(field, { target: { value: "~/drafted" } });
    fireEvent.click(header("orion"));
    expect(header("orion").getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(header("orion"));
    expect(orion.querySelector("input")).toBe(field);
    expect(field.value).toBe("~/drafted");
  });
});

describe("Settings → Threads under the Settings scope", () => {
  it("shows orion's values and names atlas when atlas refuses the read", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    daemon("orion", lifecycle({ keep_pull_requests: true }));
    const request = atlas.request;
    atlas.request = (body) =>
      body.type === "get_thread_lifecycle_settings"
        ? Promise.reject(new Error("refused"))
        : request(body);
    renderOpen(<AutoSettleSettings />);
    const keep = await screen.findByRole("switch", { name: "Keep threads with a pull request" });
    expect(keep.getAttribute("aria-checked")).toBe("true");
    expect(screen.getByText(/Couldn.t read these settings on atlas/)).toBeTruthy();
  });

  it("shows Mixed where the computers differ, and one change reaches both", async () => {
    const atlas = daemon("atlas", lifecycle({ keep_pull_requests: false }));
    const orion = daemon(
      "orion",
      lifecycle({ auto_settle_after_days: 14, keep_pull_requests: true }),
    );
    renderOpen(<AutoSettleSettings />);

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
    renderOpen(<AutoSettleSettings />);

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
    renderOpen(<AutoSettleSettings />);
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

describe("a scoped page opened again", () => {
  it("shows a value another device changed meanwhile, and a write carries it", async () => {
    const atlas = daemon("atlas", lifecycle({ auto_settle_after_days: 7 }));
    act(() => setSettingsScope({ kind: "computer", key: "atlas", name: "atlas" }));
    const first = renderOpen(<AutoSettleSettings />);
    const days = (await screen.findByRole("spinbutton", {
      name: "Days before settling",
    })) as HTMLInputElement;
    expect(days.value).toBe("7");
    first.unmount();

    // Another device sets 30 days on atlas while Settings is closed.
    await atlas.request({
      type: "set_thread_lifecycle_settings",
      settings: lifecycle({ auto_settle_after_days: 30 }),
    });
    atlas.sent.length = 0;

    renderOpen(<AutoSettleSettings />);
    await waitFor(() =>
      expect(
        (screen.getByRole("spinbutton", { name: "Days before settling" }) as HTMLInputElement)
          .value,
      ).toBe("30"),
    );
    fireEvent.click(screen.getByRole("switch", { name: "Keep threads with a pull request" }));
    await waitFor(() => expect(sets(atlas, "set_thread_lifecycle_settings")).toHaveLength(1));
    expect(sets(atlas, "set_thread_lifecycle_settings")[0]?.settings).toMatchObject({
      auto_settle_after_days: 30,
      keep_pull_requests: true,
    });
  });
});

describe("Settings → Auto-resume under the Settings scope", () => {
  it("saves the policy on the chosen computer only", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    renderOpen(<AutoResumeSettings />);

    // Save sends what was changed here; nothing changed, nothing to save.
    fireEvent.change(await screen.findByRole("spinbutton", { name: /jitter/i }), {
      target: { value: "30" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save policy" }));
    await waitFor(() => expect(sets(orion, "set_auto_resume_policy")).toHaveLength(1));
    expect(atlas.sent).toEqual([]);
    expect(fake.getClient).not.toHaveBeenCalled();
  });

  it("saves the policy on every connected computer under All computers", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<AutoResumeSettings />);

    // Save sends what was changed here; nothing changed, nothing to save.
    fireEvent.change(await screen.findByRole("spinbutton", { name: /jitter/i }), {
      target: { value: "30" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save policy" }));
    await waitFor(() => expect(sets(orion, "set_auto_resume_policy")).toHaveLength(1));
    expect(sets(atlas, "set_auto_resume_policy")).toHaveLength(1);
    // The count read with the policy is never sent back.
    expect(sets(orion, "set_auto_resume_policy")[0]?.policy).not.toHaveProperty("observed");
    expect(sets(orion, "set_auto_resume_policy")[0]?.policy).toMatchObject({ jitter_ms: 30_000 });
  });

  it("shows a prompt another device saved since the page was last open", async () => {
    daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    const first = renderOpen(<AutoResumeSettings />);
    expect(
      ((await screen.findByRole("textbox", { name: "Resume prompt" })) as HTMLTextAreaElement)
        .value,
    ).toBe("Continue.");
    first.unmount();
    // A phone changes the prompt on orion meanwhile.
    await orion.request({
      type: "set_auto_resume_policy",
      policy: { ...POLICY, prompt: "Keep going." },
    });
    renderOpen(<AutoResumeSettings />);
    const prompt = (await screen.findByRole("textbox", {
      name: "Resume prompt",
    })) as HTMLTextAreaElement;
    await waitFor(() => expect(prompt.value).toBe("Keep going."));
  });

  it("keeps a refused edit, with Save and Reset still usable", async () => {
    daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    const request = orion.request;
    let refuse = true;
    orion.request = (body) => {
      if (body.type === "set_auto_resume_policy" && refuse) {
        orion.sent.push(body);
        refuse = false;
        return Promise.reject(new Error("refused"));
      }
      return request(body);
    };
    renderOpen(<AutoResumeSettings />);
    const prompt = (await screen.findByRole("textbox", {
      name: "Resume prompt",
    })) as HTMLTextAreaElement;
    fireEvent.change(prompt, { target: { value: "Pick it up again." } });
    const save = screen.getByRole("button", { name: "Save policy" });
    fireEvent.click(save);
    await waitFor(() => expect(sets(orion, "set_auto_resume_policy")).toHaveLength(1));
    // Refused: the edit stays, and both buttons work.
    await waitFor(() => expect(save.hasAttribute("disabled")).toBe(false));
    expect(prompt.value).toBe("Pick it up again.");
    expect(screen.getByRole("button", { name: "Reset" }).hasAttribute("disabled")).toBe(false);
    // Trying again stores it and clears the edit.
    fireEvent.click(save);
    await waitFor(() => expect(sets(orion, "set_auto_resume_policy")).toHaveLength(2));
    await waitFor(() => expect(save.hasAttribute("disabled")).toBe(true));
    expect(prompt.value).toBe("Pick it up again.");
  });
});

describe("Settings → Secrets, which each computer keeps for itself", () => {
  it("reads the chosen computer's secrets, not the one in front", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    renderOpen(<SecretsSettings />);
    await waitFor(() =>
      expect(orion.sent.map((body) => body.type)).toContain("get_secrets_status"),
    );
    expect(atlas.sent).toEqual([]);
    expect(fake.getClient).not.toHaveBeenCalled();
  });
});

describe("Settings → Worktrees under the Settings scope", () => {
  it("shows Mixed for the branch prefix and saves one prefix on both, each keeping its own location", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<WorktreeSettings />);

    const prefix = (await screen.findByLabelText("Branch prefix")) as HTMLInputElement;
    await waitFor(() => expect(screen.getAllByText("Mixed").length).toBeGreaterThan(0));
    expect(prefix.value).toBe("");
    fireEvent.change(prefix, { target: { value: "team/" } });
    const group = prefix.closest(".q-group") as HTMLElement;
    fireEvent.click(within(group).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(sets(orion, "set_worktree_settings")).toHaveLength(1));
    expect(sets(atlas, "set_worktree_settings")[0]?.settings).toEqual({
      location: "~/wt-atlas",
      branch_prefix: "team/",
    });
    expect(sets(orion, "set_worktree_settings")[0]?.settings).toEqual({
      location: "/srv/worktrees",
      branch_prefix: "team/",
    });
    expect(fake.getClient).not.toHaveBeenCalled();
  });

  it("lists each computer's own location and worktrees in its own section", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<WorktreeSettings />);

    const atlasSection = screen.getByRole("region", { name: "atlas" });
    const orionSection = screen.getByRole("region", { name: "orion" });
    await waitFor(() =>
      expect((within(orionSection).getByLabelText("Location") as HTMLInputElement).value).toBe(
        "/srv/worktrees",
      ),
    );
    expect((within(atlasSection).getByLabelText("Location") as HTMLInputElement).value).toBe(
      "~/wt-atlas",
    );
    expect(sets(atlas, "list_worktrees")).toHaveLength(1);
    expect(sets(orion, "list_worktrees")).toHaveLength(1);

    // A location is a path on its own computer: saving it there touches no other.
    const field = within(orionSection).getByLabelText("Location");
    fireEvent.change(field, { target: { value: "/data/wt" } });
    fireEvent.click(
      within(field.closest(".q-group") as HTMLElement).getByRole("button", { name: "Save" }),
    );
    await waitFor(() => expect(sets(orion, "set_worktree_settings")).toHaveLength(1));
    expect(sets(orion, "set_worktree_settings")[0]?.settings).toMatchObject({
      location: "/data/wt",
    });
    expect(sets(atlas, "set_worktree_settings")).toHaveLength(0);
  });

  it("cleans up on one computer, once it was confirmed, and says what stays", async () => {
    own.worktrees.orion = {
      location: "/srv/worktrees",
      branch_prefix: "orion/",
      cleanup: { after_days: null },
    };
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<WorktreeSettings />);

    const orionSection = screen.getByRole("region", { name: "orion" });
    const choice = await within(orionSection).findByRole("combobox", {
      name: /Clean up finished worktrees/,
    });
    expect(within(orionSection).getByText(/\.env\.local.*do not come back/)).toBeTruthy();
    expect(within(orionSection).queryByText(/Last checked/)).toBeNull();
    // A daemon from before the cleanup is not offered it, nor asked about it.
    const atlasSection = screen.getByRole("region", { name: "atlas" });
    expect(within(atlasSection).queryByText("Clean up finished worktrees")).toBeNull();
    expect(sets(atlas, "get_worktree_cleanup")).toHaveLength(0);

    fireEvent.click(choice);
    fireEvent.click(await screen.findByRole("option", { name: "After 14 days" }));
    const confirm = await screen.findByRole("button", { name: "Clean up" });
    expect(sets(orion, "set_worktree_settings")).toHaveLength(0);
    fireEvent.click(confirm);
    await waitFor(() => expect(sets(orion, "set_worktree_settings")).toHaveLength(1));
    expect(sets(orion, "set_worktree_settings")[0]?.settings).toMatchObject({
      branch_prefix: "orion/",
      cleanup: { after_days: 14 },
    });
    expect(sets(atlas, "set_worktree_settings")).toHaveLength(0);
    expect(await within(orionSection).findByText("Kept: 1 worktree")).toBeTruthy();
    expect(
      within(orionSection).getByText("Its last commit is not known to be merged"),
    ).toBeTruthy();
  });

  it("reads and writes only the chosen computer, never the one in front", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    renderOpen(<WorktreeSettings />);

    const prefix = (await screen.findByLabelText("Branch prefix")) as HTMLInputElement;
    await waitFor(() => expect(prefix.value).toBe("orion/"));
    expect(screen.queryByRole("region", { name: "atlas" })).toBeNull();
    expect(atlas.sent).toEqual([]);
    expect(orion.sent.map((body) => body.type)).toContain("list_worktrees");
    expect(fake.getClient).not.toHaveBeenCalled();
  });
});

describe("Settings → Projects, one clone folder per computer", () => {
  it("gives each computer's folder field its own id, so each label names its own field", () => {
    const computer = (key: string) => ({ key, name: key, seed: key, online: true, front: false });
    render(
      <>
        <ManagedFolderSettings computer={computer("atlas")} />
        <ManagedFolderSettings computer={computer("orion")} />
      </>,
    );
    const fields = screen.getAllByLabelText("Folder");
    expect(fields).toHaveLength(2);
    expect(fields[0]).not.toBe(fields[1]);
    expect(fields[0]?.id).not.toBe(fields[1]?.id);
  });
});

describe("Settings → Forges under the Settings scope", () => {
  it("lists each computer's own accounts in its own section", async () => {
    daemon("atlas", lifecycle({}));
    daemon("orion", lifecycle({}));
    renderOpen(<ForgeSettings />);
    const orion = screen.getByRole("region", { name: "orion" });
    const atlas = screen.getByRole("region", { name: "atlas" });
    expect(await within(orion).findByText(/orion-bot/)).toBeTruthy();
    expect(await within(atlas).findByText(/ada/)).toBeTruthy();
    expect(within(atlas).queryByText(/orion-bot/)).toBeNull();
  });

  it("asks only the chosen computer for its accounts", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    renderOpen(<ForgeSettings />);
    expect(await screen.findByText(/orion-bot/)).toBeTruthy();
    expect(screen.queryByText(/\bada\b/)).toBeNull();
    expect(atlas.sent).toEqual([]);
    expect(sets(orion, "forge_list_accounts")).toHaveLength(1);
    expect(fake.getClient).not.toHaveBeenCalled();
  });
});

describe("a harness store for another computer", () => {
  it("reads that computer's configured agents through its client, and takes no front frames", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = {
      sent: [] as Sent[],
      request: (body: Sent) => {
        orion.sent.push(body);
        return Promise.resolve({ type: "acp_agents", agents: [{ id: "orion-agent" }] });
      },
    };
    const store = createHarnessStore(() => orion as never, false);
    await store.loadAcpAgents();
    expect(orion.sent.map((body) => body.type)).toEqual(["list_acp_agents"]);
    expect(store.getHarnessState().agents).toEqual([{ id: "orion-agent" }]);
    expect(atlas.sent).toEqual([]);
    // Update frames and front changes are the front's: this store ignores them.
    store.ensureHarnessEvents();
    expect(fake.getClient).not.toHaveBeenCalled();
  });
});

describe("a form of several fields under All computers", () => {
  it("sends only the field changed, so each computer keeps its own prompt", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    await orion.request({
      type: "set_auto_resume_policy",
      policy: { ...POLICY, prompt: "orion's own prompt" },
    });
    orion.sent.length = 0;
    renderOpen(<AutoResumeSettings />);

    const jitter = await screen.findByRole("spinbutton", { name: /jitter/i });
    fireEvent.change(jitter, { target: { value: "45" } });
    fireEvent.click(screen.getByRole("button", { name: "Save policy" }));

    await waitFor(() => expect(sets(orion, "set_auto_resume_policy")).toHaveLength(1));
    expect(sets(orion, "set_auto_resume_policy")[0]?.policy).toMatchObject({
      jitter_ms: 45_000,
      prompt: "orion's own prompt",
    });
    expect(sets(atlas, "set_auto_resume_policy")[0]?.policy).toMatchObject({
      jitter_ms: 45_000,
      prompt: POLICY.prompt,
    });
  });

  it("saves naming rules on each computer, keeping its own prefix style", async () => {
    own.worktrees.atlas = {
      location: null,
      branch_prefix: "rein/",
      naming: { style: "fixed" },
    };
    own.worktrees.orion = {
      location: null,
      branch_prefix: "rein/",
      naming: { style: "semantic" },
    };
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<WorktreeSettings />);
    const rules = (await screen.findByLabelText(/^Naming instructions/)) as HTMLTextAreaElement;
    await waitFor(() => expect(rules.disabled).toBe(false));
    fireEvent.change(rules, { target: { value: " Ticket number first " } });
    fireEvent.click(await screen.findByRole("button", { name: "Save naming instructions" }));
    await waitFor(() => expect(sets(orion, "set_worktree_settings")).toHaveLength(1));
    expect(sets(atlas, "set_worktree_settings")[0]?.settings).toMatchObject({
      naming: { style: "fixed", instructions: "Ticket number first" },
    });
    expect(sets(orion, "set_worktree_settings")[0]?.settings).toMatchObject({
      naming: { style: "semantic", instructions: "Ticket number first" },
    });
  });

  it("clears a Mixed branch prefix to empty on every computer", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<WorktreeSettings />);
    const prefix = (await screen.findByLabelText("Branch prefix")) as HTMLInputElement;
    await waitFor(() => expect(screen.getAllByText("Mixed").length).toBeGreaterThan(0));
    fireEvent.change(prefix, { target: { value: "x" } });
    fireEvent.change(prefix, { target: { value: "" } });
    const group = prefix.closest(".q-group") as HTMLElement;
    fireEvent.click(within(group).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(sets(orion, "set_worktree_settings")).toHaveLength(1));
    expect(sets(orion, "set_worktree_settings")[0]?.settings).toMatchObject({ branch_prefix: "" });
    expect(sets(atlas, "set_worktree_settings")[0]?.settings).toMatchObject({ branch_prefix: "" });
  });

  it("drops an unsaved prefix when the scope moves to another computer", async () => {
    daemon("atlas", lifecycle({}));
    daemon("orion", lifecycle({}));
    act(() => setSettingsScope({ kind: "computer", key: "atlas", name: "atlas" }));
    renderOpen(<WorktreeSettings />);
    const prefix = (await screen.findByLabelText("Branch prefix")) as HTMLInputElement;
    await waitFor(() => expect(prefix.value).toBe("rein/"));
    fireEvent.change(prefix, { target: { value: "typed-for-atlas/" } });
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    await waitFor(() =>
      expect((screen.getByLabelText("Branch prefix") as HTMLInputElement).value).toBe("orion/"),
    );
  });
});

describe("a computer whose link drops while its page is open (ADR-297)", () => {
  let endVisit: () => void = () => undefined;
  const links = (link: typeof fake.state.link) =>
    act(() => {
      fake.state.link = link;
      notify();
    });

  beforeEach(() => {
    daemon("atlas", lifecycle({}));
    daemon("orion", lifecycle({}));
    setSchedulesRequesterForTests(async () => ({ type: "schedules", tasks: [] }) as never);
    endVisit = beginSettingsVisit();
  });
  afterEach(() => {
    vi.useRealTimers();
    act(() => endVisit());
    setSchedulesRequesterForTests(null);
  });

  /** orion's Scheduled tasks with a prompt typed into a new one. */
  async function typeTask(): Promise<HTMLTextAreaElement> {
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    renderOpen(
      <>
        <SettingsScopeBar />
        <ScopedPage>
          <SchedulesSettings />
        </ScopedPage>
      </>,
    );
    fireEvent.click(await screen.findByRole("button", { name: "New task" }));
    const prompt = (await screen.findByRole("textbox", { name: "Prompt" })) as HTMLTextAreaElement;
    fireEvent.change(prompt, { target: { value: "Review the diff." } });
    return prompt;
  }

  it("keeps an unsaved task through a blip, and only holds its Save", async () => {
    const prompt = await typeTask();
    const save = screen.getByRole("button", { name: "Save task" }) as HTMLButtonElement;
    expect(save.disabled).toBe(false);

    links({ orion: { status: "degraded", downSince: Date.now() } });
    // The same field, never mounted again, and nothing says orion is gone.
    expect(screen.getByRole("textbox", { name: "Prompt" })).toBe(prompt);
    expect(prompt.value).toBe("Review the diff.");
    expect(save.disabled).toBe(true);
    expect(screen.queryByText(/orion is not reachable/)).toBeNull();

    links({});
    expect(screen.getByRole("textbox", { name: "Prompt" })).toBe(prompt);
    expect(save.disabled).toBe(false);
  });

  it("says so once the drop lasts, and still keeps what was typed", async () => {
    const prompt = await typeTask();
    vi.useFakeTimers();
    links({ orion: { status: "degraded", downSince: Date.now() } });
    act(() => {
      vi.advanceTimersByTime(SCOPE_GRACE_MS - 1_000);
    });
    expect(screen.queryByText(/orion is not reachable/)).toBeNull();
    act(() => {
      vi.advanceTimersByTime(1_000);
    });
    expect(screen.getByText(/orion is not reachable/)).toBeTruthy();
    expect(screen.getByRole("textbox", { name: "Prompt" })).toBe(prompt);
    expect(prompt.value).toBe("Review the diff.");
  });

  // Seen online earlier in this visit, or not at all yet.
  it.each([true, false])(
    "shows a computer that has not answered yet as loading, without a notice (seen before: %s)",
    async (seen) => {
      if (!seen) act(() => endVisit());
      links({ atlas: { status: "connecting" }, orion: { status: "connecting" } });
      if (!seen) endVisit = beginSettingsVisit();
      render(
        <>
          <SettingsScopeBar />
          <SchedulesSettings />
        </>,
      );
      // Said to a screen reader, and shown as placeholders.
      await waitFor(() =>
        expect(
          screen.getAllByRole("status").some((status) => status.textContent === "Loading…"),
        ).toBe(true),
      );
      expect(document.querySelector('[data-slot="skeleton"]')).not.toBeNull();
      expect(screen.queryByText(/not connected/)).toBeNull();
      expect(screen.queryByText("Offline")).toBeNull();
    },
  );
});

describe("Settings → Scheduled tasks under the Settings scope", () => {
  afterEach(() => setSchedulesRequesterForTests(null));

  it("starts a task on the chosen computer's own harnesses, read through its client", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    setSchedulesRequesterForTests(async () => ({ type: "schedules", tasks: [] }) as never);
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    renderOpen(<SchedulesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "New task" }));
    // orion has OpenCode and atlas has Claude Code: the editor offers orion's.
    expect(await screen.findByRole("combobox", { name: /OpenCode/ })).toBeTruthy();
    expect(orion.sent.map((body) => body.type)).toContain("list_harness_versions");
    expect(atlas.sent).toEqual([]);
    expect(fake.getClient).not.toHaveBeenCalled();
  });

  it("shows orion's model count and refreshes orion's list, never the front's", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    setSchedulesRequesterForTests(async () => ({ type: "schedules", tasks: [] }) as never);
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    renderOpen(<SchedulesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "New task" }));
    expect(await screen.findByText("2 models from OpenCode.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Refresh OpenCode models" }));
    await waitFor(() =>
      expect(sets(orion, "list_harness_models").some((body) => body.refresh === true)).toBe(true),
    );
    expect(sets(atlas, "list_harness_models")).toEqual([]);
    expect(fake.getClient).not.toHaveBeenCalled();
  });

  it("opens a run's thread on orion by orion's scoped id, not on the computer in front", async () => {
    daemon("atlas", lifecycle({}));
    daemon("orion", lifecycle({}));
    fake.openThread.mockClear();
    const run = {
      run_id: 1,
      task_id: "sch_1",
      scheduled_for: "2026-11-23T08:00:00.000Z",
      started_at: "2026-11-23T08:00:01.000Z",
      thread_id: "th_1",
      outcome: "started",
      detail: null,
    };
    const task = {
      task_id: "sch_1",
      name: "Nightly review",
      host: "host-orion",
      workspace_path: "/srv/api",
      harness: "opencode",
      agent_id: null,
      model: null,
      runtime_mode: "approval_required",
      prompt: "Review the diff.",
      schedule: { kind: "daily", time: "09:00" },
      timezone: "UTC",
      destination: "new_thread",
      enabled: true,
      thread_id: null,
      webhook_path_set: false,
      once_consumed: false,
      next_run_at: null,
      last_run: run,
      created_at: "2026-11-20T10:00:00.000Z",
      updated_at: "2026-11-20T10:00:00.000Z",
    };
    setSchedulesRequesterForTests(
      async (request) =>
        (request.type === "list_schedule_runs"
          ? { type: "schedule_runs", runs: [run] }
          : { type: "schedules", tasks: [task] }) as never,
    );
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    renderOpen(<SchedulesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Actions for Nightly review" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "History for Nightly review" }));
    fireEvent.click(await screen.findByRole("button", { name: "Open thread" }));
    const { scopedThreadId } = await import("@/lib/store/machines");
    expect(fake.openThread).toHaveBeenCalledWith(scopedThreadId("orion", "th_1"));
  });
});

/** Opens a ChipSelect's menu; it listens for the pointer down, not the click. */
function openChip(trigger: HTMLElement) {
  fireEvent.pointerDown(trigger, { button: 0, ctrlKey: false, pointerType: "mouse" });
  fireEvent.click(trigger);
}

/** One computer's own group, by its heading, in that computer's section. */
function groupIn(computer: string, heading: string): HTMLElement {
  const region = screen.getByRole("region", { name: computer });
  return within(region).getByRole("heading", { name: heading }).closest(".q-group") as HTMLElement;
}

const messagesIn = (computer: string) => groupIn(computer, "Commit & PR messages");
const titleIn = (computer: string) => groupIn(computer, "Title model");

/** Sets one computer's commit-message setting before the page opens. */
function messages(key: string, setting: Record<string, unknown>) {
  own.textGeneration[key] = {
    ...(own.textGeneration[key] as object),
    source_control: {
      mode: "off",
      harness: null,
      generator_id: null,
      model: null,
      instructions: null,
      ...setting,
    },
  };
}

/** The computer in front changes, as the app does it: no store is reset. */
function bringToFront(key: string) {
  act(() => {
    fake.state.focus = key;
    notify();
  });
}

/** One field changed in Memory settings, as the daemon is sent it. */
function memorySets(client: { sent: Sent[] }) {
  return sets(client, "memory").filter(
    (body) => (body.request as { type: string }).type === "set_settings",
  );
}

// The same mixed settings, with each computer in front: a control one
// computer does not use shows for the other, goes to it alone, and the first
// is named.
describe("controls only some computers use, under All computers", () => {
  beforeEach(() => installPopupStubs());
  afterEach(() => {
    fake.state.focus = "atlas";
  });

  for (const front of ["atlas", "orion"]) {
    it(`keeps Memory's controls for the computer with memory on, ${front} in front`, async () => {
      fake.state.focus = front;
      own.memory = { atlas: { enabled: false } };
      const atlas = daemon("atlas", lifecycle({}));
      const orion = daemon("orion", lifecycle({}));
      renderOpen(<MemorySettingsForm />);
      const toggle = await screen.findByRole("switch", { name: /Send relevant memories/ });
      expect(screen.getByText(/atlas doesn.t use this, so it keeps its own/)).toBeTruthy();
      fireEvent.click(toggle);
      await waitFor(() => expect(memorySets(orion)).toHaveLength(1));
      expect(memorySets(atlas)).toHaveLength(0);
    });

    it(`keeps the budgets for the computer that retrieves on its own, ${front} in front`, async () => {
      fake.state.focus = front;
      own.memory = { atlas: { automatic_retrieval: false } };
      const atlas = daemon("atlas", lifecycle({}));
      const orion = daemon("orion", lifecycle({}));
      renderOpen(<MemorySettingsForm />);
      const core = await screen.findByRole("combobox", { name: /Core notes/ });
      await waitFor(() => expect(core.hasAttribute("disabled")).toBe(false));
      openChip(core);
      fireEvent.click(await screen.findByRole("option", { name: /1,200 tokens/ }));
      await waitFor(() => expect(memorySets(orion)).toHaveLength(1));
      expect(memorySets(orion)[0]?.request).toMatchObject({ update: { core_budget_tokens: 1200 } });
      expect(memorySets(atlas)).toHaveLength(0);
    });
  }
});

/** Makes `client` refuse its next `type` request. */
function refuseNext(
  client: { request: (body: Sent) => Promise<unknown>; sent: Sent[] },
  type: string,
) {
  const request = client.request;
  let refused = false;
  client.request = (body) => {
    if (body.type !== type || refused) return request(body);
    refused = true;
    client.sent.push(body);
    return Promise.reject(new Error("refused"));
  };
}

describe("a worktree setting a computer refuses", () => {
  it("keeps the branch prefix typed when one computer refuses, with Save still usable", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    refuseNext(orion, "set_worktree_settings");
    renderOpen(<WorktreeSettings />);
    const prefix = (await screen.findByLabelText("Branch prefix")) as HTMLInputElement;
    fireEvent.change(prefix, { target: { value: "team/" } });
    const save = within(prefix.closest(".q-group") as HTMLElement).getByRole("button", {
      name: "Save",
    });
    fireEvent.click(save);
    await waitFor(() => expect(sets(atlas, "set_worktree_settings")).toHaveLength(1));
    await waitFor(() => expect(sets(orion, "set_worktree_settings")).toHaveLength(1));
    await waitFor(() => expect(save.hasAttribute("disabled")).toBe(false));
    expect(prefix.value).toBe("team/");
    // Trying again stores it on orion too.
    fireEvent.click(save);
    await waitFor(() => expect(sets(orion, "set_worktree_settings")).toHaveLength(2));
    await waitFor(() => expect(save.hasAttribute("disabled")).toBe(true));
  });

  it("keeps a location typed for orion when orion refuses it", async () => {
    daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    refuseNext(orion, "set_worktree_settings");
    renderOpen(<WorktreeSettings />);
    const section = screen.getByRole("region", { name: "orion" });
    const field = (await within(section).findByLabelText("Location")) as HTMLInputElement;
    await waitFor(() => expect(field.value).toBe("/srv/worktrees"));
    fireEvent.change(field, { target: { value: "/data/wt" } });
    const save = within(field.closest(".q-group") as HTMLElement).getByRole("button", {
      name: "Save",
    });
    fireEvent.click(save);
    await waitFor(() => expect(sets(orion, "set_worktree_settings")).toHaveLength(1));
    await waitFor(() => expect(save.hasAttribute("disabled")).toBe(false));
    expect(field.value).toBe("/data/wt");
  });
});

describe("a computer switched off and on again", () => {
  it("drops the old connection's harness store: a new one reads and acts through the new client", async () => {
    own.acpAgents = {
      orion: [
        {
          id: "agent_o",
          name: "Orion agent",
          command: "agent",
          env: {},
          working_dir: { kind: "thread_workspace" },
          installed: true,
          models: [],
          modes: [],
          efforts: [],
        },
      ],
    };
    daemon("atlas", lifecycle({}));
    const before = daemon("orion", lifecycle({}));
    const first = renderOpen(<HarnessSettings />);
    const section = await screen.findByRole("region", { name: "orion" });
    expect(await within(section).findByText("Orion agent")).toBeTruthy();
    first.unmount();
    // orion is switched off, then on: a new connection, a new client.
    act(() => {
      fake.state.online.orion = false;
      notify();
    });
    const after = daemon("orion", lifecycle({}));
    act(() => {
      fake.state.online.orion = true;
      notify();
    });
    const sentBefore = before.sent.length;
    renderOpen(<HarnessSettings />);
    const reopened = await screen.findByRole("region", { name: "orion" });
    expect(await within(reopened).findByText("Orion agent")).toBeTruthy();
    fireEvent.click(within(reopened).getByRole("button", { name: "Check" }));
    await waitFor(() => expect(sets(after, "probe_acp_agent")).toHaveLength(1));
    expect(sets(after, "list_acp_agents").length).toBeGreaterThan(0);
    // The stopped client is sent nothing more.
    expect(before.sent.slice(sentBefore)).toEqual([]);
  });
});

describe("the lists behind who writes, across a change of the computer in front", () => {
  beforeEach(() => installPopupStubs());
  afterEach(() => {
    fake.state.focus = "atlas";
  });

  it("shows each computer's own generators after orion comes to the front", async () => {
    own.generators = {
      atlas: [{ id: "tg_a", name: "Atlas gen", model: "a-model" }],
      orion: [{ id: "tg_o", name: "Orion gen", model: "o-model" }],
    };
    for (const [key, id] of [
      ["atlas", "tg_a"],
      ["orion", "tg_o"],
    ] as const) {
      own.textGeneration[key] = {
        ...(own.textGeneration[key] as object),
        title: { mode: "text_generator", harness: null, generator_id: id, model: null },
      };
    }
    daemon("atlas", lifecycle({}));
    daemon("orion", lifecycle({}));
    const first = renderOpen(<TitleSettings />);
    await waitFor(() =>
      expect(screen.getByRole("combobox", { name: /^Generator on orion/ }).textContent).toContain(
        "Orion gen",
      ),
    );
    first.unmount();
    // orion comes to the front: the app's own lists (atlas's until now) are
    // not orion's, whatever "the front" meant when they were read.
    bringToFront("orion");
    renderOpen(<TitleSettings />);
    await waitFor(() =>
      expect(screen.getByRole("combobox", { name: /^Generator on orion/ }).textContent).toContain(
        "Orion gen",
      ),
    );
    expect(screen.queryByText(/No text generator on orion/)).toBeNull();
    expect(screen.getByRole("combobox", { name: /^Generator on atlas/ }).textContent).toContain(
      "Atlas gen",
    );
  });

  it("Providers shows orion's failed read under orion, and atlas's generator only under atlas", async () => {
    own.generators = { atlas: [{ id: "tg_a", name: "Atlas gen", model: "a-model" }] };
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    const first = renderOpen(<ProxySettings />);
    await within(screen.getByRole("region", { name: "atlas" })).findByText("Atlas gen");
    first.unmount();
    // orion comes to the front, and its generators cannot be read.
    const request = orion.request;
    orion.request = (body) => {
      if (body.type !== "list_text_generators") return request(body);
      orion.sent.push(body);
      return Promise.reject(new Error("orion did not answer"));
    };
    bringToFront("orion");
    renderOpen(<ProxySettings />);
    const orionSection = screen.getByRole("region", { name: "orion" });
    const atlasSection = screen.getByRole("region", { name: "atlas" });
    expect(await within(orionSection).findByText("orion did not answer")).toBeTruthy();
    expect(within(orionSection).queryByText("Atlas gen")).toBeNull();
    expect(within(orionSection).queryByRole("button", { name: "Test" })).toBeNull();
    expect(await within(atlasSection).findByText("Atlas gen")).toBeTruthy();
    fireEvent.click(within(atlasSection).getByRole("button", { name: "Test" }));
    await waitFor(() => expect(sets(atlas, "test_text_generator")).toHaveLength(1));
    expect(sets(orion, "test_text_generator")).toEqual([]);
  });

  it("lists a generator added on orion while it was in front, once atlas is back in front", async () => {
    installPopupStubs();
    own.generators = { atlas: [{ id: "tg_a", name: "Atlas gen", model: "a-model" }] };
    own.textGeneration.orion = {
      ...(own.textGeneration.orion as object),
      title: { mode: "text_generator", harness: null, generator_id: "tg_orion_new", model: null },
    };
    daemon("atlas", lifecycle({}));
    daemon("orion", lifecycle({}));
    // Threads first, with atlas in front: orion has no generator yet.
    const first = renderOpen(<TitleSettings />);
    expect(await screen.findByText(/No text generator on orion yet/)).toBeTruthy();
    first.unmount();
    // orion comes to the front and a generator is added on it in Providers.
    bringToFront("orion");
    const providers = renderOpen(<ProxySettings />);
    const orionSection = await screen.findByRole("region", { name: "orion" });
    fireEvent.click(await within(orionSection).findByRole("button", { name: /Add generator/ }));
    fireEvent.change(within(orionSection).getByLabelText("Generator name"), {
      target: { value: "Orion new" },
    });
    fireEvent.change(within(orionSection).getByLabelText("Generator base URL"), {
      target: { value: "https://example.com/v1" },
    });
    fireEvent.change(within(orionSection).getByLabelText("Generator model"), {
      target: { value: "o-new" },
    });
    fireEvent.change(within(orionSection).getByLabelText("Generator API key"), {
      target: { value: ["not", "a", "real", "key"].join("-") },
    });
    fireEvent.click(within(orionSection).getByRole("button", { name: "Save generator" }));
    await within(orionSection).findByText("Orion new");
    providers.unmount();
    // Back to atlas in front: Threads lists orion's new generator under orion.
    bringToFront("atlas");
    renderOpen(<TitleSettings />);
    await waitFor(() =>
      expect(screen.getByRole("combobox", { name: /^Generator on orion/ }).textContent).toContain(
        "Orion new",
      ),
    );
    expect(screen.queryByText(/No text generator on orion/)).toBeNull();
  });
});

describe("who writes titles and messages: one section per computer", () => {
  beforeEach(() => installPopupStubs());

  it("offers each computer only its own installed agents", async () => {
    // atlas has Claude Code; orion has only OpenCode.
    messages("atlas", { mode: "coding_agent" });
    messages("orion", { mode: "coding_agent" });
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<SourceControlSettings />);
    await waitFor(() => expect(sets(orion, "list_harness_versions").length).toBeGreaterThan(0));
    await waitFor(() => expect(sets(atlas, "list_harness_versions").length).toBeGreaterThan(0));
    const atlasAgent = await within(messagesIn("atlas")).findByRole("combobox", {
      name: /Coding agent for messages/,
    });
    await waitFor(() => {
      openChip(atlasAgent);
      expect(screen.getByRole("option", { name: /^Claude Code/ })).toBeTruthy();
    });
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    cleanup();
    renderOpen(<SourceControlSettings />);
    const orionAgent = await within(messagesIn("orion")).findByRole("combobox", {
      name: /Coding agent for messages/,
    });
    openChip(orionAgent);
    expect(await screen.findByRole("option", { name: /Follow the thread/ })).toBeTruthy();
    expect(screen.queryByRole("option", { name: /^Claude Code/ })).toBeNull();
  });

  it("names a computer whose harness list failed, and offers it only the thread's agent", async () => {
    messages("orion", { mode: "coding_agent" });
    daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    const request = orion.request;
    orion.request = (body) => {
      if (body.type !== "list_harness_versions") return request(body);
      orion.sent.push(body);
      return Promise.reject(new Error("no answer"));
    };
    renderOpen(<SourceControlSettings />);
    expect(
      await within(await waitFor(() => messagesIn("orion"))).findByText(
        /Couldn.t read the harnesses on orion/,
      ),
    ).toBeTruthy();
  });

  it("keeps a refused edit in its computer's section, with Save still usable", async () => {
    messages("orion", { mode: "coding_agent" });
    daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    refuseNext(orion, "set_text_generation_settings");
    renderOpen(<SourceControlSettings />);
    const group = await waitFor(() => messagesIn("orion"));
    const box = within(group).getByRole("textbox", {
      name: /instructions/i,
    }) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "Short." } });
    const save = within(group).getByRole("button", { name: "Save" });
    fireEvent.click(save);
    await waitFor(() => expect(sets(orion, "set_text_generation_settings")).toHaveLength(1));
    await waitFor(() => expect(save.hasAttribute("disabled")).toBe(false));
    expect(box.value).toBe("Short.");
  });

  it("saves Text generator with that computer's generator in one request, on that computer alone", async () => {
    own.generators = { orion: [{ id: "tg_o", name: "Orion gen", model: "o-model" }] };
    messages("atlas", { mode: "text_generator", generator_id: "tg_a", model: "a-model" });
    messages("orion", { mode: "off" });
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<SourceControlSettings />);
    const group = await waitFor(() => messagesIn("orion"));
    fireEvent.click(within(group).getByRole("radio", { name: "Text generator" }));
    const generator = await within(group).findByRole("combobox", { name: /^Generator on orion/ });
    // Entering Text generator needs a generator picked from orion's own list.
    expect(within(group).getByRole("button", { name: "Save" }).hasAttribute("disabled")).toBe(true);
    openChip(generator);
    fireEvent.click(await screen.findByRole("option", { name: /Orion gen/ }));
    fireEvent.click(within(group).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(sets(orion, "set_text_generation_settings")).toHaveLength(1));
    expect(sets(orion, "set_text_generation_settings")[0]?.settings).toMatchObject({
      source_control: { mode: "text_generator", generator_id: "tg_o" },
    });
    expect(sets(atlas, "set_text_generation_settings")).toHaveLength(0);
  });

  it("clears the generator only on the computer that leaves Text generator", async () => {
    messages("atlas", { mode: "text_generator", generator_id: "tg_a", model: "a-model" });
    messages("orion", { mode: "text_generator", generator_id: "tg_o", model: "o-model" });
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<SourceControlSettings />);
    const group = await waitFor(() => messagesIn("orion"));
    fireEvent.click(within(group).getByRole("radio", { name: "Off" }));
    fireEvent.click(within(group).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(sets(orion, "set_text_generation_settings")).toHaveLength(1));
    expect(sets(orion, "set_text_generation_settings")[0]?.settings).toMatchObject({
      source_control: { mode: "off", generator_id: null, model: null },
    });
    expect(sets(atlas, "set_text_generation_settings")).toHaveLength(0);
  });

  it("never writes atlas when orion's instructions are edited (atlas on Text generator)", async () => {
    messages("atlas", { mode: "text_generator", generator_id: "tg_a", model: "a-model" });
    messages("orion", { mode: "coding_agent" });
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<SourceControlSettings />);
    const group = await waitFor(() => messagesIn("orion"));
    const box = within(group).getByRole("textbox", { name: /instructions/i });
    fireEvent.change(box, { target: { value: "Short." } });
    const save = within(group).getByRole("button", { name: "Save" });
    // Typed back as it was: nothing of orion's would change, so no save.
    fireEvent.change(box, { target: { value: "" } });
    expect(save.hasAttribute("disabled")).toBe(true);
    fireEvent.change(box, { target: { value: "Short." } });
    fireEvent.click(save);
    await waitFor(() => expect(sets(orion, "set_text_generation_settings")).toHaveLength(1));
    expect(sets(atlas, "set_text_generation_settings")).toHaveLength(0);
  });

  it("shows atlas's failed read in atlas's section, and orion's own values in orion's", async () => {
    messages("orion", { mode: "coding_agent", instructions: "Orion's words." });
    const atlas = daemon("atlas", lifecycle({}));
    daemon("orion", lifecycle({}));
    let refuse = true;
    const request = atlas.request;
    atlas.request = (body) => {
      if (body.type !== "get_text_generation_settings" || !refuse) return request(body);
      atlas.sent.push(body);
      return Promise.reject(new Error("atlas did not answer"));
    };
    renderOpen(<SourceControlSettings />);
    const atlasRegion = screen.getByRole("region", { name: "atlas" });
    expect(
      await within(atlasRegion).findByText(/Couldn.t read these settings on atlas/),
    ).toBeTruthy();
    const retry = within(atlasRegion).getByRole("button", { name: "Try again" });
    const orionBox = (await waitFor(() =>
      within(messagesIn("orion")).getByRole("textbox", { name: /instructions/i }),
    )) as HTMLTextAreaElement;
    expect(orionBox.value).toBe("Orion's words.");
    refuse = false;
    fireEvent.click(retry);
    expect(await waitFor(() => messagesIn("atlas"))).toBeTruthy();
  });

  it("tests a title override through that computer's own generator", async () => {
    own.generators = { orion: [{ id: "tg_o", name: "Orion gen", model: "o-model" }] };
    own.textGeneration.orion = {
      ...(own.textGeneration.orion as object),
      title: { mode: "text_generator", harness: null, generator_id: "tg_o", model: null },
    };
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<TitleSettings />);
    const model = await within(await waitFor(() => titleIn("orion"))).findByRole("textbox", {
      name: "Model on orion",
    });
    fireEvent.change(model, { target: { value: "o-model-large" } });
    fireEvent.click(within(titleIn("orion")).getByRole("button", { name: "Test" }));
    await waitFor(() => expect(sets(orion, "test_text_generator")).toHaveLength(1));
    expect(sets(orion, "test_text_generator")[0]).toMatchObject({
      generator_id: "tg_o",
      model: "o-model-large",
    });
    expect(sets(atlas, "test_text_generator")).toHaveLength(0);
  });

  it("sends only the instructions edited, on top of orion's fresh generator and model", async () => {
    own.generators = {
      orion: [
        { id: "tg1", name: "One", model: "m1" },
        { id: "tg2", name: "Two", model: "m2" },
      ],
    };
    messages("orion", { mode: "text_generator", generator_id: "tg1", model: "original" });
    daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<SourceControlSettings />);
    const group = await waitFor(() => messagesIn("orion"));
    await within(group).findByRole("combobox", { name: /^Generator on orion/ });
    // A phone moves orion to tg2/current while the page is open.
    messages("orion", { mode: "text_generator", generator_id: "tg2", model: "current" });
    fireEvent.change(within(group).getByRole("textbox", { name: /instructions/i }), {
      target: { value: "Short." },
    });
    fireEvent.click(within(group).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(sets(orion, "set_text_generation_settings")).toHaveLength(1));
    expect(sets(orion, "set_text_generation_settings")[0]?.settings).toMatchObject({
      source_control: {
        mode: "text_generator",
        generator_id: "tg2",
        model: "current",
        instructions: "Short.",
      },
    });
  });

  it("keeps an untouched form clean when its generator list fails, saves other edits, and asks again on reopen", async () => {
    messages("orion", { mode: "text_generator", generator_id: "tg1", model: "m1" });
    daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    const request = orion.request;
    orion.request = (body) => {
      if (body.type !== "list_text_generators") return request(body);
      orion.sent.push(body);
      return Promise.reject(new Error("no answer"));
    };
    const first = renderOpen(<SourceControlSettings />);
    const group = await waitFor(() => messagesIn("orion"));
    expect(await within(group).findByText(/Couldn.t read the generators on orion/)).toBeTruthy();
    const save = within(group).getByRole("button", { name: "Save" });
    expect(save.hasAttribute("disabled")).toBe(true);
    expect(within(group).queryByText("Unsaved changes")).toBeNull();
    fireEvent.change(within(group).getByRole("textbox", { name: /instructions/i }), {
      target: { value: "Short." },
    });
    await waitFor(() => expect(save.hasAttribute("disabled")).toBe(false));
    fireEvent.click(save);
    await waitFor(() => expect(sets(orion, "set_text_generation_settings")).toHaveLength(1));
    expect(sets(orion, "set_text_generation_settings")[0]?.settings).toMatchObject({
      source_control: { generator_id: "tg1", model: "m1", instructions: "Short." },
    });
    first.unmount();
    const asked = sets(orion, "list_text_generators").length;
    renderOpen(<SourceControlSettings />);
    await waitFor(() => expect(sets(orion, "list_text_generators").length).toBeGreaterThan(asked));
  });

  it("names a failed reread over the values last read, with Try again", async () => {
    messages("orion", { mode: "coding_agent", instructions: "Orion's words." });
    daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    const first = renderOpen(<SourceControlSettings />);
    await waitFor(() =>
      expect(
        (
          within(messagesIn("orion")).getByRole("textbox", {
            name: /instructions/i,
          }) as HTMLTextAreaElement
        ).value,
      ).toBe("Orion's words."),
    );
    first.unmount();
    const request = orion.request;
    orion.request = (body) => {
      if (body.type !== "get_text_generation_settings") return request(body);
      orion.sent.push(body);
      return Promise.reject(new Error("orion did not answer"));
    };
    renderOpen(<SourceControlSettings />);
    const group = await waitFor(() => messagesIn("orion"));
    expect(await within(group).findByText(/Couldn.t read these settings on orion/)).toBeTruthy();
    expect(within(group).getByRole("button", { name: "Try again" })).toBeTruthy();
    expect(
      (within(group).getByRole("textbox", { name: /instructions/i }) as HTMLTextAreaElement).value,
    ).toBe("Orion's words.");
  });

  it("drops a title agent on leaving Coding agent, and never offers one that is not installed", async () => {
    // orion stores Claude Code for titles but has only OpenCode.
    own.textGeneration.orion = {
      ...(own.textGeneration.orion as object),
      title: { mode: "coding_agent", harness: "claude_code", generator_id: null, model: null },
    };
    daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<TitleSettings />);
    const group = await waitFor(() => titleIn("orion"));
    await waitFor(() => expect(sets(orion, "list_harness_versions").length).toBeGreaterThan(0));
    openChip(await within(group).findByRole("combobox", { name: /Coding agent for titles/ }));
    const stale = await screen.findByRole("option", {
      name: /^Claude Code.*Not installed on orion/,
    });
    expect(
      stale.getAttribute("aria-disabled") ?? stale.getAttribute("data-disabled"),
    ).not.toBeNull();
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    // Off: the agent goes with it.
    fireEvent.click(within(group).getByRole("radio", { name: "Off" }));
    fireEvent.click(within(group).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(sets(orion, "set_text_generation_settings")).toHaveLength(1));
    expect(sets(orion, "set_text_generation_settings")[0]?.settings).toMatchObject({
      title: { mode: "off", harness: null },
    });
    // Coding agent again: following the thread's agent, not Claude Code.
    fireEvent.click(within(titleIn("orion")).getByRole("radio", { name: "Coding agent" }));
    fireEvent.click(within(titleIn("orion")).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(sets(orion, "set_text_generation_settings")).toHaveLength(2));
    expect(sets(orion, "set_text_generation_settings")[1]?.settings).toMatchObject({
      title: { mode: "coding_agent", harness: null },
    });
  });

  it("drops a generator picked and then left for Coding agent before the first save", async () => {
    own.generators = { orion: [{ id: "tg_o", name: "Orion gen", model: "" }] };
    own.textGeneration.orion = {
      ...(own.textGeneration.orion as object),
      title: { mode: "off", harness: null, generator_id: null, model: null },
    };
    daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<TitleSettings />);
    const group = await waitFor(() => titleIn("orion"));
    fireEvent.click(within(group).getByRole("radio", { name: "Text generator" }));
    openChip(await within(group).findByRole("combobox", { name: /^Generator on orion/ }));
    fireEvent.click(await screen.findByRole("option", { name: /Orion gen/ }));
    fireEvent.change(within(group).getByRole("textbox", { name: "Model on orion" }), {
      target: { value: "o-model" },
    });
    // Changed their mind: Coding agent, saved once.
    fireEvent.click(within(group).getByRole("radio", { name: "Coding agent" }));
    fireEvent.click(within(group).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(sets(orion, "set_text_generation_settings")).toHaveLength(1));
    expect(sets(orion, "set_text_generation_settings")[0]?.settings).toMatchObject({
      title: { mode: "coding_agent", generator_id: null, model: null },
    });
  });

  it("drops an agent picked and then left for Text generator before the first save", async () => {
    // atlas has Claude Code installed (titles offer only Claude Code).
    own.generators = { atlas: [{ id: "tg_a", name: "Atlas gen", model: "a-model" }] };
    own.textGeneration.atlas = {
      ...(own.textGeneration.atlas as object),
      title: { mode: "off", harness: null, generator_id: null, model: null },
    };
    const atlas = daemon("atlas", lifecycle({}));
    daemon("orion", lifecycle({}));
    renderOpen(<TitleSettings />);
    const group = await waitFor(() => titleIn("atlas"));
    await waitFor(() => expect(sets(atlas, "list_harness_versions").length).toBeGreaterThan(0));
    // From Off: Coding agent and Claude Code, then Text generator instead.
    fireEvent.click(within(group).getByRole("radio", { name: "Coding agent" }));
    const agent = await within(group).findByRole("combobox", { name: /Coding agent for titles/ });
    await waitFor(() => {
      openChip(agent);
      expect(screen.getByRole("option", { name: /^Claude Code/ })).toBeTruthy();
    });
    fireEvent.click(screen.getByRole("option", { name: /^Claude Code/ }));
    fireEvent.click(within(group).getByRole("radio", { name: "Text generator" }));
    openChip(await within(group).findByRole("combobox", { name: /^Generator on atlas/ }));
    fireEvent.click(await screen.findByRole("option", { name: /Atlas gen/ }));
    fireEvent.click(within(group).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(sets(atlas, "set_text_generation_settings")).toHaveLength(1));
    expect(sets(atlas, "set_text_generation_settings")[0]?.settings).toMatchObject({
      title: { mode: "text_generator", harness: null, generator_id: "tg_a" },
    });
  });

  it("shows only the chosen computer's section when one computer is picked", async () => {
    daemon("atlas", lifecycle({}));
    daemon("orion", lifecycle({}));
    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    renderOpen(<SourceControlSettings />);
    // One computer: its group alone, orion's (on Text generator, with none of its own).
    expect(await screen.findByText(/No text generator on orion yet/)).toBeTruthy();
    expect(screen.getAllByRole("heading", { name: "Commit & PR messages" })).toHaveLength(1);
    expect(screen.queryByText(/atlas/)).toBeNull();
  });
});

describe("settings an administrator locks", () => {
  /** Locks settings, by their policy names, on one computer. */
  function lock(key: string, ...locked_settings: string[]) {
    fake.policies[key] = {
      organization: "Acme",
      locked_settings,
      user_agents: true,
      managed_agents: [],
    } as unknown as ManagedPolicySummary;
  }

  it("changes the day count only where it is unlocked, and other rules everywhere", async () => {
    lock("atlas", "threads.autoSettleAfterDays");
    const atlas = daemon("atlas", lifecycle({ auto_settle_after_days: 30 }));
    const orion = daemon("orion", lifecycle({ auto_settle_after_days: 7 }));
    renderOpen(<AutoSettleSettings />);
    const days = (await screen.findByLabelText("Days before settling")) as HTMLInputElement;
    // Past the stand-in values drawn while the computers are asked.
    await waitFor(() => expect(days.closest("[data-held]")).toBeNull());
    await waitFor(() => expect(days.value).toBe("7"));
    expect(days.disabled).toBe(false);
    await screen.findByText(/^atlas doesn’t let this device change this/);

    fireEvent.change(days, { target: { value: "14" } });
    fireEvent.blur(days);
    await waitFor(() => expect(sets(orion, "set_thread_lifecycle_settings")).toHaveLength(1));
    expect(sets(atlas, "set_thread_lifecycle_settings")).toHaveLength(0);

    const keep = await screen.findByRole("switch", { name: "Keep threads with a pull request" });
    await waitFor(() => expect((keep as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(keep);
    await waitFor(() => expect(sets(atlas, "set_thread_lifecycle_settings")).toHaveLength(1));
    // The locked day count goes back as the daemon said it, so it is not refused.
    expect(sets(atlas, "set_thread_lifecycle_settings")[0]?.settings).toMatchObject({
      auto_settle_after_days: 30,
      keep_pull_requests: true,
    });
  });

  it("shows the value in force, disabled, when every computer locks it", async () => {
    lock("atlas", "threads.suggestNextPrompt");
    lock("orion", "threads.suggestNextPrompt");
    const atlas = daemon("atlas", lifecycle({ suggest_next_prompt: true }));
    const orion = daemon("orion", lifecycle({ suggest_next_prompt: true }));
    renderOpen(<SuggestionSettings />);
    const toggle = (await screen.findByRole("switch", {
      name: "Suggest next prompt",
    })) as HTMLButtonElement;
    expect(toggle.getAttribute("aria-checked")).toBe("true");
    expect(toggle.disabled).toBe(true);
    fireEvent.click(toggle);
    expect(sets(atlas, "set_thread_lifecycle_settings")).toHaveLength(0);
    expect(sets(orion, "set_thread_lifecycle_settings")).toHaveLength(0);
  });

  it("changes the naming style only where the prefix is unlocked", async () => {
    installPopupStubs();
    lock("atlas", "worktrees.branchPrefix");
    own.worktrees.atlas = { location: null, branch_prefix: "acme/", naming: { style: "fixed" } };
    own.worktrees.orion = { location: null, branch_prefix: "own/", naming: { style: "fixed" } };
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<WorktreeSettings />);
    const style = await screen.findByRole("combobox", { name: "Prefix style: Fixed prefix" });
    await waitFor(() => expect(style.hasAttribute("disabled")).toBe(false));
    openChip(style);
    fireEvent.click(await screen.findByRole("option", { name: "By kind of work" }));
    await waitFor(() => expect(sets(orion, "set_worktree_settings")).toHaveLength(1));
    expect(sets(orion, "set_worktree_settings")[0]?.settings).toMatchObject({
      naming: { style: "semantic" },
    });
    expect(sets(atlas, "set_worktree_settings")).toHaveLength(0);
  });

  it("locks the style but still saves naming instructions with a managed prefix", async () => {
    for (const key of ["atlas", "orion"]) {
      lock(key, "worktrees.branchPrefix");
      own.worktrees[key] = { location: null, branch_prefix: "acme/", naming: { style: "fixed" } };
    }
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<WorktreeSettings />);
    const style = await screen.findByRole("combobox", { name: "Prefix style: Fixed prefix" });
    expect(style.hasAttribute("disabled")).toBe(true);
    fireEvent.change(await screen.findByLabelText(/^Naming instructions/), {
      target: { value: "Ticket first" },
    });
    fireEvent.click(await screen.findByRole("button", { name: "Save naming instructions" }));
    for (const client of [atlas, orion]) {
      await waitFor(() => expect(sets(client, "set_worktree_settings")).toHaveLength(1));
      expect(sets(client, "set_worktree_settings")[0]?.settings).toMatchObject({
        branch_prefix: "acme/",
        naming: { style: "fixed", instructions: "Ticket first" },
      });
    }
  });

  it("saves the branch prefix where it is unlocked, and locks one computer's location", async () => {
    lock("atlas", "worktrees.branchPrefix");
    lock("orion", "worktrees.location");
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    renderOpen(<WorktreeSettings />);
    const prefix = (await screen.findByLabelText("Branch prefix")) as HTMLInputElement;
    await waitFor(() => expect(prefix.value).toBe("orion/"));

    const locationOn = (name: string) =>
      within(screen.getByRole("region", { name })).getByLabelText("Location") as HTMLInputElement;
    await waitFor(() => expect(locationOn("orion").value).toBe("/srv/worktrees"));
    expect(locationOn("orion").disabled).toBe(true);
    within(screen.getByRole("region", { name: "orion" })).getByText("Managed by Acme");
    await waitFor(() => expect(locationOn("atlas").disabled).toBe(false));

    fireEvent.change(prefix, { target: { value: "team/" } });
    const group = prefix.closest(".q-group") as HTMLElement;
    fireEvent.click(within(group).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(sets(orion, "set_worktree_settings")).toHaveLength(1));
    expect(sets(atlas, "set_worktree_settings")).toHaveLength(0);
  });
});

describe("a thread setting only some computers can take", () => {
  it("writes settle-on-merge only where it works and names the computer too old for it", async () => {
    const atlas = daemon("atlas", lifecycle({ settle_on_merge: false }));
    const orion = daemon("orion", lifecycle({ settle_on_merge: false }));
    fake.lifecycle.orion = 3;
    renderOpen(<AutoSettleSettings />);
    const merged = await screen.findByRole("switch", {
      name: "Settle threads whose pull request merged",
    });
    expect(screen.getByText(/orion needs an update/)).toBeTruthy();
    fireEvent.click(merged);
    await waitFor(() => expect(sets(atlas, "set_thread_lifecycle_settings")).toHaveLength(1));
    expect(sets(atlas, "set_thread_lifecycle_settings")[0]?.settings).toMatchObject({
      settle_on_merge: true,
    });
    expect(sets(orion, "set_thread_lifecycle_settings")).toHaveLength(0);
  });

  // atlas is too old to settle on a merge and stores false; orion stores true.
  // Whichever computer is in front, the switch shows orion's value, not Mixed,
  // and a click turns it off on orion: one target set for show, Mixed and write.
  for (const front of ["atlas", "orion"]) {
    it(`shows and writes settle-on-merge from the computers that have it, ${front} in front`, async () => {
      fake.state.focus = front;
      const atlas = daemon("atlas", lifecycle({ settle_on_merge: false }));
      const orion = daemon("orion", lifecycle({ settle_on_merge: true }));
      fake.lifecycle.atlas = 3;
      try {
        renderOpen(<AutoSettleSettings />);
        const merged = await screen.findByRole("switch", {
          name: "Settle threads whose pull request merged",
        });
        await waitFor(() => expect(merged.getAttribute("aria-checked")).toBe("true"));
        expect(screen.getByText(/atlas needs an update/)).toBeTruthy();
        fireEvent.click(merged);
        await waitFor(() => expect(sets(orion, "set_thread_lifecycle_settings")).toHaveLength(1));
        expect(sets(orion, "set_thread_lifecycle_settings")[0]?.settings).toMatchObject({
          settle_on_merge: false,
        });
        expect(sets(atlas, "set_thread_lifecycle_settings")).toHaveLength(0);
        await waitFor(() => expect(merged.getAttribute("aria-checked")).toBe("false"));
      } finally {
        fake.state.focus = "atlas";
      }
    });
  }

  it("writes a suggestion change to a computer whose first answer is still on its way", async () => {
    const atlas = daemon("atlas", lifecycle({ suggest_next_prompt: false }));
    const orion = daemon("orion", lifecycle({ suggest_next_prompt: false }));
    // orion's first read answers late.
    let answer: () => void = () => undefined;
    const late = new Promise<void>((resolve) => (answer = resolve));
    const request = orion.request;
    let first = true;
    orion.request = async (body) => {
      if (body.type === "get_thread_lifecycle_settings" && first) {
        first = false;
        orion.sent.push(body);
        await late;
        return {
          type: "thread_lifecycle_settings",
          settings: lifecycle({ suggest_next_prompt: false }),
        };
      }
      return request(body);
    };
    renderOpen(<SuggestionSettings />);
    const toggle = await screen.findByRole("switch", { name: "Suggest next prompt" });
    fireEvent.click(toggle);
    await waitFor(() => expect(sets(atlas, "set_thread_lifecycle_settings")).toHaveLength(1));
    await waitFor(() => expect(sets(orion, "set_thread_lifecycle_settings")).toHaveLength(1));
    expect(sets(orion, "set_thread_lifecycle_settings")[0]?.settings).toMatchObject({
      suggest_next_prompt: true,
    });
    act(() => answer());
  });
});

/**
 * Holds a computer's first read of one setting until `release`: the page is
 * used before that computer has answered.
 */
function holdFirstRead(
  client: { request: (body: Sent) => Promise<unknown>; sent: Sent[] },
  isRead: (body: Sent) => boolean,
): () => void {
  let release: () => void = () => undefined;
  const late = new Promise<void>((resolve) => (release = resolve));
  const request = client.request;
  let held = false;
  client.request = async (body) => {
    if (held || !isRead(body)) return request(body);
    held = true;
    client.sent.push(body);
    await late;
    return request(body);
  };
  return () => release();
}

const innerType = (body: Sent) => (body.request as { type?: string } | undefined)?.type;

// orion has not answered yet when the control is used; its answer then says
// this device may not change it. It gets no setter call.
describe("a computer whose late answer does not let this device change the setting", () => {
  beforeEach(() => {
    installPopupStubs();
    own.readOnly = new Set(["orion"]);
  });

  it("sends the preview tunnel change to atlas only", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    for (const client of [atlas, orion]) (client as { localServers?: boolean }).localServers = true;
    const release = holdFirstRead(
      orion,
      (body) => body.type === "local_servers" && innerType(body) === "get_settings",
    );
    renderOpen(<PreviewTunnelSetting />);
    const toggle = await screen.findByRole("switch", { name: "Preview tunnel" });
    await waitFor(() => expect(toggle.hasAttribute("disabled")).toBe(false));
    fireEvent.click(toggle);
    act(() => release());
    const setter = (client: { sent: Sent[] }) =>
      sets(client, "local_servers").filter((body) => innerType(body) === "set_tunnel_enabled");
    await waitFor(() => expect(setter(atlas)).toHaveLength(1));
    expect(await screen.findByText(/orion doesn.t let this device change this/)).toBeTruthy();
    expect(setter(orion)).toHaveLength(0);
  });

  it("sends the memory settings change to atlas only", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    const release = holdFirstRead(
      orion,
      (body) => body.type === "memory" && innerType(body) === "get_settings",
    );
    renderOpen(<MemorySettingsForm />);
    const toggle = await screen.findByRole("switch", { name: /Send relevant memories/ });
    await waitFor(() => expect(toggle.hasAttribute("disabled")).toBe(false));
    fireEvent.click(toggle);
    act(() => release());
    const setter = (client: { sent: Sent[] }) =>
      sets(client, "memory").filter((body) => innerType(body) === "set_settings");
    await waitFor(() => expect(setter(atlas)).toHaveLength(1));
    expect(await screen.findByText(/orion doesn.t let this device change this/)).toBeTruthy();
    expect(setter(orion)).toHaveLength(0);
  });

  it("sends the account-limit check change to atlas only", async () => {
    const atlas = daemon("atlas", lifecycle({}));
    const orion = daemon("orion", lifecycle({}));
    const release = holdFirstRead(orion, (body) => body.type === "get_account_limits_settings");
    renderOpen(<AutoResumeSettings />);
    const trigger = await screen.findByRole("combobox", { name: /Check account limits/ });
    await waitFor(() => expect(trigger.hasAttribute("disabled")).toBe(false));
    openChip(trigger);
    fireEvent.click(await screen.findByRole("option", { name: "Every minute" }));
    act(() => release());
    await waitFor(() => expect(sets(atlas, "set_account_limits_settings")).toHaveLength(1));
    expect(await screen.findByText(/orion doesn.t let this device change this/)).toBeTruthy();
    expect(sets(orion, "set_account_limits_settings")).toHaveLength(0);
  });
});

// atlas does not let this device change these (no admin scope); orion does.
// Whichever is in front, the control works and writes only orion.
describe("a setting one computer does not let this device change", () => {
  beforeEach(() => installPopupStubs());

  for (const front of ["atlas", "orion"]) {
    it(`checks account limits only on orion, naming atlas, ${front} in front`, async () => {
      fake.state.focus = front;
      own.readOnly = new Set(["atlas"]);
      try {
        const atlas = daemon("atlas", lifecycle({}));
        const orion = daemon("orion", lifecycle({}));
        renderOpen(<AutoResumeSettings />);
        const trigger = await screen.findByRole("combobox", { name: /Check account limits/ });
        await waitFor(() => expect(trigger.hasAttribute("disabled")).toBe(false));
        expect(await screen.findByText(/atlas doesn.t let this device change this/)).toBeTruthy();
        openChip(trigger);
        fireEvent.click(await screen.findByRole("option", { name: "Every minute" }));
        await waitFor(() => expect(sets(orion, "set_account_limits_settings")).toHaveLength(1));
        expect(sets(atlas, "set_account_limits_settings")).toHaveLength(0);
      } finally {
        fake.state.focus = "atlas";
      }
    });

    it(`turns the preview tunnel off only on orion, naming atlas, ${front} in front`, async () => {
      fake.state.focus = front;
      own.readOnly = new Set(["atlas"]);
      try {
        const atlas = daemon("atlas", lifecycle({}));
        const orion = daemon("orion", lifecycle({}));
        for (const client of [atlas, orion])
          (client as { localServers?: boolean }).localServers = true;
        renderOpen(<PreviewTunnelSetting />);
        const toggle = await screen.findByRole("switch", { name: "Preview tunnel" });
        await waitFor(() => expect(toggle.hasAttribute("disabled")).toBe(false));
        expect(await screen.findByText(/atlas doesn.t let this device change this/)).toBeTruthy();
        fireEvent.click(toggle);
        const tunnelSets = (client: { sent: Sent[] }) =>
          sets(client, "local_servers").filter(
            (body) => (body.request as { type: string }).type === "set_tunnel_enabled",
          );
        await waitFor(() => expect(tunnelSets(orion)).toHaveLength(1));
        expect(tunnelSets(atlas)).toHaveLength(0);
      } finally {
        fake.state.focus = "atlas";
      }
    });

    it(`changes memory settings only on orion, naming atlas, ${front} in front`, async () => {
      fake.state.focus = front;
      own.readOnly = new Set(["atlas"]);
      try {
        const atlas = daemon("atlas", lifecycle({}));
        const orion = daemon("orion", lifecycle({}));
        renderOpen(<MemorySettingsForm />);
        const toggle = await screen.findByRole("switch", { name: /Send relevant memories/ });
        await waitFor(() => expect(toggle.hasAttribute("disabled")).toBe(false));
        expect(await screen.findByText(/atlas doesn.t let this device change this/)).toBeTruthy();
        fireEvent.click(toggle);
        const memorySets = (client: { sent: Sent[] }) =>
          sets(client, "memory").filter(
            (body) => (body.request as { type: string }).type === "set_settings",
          );
        await waitFor(() => expect(memorySets(orion)).toHaveLength(1));
        expect(memorySets(atlas)).toHaveLength(0);
      } finally {
        fake.state.focus = "atlas";
      }
    });
  }
});

describe("Settings → Memory under the Settings scope", () => {
  it("offers the memory list only for the computer in front, and names it", async () => {
    daemon("atlas", lifecycle({}));
    daemon("orion", lifecycle({}));
    const { unmount } = renderOpen(<MemorySettingsForm />);
    expect(await screen.findByText(/memories of atlas, the computer in use/)).toBeTruthy();
    unmount();

    act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
    renderOpen(<MemorySettingsForm />);
    await screen.findAllByRole("switch");
    // The list would be atlas's: it is not offered while orion is the one shown.
    expect(screen.queryByText(/the computer in use/)).toBeNull();
  });
});
