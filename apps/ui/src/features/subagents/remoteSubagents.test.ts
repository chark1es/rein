import { describe, expect, it } from "vitest";
import type { HostSummary, SubagentView } from "@/gen";
// Starts i18n with the English catalogue, as main.tsx does in the app.
import { ensureNamespaces } from "@/lib/i18n";
import type { MachineSlice } from "@/lib/store/appStore";

import {
  computerOptions,
  type DelegateInput,
  delegateComputers,
  folderOptions,
  subagentComputer,
  unreachableLabel,
} from "./remoteSubagents";

// The Delegate dialog's words load with it, not at startup.
await ensureNamespaces(["dialogs", "thread"]);

function host(id: string, name: string, extra: Partial<HostSummary> = {}): HostSummary {
  return {
    host_id: id,
    name,
    platform: "linux",
    online: true,
    last_seen: "2026-12-13T00:00:00.000Z",
    harnesses: ["claude_code", "codex"],
    latency_ms: null,
    path: null,
    enabled: true,
    ...extra,
  };
}

function slice(
  hostId: string,
  hostSummary: HostSummary | null,
  extra: { online?: boolean; machineId?: string | null } = {},
): MachineSlice {
  return {
    localHostId: hostId,
    hosts: hostSummary ? { [hostId]: hostSummary } : {},
    daemonHosts: [],
    daemonMachineId: extra.machineId === undefined ? `m_${hostId}` : extra.machineId,
    connection: { status: extra.online === false ? "offline" : "online" },
  } as unknown as MachineSlice;
}

function input(elsewhere: Record<string, MachineSlice>): DelegateInput {
  return {
    hosts: { host_laptop: host("host_laptop", "Laptop") },
    focus: "local",
    elsewhere,
    machines: {
      "machine:m_host_studio": {
        key: "machine:m_host_studio",
        name: "Studio",
        kind: "account",
        machineId: "m_host_studio",
        alwaysOn: true,
      },
    },
    daemonMachineId: "m_laptop",
  } as DelegateInput;
}

describe("delegating to another computer", () => {
  it("lists the parent's computer first and every other connected computer", () => {
    const computers = delegateComputers(
      "host_laptop",
      input({
        "machine:m_host_studio": slice("host_studio", host("host_studio", "studio-box")),
      }),
    );
    expect(computers.map((computer) => [computer.hostId, computer.name, computer.local])).toEqual([
      ["host_laptop", "Laptop", true],
      ["host_studio", "Studio", false],
    ]);
  });

  it("enables a computer only when it can run the chosen harness now", () => {
    const computers = delegateComputers(
      "host_laptop",
      input({
        "machine:m_host_studio": slice("host_studio", host("host_studio", "Studio")),
        "machine:m_host_nas": slice(
          "host_nas",
          host("host_nas", "NAS", { harnesses: ["opencode"] }),
        ),
        "machine:m_host_old": slice("host_old", host("host_old", "Old"), { online: false }),
        "machine:m_host_off": slice("host_off", host("host_off", "Off", { enabled: false })),
        "machine:local": slice("host_lan", host("host_lan", "LAN box"), { machineId: null }),
      }),
    );
    const options = computerOptions(computers);
    const byLabel = Object.fromEntries(options.map((option) => [option.label, option]));
    expect(byLabel.Laptop?.disabled).toBeUndefined();
    expect(byLabel.Studio?.disabled).toBeUndefined();
    // The computer is picked first: one without this thread's harness is
    // still offered, and its own harnesses are then listed.
    expect(byLabel.NAS?.disabled).toBeUndefined();
    expect(byLabel.Old).toMatchObject({ disabled: true, hint: "Offline" });
    expect(byLabel.Off).toMatchObject({ disabled: true, hint: "Switched off" });
    expect(byLabel["LAN box"]).toMatchObject({
      disabled: true,
      hint: "Not on your rein-connect account",
    });
  });

  it("offers no other computer while this one is off the account", () => {
    const state = {
      ...input({ "machine:m_host_studio": slice("host_studio", host("host_studio", "Studio")) }),
      daemonMachineId: null,
    };
    const options = computerOptions(delegateComputers("host_laptop", state));
    expect(options[1]).toMatchObject({
      disabled: true,
      hint: "Sign this computer in to rein-connect to delegate to others",
    });
  });
});

describe("a subagent on another computer", () => {
  const away = {
    machine_id: "m_studio",
    machine_name: "Studio",
    reachable: false,
    last_seen: null,
  };
  const remote = { host: "host_studio", state: "running", remote: away } as unknown as SubagentView;

  it("names that computer and wears its account face", () => {
    expect(subagentComputer(remote, {})).toEqual({ name: "Studio", seed: "machine:m_studio" });
    expect(
      subagentComputer({ host: "host_laptop" }, { host_laptop: host("host_laptop", "Laptop") }),
    ).toEqual({ name: "Laptop", seed: "machine:host_laptop" });
  });

  it("says it can't reach the computer only while the child is unfinished", () => {
    expect(unreachableLabel(remote)).toBe("Can't reach Studio");
    expect(unreachableLabel({ ...remote, state: "completed" })).toBeNull();
    expect(unreachableLabel({ ...remote, remote: { ...away, reachable: true } })).toBeNull();
    expect(unreachableLabel({ state: "running" } as SubagentView)).toBeNull();
  });
});

describe("folderOptions", () => {
  it("offers the checkout, that host's projects by name, and a new folder", () => {
    const project = (id: string, host: string, name: string, path: string) =>
      ({ id, host, name, path, git: true, created_at: "", repo: null }) as never;
    const options = folderOptions(
      [
        project("prj_web", "host_studio", "web", "/home/you/web"),
        project("prj_api", "host_studio", "api", "/home/you/api"),
        project("prj_nas", "host_nas", "nas", "/srv/nas"),
      ],
      "host_studio",
    );
    expect(options.map((option) => option.value)).toEqual(["auto", "prj_api", "prj_web", ":new"]);
    expect(options[1]).toMatchObject({ label: "api", hint: "~/api" });
    expect(options[0]?.label).toBe("Its checkout of this repository");
    expect(options[3]?.label).toBe("New folder there");
  });
});
