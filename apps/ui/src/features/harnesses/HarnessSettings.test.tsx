// @vitest-environment jsdom

import { readFileSync } from "node:fs";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector({ connection: { status: "online" } }),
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
    updating: {} as Record<string, boolean>,
    output: {} as Record<string, string[]>,
    results: {} as Record<string, { ok: boolean; message: string }>,
    updatingAll: false,
  };
  return {
    base,
    state: { ...base },
    updateHarness: vi.fn(() => Promise.resolve()),
    updateAllHarnesses: vi.fn(() => Promise.resolve()),
  };
});

vi.mock("./harnessStore", async (original) => ({
  harnessUpdatable: (await original<typeof import("./harnessStore")>()).harnessUpdatable,
  useHarnessVersions: () => undefined,
  useAcpAgents: () => undefined,
  useHarnesses: (selector: (state: unknown) => unknown) => selector(store.state),
  loadHarnessVersions: () => Promise.resolve(),
  updateHarness: store.updateHarness,
  updateAllHarnesses: store.updateAllHarnesses,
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
  getRemoteState: () => remote.state,
  machineVerified: (_state: unknown, id: string) => (remote.unpaired.has(id) ? "no" : "unknown"),
}));

const fleet = vi.hoisted(() => ({
  state: { machines: {} as Record<string, unknown>, everywhere: false },
  plan: { count: 0, machineIds: [] as string[] },
  updateMachineHarness: vi.fn(() => Promise.resolve()),
  updateAllOnMachine: vi.fn(() => Promise.resolve()),
  updateEverywhere: vi.fn(() => Promise.resolve()),
  retryMachine: vi.fn(),
}));
vi.mock("./fleetHarnessStore", async (original) => {
  const real = await original<typeof import("./fleetHarnessStore")>();
  return {
    providersSkip: real.providersSkip,
    providersSignature: () => "",
    updatableOn: real.updatableOn,
    useFleetProviders: (selector: (state: unknown) => unknown) => selector(fleet.state),
    watchProviders: () => () => {},
    syncProviderSessions: () => {},
    loadMachine: () => Promise.resolve(true),
    everywherePlan: () => fleet.plan,
    updateMachineHarness: fleet.updateMachineHarness,
    updateAllOnMachine: fleet.updateAllOnMachine,
    updateEverywhere: fleet.updateEverywhere,
    retryMachine: fleet.retryMachine,
  };
});

import type { HarnessVersionInfo, MachineSummary } from "@/gen";
import { HarnessSettings, statusText } from "./HarnessSettings";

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
    method: { kind: "manual", command: "brew upgrade opencode" },
    path: null,
  };

  afterEach(() => {
    cleanup();
    store.state = { ...store.base };
    store.updateHarness.mockClear();
    store.updateAllHarnesses.mockClear();
  });

  it("puts the version beside the name and the update behind its arrow", async () => {
    store.state = { ...store.base, rows: [codex, claude] };
    render(<HarnessSettings />);

    expect(screen.getByText("0.172.0")).toBeTruthy();
    expect(screen.getByText("Update available · 0.173.0")).toBeTruthy();
    // No Update button sits in the row; it lives in the arrow's popover.
    expect(screen.queryByRole("button", { name: "Update now" })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Codex: Update available, view details" }));
    expect(await screen.findByText("Install Codex 0.173.0.")).toBeTruthy();
    expect(screen.getByText("npm i -g @openai/codex@latest")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Copy command" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Update now" }));
    expect(store.updateHarness).toHaveBeenCalledWith("codex");

    // Claude Code is current: a version, no arrow.
    expect(screen.queryByRole("button", { name: /Claude Code: .*view details/ })).toBeNull();
  });

  it("offers only the command for an install rein won't change", async () => {
    store.state = { ...store.base, rows: [opencode] };
    render(<HarnessSettings />);
    fireEvent.click(
      screen.getByRole("button", { name: "OpenCode: Update available, view details" }),
    );
    expect(await screen.findByText("brew upgrade opencode")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Update now" })).toBeNull();
    // Nothing rein can run, so no Update all either.
    expect(screen.queryByRole("button", { name: "Update all" })).toBeNull();
  });

  it("updates every runnable harness from Update all", () => {
    store.state = { ...store.base, rows: [codex, claude, opencode] };
    render(<HarnessSettings />);
    fireEvent.click(screen.getByRole("button", { name: "Update all" }));
    expect(store.updateAllHarnesses).toHaveBeenCalledWith(["codex"]);
  });

  it("shows the update log from a button, not a dropdown", async () => {
    store.state = {
      ...store.base,
      rows: [claude],
      output: { claude_code: ["Checking for updates", "Updated to 2.1.336"] },
      results: {
        claude_code: { ok: true, message: "Updated Claude Code from 2.1.333 to 2.1.336." },
      },
    };
    render(<HarnessSettings />);

    expect(screen.getByText("Updated Claude Code from 2.1.333 to 2.1.336.")).toBeTruthy();
    expect(screen.queryByText(/Updated to 2\.1\.336/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "View the Claude Code update log" }));
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("Checking for updates\nUpdated to 2.1.336");
    expect(dialog.textContent).toContain("Claude Code update log");
  });

  it("reads a failed update in the row and keeps its log", () => {
    store.state = {
      ...store.base,
      rows: [codex],
      output: { codex: ["npm ERR! EACCES"] },
      results: { codex: { ok: false, message: "npm exited with status 243." } },
    };
    render(<HarnessSettings />);
    expect(screen.getByText("Failed · npm exited with status 243.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "View the Codex update log" })).toBeTruthy();
  });

  it("shows the latest output line while an update runs", () => {
    store.state = {
      ...store.base,
      rows: [codex],
      updating: { codex: true },
      output: { codex: ["resolving", "added 1 package in 4s"] },
    };
    render(<HarnessSettings />);
    expect(screen.getByText("Updating · added 1 package in 4s")).toBeTruthy();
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
  const entry = (overrides: Record<string, unknown> = {}) => ({
    phase: "ready",
    rows: [codex],
    error: null,
    canUpdate: true,
    loading: false,
    updating: {},
    output: {},
    results: {},
    updatingAll: false,
    ...overrides,
  });

  afterEach(() => {
    cleanup();
    remote.state = { machines: [], activeMachineId: null };
    remote.unpaired = new Set();
    fleet.state = { machines: {}, everywhere: false };
    fleet.plan = { count: 0, machineIds: [] };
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
    fleet.state = { machines: { orion: entry() }, everywhere: false };
    fleet.plan = { count: 2, machineIds: ["atlas", "orion"] };
    render(<HarnessSettings />);

    const headings = screen.getAllByRole("heading", { level: 2 }).map((node) => node.textContent);
    expect(headings.slice(0, 2)).toEqual(["atlasConnected", "orion"]);
    expect(screen.getByText("2 harness updates on atlas and orion.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Update all harnesses" }));
    expect(fleet.updateEverywhere).toHaveBeenCalled();

    const orion = screen.getByRole("region", { name: "orion" });
    fireEvent.click(within(orion).getByRole("button", { name: "Update all" }));
    expect(fleet.updateAllOnMachine).toHaveBeenCalledWith("orion");
    fireEvent.click(
      within(orion).getByRole("button", { name: "Codex: Update available, view details" }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Update now" }));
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
      machines: { lost: entry({ phase: "unreachable", rows: [] }) },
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

  it("says a session without admin can only read versions, and offers no Update", async () => {
    remote.state = { machines: [machine("atlas"), machine("orion")], activeMachineId: "atlas" };
    fleet.state = { machines: { orion: entry({ canUpdate: false }) }, everywhere: false };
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
    expect(await screen.findByText("npm i -g @openai/codex@latest")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Update now" })).toBeNull();
  });

  it("keeps the one-machine page as it was", () => {
    remote.state = { machines: [machine("atlas")], activeMachineId: "atlas" };
    render(<HarnessSettings />);
    expect(screen.getByRole("heading", { name: "CLI versions" })).toBeTruthy();
    expect(screen.queryByText("All machines")).toBeNull();
  });
});
