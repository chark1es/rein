// @vitest-environment jsdom

import { act, cleanup, fireEvent, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
import { openComputers, renderOpen } from "@/test/computers";
import { quietCss } from "@/test/sheets";

/** The app's front connection: `focus` is `local` or `machine:<id>`. */
const app = vi.hoisted(() => ({
  state: {
    connection: { status: "online" },
    focus: null as string | null,
    daemonMachineId: null as string | null,
    localHostId: null as string | null,
    hosts: {} as Record<string, { name: string }>,
  },
}));
/**
 * The computers the app keeps connected (ADR-115): the one in front, then
 * every account machine this device reaches. One that is switched off,
 * removed here or not paired is not connected, so Settings has no section
 * for it (ADR-159); the scope's line names it instead.
 */
const connected = vi.hoisted(() => ({ keys: (): string[] => [], extra: [] as string[] }));
vi.mock("@/lib/store/appStore", () => {
  // One client per computer, so a test can tell whose a store reads through.
  const clients = new Map<string, { key: string; request: () => Promise<never> }>();
  const clientOf = (key: string) => {
    let client = clients.get(key);
    if (!client) {
      client = { key, request: () => new Promise(() => undefined) };
      clients.set(key, client);
    }
    return client;
  };
  // Each connected computer's name, as the app keeps it (ADR-115).
  const withMachines = () => ({
    ...app.state,
    // A connected app always has a computer in front: the account machine
    // it signed in to, else its own daemon.
    focus: frontOf(),
    machines: {
      ...Object.fromEntries(
        (remote.state.machines as Array<{ id: string; name: string }>).map((machine) => [
          `machine:${machine.id}`,
          { name: machine.name },
        ]),
      ),
      // An SSH computer on no account, named by the app.
      ...Object.fromEntries(connected.extra.map((key) => [key, { name: key.slice(4) }])),
      // This desktop's own daemon is named as the account names it.
      ...(app.state.daemonMachineId
        ? {
            local: {
              name:
                (remote.state.machines as Array<{ id: string; name: string }>).find(
                  (machine) => machine.id === app.state.daemonMachineId,
                )?.name ?? "local",
            },
          }
        : {}),
    },
  });
  const frontOf = () =>
    app.state.focus ??
    (remote.state.activeMachineId ? `machine:${remote.state.activeMachineId}` : "local");
  return {
    useApp: (selector: (state: unknown) => unknown) => selector(withMachines()),
    getState: () => withMachines(),
    machineRef: () => null,
    clientFor: (key: string | null) =>
      key && connected.keys().includes(key) ? clientOf(key) : null,
    connectedMachines: () => connected.keys(),
    sliceFor: (key: string) =>
      connected.keys().includes(key)
        ? { connection: { status: "online" }, daemonMachineId: app.state.daemonMachineId }
        : undefined,
    onClientChange: () => () => undefined,
  };
});

/** The client each per-computer harness store was made to read through. */
/** The computers whose own harness store a section asked for. */
const asked = vi.hoisted(() => [] as string[]);

const store = vi.hoisted(() => {
  const base = {
    rows: [] as unknown[],
    loaded: true,
    loading: false,
    error: null,
    agents: [],
    agentsLoaded: true,
    agentsError: null,
    probes: {},
    probing: {},
  };
  return { base, state: { ...base } };
});

vi.mock("./harnessStore", async (original) => {
  // Every computer's store reads the same test state.
  const one = {
    useHarnessVersions: () => undefined,
    useAcpAgents: () => undefined,
    useHarnesses: (selector: (state: unknown) => unknown) => selector(store.state),
    loadHarnessVersions: () => Promise.resolve(),
    getHarnessState: () => store.state,
    subscribeHarnesses: () => () => undefined,
    setFinishFollowed: () => undefined,
    probeAcpAgent: () => Promise.resolve(null),
    addAcpAgent: () => Promise.resolve(null),
    updateAcpAgent: () => Promise.resolve(null),
    removeAcpAgent: () => Promise.resolve(null),
    loadAcpAgentSpec: () => Promise.resolve({}),
  };
  return {
    ...one,
    harnessUpdatable: (await original<typeof import("./harnessStore")>()).harnessUpdatable,
    harnessRunnable: (await original<typeof import("./harnessStore")>()).harnessRunnable,
    harnessInstallOffer: (await original<typeof import("./harnessStore")>()).harnessInstallOffer,
    frontHarnessStore: one,
    // Each computer's one store (ADR-159), asked for by its key.
    harnessStoreOf: (key: string) => {
      asked.push(key);
      return one;
    },
    useHarnessStoreOf: (key: string) => {
      asked.push(key);
      return one;
    },
  };
});

const remote = vi.hoisted(() => ({
  state: { machines: [] as unknown[], activeMachineId: null as string | null },
  unpaired: new Set<string>(),
}));
vi.mock("@/features/remote/remoteStore", () => ({
  useRemote: (selector: (state: unknown) => unknown) => selector(remote.state),
  // Every machine is on this device's allowlist; an unpaired one is not linked.
  getRemoteState: () => ({
    ...remote.state,
    device: { id: "dev_phone" },
    verified: {
      deviceId: "dev_phone",
      machines: Object.fromEntries(
        (remote.state.machines as Array<{ id: string }>).map((machine) => [machine.id, "key"]),
      ),
    },
  }),
  machineLink: (_state: unknown, id: string) => (remote.unpaired.has(id) ? "unlinked" : "linked"),
  onAccountTeardown: () => () => undefined,
  remoteUsesFixtures: () => false,
  remoteDescriptorFor: (id: string) => ({ machineId: id, daemonNoiseKey: "key" }),
}));

const fleet = vi.hoisted(() => ({
  state: { machines: {} as Record<string, unknown>, everywhere: false },
  plan: { count: 0, machineIds: [] as string[], checking: false },
  updateMachineHarness: vi.fn(() => Promise.resolve()),
  installMachineHarness: vi.fn((_key: string, _harness: string) => Promise.resolve()),
  updateAllOnMachine: vi.fn(() => Promise.resolve()),
  updateEverywhere: vi.fn(() => Promise.resolve()),
  retryMachine: vi.fn(),
  loadMachine: vi.fn((_key: string) => Promise.resolve(true)),
  scopes: [] as Array<ReadonlySet<string> | null>,
  /** "scope" and "watch" calls, in the order the page makes them. */
  calls: [] as string[],
}));
vi.mock("./fleetHarnessStore", async (original) => {
  const real = await original<typeof import("./fleetHarnessStore")>();
  return {
    THIS_MACHINE: real.THIS_MACHINE,
    frontKey: real.frontKey,
    frontMachineId: real.frontMachineId,
    providersSkip: real.providersSkip,
    providersSignature: () => "",
    updatableOn: real.updatableOn,
    useFleetProviders: (selector: (state: unknown) => unknown) => selector(fleet.state),
    watchProviders: () => {
      fleet.calls.push("watch");
      return () => {};
    },
    syncProviderSessions: () => {},
    loadMachine: fleet.loadMachine,
    everywherePlan: () => fleet.plan,
    updateMachineHarness: fleet.updateMachineHarness,
    installMachineHarness: fleet.installMachineHarness,
    updateAllOnMachine: fleet.updateAllOnMachine,
    updateEverywhere: fleet.updateEverywhere,
    retryMachine: fleet.retryMachine,
    setProviderScope: (ids: ReadonlySet<string> | null) => {
      fleet.calls.push("scope");
      fleet.scopes.push(ids);
    },
  };
});

import {
  addMachineBack,
  clearRemovedMachines,
  removeMachineHere,
} from "@/features/remote/removedMachines";
import { resetComputerStoresForTests } from "@/features/settingsScope/ScopedPage";
import { resetSettingsScope, setSettingsScope } from "@/features/settingsScope/scope";
import type { HarnessVersionInfo, MachineSummary } from "@/gen";
import { providersSkip, THIS_MACHINE } from "./fleetHarnessStore";
import { HarnessSettings, statusText } from "./HarnessSettings";

await ensureNamespaces(["settings"]);

connected.keys = () => {
  const front =
    app.state.focus ??
    (remote.state.activeMachineId ? `machine:${remote.state.activeMachineId}` : "local");
  const others = (remote.state.machines as MachineSummary[])
    .filter((machine) => machine.id !== app.state.daemonMachineId)
    .filter((machine) => `machine:${machine.id}` !== front)
    .filter((machine) => providersSkip(machine) === null)
    .map((machine) => `machine:${machine.id}`);
  return [front, ...others, ...connected.extra];
};

/** One machine's controller entry, ready and answering. */
const entry = (overrides: Record<string, unknown> = {}) => ({
  phase: "ready",
  rows: [],
  error: null,
  canUpdate: true,
  online: true,
  loading: false,
  updating: {},
  queued: {},
  output: {},
  results: {},
  updatingAll: false,
  installing: {},
  lastRun: {},
  ...overrides,
});

/** The machine in front off the account, as its controller reads it: the app's list by default. */
function front(overrides: Record<string, unknown> = {}) {
  fleet.state = {
    ...fleet.state,
    machines: {
      ...fleet.state.machines,
      [THIS_MACHINE]: entry({ rows: store.state.rows, ...overrides }),
    },
  };
}

describe("ACP agent form layout", () => {
  afterEach(() => {
    cleanup();
  });

  it("keeps one environment row together and stacks it on a phone", async () => {
    renderOpen(<HarnessSettings />);
    fireEvent.click(await screen.findByRole("button", { name: /Add ACP agent/ }));

    const name = await screen.findByLabelText("Environment name 1");
    const value = screen.getByLabelText("Environment value 1");
    const remove = screen.getByLabelText("Remove environment row 1");
    const row = name.closest(".q-acp-row");
    expect(row).not.toBeNull();
    // The name, value and Remove are one row the phone can stack.
    expect(row?.querySelector('[aria-label="Environment value 1"]')).toBe(value);
    expect(row?.querySelector('[aria-label="Remove environment row 1"]')).toBe(remove);

    // The phone breakpoint stacks the three controls and gives each a
    // comfortable 44 px target; a single row would squeeze them.
    const css = quietCss();
    expect(css).toMatch(
      /@media \(max-width: 639px\) \{\s*\.q-acp-row \{\s*flex-direction: column;/,
    );
    expect(css).toMatch(
      /@media \(max-width: 639px\) \{[^@]*\.q-acp-row \.q-input,\s*\.q-acp-row \.q-btn \{\s*min-height: 44px;/,
    );
    expect(css).toContain(".q-acp-row .q-acp-name");
    expect(css).toContain(".q-acp-row .q-acp-value");
  });
});

describe("harness row status", () => {
  const row = (fields: Partial<HarnessVersionInfo>): HarnessVersionInfo => ({
    harness: "codex",
    installed: null,
    latest: null,
    update_available: false,
    method: { kind: "unavailable" },
    path: null,
    ...fields,
  });

  it("calls a CLI whose version did not answer in time installed, not missing", () => {
    expect(statusText(row({ version_timed_out: true }))).toBe(
      "Installed · version didn't answer in time",
    );
    expect(statusText(row({}))).toBe("Not installed");
    // An older daemon omits the flag: missing, as before.
    const older = row({});
    delete older.version_timed_out;
    expect(statusText(older)).toBe("Not installed");
  });
});

describe("harness rows, as T3 Code lists providers", () => {
  const codex: HarnessVersionInfo = {
    harness: "codex",
    installed: "0.172.0",
    latest: "0.173.0",
    update_available: true,
    method: { kind: "npm", package: "@openai/codex", command: "npm i -g @openai/codex@latest" },
    path: null,
  };
  const claude: HarnessVersionInfo = {
    harness: "claude_code",
    installed: "2.1.336",
    latest: "2.1.336",
    update_available: false,
    method: { kind: "self_update", program: "claude", args: ["update"], command: "claude update" },
    path: null,
  };
  const opencode: HarnessVersionInfo = {
    harness: "opencode",
    installed: "2.1.3",
    latest: "2.4.4",
    update_available: true,
    method: { kind: "manual", command: "brew upgrade opencode", reason: "homebrew_as_root" },
    path: null,
  };
  const brew: HarnessVersionInfo = {
    ...opencode,
    method: { kind: "homebrew", name: "opencode", cask: false, command: "brew upgrade opencode" },
  };
  const pnpm: HarnessVersionInfo = {
    ...codex,
    method: { kind: "pnpm", package: "@openai/codex", command: "pnpm add -g @openai/codex@latest" },
  };
  const missing = (install: HarnessVersionInfo["install"]): HarnessVersionInfo => ({
    harness: "antigravity",
    installed: null,
    latest: null,
    update_available: false,
    method: { kind: "unavailable" },
    path: null,
    ...(install === undefined ? {} : { install }),
  });

  afterEach(() => {
    cleanup();
    store.state = { ...store.base };
    fleet.state = { machines: {}, everywhere: false };
    fleet.updateMachineHarness.mockClear();
    fleet.installMachineHarness.mockClear();
    fleet.updateAllOnMachine.mockClear();
  });

  it("puts the version beside the name and one labelled Update in the row, like T3 Code", () => {
    store.state = { ...store.base, rows: [codex, claude] };
    front();
    renderOpen(<HarnessSettings />);

    expect(screen.getByText("0.172.0")).toBeTruthy();
    expect(screen.getByText("Update available · 0.173.0")).toBeTruthy();
    // ADR-161: one labelled button, no arrow to open first and no
    // "or, update manually" command to copy.
    expect(screen.queryByRole("button", { name: /Codex: .*view details/ })).toBeNull();
    expect(screen.queryByText("npm i -g @openai/codex@latest")).toBeNull();
    expect(screen.queryByText("or, update manually using")).toBeNull();
    expect(screen.queryByRole("button", { name: "Copy command" })).toBeNull();
    const update = screen.getByRole("button", { name: "Update Codex to 0.173.0" });
    expect(update.textContent).toBe("Update");
    fireEvent.click(update);
    expect(fleet.updateMachineHarness).toHaveBeenCalledWith(THIS_MACHINE, "codex");

    // Claude Code is current: a version, nothing to click.
    expect(screen.queryByRole("button", { name: /Update Claude Code/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /Claude Code: .*view details/ })).toBeNull();
  });

  /** ADR-161: the daemon's reason code is worded here, its sentence kept under it. */
  it("words why an update did not update in this app's language", async () => {
    store.state = { ...store.base, rows: [codex] };
    front({
      results: {
        codex: {
          ok: false,
          message: "Codex is still at 0.172.0; 0.173.0 did not install.",
          outcome: "still_outdated",
          reason: "homebrew_behind",
        },
      },
      output: { codex: ["==> Upgrading 0 outdated packages"] },
      lastRun: { codex: "update" },
    });
    renderOpen(<HarnessSettings />);
    expect(
      screen.getByText(
        "Still needs an update · Homebrew doesn't have the newer version yet; it often follows npm by a few days.",
      ),
    ).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "View the Codex update log" }));
    expect(
      await screen.findByText(
        "rein on that machine said: Codex is still at 0.172.0; 0.173.0 did not install.",
      ),
    ).toBeTruthy();
  });

  it("says why it cannot update an install, with the command as a detail", async () => {
    store.state = { ...store.base, rows: [opencode] };
    front();
    renderOpen(<HarnessSettings />);
    fireEvent.click(
      screen.getByRole("button", { name: "OpenCode: Update available, view details" }),
    );
    expect(await screen.findByText(/Homebrew won't run as root/)).toBeTruthy();
    expect(screen.getByText("Command to run on that machine")).toBeTruthy();
    expect(screen.getByText("brew upgrade opencode")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Update now" })).toBeNull();
    // Nothing rein can run, so no Update all either.
    expect(screen.queryByRole("button", { name: "Update all" })).toBeNull();
  });

  /** ADR-161: these were "Run this in a terminal". */
  it("updates pnpm and Homebrew installs itself", async () => {
    store.state = { ...store.base, rows: [pnpm, brew] };
    front();
    renderOpen(<HarnessSettings />);
    fireEvent.click(screen.getByRole("button", { name: /^Update OpenCode to / }));
    expect(fleet.updateMachineHarness).toHaveBeenCalledWith(THIS_MACHINE, "opencode");
    expect(screen.queryByText("brew upgrade opencode")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Update all" }));
    expect(fleet.updateAllOnMachine).toHaveBeenCalledWith(THIS_MACHINE);
  });

  it("installs a missing harness from its row", () => {
    store.state = {
      ...store.base,
      rows: [missing({ kind: "available", command: "curl -fsSL https://example.invalid | sh" })],
    };
    front();
    renderOpen(<HarnessSettings />);
    expect(screen.getByText("Not installed")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Install Antigravity" }));
    expect(fleet.installMachineHarness).toHaveBeenCalledWith(THIS_MACHINE, "antigravity");
  });

  it("keeps Install off without admin, and while the machine reconnects", () => {
    store.state = { ...store.base, rows: [missing({ kind: "available", command: "x" })] };
    front({ canUpdate: false });
    renderOpen(<HarnessSettings />);
    const install = screen.getByRole("button", { name: "Install Antigravity" });
    // Focusable, so its tip can say why it does nothing.
    expect(install.getAttribute("aria-disabled")).toBe("true");
    vi.mocked(fleet.installMachineHarness).mockClear();
    fireEvent.click(install);
    expect(fleet.installMachineHarness).not.toHaveBeenCalled();
    cleanup();
    front({ online: false });
    renderOpen(<HarnessSettings />);
    expect(
      (screen.getByRole("button", { name: "Install Antigravity" }) as HTMLButtonElement).disabled,
    ).toBe(true);
  });

  it("says why there is no Install: no installer here, or an older rein there", () => {
    store.state = { ...store.base, rows: [missing({ kind: "unknown" })] };
    front();
    renderOpen(<HarnessSettings />);
    expect(
      screen.getByText("Not installed · rein has no installer for it on this machine"),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Install Antigravity" })).toBeNull();
    cleanup();
    // An older daemon sends no offer.
    store.state = { ...store.base, rows: [missing(undefined)] };
    front();
    renderOpen(<HarnessSettings />);
    expect(screen.getByText(/too old to install agents from here/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Install Antigravity" })).toBeNull();
  });

  it("shows an install's progress and its log", async () => {
    store.state = { ...store.base, rows: [missing({ kind: "available", command: "x" })] };
    front({
      installing: { antigravity: true },
      lastRun: { antigravity: "install" },
      output: { antigravity: ["Downloading installer…"] },
    });
    renderOpen(<HarnessSettings />);
    expect(screen.getByText("Installing · Downloading installer…")).toBeTruthy();
    const install = screen.getByRole("button", { name: "Install Antigravity" });
    expect((install as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "View the Antigravity install log" }));
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("Antigravity install log");
    expect(dialog.textContent).toContain("Downloading installer…");
  });

  it("updates every runnable harness from Update all, on the machine in front", () => {
    store.state = { ...store.base, rows: [codex, claude, opencode] };
    front();
    renderOpen(<HarnessSettings />);
    fireEvent.click(screen.getByRole("button", { name: "Update all" }));
    expect(fleet.updateAllOnMachine).toHaveBeenCalledWith(THIS_MACHINE);
  });

  it("keeps Update now off while the machine in front reconnects", async () => {
    store.state = { ...store.base, rows: [codex] };
    front({ online: false });
    renderOpen(<HarnessSettings />);
    const update = screen.getByRole("button", { name: "Update Codex to 0.173.0" });
    expect((update as HTMLButtonElement).disabled).toBe(true);
    expect(screen.queryByRole("button", { name: "Update all" })).toBeNull();
  });

  it("holds the machine in front to its admin scope", async () => {
    store.state = { ...store.base, rows: [codex] };
    front({ canUpdate: false });
    renderOpen(<HarnessSettings />);
    expect(
      screen.getByText(
        "This device can read versions here but not update them. Updating needs admin access on this machine.",
      ),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Update all" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Codex: Update available, view details" }));
    expect(await screen.findByText("Install Codex 0.173.0.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Update now" })).toBeNull();
  });

  it("says an update it lost track of plainly, not as a failure", () => {
    store.state = { ...store.base, rows: [codex] };
    front({
      results: {
        codex: {
          ok: false,
          interrupted: true,
          message:
            "Lost track of this update when the connection dropped. Check again to see how it went.",
        },
      },
    });
    renderOpen(<HarnessSettings />);
    expect(
      screen.getByText(
        "Lost track of this update when the connection dropped. Check again to see how it went.",
      ),
    ).toBeTruthy();
    expect(screen.queryByText(/^Failed/)).toBeNull();
  });

  it("shows the update log from a button, not a dropdown", async () => {
    store.state = { ...store.base, rows: [claude] };
    front({
      output: { claude_code: ["Checking for updates", "Updated to 2.1.336"] },
      results: {
        claude_code: { ok: true, message: "Updated Claude Code from 2.1.333 to 2.1.336." },
      },
    });
    renderOpen(<HarnessSettings />);

    expect(screen.getByText("Updated Claude Code from 2.1.333 to 2.1.336.")).toBeTruthy();
    expect(screen.queryByText(/Updated to 2\.1\.336/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "View the Claude Code update log" }));
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("Checking for updates\nUpdated to 2.1.336");
    expect(dialog.textContent).toContain("Claude Code update log");
  });

  it("reads a failed update in the row and keeps its log", () => {
    store.state = { ...store.base, rows: [codex] };
    front({
      output: { codex: ["npm ERR! EACCES"] },
      results: { codex: { ok: false, message: "npm exited with status 243." } },
    });
    renderOpen(<HarnessSettings />);
    expect(screen.getByText("Failed · npm exited with status 243.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "View the Codex update log" })).toBeTruthy();
  });

  it("shows the latest output line while an update runs", () => {
    store.state = { ...store.base, rows: [codex] };
    front({
      updating: { codex: true },
      output: { codex: ["resolving", "added 1 package in 4s"] },
    });
    renderOpen(<HarnessSettings />);
    expect(screen.getByText("Updating · added 1 package in 4s")).toBeTruthy();
  });

  it("says a harness waits its turn in the machine's queue", async () => {
    store.state = { ...store.base, rows: [codex] };
    front({ queued: { codex: true } });
    renderOpen(<HarnessSettings />);
    expect(screen.getByText("Waiting for the update before it to finish.")).toBeTruthy();
    const update = screen.getByRole("button", { name: "Update Codex to 0.173.0" });
    expect(update.textContent).toBe("Updating…");
    expect((update as HTMLButtonElement).disabled).toBe(true);
  });
});

describe("harnesses on every machine (ADR-138)", () => {
  const machine = (id: string, overrides: Partial<MachineSummary> = {}): MachineSummary => ({
    id,
    name: id,
    online: true,
    last_seen: null,
    daemon_device_id: null,
    hosts: [{ id: `h-${id}`, name: id, kind: "host", distro: null, enabled: true }],
    addresses: [],
    ...overrides,
  });
  const codex: HarnessVersionInfo = {
    harness: "codex",
    installed: "0.172.0",
    latest: "0.173.0",
    update_available: true,
    method: { kind: "npm", package: "@openai/codex", command: "npm i -g @openai/codex@latest" },
    path: null,
  };
  const other = (overrides: Record<string, unknown> = {}) => entry({ rows: [codex], ...overrides });

  afterEach(() => {
    cleanup();
    clearRemovedMachines();
    remote.state = { machines: [], activeMachineId: null };
    remote.unpaired = new Set();
    app.state = { ...app.state, focus: null, daemonMachineId: null, localHostId: null, hosts: {} };
    fleet.state = { machines: {}, everywhere: false };
    fleet.plan = { count: 0, machineIds: [], checking: false };
    fleet.updateMachineHarness.mockClear();
    fleet.updateAllOnMachine.mockClear();
    fleet.updateEverywhere.mockClear();
    store.state = { ...store.base };
  });

  it("gives each connected machine its own section, the one in front first, with its own updates", async () => {
    remote.state = {
      machines: [machine("orion"), machine("atlas")],
      activeMachineId: "atlas",
    };
    store.state = { ...store.base, rows: [codex] };
    fleet.state = {
      machines: { atlas: entry({ rows: [codex] }), orion: other() },
      everywhere: false,
    };
    fleet.plan = { count: 2, machineIds: ["atlas", "orion"], checking: false };
    renderOpen(<HarnessSettings />);

    // One section per connected computer under All computers (ADR-159).
    const headings = screen.getAllByRole("heading", { level: 3 }).map((node) => node.textContent);
    expect(headings).toEqual(["atlas", "orion"]);
    expect(screen.getByText("2 harness updates on atlas and orion.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Update all harnesses" }));
    expect(fleet.updateEverywhere).toHaveBeenCalled();

    const orion = screen.getByRole("region", { name: "orion" });
    fireEvent.click(within(orion).getByRole("button", { name: "Update all" }));
    expect(fleet.updateAllOnMachine).toHaveBeenCalledWith("orion");
    fireEvent.click(within(orion).getByRole("button", { name: "Update Codex to 0.173.0" }));
    expect(fleet.updateMachineHarness).toHaveBeenCalledWith("orion", "codex");
    // Each computer keeps its own ACP agents, in its own section.
    for (const name of ["atlas", "orion"]) {
      const section = screen.getByRole("region", { name });
      expect(within(section).getByRole("heading", { name: "Local coding agents" })).toBeTruthy();
    }
  });

  it("has no section for a machine that is not connected, and offers Retry when one could not be reached", () => {
    remote.unpaired = new Set(["stranger"]);
    remote.state = {
      machines: [
        machine("atlas"),
        machine("away", { online: false }),
        machine("stranger"),
        machine("lost"),
      ],
      activeMachineId: "atlas",
    };
    fleet.state = {
      machines: { lost: other({ phase: "unreachable", rows: [] }) },
      everywhere: false,
    };
    renderOpen(<HarnessSettings />);
    // Offline or not paired: not connected, so the scope's line names it
    // instead of a section here (ADR-159).
    expect(screen.queryByRole("region", { name: "away" })).toBeNull();
    expect(screen.queryByRole("region", { name: "stranger" })).toBeNull();
    const lost = screen.getByRole("region", { name: "lost" });
    expect(within(lost).getByText("Couldn’t reach this machine.")).toBeTruthy();
    fireEvent.click(within(lost).getByRole("button", { name: "Retry" }));
    expect(fleet.retryMachine).toHaveBeenCalledWith("lost");
    expect(screen.getByText("Nothing rein can update on the computers it reaches.")).toBeTruthy();
  });

  it("drops a machine's section as soon as it is removed on this device, and lists it again on Add back", () => {
    remote.state = {
      machines: [machine("atlas"), machine("orion", { account_trusted: true })],
      activeMachineId: "atlas",
    };
    fleet.state = { machines: { atlas: entry({ rows: [] }), orion: other() }, everywhere: false };
    renderOpen(<HarnessSettings />);
    const orion = () => screen.getByRole("region", { name: "orion" });
    expect(within(orion()).getByRole("button", { name: "Update all" })).toBeTruthy();
    // Nothing else changes: the page follows the removal itself.
    act(() => removeMachineHere("orion"));
    // Removed here, it is no longer connected: no section, nothing to update.
    expect(screen.queryByRole("region", { name: "orion" })).toBeNull();
    act(() => addMachineBack("orion"));
    // A new section starts folded, as at first.
    openComputers();
    expect(within(orion()).getByRole("button", { name: "Update all" })).toBeTruthy();
  });

  it("keeps the rows of a machine whose session stopped, with how their update ended", () => {
    remote.state = { machines: [machine("atlas"), machine("orion")], activeMachineId: "atlas" };
    fleet.state = {
      machines: {
        orion: other({
          phase: "unreachable",
          online: false,
          results: {
            codex: {
              ok: false,
              interrupted: true,
              message:
                "Lost track of this update when the connection dropped. Check again to see how it went.",
            },
          },
        }),
      },
      everywhere: false,
    };
    renderOpen(<HarnessSettings />);
    const orion = screen.getByRole("region", { name: "orion" });
    expect(within(orion).getByText("Couldn’t reach this machine.")).toBeTruthy();
    expect(within(orion).getByRole("button", { name: "Retry" })).toBeTruthy();
    expect(
      within(orion).getByText(
        "Lost track of this update when the connection dropped. Check again to see how it went.",
      ),
    ).toBeTruthy();
  });

  it("says a session without admin can only read versions, and offers no Update", async () => {
    remote.state = { machines: [machine("atlas"), machine("orion")], activeMachineId: "atlas" };
    fleet.state = { machines: { orion: other({ canUpdate: false }) }, everywhere: false };
    renderOpen(<HarnessSettings />);
    expect(
      screen.getByText(
        "This device can read versions on orion but not update them. Updating needs admin access there.",
      ),
    ).toBeTruthy();
    const orion = screen.getByRole("region", { name: "orion" });
    expect(within(orion).queryByRole("button", { name: "Update all" })).toBeNull();
    fireEvent.click(
      within(orion).getByRole("button", { name: "Codex: Update available, view details" }),
    );
    expect(await screen.findByText("Install Codex 0.173.0.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Update now" })).toBeNull();
  });

  it("lists this desktop's own daemon once, in front, when it is reached over loopback", () => {
    // Signed in on a desktop: its daemon is in front as `local` and is on
    // the account as "desk" too.
    app.state = { ...app.state, focus: "local", daemonMachineId: "desk" };
    remote.state = { machines: [machine("desk"), machine("orion")], activeMachineId: null };
    store.state = { ...store.base, rows: [codex] };
    fleet.state = {
      machines: { desk: entry({ rows: [codex] }), orion: other() },
      everywhere: false,
    };
    renderOpen(<HarnessSettings />);
    const headings = screen.getAllByRole("heading", { level: 3 }).map((node) => node.textContent);
    expect(headings.filter((text) => text?.startsWith("desk"))).toEqual(["desk"]);
    expect(screen.queryByRole("region", { name: "desk" })).not.toBeNull();
    expect(screen.getAllByRole("region", { name: "desk" })).toHaveLength(1);
  });

  it("offers no update on this desktop's own daemon while its account switch is off, and says why", async () => {
    // Reached over loopback, so the app is connected to it, but switched off
    // for the account.
    app.state = { ...app.state, focus: "local", daemonMachineId: "desk" };
    remote.state = {
      machines: [
        machine("desk", {
          hosts: [{ id: "h-desk", name: "desk", kind: "host", distro: null, enabled: false }],
        }),
        machine("orion"),
      ],
      activeMachineId: null,
    };
    store.state = { ...store.base, rows: [codex] };
    fleet.state = {
      machines: { desk: entry({ rows: [codex] }), orion: other() },
      everywhere: false,
    };
    renderOpen(<HarnessSettings />);
    const desk = screen.getByRole("region", { name: "desk" });
    expect(within(desk).getByText("Turned off on this account.")).toBeTruthy();
    expect(within(desk).queryByRole("button", { name: "Update all" })).toBeNull();
    fireEvent.click(
      within(desk).getByRole("button", { name: "Codex: Update available, view details" }),
    );
    expect(await screen.findByText("Install Codex 0.173.0.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Update now" })).toBeNull();
    expect(fleet.updateAllOnMachine).not.toHaveBeenCalled();
    expect(fleet.updateMachineHarness).not.toHaveBeenCalled();
  });

  it("waits for every machine before offering Update all harnesses", () => {
    remote.state = { machines: [machine("atlas"), machine("orion")], activeMachineId: "atlas" };
    fleet.state = {
      machines: { atlas: entry(), orion: other({ phase: "connecting", rows: [] }) },
      everywhere: false,
    };
    fleet.plan = { count: 1, machineIds: ["atlas"], checking: true };
    renderOpen(<HarnessSettings />);
    expect(screen.getByText("Checking each computer…")).toBeTruthy();
    const button = screen.getByRole("button", { name: "Update all harnesses" });
    expect((button as HTMLButtonElement).disabled).toBe(true);
  });

  it("keeps another machine's Update now off while its session reconnects", async () => {
    remote.state = { machines: [machine("atlas"), machine("orion")], activeMachineId: "atlas" };
    fleet.state = {
      machines: { atlas: entry(), orion: other({ online: false }) },
      everywhere: false,
    };
    renderOpen(<HarnessSettings />);
    const orion = screen.getByRole("region", { name: "orion" });
    const update = within(orion).getByRole("button", { name: "Update Codex to 0.173.0" });
    expect((update as HTMLButtonElement).disabled).toBe(true);
  });

  it("renders the machine in front from its controller's list, and Check again reads through it", async () => {
    remote.state = { machines: [machine("atlas"), machine("orion")], activeMachineId: "atlas" };
    // The app's list is stale; the controller's says Codex has an update.
    store.state = { ...store.base, rows: [] };
    fleet.state = {
      machines: { atlas: entry({ rows: [codex] }), orion: other() },
      everywhere: false,
    };
    const load = vi.fn(() => Promise.resolve(true));
    fleet.loadMachine.mockImplementation(load);
    renderOpen(<HarnessSettings />);
    const atlas = screen.getByRole("region", { name: "atlas" });
    expect(within(atlas).getByText("Update available · 0.173.0")).toBeTruthy();
    fireEvent.click(within(atlas).getByRole("button", { name: "Update all" }));
    expect(fleet.updateAllOnMachine).toHaveBeenCalledWith("atlas");
    fireEvent.click(within(atlas).getByRole("button", { name: /^Check again/ }));
    expect(load).toHaveBeenCalledWith("atlas");
  });

  it("keeps an open ACP agent editor with its own computer when another comes to the front", async () => {
    remote.state = { machines: [machine("atlas"), machine("orion")], activeMachineId: "atlas" };
    app.state = { ...app.state, focus: "machine:atlas" };
    fleet.state = {
      machines: { atlas: entry(), orion: other() },
      everywhere: false,
    };
    try {
      const { rerender } = renderOpen(<HarnessSettings />);
      const atlas = () => screen.getByRole("region", { name: "atlas" });
      fireEvent.click(within(atlas()).getByRole("button", { name: /Add ACP agent/ }));
      expect(await within(atlas()).findByLabelText("Environment name 1")).toBeTruthy();
      remote.state = { ...remote.state, activeMachineId: "orion" };
      app.state = { ...app.state, focus: "machine:orion" };
      fleet.state = {
        machines: { atlas: other(), orion: entry() },
        everywhere: false,
      };
      rerender(<HarnessSettings />);
      // The editor is atlas's: it stays in atlas's section, whichever is in front.
      expect(within(atlas()).getByLabelText("Environment name 1")).toBeTruthy();
      const orion = screen.getByRole("region", { name: "orion" });
      expect(within(orion).queryByLabelText("Environment name 1")).toBeNull();
    } finally {
      app.state = { ...app.state, focus: null };
    }
  });

  it("always offers Check again on a front that could not be reached", () => {
    remote.state = { machines: [machine("atlas"), machine("orion")], activeMachineId: "atlas" };
    fleet.state = {
      machines: {
        atlas: entry({ phase: "unreachable", rows: [], online: false }),
        orion: other(),
      },
      everywhere: false,
    };
    const load = vi.fn(() => Promise.resolve(false));
    fleet.loadMachine.mockImplementation(load);
    renderOpen(<HarnessSettings />);
    const atlas = screen.getByRole("region", { name: "atlas" });
    expect(within(atlas).getByText("Couldn’t reach this machine.")).toBeTruthy();
    const check = within(atlas).getByRole("button", { name: /^Check again/ });
    expect((check as HTMLButtonElement).disabled).toBe(false);
    fireEvent.click(check);
    expect(load).toHaveBeenCalledWith("atlas");
  });

  it("keeps a machine's last rows on the page while it is asked again", () => {
    remote.state = { machines: [machine("atlas"), machine("orion")], activeMachineId: "atlas" };
    fleet.state = {
      machines: {
        atlas: entry({ rows: [] }),
        orion: other({ phase: "connecting", rows: [codex], online: false }),
      },
      everywhere: false,
    };
    renderOpen(<HarnessSettings />);
    const orion = screen.getByRole("region", { name: "orion" });
    expect(within(orion).getByText("Update available · 0.173.0")).toBeTruthy();
    expect(within(orion).getByRole("status").textContent).toBe("Loading…");
  });

  it("shows the front's failed first read, then its list once a refresh succeeds", () => {
    remote.state = { machines: [machine("atlas")], activeMachineId: "atlas" };
    fleet.state = {
      machines: { atlas: entry({ phase: "failed", rows: [], error: "Not connected." }) },
      everywhere: false,
    };
    const { rerender } = renderOpen(<HarnessSettings />);
    expect(screen.getByText("Not connected.")).toBeTruthy();
    fleet.state = { machines: { atlas: entry({ rows: [codex] }) }, everywhere: false };
    rerender(<HarnessSettings />);
    expect(screen.queryByText("Not connected.")).toBeNull();
    expect(screen.getByText("Update available · 0.173.0")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Update all" })).toBeTruthy();
  });

  it("names a front that is on no account by its host, never by its internal key", () => {
    remote.state = { machines: [machine("orion")], activeMachineId: null };
    fleet.state = {
      machines: { [THIS_MACHINE]: entry({ rows: [codex] }), orion: other() },
      everywhere: false,
    };
    fleet.plan = { count: 2, machineIds: [THIS_MACHINE, "orion"], checking: false };
    const { unmount } = renderOpen(<HarnessSettings />);
    expect(screen.getByText("2 harness updates on the connected machine and orion.")).toBeTruthy();
    unmount();
    app.state = { ...app.state, localHostId: "h-desk", hosts: { "h-desk": { name: "Desk" } } };
    renderOpen(<HarnessSettings />);
    expect(screen.getByText("2 harness updates on Desk and orion.")).toBeTruthy();
    expect(screen.queryByText(/@this/)).toBeNull();
  });

  it("keeps the one-machine page as it was", () => {
    remote.state = { machines: [machine("atlas")], activeMachineId: "atlas" };
    renderOpen(<HarnessSettings />);
    expect(screen.getByRole("heading", { name: "CLI versions" })).toBeTruthy();
    expect(screen.queryByText("All computers")).toBeNull();
  });

  it("gives each computer's section that computer's own store", () => {
    remote.state = { machines: [machine("atlas"), machine("orion")], activeMachineId: "atlas" };
    fleet.state = { machines: { atlas: entry(), orion: other() }, everywhere: false };
    asked.length = 0;
    resetComputerStoresForTests();
    renderOpen(<HarnessSettings />);
    // Each section asks for its own computer's store, the front's included.
    expect(new Set(asked)).toEqual(new Set(["machine:atlas", "machine:orion"]));
  });

  it("asks only the computer chosen in the scope for its versions", () => {
    remote.state = { machines: [machine("atlas"), machine("orion")], activeMachineId: "atlas" };
    fleet.state = { machines: { atlas: entry(), orion: other() }, everywhere: false };
    fleet.scopes.length = 0;
    fleet.calls.length = 0;
    act(() => setSettingsScope({ kind: "computer", key: "machine:orion", name: "orion" }));
    try {
      const { unmount } = renderOpen(<HarnessSettings />);
      expect([...(fleet.scopes.at(-1) ?? [])]).toEqual(["orion"]);
      // The scope is in place before watching starts, so atlas is never asked.
      expect(fleet.calls.slice(0, 2)).toEqual(["scope", "watch"]);
      unmount();
      // Leaving the page lifts the limit for the rest of the app.
      expect(fleet.scopes.at(-1)).toBeNull();
    } finally {
      act(() => resetSettingsScope());
    }
  });

  it("reads an SSH computer's versions through its own client", () => {
    remote.state = { machines: [machine("atlas")], activeMachineId: "atlas" };
    fleet.state = { machines: { atlas: entry() }, everywhere: false };
    connected.extra = ["ssh:box"];
    store.state = { ...store.base, rows: [codex] };
    try {
      renderOpen(<HarnessSettings />);
      const box = screen.getByRole("region", { name: "box" });
      expect(within(box).getByRole("heading", { name: "CLI versions" })).toBeTruthy();
      expect(within(box).getByText("Update available · 0.173.0")).toBeTruthy();
    } finally {
      connected.extra = [];
    }
  });
});
