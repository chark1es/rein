// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type {
  AccountLimit,
  AccountLimitMachine,
  AccountLimitSource,
  AccountLimitsReport,
  LimitWindow,
} from "@/gen";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { stubPhoneLayout } from "@/test/popups";
import { setGroupLimitsByProvider } from "./limitDisplay";

const NOW = Date.parse("2026-03-10T12:00:00Z");
const at = (ms: number) => new Date(NOW + ms).toISOString();
const MIN = 60_000;
const HOUR = 60 * MIN;
// Built at runtime so no address-shaped literal sits in the source.
const email = (user: string) => [user, "example.com"].join("@");

const mock = vi.hoisted(() => ({
  app: {
    connection: { status: "online" as string },
    ui: { selectedThreadId: null as string | null },
    threads: {} as Record<string, unknown>,
    localHostId: "atlas",
    hosts: {} as Record<string, unknown>,
    hostSwitches: {} as Record<string, unknown>,
    focus: "local",
    machines: {} as Record<string, unknown>,
  },
  requests: [] as Array<{ type: string; refresh?: boolean }>,
  responses: {} as Record<string, unknown>,
  navigate: ((_route: unknown) => undefined) as (route: unknown) => unknown,
  toasts: [] as Array<{ title: string; description?: string }>,
}));

const client = vi.hoisted(() => ({
  request: async (body: { type: string; refresh?: boolean }) => {
    mock.requests.push(body);
    return mock.responses[body.type];
  },
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.app),
  getState: () => mock.app,
  getClient: () => client,
  // One computer, in front: Settings reaches it through the scope (ADR-159).
  clientFor: () => client,
  connectedMachines: () => ["local"],
  sliceFor: () => ({ connection: mock.app.connection, daemonMachineId: null }),
  pushToast: (toast: { title: string; description?: string }) => mock.toasts.push(toast),
  navigate: (route: unknown) => mock.navigate(route),
  applyResumeSchedule: vi.fn(),
  applyLimitObservation: vi.fn(),
}));

vi.mock("@/lib/client/frames", () => ({ onUsageFrame: () => () => undefined }));

const { UsagePage } = await import("./UsagePage");
const { isLocalStandIn } = await import("./AccountLimits");
const { AutoResumeSettings } = await import("./AutoResumeSettings");
const { resetUsageStoreForTests } = await import("./usageStore");
const { resetScopedResourcesForTests } = await import("@/features/settingsScope/resource");

function limitWindow(id: string, fields: Partial<LimitWindow>): LimitWindow {
  return {
    id,
    kind: "session",
    label: null,
    used_percent: null,
    used: null,
    limit: null,
    unit: null,
    window_minutes: null,
    resets_at: null,
    observed: false,
    observed_at: null,
    ...fields,
  };
}

function account(fields: Partial<AccountLimit> & Pick<AccountLimit, "id">): AccountLimit {
  return {
    provider: "claude",
    harness: null,
    label: null,
    plan: null,
    state: "ok",
    detail: null,
    windows: [],
    cooling_until: null,
    reset_credits: null,
    identity: null,
    detail_code: null,
    machines: [],
    also_in: [],
    aliases: [],
    read_on: null,
    stale: false,
    checked_at: at(-2 * MIN),
    ...fields,
  };
}

const report: AccountLimitsReport = {
  checked_at: at(-2 * MIN),
  remote_state: null,
  share_failed: false,
  sources: [
    {
      id: "local",
      kind: "local",
      label: "",
      harnesses: ["claude_code", "codex"],
      state: "ok",
      detail: null,
      checked_at: at(-2 * MIN),
      machine: null,
      hub: null,
      stale: false,
      accounts: [
        account({
          id: "codex",
          provider: "codex",
          harness: "codex",
          label: email("dev"),
          plan: "Plus",
          reset_credits: 2,
          windows: [
            limitWindow("five_hour", {
              used_percent: 38,
              window_minutes: 300,
              resets_at: at(2 * HOUR + 14 * MIN),
            }),
            limitWindow("seven_day:opus", {
              kind: "weekly",
              label: "Opus",
              used_percent: 100,
              window_minutes: 10_080,
            }),
          ],
        }),
        account({
          id: "claude-code",
          harness: "claude_code",
          state: "no_plan_limits",
          detail: "signed in with ANTHROPIC_AUTH_TOKEN",
        }),
      ],
    },
    {
      id: "home",
      kind: "proxy",
      label: "home",
      harnesses: ["opencode"],
      state: "ok",
      detail: null,
      checked_at: at(-2 * MIN),
      machine: null,
      hub: null,
      stale: false,
      accounts: [
        account({
          id: "4",
          harness: "claude_code",
          label: email("side"),
          plan: "Pro",
          cooling_until: "2026-03-10T12:47:00Z",
          windows: [limitWindow("five_hour", { used_percent: 92, window_minutes: 300 })],
        }),
        account({
          id: "5",
          provider: "codex",
          harness: "codex",
          label: email("ci"),
          windows: [
            limitWindow("primary", {
              used_percent: 22,
              window_minutes: 480,
              observed: true,
              observed_at: at(-12 * MIN),
            }),
          ],
        }),
        account({
          id: "6",
          provider: "synthetic",
          label: "synthetic-main",
          windows: [
            limitWindow("credits:weekly", {
              kind: "credits",
              label: "Weekly credits",
              used: 7.6,
              limit: 20,
              unit: "USD",
            }),
          ],
        }),
        account({ id: "7", label: email("old"), state: "disabled" }),
      ],
    },
    {
      id: "lab",
      kind: "proxy",
      label: "lab",
      harnesses: [],
      state: "management_key_missing",
      detail: null,
      checked_at: at(-2 * MIN),
      machine: null,
      hub: null,
      stale: false,
      accounts: [],
    },
    {
      id: "far",
      kind: "proxy",
      label: "far",
      harnesses: ["antigravity"],
      state: "unreachable",
      detail: "connection refused",
      checked_at: at(-2 * MIN),
      machine: null,
      hub: null,
      stale: false,
      accounts: [],
    },
  ],
};

beforeAll(async () => {
  await ensureNamespaces(["usage", "thread"]);
  Element.prototype.hasPointerCapture ??= () => false;
  Element.prototype.scrollIntoView ??= () => undefined;
  Object.defineProperty(window, "matchMedia", {
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      dispatchEvent: () => false,
    }),
  });
});

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW);
  mock.app.connection.status = "online";
  mock.app.hosts = {};
  mock.app.hostSwitches = {};
  mock.requests = [];
  mock.navigate = vi.fn();
  mock.responses = {
    get_usage: { type: "usage_report", report: null },
    get_limits: { type: "limits", report: { limits: [] } },
    list_resets: { type: "resets", resets: { schedules: [], history: [] } },
    get_account_limits: { type: "account_limits", report },
  };
  resetUsageStoreForTests();
  resetScopedResourcesForTests();
});

afterEach(async () => {
  cleanup();
  stubPhoneLayout(false);
  setGroupLimitsByProvider(true);
  vi.useRealTimers();
  await act(() => setLocalePreference("en"));
});

async function openLimits() {
  render(<UsagePage />);
  await act(async () => {
    fireEvent.click(screen.getByRole("radio", { name: "Limits" }));
  });
  await screen.findByText("Checked 2 minutes ago");
}

function section(name: string): HTMLElement {
  const heading = screen.getByRole("heading", { name });
  const element = heading.closest("section");
  if (!element) throw new Error(`no section for ${name}`);
  return element;
}

describe("the Limits view", () => {
  it("swaps the period pickers for a reading of every account", async () => {
    render(<UsagePage />);
    expect(screen.getByRole("radiogroup", { name: "Range" })).toBeTruthy();
    await act(async () => {
      fireEvent.click(screen.getByRole("radio", { name: "Limits" }));
    });
    await screen.findByRole("heading", { name: "Codex" });
    expect(screen.queryByRole("radiogroup", { name: "Range" })).toBeNull();
    expect(screen.getByRole("radio", { name: "Limits", checked: true })).toBeTruthy();
    expect(screen.getByText("Checked 2 minutes ago")).toBeTruthy();
    expect(mock.requests).toContainEqual({ type: "get_account_limits", refresh: false });

    fireEvent.click(screen.getByRole("button", { name: "Refresh limits" }));
    expect(mock.requests).toContainEqual({ type: "get_account_limits", refresh: true });
  });

  it("shows what is left on each local account", async () => {
    await openLimits();
    const local = section("Codex");
    expect(within(local).getByText("2 accounts")).toBeTruthy();
    expect(within(local).getByText(email("dev"))).toBeTruthy();
    expect(within(local).getByText(email("ci"))).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "This machine" })).toBeNull();
    expect(screen.queryByRole("heading", { name: "home" })).toBeNull();
    expect(within(local).getByText("Plus")).toBeTruthy();
    expect(within(local).getByText("2 reset credits")).toBeTruthy();
    expect(within(local).getByText("62% left")).toBeTruthy();
    expect(within(local).getByText("Resets in 2h 14m")).toBeTruthy();
    expect(
      within(local).getByRole("img", { name: "5-hour: 62% left, resets in 2h 14m" }),
    ).toBeTruthy();
    // An exhausted window reads red and says so in words.
    const opus = within(local).getByText("0% left");
    expect(opus.className).toContain("q-danger");
    expect(within(local).getByText("Weekly · Opus")).toBeTruthy();
    // An API-key login is not an error: it has no plan limits.
    expect(within(section("Claude")).getByText("No plan limits — billed per use")).toBeTruthy();
  });

  it("shows nothing left in the 5-hour window once the week is used up", async () => {
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: {
        ...report,
        sources: [
          {
            ...report.sources[0],
            accounts: [
              account({
                id: "claude",
                harness: "claude_code",
                label: email("dev"),
                windows: [
                  limitWindow("five_hour", { used_percent: 0, window_minutes: 300 }),
                  limitWindow("seven_day", {
                    kind: "weekly",
                    used_percent: 100,
                    window_minutes: 10_080,
                    resets_at: at(30 * HOUR),
                  }),
                  limitWindow("seven_day:fable", {
                    kind: "weekly",
                    label: "Fable",
                    used_percent: 0,
                    window_minutes: 10_080,
                    resets_at: at(30 * HOUR),
                  }),
                ],
              }),
            ],
          },
        ],
      },
    };
    await openLimits();
    const local = section("Claude");
    expect(within(local).queryByText("100% left")).toBeNull();
    expect(within(local).getAllByText("0% left")).toHaveLength(3);
    // The 5-hour window opens again when the week does, and says why.
    expect(
      within(local).getByRole("img", {
        name: "5-hour: 0% left, resets in 1d 6h Weekly limit reached, so nothing is left until it resets",
      }),
    ).toBeTruthy();
  });

  it("says nothing about a reset it cannot know for a blocked window", async () => {
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: {
        ...report,
        sources: [
          {
            ...report.sources[0],
            accounts: [
              account({
                id: "claude",
                harness: "claude_code",
                label: email("dev"),
                windows: [
                  limitWindow("five_hour", {
                    used_percent: 0,
                    window_minutes: 300,
                    resets_at: at(2 * HOUR),
                  }),
                  limitWindow("seven_day", {
                    kind: "weekly",
                    used_percent: 100,
                    window_minutes: 10_080,
                    resets_at: null,
                  }),
                ],
              }),
            ],
          },
        ],
      },
    };
    await openLimits();
    const local = section("Claude");
    expect(within(local).getAllByText("0% left")).toHaveLength(2);
    // The 5-hour window's own reset would promise too early a reopening.
    expect(within(local).queryByText(/Resets in/)).toBeNull();
  });

  it("names a proxy's cooldowns, passive readings, credits and disabled credentials", async () => {
    await openLimits();
    const home = section("Claude");
    expect(within(home).getByText(/^Cooling down until /)).toBeTruthy();
    expect(within(home).getByText("8% left").className).toContain("q-warn");
    expect(within(section("Codex")).getByText("8-hour")).toBeTruthy();
    expect(within(section("Codex")).getByText("as of 12 minutes ago")).toBeTruthy();
    expect(within(section("Synthetic")).getByText("$12.40 of $20 left")).toBeTruthy();
    expect(within(home).getByText("Disabled")).toBeTruthy();
  });

  it("says why a proxy could not be read and where to fix it", async () => {
    await openLimits();
    const lab = screen.getByText("lab").closest(".q-acct-src-note") as HTMLElement;
    expect(
      within(lab).getByText("Add the management key to read this proxy's accounts."),
    ).toBeTruthy();
    fireEvent.click(within(lab).getByRole("button", { name: "Open CLIProxyAPI settings" }));
    expect(mock.navigate).toHaveBeenCalledWith({
      kind: "placeholder",
      surface: "settings",
      path: "/settings/providers",
    });

    const far = screen.getByText("far").closest(".q-acct-src-note") as HTMLElement;
    expect(within(far).getByText("Couldn't reach this proxy.")).toBeTruthy();
    expect(within(far).queryByRole("button")).toBeNull();
  });

  it("distinguishes failed proxies with the same name on different machines", async () => {
    const home = source({
      id: "home",
      label: "home",
      kind: "proxy",
      state: "management_key_missing",
    });
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: {
        ...report,
        sources: [home, { ...home, machine: orion }],
      },
    };
    await openLimits();
    const notes = screen
      .getAllByText("home")
      .map((label) => label.closest(".q-acct-src-note")?.textContent);
    expect(notes[0]).not.toContain("orion");
    expect(notes[1]).toContain("home · orion");
  });

  it("quietly identifies saved phone limits while disconnected", async () => {
    stubPhoneLayout(true);
    const page = render(<UsagePage />);
    fireEvent.click(screen.getByRole("radio", { name: "Limits" }));
    await screen.findByText(email("ci"));
    mock.app.connection.status = "offline";
    page.rerender(<UsagePage />);
    expect(screen.getByText("Showing the last report")).toBeTruthy();
    expect(screen.queryByText(/daemon is offline/)).toBeNull();
  });

  it("says when there are no accounts to show", async () => {
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: { sources: [], checked_at: at(0), remote_state: null },
    };
    render(<UsagePage />);
    await act(async () => {
      fireEvent.click(screen.getByRole("radio", { name: "Limits" }));
    });
    expect(await screen.findByText("No accounts to show")).toBeTruthy();
  });

  it("words the accounts in Japanese", async () => {
    await act(() => setLocalePreference("ja"));
    render(<UsagePage />);
    await act(async () => {
      fireEvent.click(screen.getByRole("radio", { name: "上限" }));
    });
    await screen.findByRole("heading", { name: "Codex" });
    expect(screen.getByText("残り 62%")).toBeTruthy();
    expect(screen.getByText("あと 2時間14分 でリセット")).toBeTruthy();
    expect(screen.getByText("リセットクレジット 2 件")).toBeTruthy();
    expect(screen.getByText("週次 · Opus")).toBeTruthy();
  });
});

const here: AccountLimitMachine = {
  id: "mch_atlas",
  label: "atlas",
  local: true,
  observed_at: at(-2 * MIN),
};
const orion: AccountLimitMachine = {
  id: "mch_orion",
  label: "orion",
  local: false,
  observed_at: at(-20 * MIN),
};

function source(fields: Partial<AccountLimitSource> & Pick<AccountLimitSource, "id">) {
  return {
    kind: "local",
    label: "",
    harnesses: [],
    state: "ok",
    detail: null,
    checked_at: at(-2 * MIN),
    machine: null,
    hub: null,
    stale: false,
    accounts: [],
    ...fields,
  } satisfies AccountLimitSource;
}

const merged: AccountLimitsReport = {
  checked_at: at(-2 * MIN),
  remote_state: "ok",
  share_failed: false,
  sources: [
    source({
      id: "local",
      harnesses: ["codex", "opencode", "antigravity"],
      accounts: [
        account({
          id: "codex",
          provider: "codex",
          harness: "codex",
          label: email("dev"),
          identity: "openai:email:x",
          machines: [here, orion],
          also_in: [{ source_id: "local", kind: "local", label: "", machine: orion }],
          windows: [limitWindow("five_hour", { used_percent: 10, window_minutes: 300 })],
        }),
        account({
          id: "opencode-go",
          provider: "opencode-go",
          harness: "opencode",
          label: "OpenCode Go",
          windows: [
            limitWindow("go_rolling", { used_percent: 24, window_minutes: 300 }),
            limitWindow("go_monthly", { kind: "monthly", used_percent: 31 }),
          ],
        }),
        account({
          id: "antigravity",
          provider: "antigravity",
          harness: "antigravity",
          label: email("dev"),
          state: "error",
          detail_code: "sign_in_expired",
          detail: "Antigravity's saved sign-in has expired; run an Antigravity turn to renew it",
        }),
      ],
    }),
    source({
      id: "local",
      harnesses: ["claude_code"],
      checked_at: at(-20 * MIN),
      machine: orion,
      stale: true,
      accounts: [
        account({
          id: "claude-code",
          harness: "claude_code",
          label: email("orion"),
          machines: [orion],
          windows: [limitWindow("five_hour", { used_percent: 46, window_minutes: 300 })],
        }),
      ],
    }),
    source({
      id: "lab",
      kind: "proxy",
      label: "lab",
      harnesses: ["opencode"],
      machine: orion,
      accounts: [account({ id: "9", label: email("lab"), also_in: [] })],
    }),
  ],
};

describe("the Limits view across machines", () => {
  it("groups all machines and proxies under providers, once per linked account", async () => {
    mock.responses.get_account_limits = { type: "account_limits", report: merged };
    await openLimits();
    expect(within(section("Codex")).getAllByText(email("dev"))).toHaveLength(1);
    expect(within(section("Codex")).getByText("Also on orion")).toBeTruthy();
    expect(screen.getAllByText("OpenCode Go")).toHaveLength(1);
    expect(within(section("OpenCode Go")).getByText("Monthly")).toBeTruthy();
    expect(
      within(section("Antigravity")).getByText(
        "Sign-in expired — run a turn in Antigravity to renew it",
      ),
    ).toBeTruthy();
    const claude = section("Claude");
    expect(within(claude).getByText("as of 20 minutes ago")).toBeTruthy();
    expect(within(claude).getByText(email("orion"))).toBeTruthy();
    expect(within(claude).getByText(email("lab"))).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "orion" })).toBeNull();
    expect(screen.queryByRole("heading", { name: "lab" })).toBeNull();
  });

  it("groups aliases while keeping distinct workspaces with identical labels and ids", async () => {
    const same = { id: "1", label: email("same") };
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: {
        ...merged,
        sources: [
          source({
            id: "local",
            accounts: [account({ ...same, provider: "codex", identity: "workspace-a" })],
          }),
          source({
            id: "proxy",
            label: "Office",
            kind: "proxy",
            accounts: [account({ ...same, provider: "OpenAI", identity: "workspace-b" })],
          }),
          source({
            id: "local",
            machine: orion,
            accounts: [account({ ...same, provider: "chatgpt" })],
          }),
        ],
      },
    };
    await openLimits();
    expect(within(section("Codex")).getAllByText(email("same"))).toHaveLength(3);
    expect(screen.getByText("3 accounts")).toBeTruthy();
    for (const grouped of [true, false]) {
      act(() => setGroupLimitsByProvider(grouped));
      expect(
        screen
          .getAllByText(email("same"))
          .map((label) => label.closest(".q-acct-h")?.querySelector(".meta")?.textContent),
      ).toEqual(["This machine", "Office", "orion"]);
    }
  });

  it("numbers otherwise identical workspaces from one source", async () => {
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: {
        ...merged,
        sources: [
          source({
            id: "proxy",
            kind: "proxy",
            accounts: [
              account({ id: "1", label: email("same") }),
              account({ id: "2", label: email("same") }),
            ],
          }),
        ],
      },
    };
    await openLimits();
    expect(screen.getByText("Account 1")).toBeTruthy();
    expect(screen.getByText("Account 2")).toBeTruthy();
  });

  it("says quietly when other machines are missing, only if there are others", async () => {
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: { ...report, remote_state: "signed_out" },
    };
    mock.app.hosts = { atlas: {} };
    mock.app.hostSwitches = {};
    await openLimits();
    expect(screen.queryByText(/showing this machine only/i)).toBeNull();
    cleanup();

    // Two Connect machines with one host each: the other machine counts.
    resetUsageStoreForTests();
    resetScopedResourcesForTests();
    mock.app.hostSwitches = { mch_atlas: {}, mch_orion: {} };
    await openLimits();
    expect(
      screen.getByText(
        "Showing this machine only — sign in to Connect to include your other machines",
      ),
    ).toBeTruthy();
    cleanup();

    resetUsageStoreForTests();
    resetScopedResourcesForTests();
    mock.app.hostSwitches = {};
    mock.app.hosts = { atlas: {}, orion: {} };
    await openLimits();
    expect(
      screen.getByText(
        "Showing this machine only — sign in to Connect to include your other machines",
      ),
    ).toBeTruthy();
    cleanup();

    // A daemon signed in to Connect that cannot reach it says so, even
    // when this device knows of no other machine.
    resetUsageStoreForTests();
    resetScopedResourcesForTests();
    mock.app.hosts = { atlas: {} };
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: { ...report, remote_state: "unreachable" },
    };
    await openLimits();
    expect(screen.getByText("Couldn't reach Connect; showing this machine only")).toBeTruthy();
    cleanup();

    resetUsageStoreForTests();
    resetScopedResourcesForTests();
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: { ...report, remote_state: "unsupported" },
    };
    await openLimits();
    expect(
      screen.getByText(
        "Your Connect server doesn't share account limits yet; showing this machine only",
      ),
    ).toBeTruthy();
    cleanup();

    // Another machine's reading folded into this machine's section is still
    // another machine's, shown as last seen.
    resetUsageStoreForTests();
    resetScopedResourcesForTests();
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: {
        ...report,
        remote_state: "unreachable",
        sources: [
          ...report.sources.slice(0, 1),
          source({
            id: "home",
            kind: "proxy",
            label: "home",
            accounts: [account({ id: "1", machines: [orion] })],
          }),
        ],
      },
    };
    await openLimits();
    expect(
      screen.getByText("Couldn't reach Connect; other machines are shown as last seen"),
    ).toBeTruthy();
    cleanup();

    // Connect answered but did not store this machine's snapshot.
    resetUsageStoreForTests();
    resetScopedResourcesForTests();
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: { ...report, remote_state: "ok", share_failed: true },
    };
    await openLimits();
    expect(
      screen.getByText("Couldn't share this machine's limits with your other machines"),
    ).toBeTruthy();
    cleanup();
    mock.app.hosts = { atlas: {}, orion: {} };

    // Still showing the other machines last read: the line says so.
    resetUsageStoreForTests();
    resetScopedResourcesForTests();
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: { ...merged, remote_state: "unreachable" },
    };
    await openLimits();
    expect(
      screen.getByText("Couldn't reach Connect; other machines are shown as last seen"),
    ).toBeTruthy();
    expect(screen.queryByText(/showing this machine only/i)).toBeNull();
  });

  it("dates a reading folded from another machine's old snapshot", async () => {
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: {
        ...merged,
        sources: [
          ...merged.sources.slice(0, 1),
          source({
            id: "home",
            kind: "proxy",
            label: "home",
            stale: true,
            checked_at: at(-20 * MIN),
            accounts: [account({ id: "1", label: email("hub"), machines: [orion] })],
          }),
        ],
      },
    };
    await openLimits();
    expect(within(section("Claude")).getByText("as of 20 minutes ago")).toBeTruthy();
  });

  it("dates an account whose reading came from another machine's old snapshot", async () => {
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: {
        ...merged,
        sources: [
          ...merged.sources.slice(0, 1),
          source({
            id: "home",
            kind: "proxy",
            label: "home",
            checked_at: at(-1 * MIN),
            accounts: [
              account({
                id: "1",
                label: email("hub"),
                machines: [orion],
                stale: true,
                read_on: { ...orion, observed_at: at(-20 * MIN) },
              }),
            ],
          }),
        ],
      },
    };
    await openLimits();
    const home = section("Claude");
    expect(within(home.querySelector(".aside") as HTMLElement).queryByText(/as of/)).toBeNull();
    expect(within(home).getByText("as of 20 minutes ago")).toBeTruthy();
  });

  it("says this machine's own read just failed, and why, for a local stand-in", async () => {
    const local = report.sources[0] as AccountLimitSource;
    const codex = local.accounts[0] as AccountLimit;
    const standIn = account({
      ...codex,
      stale: true,
      detail: "the CLI did not report its limits",
      read_on: { id: "", label: "", local: true, observed_at: at(-5 * MIN) },
    });
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: { ...report, sources: [{ ...local, accounts: [standIn] }] },
    };
    await openLimits();
    expect(within(section("Codex")).getByText("as of 5 minutes ago")).toBeTruthy();
    const tips = screen
      .getAllByRole("tooltip", { hidden: true })
      .map((tip) => tip.textContent ?? "");
    const hint = tips.find((text) => text.includes("Couldn't read just now"));
    expect(hint).toBeTruthy();
    expect(hint).toContain("showing the reading from");
    expect(hint).toContain("the CLI did not report its limits");
    expect(tips.some((text) => text.includes("hasn't sent a newer reading"))).toBe(false);

    expect(isLocalStandIn(standIn)).toBe(true);
    // Another machine's old snapshot is stale for another reason.
    expect(isLocalStandIn({ ...standIn, read_on: { ...orion, observed_at: at(-5 * MIN) } })).toBe(
      false,
    );
    expect(isLocalStandIn({ ...standIn, stale: false })).toBe(false);
    expect(isLocalStandIn({ ...standIn, state: "error" })).toBe(false);
  });
});

describe("failures only the person can fix", () => {
  it("says what each one needs", async () => {
    const local = report.sources[0] as AccountLimitSource;
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: {
        ...report,
        sources: [
          {
            ...local,
            accounts: [
              account({
                id: "claude_code",
                provider: "claude",
                harness: "claude_code",
                state: "error",
                detail: "this Claude Code is too old to report its limits",
                detail_code: "cli_too_old",
              }),
              account({
                id: "opencode",
                provider: "opencode-go",
                harness: "opencode",
                state: "error",
                detail_code: "key_rejected",
              }),
            ],
          },
        ],
      },
    };
    await openLimits();
    const here = section("Claude");
    expect(within(here).getByText("Update Claude Code to see its limits")).toBeTruthy();
    expect(
      within(section("OpenCode Go")).getByText(
        "The key was rejected — update it to read this account",
      ),
    ).toBeTruthy();
  });
});

describe("a provider with readings of different ages", () => {
  it("dates each stale reading separately", async () => {
    mock.responses.get_account_limits = {
      type: "account_limits",
      report: {
        ...merged,
        sources: [
          ...merged.sources.slice(0, 1),
          source({
            id: "home",
            kind: "proxy",
            label: "home",
            stale: true,
            checked_at: at(-20 * MIN),
            accounts: [
              account({
                id: "1",
                label: email("same"),
                machines: [orion],
                stale: true,
                read_on: { ...orion, observed_at: at(-20 * MIN) },
              }),
              account({
                id: "2",
                label: email("older"),
                machines: [orion],
                stale: true,
                read_on: { ...orion, observed_at: at(-45 * MIN) },
              }),
            ],
          }),
        ],
      },
    };
    await openLimits();
    const home = section("Claude");
    expect(within(home).getAllByText("as of 20 minutes ago")).toHaveLength(1);
    expect(within(home).getByText("as of 45 minutes ago")).toBeTruthy();
  });
});

describe("the Limits view's failures", () => {
  it("tries again from the daemon's cache after a failed read", async () => {
    mock.responses = new Proxy(mock.responses, {
      get(target, key: string) {
        if (key === "get_account_limits") throw new Error("timed out");
        return target[key];
      },
    });
    render(<UsagePage />);
    await act(async () => {
      fireEvent.click(screen.getByRole("radio", { name: "Limits" }));
    });
    const retry = await screen.findByRole("button", { name: "Try again" });
    mock.requests.length = 0;
    await act(async () => {
      fireEvent.click(retry);
    });
    expect(mock.requests).toContainEqual({ type: "get_account_limits", refresh: false });
    expect(mock.requests).not.toContainEqual({ type: "get_account_limits", refresh: true });
  });

  it("says an older daemon cannot read account limits, without a retry", async () => {
    const { clientProto, ReinRequestError } = await import("@/lib/client/errors");
    mock.responses = new Proxy(mock.responses, {
      get(target, key: string) {
        if (key === "get_account_limits") {
          throw new ReinRequestError(clientProto("unsupported", "accountLimitsUnsupported"));
        }
        return target[key];
      },
    });
    render(<UsagePage />);
    await act(async () => {
      fireEvent.click(screen.getByRole("radio", { name: "Limits" }));
    });
    expect(await screen.findByText("This daemon can't read account limits.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
  });
});

describe("the background check setting", () => {
  beforeEach(() => {
    mock.responses.get_limits = {
      type: "limits",
      report: {
        limits: [],
        policy: { failover: false, max_wait_ms: 6 * HOUR, prompt: "Continue.", jitter_ms: 15_000 },
      },
    };
    mock.responses.get_account_limits_settings = {
      type: "account_limits_settings",
      settings: { refresh_interval: "five_minutes" },
    };
  });

  it.each([false, true])(
    "switches to one list of separate accounts on this device (phone %s)",
    async (phone) => {
      stubPhoneLayout(phone);
      const settings = render(<AutoResumeSettings />);
      const toggle = await screen.findByRole("switch", {
        name: "Group accounts by provider",
        checked: true,
      });
      fireEvent.click(toggle);
      expect(toggle.getAttribute("aria-checked")).toBe("false");
      expect(window.localStorage.getItem("rein.usage.groupLimitsByProvider")).toBe("false");
      expect(mock.requests.some((request) => request.type.startsWith("set_"))).toBe(false);
      settings.unmount();
      render(<UsagePage />);
      await act(async () => {
        fireEvent.click(screen.getByRole("radio", { name: "Limits" }));
      });
      await screen.findByText(email("ci"));
      expect(screen.queryByRole("heading", { name: "Codex" })).toBeNull();
      expect(screen.getAllByText("Codex")).toHaveLength(2);
      expect(document.querySelectorAll(".q-acct-list")).toHaveLength(1);
      expect(document.querySelectorAll(".q-acct")).toHaveLength(6);
      expect(screen.getByText("62% left")).toBeTruthy();
      expect(screen.getByText("78% left")).toBeTruthy();
      act(() => setGroupLimitsByProvider(true));
      const codex = section("Codex");
      expect(codex.querySelectorAll(".q-acct")).toHaveLength(2);
      expect(codex.querySelector(".q-ph-group") !== null).toBe(phone);
      expect(within(codex).getByText("62% left")).toBeTruthy();
      expect(within(codex).getByText("78% left")).toBeTruthy();
    },
  );

  it("shows the daemon's interval beside the auto-resume policy", async () => {
    render(<AutoResumeSettings />);
    expect(await screen.findByText("Check account limits")).toBeTruthy();
    expect(
      await screen.findByRole("combobox", { name: "Check account limits: Every 5 minutes" }),
    ).toBeTruthy();
    expect(screen.getByText("How often rein reads each account in the background")).toBeTruthy();
    expect(mock.requests).toContainEqual({ type: "get_account_limits_settings" });
  });

  it("disables the interval for a connection without admin access", async () => {
    mock.responses.get_account_limits_settings = {
      type: "account_limits_settings",
      settings: { refresh_interval: "five_minutes" },
      editable: false,
    };
    render(<AutoResumeSettings />);
    const picker = await screen.findByRole("combobox", {
      name: "Check account limits: Every 5 minutes",
    });
    expect(picker.hasAttribute("disabled") || picker.getAttribute("aria-disabled") === "true").toBe(
      true,
    );
    expect(screen.getByText("Only a device with admin access can change this")).toBeTruthy();
  });

  it("says why a change was refused, on which computer, and keeps the daemon's value", async () => {
    const { saveScoped } = await import("@/features/settingsScope/resource");
    const { accountLimitsSettingsResource } = await import("./usageStore");
    mock.toasts = [];
    render(<AutoResumeSettings />);
    await screen.findByRole("combobox", { name: "Check account limits: Every 5 minutes" });
    const original = mock.responses;
    mock.responses = new Proxy(original, {
      get(target, key: string) {
        if (key === "set_account_limits_settings") {
          throw new Error("This device may only view this machine's settings.");
        }
        return target[key];
      },
    });
    await act(async () => {
      const computer = { key: "local", name: "atlas", seed: "local", online: true, front: true };
      await saveScoped(accountLimitsSettingsResource, [computer], { refresh_interval: "off" });
    });
    mock.responses = original;
    expect(mock.toasts.at(-1)?.title).toContain("atlas");
    expect(mock.toasts.at(-1)?.description).toBe(
      "This device may only view this machine's settings.",
    );
    expect(
      screen.getByRole("combobox", { name: "Check account limits: Every 5 minutes" }),
    ).toBeTruthy();
  });
});
