/**
 * Sharing & access: outside agents connected through OAuth, the MCP URL an
 * agent puts in its client, and rein's own per-harness tool switches.
 *
 * The daemon owns every decision. The store keeps the last authoritative
 * answer, moves a switch or a revocation optimistically, and puts it back when
 * the daemon refuses.
 */
import { useSyncExternalStore } from "react";
import type { ScopedResource } from "@/features/settingsScope/resource";
import type {
  AgentToolSettings,
  ApprovalDecision,
  ClientRequest,
  CouncilSettings,
  HarnessKind,
  McpEnabledMatrix,
  OutsideAgentLevel,
  OutsideAgentSignIn,
  OutsideAgentView,
  ProtoError,
  ResponseBody,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { getClient, pushToast } from "@/lib/store/appStore";

export type AccessState = {
  agents: OutsideAgentView[];
  /** Sign-ins waiting for the person's decision inside rein. */
  signIns: OutsideAgentSignIn[];
  /** Streamable-HTTP endpoint an outside agent connects to. */
  mcpUrl: string;
  /** Whether Settings → Labs → Outside agents (OAuth) is on; `null` until loaded. */
  outsideEnabled: boolean | null;
  settings: AgentToolSettings | null;
  loading: boolean;
  refreshing: boolean;
  error: ProtoError | null;
  /** Client ids or harness names with a request in flight. */
  pending: Record<string, boolean>;
};

const initialState: AccessState = {
  agents: [],
  signIns: [],
  mcpUrl: "",
  outsideEnabled: null,
  settings: null,
  loading: false,
  refreshing: false,
  error: null,
  pending: {},
};

type Requester = (body: ClientRequest) => Promise<ResponseBody>;
let requester: Requester | null = null;

/** Replaces the transport for tests, for every computer's instance. */
export function setAccessRequesterForTests(next: Requester | null): void {
  requester = next;
}

function matrixWithHarness(
  matrix: McpEnabledMatrix,
  harness: HarnessKind,
  enabled: boolean,
): McpEnabledMatrix {
  return {
    ...matrix,
    by_harness: [
      ...matrix.by_harness.filter((entry) => entry.harness !== harness),
      { harness, enabled },
    ],
  };
}

/** Human words for a granted level. */
export function levelLabel(level: OutsideAgentLevel): string {
  switch (level) {
    case "read_only":
      return i18n.t("settings:access.levels.read_only.label");
    case "supervised":
      return i18n.t("settings:access.levels.supervised.label");
    case "full_access":
      return i18n.t("settings:access.levels.full_access.label");
  }
}

/** What the level lets an agent do, in one line. */
export function levelDescription(level: OutsideAgentLevel): string {
  switch (level) {
    case "read_only":
      return i18n.t("settings:access.levels.read_only.description");
    case "supervised":
      return i18n.t("settings:access.levels.supervised.description");
    case "full_access":
      return i18n.t("settings:access.levels.full_access.description");
  }
}

/**
 * The store for one computer (ADR-159): Settings makes one per connected
 * computer through `storeForComputer`; the module's own exports below are the
 * instance for the computer in front.
 */
export function createAccessStore(clientOf: () => ReinClient) {
  let state: AccessState = initialState;
  const listeners = new Set<() => void>();

  function set(patch: Partial<AccessState>): void {
    state = { ...state, ...patch };
    for (const listener of listeners) listener();
  }

  async function request(body: ClientRequest): Promise<ResponseBody> {
    return requester ? requester(body) : clientOf().request(body);
  }

  /** Clears the store; tests call this between renders. */
  function resetAccessStore(): void {
    state = initialState;
    for (const listener of listeners) listener();
  }

  function getAccessState(): AccessState {
    return state;
  }

  // biome-ignore lint/correctness/noComponentHookFactories: made once per computer's store (ADR-159), never per render
  function useAccess<T>(selector: (value: AccessState) => T): T {
    return useSyncExternalStore(
      (listener) => {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
      () => selector(state),
      () => selector(state),
    );
  }

  function applyAgents(response: ResponseBody): boolean {
    if (response.type !== "outside_agents") return false;
    set({ agents: response.agents, mcpUrl: response.mcp_url, error: null });
    return true;
  }

  function applySignIns(response: ResponseBody): boolean {
    if (response.type !== "outside_agent_sign_ins") return false;
    set({ signIns: response.sign_ins });
    return true;
  }

  function applySettings(response: ResponseBody): boolean {
    if (response.type !== "agent_tools") return false;
    set({ settings: response.settings });
    return true;
  }

  function applyOutsideSettings(response: ResponseBody): boolean {
    if (response.type !== "outside_agent_settings") return false;
    set({ outsideEnabled: response.settings.enabled });
    return true;
  }

  /** Reads the connected agents, the waiting sign-ins, the MCP URL and the tools. */
  async function loadAccess(quiet = false): Promise<void> {
    set(quiet ? { refreshing: true } : { loading: true, error: null });
    try {
      const outside = await request({
        type: "mcp",
        request: { type: "outside_agent_settings" },
      });
      applyOutsideSettings(outside);
      const agents = await request({ type: "mcp", request: { type: "list_outside_agents" } });
      applyAgents(agents);
      const signIns = await request({
        type: "mcp",
        request: { type: "list_outside_agent_sign_ins" },
      });
      applySignIns(signIns);
      const settings = await request({ type: "mcp", request: { type: "agent_tools" } });
      applySettings(settings);
      set({ loading: false, refreshing: false });
    } catch (error) {
      const proto = toProtoError(error);
      set({ loading: false, refreshing: false, error: proto });
    }
  }

  /** Answers one waiting sign-in. Nothing is granted until a level is chosen. */
  async function respondSignIn(
    signIn: OutsideAgentSignIn,
    decision: ApprovalDecision,
    level: OutsideAgentLevel | null,
  ): Promise<boolean> {
    const before = state.signIns;
    set({
      signIns: before.filter((row) => row.request_id !== signIn.request_id),
      pending: { ...state.pending, [signIn.request_id]: true },
    });
    try {
      if (decision === "approve" && !level) {
        // i18n-ignore-next-line: the page always passes a level with Approve; none is a bug
        throw new Error("choose read-only, supervised or full access");
      }
      await request({
        type: "mcp",
        request: {
          type: "respond_outside_agent_sign_in",
          request_id: signIn.request_id,
          decision,
          level: decision === "approve" ? level : null,
        },
      });
      if (decision === "approve" && level) {
        pushToast({
          title: i18n.t("settings:access.toast.connected", { name: signIn.client_name }),
          description: `${levelLabel(level)}: ${levelDescription(level)}`,
        });
      }
      return true;
    } catch (error) {
      const proto = toProtoError(error);
      set({ signIns: before });
      pushToast({
        title: i18n.t("settings:access.toast.answerFailed", { name: signIn.client_name }),
        description: `${proto.message}${proto.hint ? ` ${proto.hint}` : ""}`,
        variant: "error",
      });
      return false;
    } finally {
      const pending = { ...state.pending };
      delete pending[signIn.request_id];
      set({ pending });
    }
  }

  /** Cuts one outside agent off immediately. */
  async function revokeAccessAgent(agent: OutsideAgentView): Promise<boolean> {
    const before = state.agents;
    set({
      agents: before.filter((row) => row.client_id !== agent.client_id),
      pending: { ...state.pending, [agent.client_id]: true },
    });
    try {
      await request({
        type: "mcp",
        request: { type: "revoke_outside_agent", client_id: agent.client_id },
      });
      pushToast({
        title: i18n.t("settings:access.toast.revoked", { name: agent.name }),
        description: i18n.t("settings:access.toast.revokedHint"),
      });
      return true;
    } catch (error) {
      const proto = toProtoError(error);
      set({ agents: before });
      pushToast({
        title: i18n.t("settings:access.toast.revokeFailed", { name: agent.name }),
        description: `${proto.message}${proto.hint ? ` ${proto.hint}` : ""}`,
        variant: "error",
      });
      return false;
    } finally {
      const pending = { ...state.pending };
      delete pending[agent.client_id];
      set({ pending });
    }
  }

  /** Turns rein's own tools on or off for one harness. */
  async function setAgentToolsEnabled(harness: HarnessKind, enabled: boolean): Promise<boolean> {
    const current = state.settings;
    if (!current) return false;
    const before = current.enabled;
    set({
      settings: { ...current, enabled: matrixWithHarness(before, harness, enabled) },
      pending: { ...state.pending, [`harness:${harness}`]: true },
    });
    try {
      const response = await request({
        type: "mcp",
        request: { type: "set_agent_tools_enabled", harness, enabled },
      });
      if (!applySettings(response)) {
        // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
        throw new Error(`The daemon answered \`${response.type}\`, not the tool settings.`);
      }
      return true;
    } catch (error) {
      const proto = toProtoError(error);
      set({ settings: { ...current, enabled: before } });
      pushToast({
        title: enabled
          ? i18n.t("settings:access.toast.toolsOnFailed")
          : i18n.t("settings:access.toast.toolsOffFailed"),
        description: `${proto.message} ${i18n.t("settings:access.toast.switchRestored")}${proto.hint ? ` ${proto.hint}` : ""}`,
        variant: "error",
      });
      return false;
    } finally {
      const pending = { ...state.pending };
      delete pending[`harness:${harness}`];
      set({ pending });
    }
  }

  /** Reads only the outside-agent Labs switch. */
  async function loadOutsideAgentSettings(): Promise<void> {
    try {
      const response = await request({
        type: "mcp",
        request: { type: "outside_agent_settings" },
      });
      applyOutsideSettings(response);
    } catch (error) {
      set({ error: toProtoError(error) });
    }
  }

  /**
   * Turns outside-agent access on or off for this machine.
   *
   * Turning it off revokes every grant and drops every waiting sign-in in one
   * durable write on the daemon. The local copies are cleared so the page does
   * not keep showing agents that are already gone.
   */
  async function setOutsideAgentEnabled(enabled: boolean): Promise<boolean> {
    const before = state.outsideEnabled;
    set({ pending: { ...state.pending, "outside:switch": true }, error: null });
    try {
      const response = await request({
        type: "mcp",
        request: { type: "set_outside_agent_settings_enabled", enabled },
      });
      if (!applyOutsideSettings(response)) {
        // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
        throw new Error(`The daemon answered \`${response.type}\`, not the outside-agent setting.`);
      }
      if (!enabled) set({ agents: [], signIns: [], mcpUrl: "" });
      pushToast({
        title: enabled
          ? i18n.t("settings:access.toast.outsideOn")
          : i18n.t("settings:access.toast.outsideOff"),
        description: enabled
          ? i18n.t("settings:access.toast.outsideOnHint")
          : i18n.t("settings:access.toast.outsideOffHint"),
      });
      return true;
    } catch (error) {
      const proto = toProtoError(error);
      set({ outsideEnabled: before });
      pushToast({
        title: enabled
          ? i18n.t("settings:access.toast.outsideOnFailed")
          : i18n.t("settings:access.toast.outsideOffFailed"),
        description: `${proto.message}${proto.hint ? ` ${proto.hint}` : ""}`,
        variant: "error",
      });
      return false;
    } finally {
      const pending = { ...state.pending };
      delete pending["outside:switch"];
      set({ pending });
    }
  }

  return {
    resetAccessStore,
    getAccessState,
    useAccess,
    loadAccess,
    respondSignIn,
    revokeAccessAgent,
    setAgentToolsEnabled,
    loadOutsideAgentSettings,
    setOutsideAgentEnabled,
  };
}

export type AccessStore = ReturnType<typeof createAccessStore>;

const frontStore = createAccessStore(() => getClient());

export const {
  resetAccessStore,
  getAccessState,
  useAccess,
  loadAccess,
  respondSignIn,
  revokeAccessAgent,
  setAgentToolsEnabled,
  loadOutsideAgentSettings,
  setOutsideAgentEnabled,
} = frontStore;

/** The harnesses rein's own tools can be switched for. */
export const TOOL_HARNESSES: HarnessKind[] = [
  "claude_code",
  "codex",
  "opencode",
  "antigravity",
  "acp",
];

/** What a computer may also let its own agents do with rein's tools. */
export const AGENT_CAPABILITIES = [
  "forge_actions",
  "thread_coordination",
  "project_management",
  "environment_management",
  "thread_moves",
  "app_appearance",
  "home_widgets",
  "issue_actions",
  "workflow_actions",
] as const;
export type AgentCapability = (typeof AGENT_CAPABILITIES)[number];

/**
 * Whether rein's tools are on for each harness (a harness not listed is on),
 * and what else the computer lets agents do (off until turned on). A daemon
 * that predates a capability does not send it: the key is absent, never off.
 */
export type ToolSwitches = Record<HarnessKind, boolean> & Partial<Record<AgentCapability, boolean>>;

function toolSwitches(response: ResponseBody): ToolSwitches {
  // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
  if (response.type !== "agent_tools") throw new Error(response.type);
  const switches = {} as ToolSwitches;
  for (const harness of TOOL_HARNESSES) {
    switches[harness] =
      response.settings.enabled.by_harness.find((entry) => entry.harness === harness)?.enabled ??
      true;
  }
  for (const capability of AGENT_CAPABILITIES) {
    const enabled = response.settings[capability];
    if (enabled !== undefined) switches[capability] = enabled;
  }
  return switches;
}

function isCapability(key: string): key is AgentCapability {
  return (AGENT_CAPABILITIES as readonly string[]).includes(key);
}

/**
 * Rein's tools as Settings edits them (ADR-159): together on every computer
 * in scope. A change sends one request per harness or capability changed.
 */
export const agentToolsResource: ScopedResource<ToolSwitches> = {
  id: "agent-tools",
  // Sends only the changed fields: no fresh read needed first.
  partial: true,
  supported: () => true,
  read: async (client) =>
    toolSwitches(
      (await client.request({
        type: "mcp",
        request: { type: "agent_tools" },
      })) as ResponseBody,
    ),
  write: async (client, next, patch) => {
    let stored = next;
    for (const key of Object.keys(patch) as (HarnessKind | AgentCapability)[]) {
      if (isCapability(key)) {
        const enabled = next[key] === true;
        stored = toolSwitches(
          (await client.request({
            type: "mcp",
            request: { type: "set_agent_capability", capability: key, enabled },
          })) as ResponseBody,
        );
        // What an agent may do is never shown as changed on a reply that says otherwise.
        // i18n-ignore-next-line: a daemon that answers ok without storing it is a bug
        if (stored[key] !== enabled) throw new Error(`The daemon did not store \`${key}\`.`);
        continue;
      }
      stored = toolSwitches(
        (await client.request({
          type: "mcp",
          request: { type: "set_agent_tools_enabled", harness: key, enabled: next[key] },
        })) as ResponseBody,
      );
    }
    return stored;
  },
};

/** One computer's council review; `council` is absent on a daemon that predates it. */
export type CouncilValue = { council?: CouncilSettings; optIn?: boolean };

function councilValue(response: ResponseBody): CouncilValue {
  // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
  if (response.type !== "agent_tools") throw new Error(response.type);
  const council = response.settings.council;
  return council ? { council } : {};
}

/**
 * The council review of one computer. Its seats name that computer's own
 * generators and agents, so it is never edited together with another's. It is
 * saved whole, on top of a fresh read: turning it off keeps the seats stored.
 */
export const councilResource: ScopedResource<CouncilValue> = {
  id: "council",
  supported: () => true,
  read: async (client) =>
    councilValue(
      (await client.request({
        type: "mcp",
        request: { type: "agent_tools" },
      })) as ResponseBody,
    ),
  write: async (client, next) => {
    // i18n-ignore-next-line: only a computer that sent a council is written
    if (!next.council) throw new Error("This computer has no council review.");
    const stored = councilValue(
      (await client.request({
        type: "mcp",
        request: {
          type: "set_council_settings",
          settings: next.council,
          opt_in: next.optIn === true,
        },
      })) as ResponseBody,
    );
    if (stored.council?.enabled !== next.council.enabled) {
      // i18n-ignore-next-line: a daemon that answers ok without storing it is a bug
      throw new Error("The daemon did not store the council review settings.");
    }
    return stored;
  },
};

/** Whether a computer lets other devices open its threads' dev servers (ADR-158). */
export type TunnelSetting = { enabled: boolean; editable: boolean };

function tunnelSetting(response: ResponseBody): TunnelSetting {
  // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
  if (response.type !== "preview_tunnel_settings") throw new Error(response.type);
  return { enabled: response.settings.enabled, editable: response.editable };
}

export const previewTunnelResource: ScopedResource<TunnelSetting> = {
  id: "preview-tunnel",
  // Sends only the changed fields: no fresh read needed first.
  partial: true,
  // A daemon that never said it serves local servers has no tunnel to set.
  supported: (_slice, client) => client?.localServers === true,
  read: async (client) =>
    tunnelSetting(
      (await client.request({
        type: "local_servers",
        request: { type: "get_settings" },
      })) as ResponseBody,
    ),
  write: async (client, next) =>
    tunnelSetting(
      (await client.request({
        type: "local_servers",
        request: { type: "set_tunnel_enabled", enabled: next.enabled },
      })) as ResponseBody,
    ),
};
