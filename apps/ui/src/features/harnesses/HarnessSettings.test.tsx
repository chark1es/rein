// @vitest-environment jsdom

import { readFileSync } from "node:fs";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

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
vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(app.state),
  getState: () => app.state,
  machineRef: () => null,
  clientFor: () => null,
  onClientChange: () => () => undefined,
}));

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

vi.mock("./harnessStore", async (original) => ({
  harnessUpdatable: (await original<typeof import("./harnessStore")>()).harnessUpdatable,
  harnessRunnable: (await original<typeof import("./harnessStore")>()).harnessRunnable,
  harnessInstallOffer: (await original<typeof import("./harnessStore")>()).harnessInstallOffer,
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
}));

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
    watchProviders: () => () => {},
    syncProviderSessions: () => {},
    loadMachine: fleet.loadMachine,
    everywherePlan: () => fleet.plan,
    updateMachineHarness: fleet.updateMachineHarness,
    installMachineHarness: fleet.installMachineHarness,
    updateAllOnMachine: fleet.updateAllOnMachine,
    updateEverywhere: fleet.updateEverywhere,
    retryMachine: fleet.retryMachine,
  };
});

import {
  addMachineBack,
  clearRemovedMachines,
  removeMachineHere,
} from "@/features/remote/removedMachines";
import type { HarnessVersionInfo, MachineSummary } from "@/gen";
import { THIS_MACHINE } from "./fleetHarnessStore";
import { HarnessSettings, statusText } from "./HarnessSettings";

await ensureNamespaces(["settings"]);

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
    render(<HarnessSettings />);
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
    const css = readFileSync("src/styles/quiet.css", "utf8");
    expect(css).toMatch(
      /@media \(max-width: 639px\) \{[\s\S]*?\.q-acp-row \{[\s\S]*?flex-direction: column;[\s\S]*?\.q-acp-row \.q-input,[\s\S]*?\.q-acp-row \.q-btn \{[\s\S]*?min-height: 44px;/,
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
    render(<HarnessSettings />);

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
    render(<HarnessSettings />);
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
    render(<HarnessSettings />);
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
    render(<HarnessSettings />);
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
    render(<HarnessSettings />);
    expect(screen.getByText("Not installed")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Install Antigravity" }));
    expect(fleet.installMachineHarness).toHaveBeenCalledWith(THIS_MACHINE, "antigravity");
  });

  it("keeps Install off without admin, and while the machine reconnects", () => {
    store.state = { ...store.base, rows: [missing({ kind: "available", command: "x" })] };
    front({ canUpdate: false });
    render(<HarnessSettings />);
    const install = screen.getByRole("button", { name: "Install Antigravity" });
    expect((install as HTMLButtonElement).disabled).toBe(true);
    expect(install.getAttribute("title")).toBe("Installing needs admin access on this machine.");
    cleanup();
    front({ online: false });
    render(<HarnessSettings />);
    expect(
      (screen.getByRole("button", { name: "Install Antigravity" }) as HTMLButtonElement).disabled,
    ).toBe(true);
  });

  it("says why there is no Install: no installer here, or an older rein there", () => {
    store.state = { ...store.base, rows: [missing({ kind: "unknown" })] };
    front();
    render(<HarnessSettings />);
    expect(
      screen.getByText("Not installed · rein has no installer for it on this machine"),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Install Antigravity" })).toBeNull();
    cleanup();
    // An older daemon sends no offer.
    store.state = { ...store.base, rows: [missing(undefined)] };
    front();
    render(<HarnessSettings />);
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
    render(<HarnessSettings />);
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
    render(<HarnessSettings />);
    fireEvent.click(screen.getByRole("button", { name: "Update all" }));
    expect(fleet.updateAllOnMachine).toHaveBeenCalledWith(THIS_MACHINE);
  });

  it("keeps Update now off while the machine in front reconnects", async () => {
    store.state = { ...store.base, rows: [codex] };
    front({ online: false });
    render(<HarnessSettings />);
    const update = screen.getByRole("button", { name: "Update Codex to 0.173.0" });
    expect((update as HTMLButtonElement).disabled).toBe(true);
    expect(screen.queryByRole("button", { name: "Update all" })).toBeNull();
  });

  it("holds the machine in front to its admin scope", async () => {
    store.state = { ...store.base, rows: [codex] };
    front({ canUpdate: false });
    render(<HarnessSettings />);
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
    render(<HarnessSettings />);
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
    render(<HarnessSettings />);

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
    render(<HarnessSettings />);
    expect(screen.getByText("Failed · npm exited with status 243.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "View the Codex update log" })).toBeTruthy();
  });

  it("shows the latest output line while an update runs", () => {
    store.state = { ...store.base, rows: [codex] };
    front({
      updating: { codex: true },
      output: { codex: ["resolving", "added 1 package in 4s"] },
    });
    render(<HarnessSettings />);
    expect(screen.getByText("Updating · added 1 package in 4s")).toBeTruthy();
  });

  it("says a harness waits its turn in the machine's queue", async () => {
    store.state = { ...store.base, rows: [codex] };
    front({ queued: { codex: true } });
    render(<HarnessSettings />);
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

  it("lists the connected machine first, then every other machine with its own updates", async () => {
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
    render(<HarnessSettings />);

    const headings = screen.getAllByRole("heading", { level: 2 }).map((node) => node.textContent);
    expect(headings.slice(0, 2)).toEqual(["atlasConnected", "orion"]);
    expect(screen.getByText("2 harness updates on atlas and orion.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Update all harnesses" }));
    expect(fleet.updateEverywhere).toHaveBeenCalled();

    const orion = screen.getByRole("region", { name: "orion" });
    fireEvent.click(within(orion).getByRole("button", { name: "Update all" }));
    expect(fleet.updateAllOnMachine).toHaveBeenCalledWith("orion");
    fireEvent.click(within(orion).getByRole("button", { name: "Update Codex to 0.173.0" }));
    expect(fleet.updateMachineHarness).toHaveBeenCalledWith("orion", "codex");
    // The connected machine keeps its ACP agents, named for it.
    expect(screen.getByRole("heading", { name: "Local ACP agents on atlas" })).toBeTruthy();
  });

  it("says why a machine is not asked, and offers Retry when it could not be reached", () => {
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
    render(<HarnessSettings />);
    expect(screen.getByText("Offline. Its harnesses show here when it’s back.")).toBeTruthy();
    expect(
      screen.getByText(
        "This device isn’t paired with this machine, so it can’t read its harnesses.",
      ),
    ).toBeTruthy();
    expect(screen.getByText("Couldn’t reach this machine.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(fleet.retryMachine).toHaveBeenCalledWith("lost");
    expect(screen.getByText("Nothing rein can update on the machines it reaches.")).toBeTruthy();
  });

  it("says a machine was removed on this device as soon as it is, and lists it again on Add back", () => {
    remote.state = {
      machines: [machine("atlas"), machine("orion", { account_trusted: true })],
      activeMachineId: "atlas",
    };
    fleet.state = { machines: { atlas: entry({ rows: [] }), orion: other() }, everywhere: false };
    render(<HarnessSettings />);
    const orion = () => screen.getByRole("region", { name: "orion" });
    expect(within(orion()).getByRole("button", { name: "Update all" })).toBeTruthy();
    // Nothing else changes: the page follows the removal itself.
    act(() => removeMachineHere("orion"));
    expect(
      within(orion()).getByText(
        "Removed on this device. Add it back in Settings → Hosts & devices to see its harnesses.",
      ),
    ).toBeTruthy();
    expect(within(orion()).queryByRole("button", { name: "Update all" })).toBeNull();
    act(() => addMachineBack("orion"));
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
    render(<HarnessSettings />);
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
    render(<HarnessSettings />);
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
    render(<HarnessSettings />);
    const headings = screen.getAllByRole("heading", { level: 2 }).map((node) => node.textContent);
    expect(headings.filter((text) => text?.startsWith("desk"))).toEqual(["deskConnected"]);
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
    render(<HarnessSettings />);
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
    render(<HarnessSettings />);
    expect(screen.getByText("Checking each machine…")).toBeTruthy();
    const button = screen.getByRole("button", { name: "Update all harnesses" });
    expect((button as HTMLButtonElement).disabled).toBe(true);
  });

  it("keeps another machine's Update now off while its session reconnects", async () => {
    remote.state = { machines: [machine("atlas"), machine("orion")], activeMachineId: "atlas" };
    fleet.state = {
      machines: { atlas: entry(), orion: other({ online: false }) },
      everywhere: false,
    };
    render(<HarnessSettings />);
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
    render(<HarnessSettings />);
    const atlas = screen.getByRole("region", { name: "atlas" });
    expect(within(atlas).getByText("Update available · 0.173.0")).toBeTruthy();
    fireEvent.click(within(atlas).getByRole("button", { name: "Update all" }));
    expect(fleet.updateAllOnMachine).toHaveBeenCalledWith("atlas");
    fireEvent.click(within(atlas).getByRole("button", { name: /^Check again/ }));
    expect(load).toHaveBeenCalledWith("atlas");
  });

  it("closes an open ACP agent editor when another machine comes to the front", async () => {
    remote.state = { machines: [machine("atlas"), machine("orion")], activeMachineId: "atlas" };
    app.state = { ...app.state, focus: "machine:atlas" };
    fleet.state = {
      machines: { atlas: entry(), orion: other() },
      everywhere: false,
    };
    try {
      const { rerender } = render(<HarnessSettings />);
      fireEvent.click(await screen.findByRole("button", { name: /Add ACP agent/ }));
      expect(await screen.findByLabelText("Environment name 1")).toBeTruthy();
      remote.state = { ...remote.state, activeMachineId: "orion" };
      app.state = { ...app.state, focus: "machine:orion" };
      fleet.state = {
        machines: { atlas: other(), orion: entry() },
        everywhere: false,
      };
      rerender(<HarnessSettings />);
      expect(screen.queryByLabelText("Environment name 1")).toBeNull();
      expect(screen.getByRole("heading", { name: "Local ACP agents on orion" })).toBeTruthy();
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
    render(<HarnessSettings />);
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
    render(<HarnessSettings />);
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
    const { rerender } = render(<HarnessSettings />);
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
    const { unmount } = render(<HarnessSettings />);
    expect(screen.getByText("2 harness updates on the connected machine and orion.")).toBeTruthy();
    unmount();
    app.state = { ...app.state, localHostId: "h-desk", hosts: { "h-desk": { name: "Desk" } } };
    render(<HarnessSettings />);
    expect(screen.getByText("2 harness updates on Desk and orion.")).toBeTruthy();
    expect(screen.queryByText(/@this/)).toBeNull();
  });

  it("keeps the one-machine page as it was", () => {
    remote.state = { machines: [machine("atlas")], activeMachineId: "atlas" };
    render(<HarnessSettings />);
    expect(screen.getByRole("heading", { name: "CLI versions" })).toBeTruthy();
    expect(screen.queryByText("All machines")).toBeNull();
  });
});
