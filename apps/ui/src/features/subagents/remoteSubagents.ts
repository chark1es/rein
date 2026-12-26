/**
 * Subagents on another of the account's computers (ADR-157).
 *
 * The parent's daemon keeps the record and follows the child over its peer
 * link; the child thread lives on that computer, which the app is already
 * connected to (ADR-115). These helpers name that computer, open the child
 * where it lives, and list the computers the Delegate dialog can send to.
 */

import type {
  AcpAgent,
  HarnessKind,
  HarnessModel,
  HarnessModelCatalog,
  HarnessModelSource,
  HostSummary,
  Project,
  SubagentView,
  ThreadSummary,
} from "@/gen";
import { machineSeed } from "@/lib/entities";
import { tildePath } from "@/lib/format";
import { hostEnabled } from "@/lib/host-switch";
import { i18n } from "@/lib/i18n";
import {
  type AppState,
  clientFor,
  connectedMachines,
  getState,
  openThread,
  pushToast,
  sliceFor,
} from "@/lib/store/appStore";
import { type MachineKey, machineIdOf, scopedThreadId } from "@/lib/store/machines";
import type { ThreadHostOption } from "@/lib/thread-hosts";

import type { SubagentRow } from "./subagentRows";

/** `SpawnSubagentRequest.workspace` for a new folder on the other computer. */
export const NEW_FOLDER_WORKSPACE = ":new";

/** The computer a subagent row names, and the face it wears. */
export function subagentComputer(
  view: Pick<SubagentView, "host"> & Partial<Pick<SubagentView, "remote">>,
  hosts: Record<string, HostSummary | undefined>,
): { name: string; seed: string } {
  if (view.remote) {
    return {
      name: view.remote.machine_name,
      // The same face Settings → Hosts and the sidebar give that computer.
      seed: machineSeed(view.remote.machine_id ?? view.host),
    };
  }
  return { name: hosts[view.host]?.name ?? view.host, seed: machineSeed(view.host) };
}

export { unreachableLabel } from "./subagentRows";

/** The connected computer whose daemon is rein-connect machine `machineId`. */
export function machineKeyOf(machineId: string, state: AppState = getState()): MachineKey | null {
  for (const key of connectedMachines(state)) {
    if (machineIdOf(key) === machineId) return key;
    if (sliceFor(key, state)?.daemonMachineId === machineId) return key;
  }
  return null;
}

/**
 * The app's id for `threadId`, a thread on the computer that runs `remote`'s
 * child: scoped to that computer unless it is the one in front. `null` while
 * the app is not connected to it.
 */
export function threadIdOn(remote: SubagentView, threadId: string): string | null {
  if (!remote.remote) return threadId;
  const state = getState();
  const key = remote.remote.machine_id ? machineKeyOf(remote.remote.machine_id, state) : null;
  if (key === null) return null;
  return key === state.focus ? threadId : scopedThreadId(key, threadId);
}

/**
 * The view that says which computer runs `view`, a subagent nested in `via`:
 * its own remote machine when it has one (a child here that delegated to
 * another computer), otherwise the enclosing child's (a subagent local to a
 * child on another computer runs there too).
 */
export function subagentMachine(view: SubagentView, via?: SubagentView): SubagentView {
  return view.remote ? view : (via ?? view);
}

/**
 * Opens a subagent's child thread where it lives: on this computer, or on the
 * computer that runs it, brought to the front. A subagent nested in a child
 * (`via`) lives on its own remote machine when it has one, otherwise on the
 * child's. False (with a message) when the app is not connected to that
 * computer.
 */
export function openSubagentThread(view: SubagentView, via?: SubagentView): boolean {
  const child = view.child_thread_id;
  if (!child) return false;
  const holder = subagentMachine(view, via);
  if (!holder.remote) {
    openThread(child);
    return true;
  }
  const id = threadIdOn(holder, child);
  if (id === null) {
    pushToast({
      variant: "error",
      title: i18n.t("thread:subagents.toasts.notConnected", { name: holder.remote.machine_name }),
    });
    return false;
  }
  openThread(id);
  return true;
}

/**
 * The thread a harness subagent's transcript is read from: the parent
 * thread's, or for one nested in a child on another computer, that child's
 * thread there.
 */
export function readingThreadId(
  thread: Pick<ThreadSummary, "thread_id">,
  row: SubagentRow,
): string {
  const child = row.via?.child_thread_id;
  if (!row.via || !child) return thread.thread_id;
  return threadIdOn(row.via, child) ?? child;
}

/** One computer the Delegate dialog offers. */
export type DelegateComputer = {
  /** The host id the spawn request names: the computer's own daemon host. */
  hostId: string;
  /** The connected computer, for its project list; `null` for the parent's own. */
  machine: MachineKey | null;
  name: string;
  /** The parent's own computer. */
  local: boolean;
  online: boolean;
  /** Switched on in Connect. */
  enabled: boolean;
  /** On the account (it has a rein-connect machine id). */
  onAccount: boolean;
  /** Harnesses installed there; `null` while unknown. */
  harnesses: HarnessKind[] | null;
};

/** The store fields the dialog reads to list computers. */
export type DelegateInput = Pick<
  AppState,
  "hosts" | "focus" | "elsewhere" | "machines" | "daemonMachineId"
>;

/**
 * The parent's own computer and every other connected computer, each by its
 * daemon's host (ADR-157). The parent's computer is the one in front, whose
 * daemon the spawn request goes to.
 */
export function delegateComputers(parentHost: string, state: DelegateInput): DelegateComputer[] {
  const own = state.hosts?.[parentHost];
  const computers: DelegateComputer[] = [
    {
      hostId: parentHost,
      machine: null,
      name: own?.name ?? parentHost,
      local: true,
      online: own?.online ?? true,
      enabled: own ? hostEnabled(own) : true,
      onAccount: (state.daemonMachineId ?? null) !== null,
      harnesses: null,
    },
  ];
  for (const [key, slice] of Object.entries(state.elsewhere ?? {})) {
    if (key === state.focus || !slice?.localHostId || slice.localHostId === parentHost) continue;
    const host =
      slice.hosts[slice.localHostId] ??
      slice.daemonHosts.find((candidate) => candidate.host_id === slice.localHostId);
    computers.push({
      hostId: slice.localHostId,
      machine: key as MachineKey,
      name: state.machines?.[key]?.name || host?.name || slice.localHostId,
      local: false,
      online: slice.connection.status === "online" && (host?.online ?? true),
      enabled: host ? hostEnabled(host) : true,
      onAccount: slice.daemonMachineId !== null,
      harnesses: host?.harnesses ?? null,
    });
  }
  return computers;
}

/** The folder choice that lets the other computer match this project. */
export const FOLDER_AUTO = "auto";

/**
 * The Delegate dialog's folder choices on another computer (ADR-157): its
 * checkout of this repository (the other computer decides), each of its
 * registered projects on that host, or a new folder there.
 */
export function folderOptions(
  projects: readonly Project[],
  hostId: string,
): { value: string; label: string; hint?: string }[] {
  return [
    { value: FOLDER_AUTO, label: i18n.t("dialogs:delegate.folderPlaceholder") },
    ...projects
      .filter((project) => project.host === hostId)
      .slice()
      .sort((left, right) => left.name.localeCompare(right.name))
      .map((project) => ({
        value: project.id,
        label: project.name,
        hint: tildePath(project.path),
      })),
    { value: NEW_FOLDER_WORKSPACE, label: i18n.t("dialogs:delegate.folderNew") },
  ];
}

/**
 * The dialog's computer choices: the parent's own always, another computer
 * only while it is online, switched on, on the account (with this one) and
 * has a harness installed; otherwise it is shown disabled with the reason.
 * The computer is picked first, and the harness and model lists then come
 * from it, so a Claude-only laptop can send to a Codex-only desktop.
 */
export function computerOptions(computers: readonly DelegateComputer[]): ThreadHostOption[] {
  const parentOnAccount = computers.find((computer) => computer.local)?.onAccount ?? false;
  return computers.map((computer) => {
    const option = { value: computer.hostId, label: computer.name };
    if (computer.local) return option;
    const hint = !parentOnAccount
      ? i18n.t("dialogs:delegate.notOnAccount")
      : !computer.onAccount
        ? i18n.t("dialogs:delegate.otherNotOnAccount")
        : !computer.enabled
          ? i18n.t("dialogs:delegate.hostOff")
          : !computer.online
            ? i18n.t("dialogs:delegate.hostOffline")
            : computer.harnesses !== null && computer.harnesses.length === 0
              ? i18n.t("dialogs:delegate.noHarnesses")
              : null;
    return hint === null ? option : { ...option, disabled: true, hint };
  });
}

/**
 * Another computer's model list for `harness`, read from that computer (the
 * app is connected to it, ADR-115), with where the list came from: a
 * CLIProxyAPI profile's catalogue has no configuration behind it, so the
 * dialog sends the model it shows instead of the harness's own default.
 * `null` for this computer, whose own lists the model store keeps, and while
 * the answer is on its way.
 */
export type ComputerModels = {
  models: HarnessModel[];
  source: HarnessModelSource;
  /** The whole list as that computer has it (status, error, refreshing), when it sent one. */
  catalog: HarnessModelCatalog | null;
};

/**
 * The ACP agents configured on another computer, which a child there can run
 * on. Empty for a computer on an older rein, which refuses such a child, and
 * for one that did not answer.
 */
export async function computerAgents(machine: MachineKey): Promise<AcpAgent[]> {
  try {
    const remote = clientFor(machine);
    if (!remote?.subagentLaunch) return [];
    const response = await remote.request({ type: "list_acp_agents" });
    return response.type === "acp_agents" ? response.agents : [];
  } catch {
    return [];
  }
}

export async function computerModels(
  machine: MachineKey,
  harness: HarnessKind,
  /** For `acp`, the configured agent: each has its own list. */
  agentId: string | null = null,
  /** Asks that computer to detect the list again (the reply is its cache, marked refreshing). */
  options: { refresh?: boolean } = {},
): Promise<ComputerModels | null> {
  try {
    const remote = clientFor(machine);
    if (!remote) return null;
    const agent = harness === "acp" ? agentId : null;
    const response = await remote.request({
      type: "list_harness_models",
      host: null,
      refresh: options.refresh ?? false,
      harness,
      ...(agent ? { agent_id: agent } : {}),
    });
    if (response.type !== "harness_models") return null;
    const catalog = (response.catalogs ?? []).find(
      (entry) => entry.harness === harness && (agent === null || entry.agent_id === agent),
    );
    // An older computer may not say where its list came from: the harness.
    return {
      models: catalog?.models ?? [],
      source: catalog?.source ?? { kind: "harness" },
      catalog: catalog ?? null,
    };
  } catch {
    return null;
  }
}
