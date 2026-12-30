import type { TFunction } from "i18next";
import type { LucideIcon } from "lucide-react";
import {
  ChartNoAxesColumnIcon,
  CheckIcon,
  ChevronDownIcon,
  ChevronLeftIcon,
  CircleAlertIcon,
  CircleArrowUpIcon,
  CircleCheckIcon,
  CircleDotIcon,
  CircleIcon,
  CircleXIcon,
  FolderPlusIcon,
  GitPullRequestIcon,
  KeyRoundIcon,
  LogInIcon,
  PanelLeftCloseIcon,
  PanelLeftIcon,
  PencilIcon,
  QrCodeIcon,
  SearchIcon,
  ServerIcon,
  SettingsIcon,
  SquarePenIcon,
  WifiOffIcon,
  XIcon,
} from "lucide-react";
import { useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { Trans, useTranslation } from "react-i18next";
import { AgentGlyph } from "@/components/agent/AgentGlyph";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { ThreadSections } from "@/components/inbox/ThreadSections";
import { RenameComputerDialog } from "@/components/shell/lazyDialogs";
import { preloadPanes, warmOn } from "@/components/shell/lazyPanes";
import { ShortcutCaps } from "@/components/ui/kbd";
import {
  Menu,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuNote,
  MenuSeparator,
  MenuTrigger,
} from "@/components/ui/menu";
import { LoadingState } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import {
  harnessUpdateCount,
  useHarnesses,
  useHarnessVersions,
} from "@/features/harnesses/harnessStore";
import { SidebarHarnessPill } from "@/features/harnesses/SidebarHarnessPill";
import { SidebarLoadGate } from "@/features/hostLoad/LoadGate";
import { usePendingMcpApprovals } from "@/features/mcp/approvals";
import { loadMcpServers, useMcp } from "@/features/mcp/inventory";
import { serverStatus } from "@/features/mcp/status";
import { useMemory } from "@/features/memory/store";
import {
  ProjectActions,
  ProjectGroupSection,
  ProjectsTail,
  useProjectDrag,
} from "@/features/projects/SidebarProjects";
import {
  idleProjects,
  isFolderClosed,
  manyHostsOnOneMachine,
  useAnyProject,
  useProjectGroups,
  useProjectListsLoading,
  useProjectNames,
} from "@/features/projects/store";
import { accountDeviceCount } from "@/features/remote/deviceGroups";
import { UseThisMachineButton } from "@/features/remote/LocalMachineAction";
import {
  anotherOnline,
  connectionOf,
  keyForMachine,
  presenceOf,
  useAnyMachineOnline,
  useFrontAsleep,
  useMachineStateSignature,
} from "@/features/remote/machineStatus";
import type { RenameComputerTarget } from "@/features/remote/RenameComputerDialog";
import {
  bringThisComputerToFront,
  forgetMachine,
  pickMachine,
  useRemote,
} from "@/features/remote/remoteStore";
import { loadSkills, useSkills } from "@/features/skills/inventory";
import { useInGroups } from "@/features/threads/groups";
import { useThreadSettings } from "@/features/threads/settings";
import { SidebarUpdatePill } from "@/features/updates/SidebarUpdatePill";
import { useWorkflows, useWorkflowsOn } from "@/features/workflows/store";
import { useInboxInput } from "@/hooks/use-inbox-input";
import { useKeptScroll } from "@/hooks/use-kept-scroll";
import { useInboxNow, useNow } from "@/hooks/use-now";
import { useRowReveal } from "@/hooks/use-row-reveal";
import { errorWords } from "@/lib/client/errors";
import { harnessLabel, machineSeed } from "@/lib/entities";
import { absoluteTime } from "@/lib/format";
import { hostEnabled, machineEnabled, mainHost } from "@/lib/host-switch";
import { formatAge, formatList, formatNumber } from "@/lib/i18n";
import { inboxForState, inboxOrder, isSnoozed, needsAttention, routeThreadId } from "@/lib/inbox";
import type { CommandId } from "@/lib/keybindings";
import { fold } from "@/lib/palette";
import { isConversationWindow } from "@/lib/platform/conversationWindow";
import { goUp } from "@/lib/platform/goBack";
import { hasLocalDaemon } from "@/lib/platform/phoneStart";
import { windowCaptureOffered } from "@/lib/platform/windowCapture";
import { isSettingsRoute } from "@/lib/router";
import { SETTINGS_SECTIONS, type SettingsGroup, settingsPath } from "@/lib/settings";
import { isImeKey } from "@/lib/softwareKeyboard";
import {
  getState,
  loadThreads,
  machineInUse,
  navigate,
  openAddProject,
  openNewThread,
  setLibrarySelected,
  setUi,
  toggleSidebar,
  useApp,
} from "@/lib/store/appStore";
import { LOCAL_MACHINE, type MachineKey } from "@/lib/store/machines";
import { frontOwner } from "@/lib/store/pageOwner";
import { groupOf } from "@/lib/threadGroups";
import { cn } from "@/lib/utils";
import { HiddenComputers } from "./HiddenComputers";
import { hostStatus } from "./hostStatus";
import { McpApprovalsAway } from "./McpApprovalNotice";
import { UnreadableDialogHost, UnreadableEnd } from "./UnreadableThreads";
import { useSidebarOfflineNotice } from "./useConnectionProblem";

const SKELETON_WIDTHS: Array<[string, string]> = [
  ["78%", "42%"],
  ["62%", "54%"],
  ["88%", "38%"],
  ["71%", "48%"],
  ["58%", "56%"],
  ["83%", "44%"],
  ["66%", "36%"],
];

function ThreadRowSkeleton({ index = 0 }: { index?: number }) {
  const [title, meta] =
    SKELETON_WIDTHS[index % SKELETON_WIDTHS.length] ?? (["78%", "42%"] as const);
  return (
    <div className="q-row" style={{ pointerEvents: "none" }}>
      <span className="q-row-st">
        <span className="q-skel" style={{ width: 10, height: 10, borderRadius: "50%" }} />
      </span>
      <span className="q-row-main" style={{ gap: 8, paddingTop: 2 }}>
        <span className="q-skel" style={{ height: 11, width: title }} />
        <span className="q-skel" style={{ height: 9, width: meta }} />
      </span>
    </div>
  );
}

function FilterGroupSkeleton() {
  const { t } = useTranslation("sidebar");
  return (
    <LoadingState label={t("loadingProjects")} bodyClassName="q-side-skel">
      {[64, 48, 72].map((width, group) => (
        <section className="q-pg" key={width}>
          <div className="q-pg-h" style={{ pointerEvents: "none" }}>
            <span className="q-pg-tog">
              <span className="q-skel" style={{ width: 16, height: 16, borderRadius: 4 }} />
              <span className="q-skel" style={{ height: 10, width }} />
            </span>
          </div>
          <div className="q-rows">
            {Array.from({ length: group === 2 ? 1 : 2 }, (_, row) => (
              <ThreadRowSkeleton
                key={`${width}-${group === 2 ? "only" : row === 0 ? "first" : "second"}`}
                index={group + row}
              />
            ))}
          </div>
        </section>
      ))}
    </LoadingState>
  );
}

/** The prototype lists WSL distros under their Windows host. */
function parentHostId(hostId: string, wsl: boolean): string | null {
  if (!wsl) return null;
  const prefix = hostId.split("-")[0];
  return prefix && prefix !== hostId ? prefix : null;
}

type PathKind = "tailscale" | "relay" | "direct";

type HostRow = {
  id: string;
  name: string;
  online: boolean;
  /** When an offline host was last seen, as the daemon or Connect reported it. */
  lastSeen: string | null;
  sub: boolean;
  harnesses: string[];
  latencyMs: number | null;
  /** Path the session uses, when this row is the active machine. */
  path: PathKind | null;
  /** Connect machine id, when this row can be switched to. */
  machineId: string | null;
  /** The key it is connected under, when it is connected here (ADR-115). */
  key: MachineKey | null;
  /** In front: its threads and hosts are the ones the app shows. */
  active: boolean;
  /** Often offline and not answering while another computer is up (T3's rule). */
  asleep: boolean;
};

function pathKind(transport: string): PathKind {
  if (transport === "tailscale") return "tailscale";
  if (transport === "relay") return "relay";
  return "direct";
}

/** A round trip in milliseconds; "ms" reads the same in every language. */
function latencyText(ms: number): string {
  return `${formatNumber(Math.round(ms))} ms`;
}

function useSidebarConnection() {
  const status = useApp((state) => state.connection.status);
  const transport = useApp((state) => state.connection.transport);
  const latencyMs = useApp((state) => state.connection.latencyMs);
  return useMemo(() => ({ status, transport, latencyMs }), [status, transport, latencyMs]);
}

function useHostRows(): HostRow[] {
  const hosts = useApp((state) => state.hosts);
  const connection = useSidebarConnection();
  const machines = useRemote((state) => state.machines);
  const signedIn = useRemote((state) => state.user !== null);
  // Every connected computer's own state (ADR-115), by signature so a thread
  // event elsewhere does not redraw the footer.
  const signature = useMachineStateSignature();
  // The computer in use: the one in front, or one chosen to follow it.
  const chosen = useApp(machineInUse);
  return useMemo(() => {
    void signature;
    void chosen;
    const app = getState();
    if (signedIn && machines.length > 0) {
      // A connect machine is addressable per host: a Windows box and each of
      // its WSL distros are separate rows. A computer connected here reports
      // its own presence and RTT; any other, connect's presence.
      const rows: HostRow[] = [];
      for (const machine of machines) {
        // A switched-off host leaves the menu and the online count; a machine
        // whose main host is off cannot be connected to, so none of its rows
        // can be chosen (ADR-057). Settings → Hosts still lists them.
        if (!machineEnabled(machine)) continue;
        const key = keyForMachine(app, machine.id);
        const own = connectionOf(app, key);
        const presence = presenceOf(app, key);
        const ownHosts = key === app.focus ? app.hosts : (app.elsewhere[key]?.hosts ?? {});
        const byName = new Map(
          Object.values(ownHosts).map((host) => [host.name.toLowerCase(), host]),
        );
        // A computer chosen while a thread of another one stays open is the
        // one in use already (ADR-134).
        const active = key === machineInUse(app);
        const machineOnline = own ? own.status === "online" : machine.online;
        const asleep =
          presence === "asleep" ||
          (own === null &&
            !machine.online &&
            app.machines[key]?.alwaysOn === false &&
            anotherOnline(app, null));
        const machineHosts =
          machine.hosts.length > 0
            ? machine.hosts.filter(hostEnabled)
            : [{ id: machine.id, name: machine.name, kind: "host" as const, distro: null }];
        const main = mainHost(machine);
        for (const host of machineHosts) {
          const daemonHost = byName.get(host.name.toLowerCase());
          const online = machineOnline;
          const latency = daemonHost?.latency_ms ?? own?.latencyMs ?? null;
          const path = online ? (own ? own.transport : (daemonHost?.path ?? null)) : null;
          rows.push({
            id: host.id,
            // The computer's own host goes by the computer's name (ADR-141);
            // a WSL distribution by its own.
            name: host.id === main?.id ? machine.name : host.name,
            online,
            lastSeen: online ? null : (machine.last_seen ?? null),
            // The machine's main host is its own row, even when it is a WSL
            // distribution (a daemon run inside WSL reports only that).
            sub: host.kind === "wsl" && host.id !== main?.id,
            harnesses: (daemonHost?.harnesses ?? []).map(harnessLabel),
            latencyMs: online && latency !== null && latency !== undefined ? latency : null,
            path: path ? pathKind(path) : null,
            machineId: machine.id,
            key: own ? key : null,
            active,
            asleep,
          });
        }
      }
      return rows;
    }
    // The daemon drops a switched-off distro itself and marks its own host,
    // which goes by the computer's name (ADR-141).
    const own = app.focus === null ? undefined : app.machines[app.focus];
    const list = Object.values(hosts)
      .filter(hostEnabled)
      .map((host) =>
        own?.named && host.host_id === app.localHostId ? { ...host, name: own.name } : host,
      );
    // The daemon's own host is found by its id: a daemon run inside WSL
    // reports its distribution as its own host, which is then the computer's
    // row rather than a child of one.
    const isChild = (host: (typeof list)[number]) =>
      host.platform.startsWith("wsl:") && host.host_id !== app.localHostId;
    const roots = list
      .filter((host) => !isChild(host))
      .sort((a, b) => Number(b.online) - Number(a.online) || a.name.localeCompare(b.name));
    const children = list.filter(isChild);
    const rows: HostRow[] = [];
    const push = (host: (typeof list)[number], sub: boolean) => {
      rows.push({
        id: host.host_id,
        name: host.name,
        online: host.online,
        lastSeen: host.online ? null : (host.last_seen ?? ""),
        sub,
        harnesses: host.harnesses.map(harnessLabel),
        latencyMs:
          host.latency_ms !== null && host.latency_ms !== undefined
            ? host.latency_ms
            : connection.status === "online" && connection.latencyMs !== null && rows.length === 0
              ? connection.latencyMs
              : null,
        path: host.online
          ? host.path
            ? pathKind(host.path)
            : pathKind(connection.transport)
          : null,
        machineId: null,
        key: null,
        active: rows.length === 0 && host.online && connection.status === "online",
        asleep: false,
      });
    };
    for (const host of roots) {
      push(host, false);
      for (const child of children) {
        if (parentHostId(child.host_id, true) === host.host_id) push(child, true);
      }
    }
    for (const child of children) {
      if (!rows.some((row) => row.id === child.host_id)) push(child, true);
    }
    return rows;
  }, [hosts, machines, signedIn, connection, signature, chosen]);
}

function HostsMenuContent({
  rows,
  connection,
  onClose,
  onRename,
}: {
  rows: HostRow[];
  connection: { status: string; latencyMs: number | null; transport: string };
  onClose: () => void;
  /** Opens the rename dialog for the computer in use (ADR-141). */
  onRename: (target: RenameComputerTarget) => void;
}) {
  const { t } = useTranslation("sidebar");
  const user = useRemote((state) => state.user);
  const busy = useRemote((state) => state.busy);
  const stored = useRemote((state) => state.active);
  const now = useNow();
  // No local daemon to fall back on: the phone and the hosted web app.
  const mobile = !hasLocalDaemon();
  const online = rows.filter((row) => row.online).length;
  // Computers listed as their own rows (ADR-115), not their WSL hosts.
  const computers = rows.filter((row) => row.key !== null && !row.sub).length;
  const active = rows.find((row) => row.active) ?? rows.find((row) => row.online);
  // The menu renames the computer in use, as it removes it (ADR-141).
  const inUse = rows.find((row) => row.active && !row.sub);
  const renameTarget: RenameComputerTarget | null = inUse
    ? {
        key: inUse.key ?? (inUse.machineId === null ? getState().focus : null),
        machineId: inUse.machineId,
        name: inUse.name,
      }
    : null;
  // The daemon answers but this host does not: that is an unreachable host,
  // shown in `danger` with its last-seen time (DESIGN §States).
  const reachableLink = connection.status === "online";
  const connectionLine =
    connection.status === "online"
      ? connection.latencyMs !== null
        ? t("hosts.connectionLatency", {
            path: t(`hosts.path.${pathKind(connection.transport)}`),
            host: active?.name ?? t("hosts.local"),
            latency: latencyText(connection.latencyMs),
          })
        : t("hosts.connection", {
            path: t(`hosts.path.${pathKind(connection.transport)}`),
            host: active?.name ?? t("hosts.local"),
          })
      : connection.status === "connecting"
        ? t("hosts.connecting")
        : t("hosts.offline");
  const emptyKey =
    stored && connection.status === "online"
      ? "hosts.empty.connected"
      : stored && connection.status === "connecting"
        ? "hosts.empty.connecting"
        : stored
          ? mobile
            ? "hosts.empty.unreachableMobile"
            : "hosts.empty.unreachable"
          : "hosts.empty.none";
  const goToSettings = (path: string) =>
    navigate({ kind: "placeholder", surface: "settings", path: settingsPath(path) });
  return (
    <MenuContent
      side="top"
      align="start"
      aria-label={t("hosts.title")}
      className="w-(--anchor-width) min-w-72"
    >
      <MenuGroup>
        <MenuGroupLabel className="justify-between gap-2 text-sm font-semibold text-foreground">
          <span>{t("hosts.title")}</span>
          <span className="text-xs font-normal text-muted-foreground tabular-nums">
            {t("hosts.onlineCount", { online: formatNumber(online), count: rows.length })}
          </span>
        </MenuGroupLabel>
        {rows.length === 0 ? (
          <MenuNote className="text-sm">
            <Trans
              t={t}
              i18nKey={emptyKey}
              values={{ name: stored?.machineName ?? "", command: "rein host" }}
              components={{ b: <b />, code: <span className="font-mono" /> }}
            />
          </MenuNote>
        ) : (
          rows.map((row) => {
            // A computer that is often offline reads as asleep while another
            // is up, never as a problem (ADR-115, T3's rule).
            const state = row.online
              ? "online"
              : row.asleep
                ? "asleep"
                : reachableLink && row.machineId === null
                  ? "unreachable"
                  : "offline";
            return (
              <MenuItem
                key={row.id}
                label={row.name}
                className={cn(row.sub && "ps-6", row.active && "bg-sel")}
                title={formatList(row.harnesses, "conjunction", "narrow")}
                aria-current={row.active ? "true" : undefined}
                disabled={row.machineId !== null && busy !== null}
                icon={
                  <EntityAvatar
                    // A machine wears the same face here as on its thread rows
                    // and in Settings → Hosts; a WSL host its own.
                    seed={machineSeed(row.machineId !== null && !row.sub ? row.machineId : row.id)}
                    kind="machine"
                    label={row.name}
                    size={14}
                  />
                }
                trailing={
                  <>
                    <span>
                      {row.online
                        ? row.path
                          ? `${t(`hosts.path.${row.path}`)}${
                              row.latencyMs !== null ? ` · ${latencyText(row.latencyMs)}` : ""
                            }`
                          : t("hosts.online")
                        : row.lastSeen === null
                          ? t(`hosts.dot.${state}`)
                          : `${t(`hosts.dot.${state}`)} · ${formatAge(row.lastSeen, now)}`}
                    </span>
                    <span
                      className={cn(
                        "q-dot",
                        row.online ? "on" : "off",
                        state === "unreachable" && "bad",
                      )}
                      aria-hidden
                    />
                    <CheckIcon
                      strokeWidth={2}
                      className={cn(
                        "size-3.5 text-muted-foreground",
                        !(row.active && !row.sub) && "invisible",
                      )}
                      aria-label={row.active && !row.sub ? t("hosts.active") : undefined}
                      aria-hidden={row.active && !row.sub ? undefined : true}
                    />
                  </>
                }
                onSelect={(event) => {
                  if (row.key === LOCAL_MACHINE) {
                    // This device's own daemon, connected directly.
                    bringThisComputerToFront();
                    onClose();
                    return;
                  }
                  if (row.machineId) {
                    event.preventDefault();
                    void pickMachine(row.machineId).then((outcome) => {
                      // In use now, or back on its unfinished code check.
                      if (outcome === "connected" || outcome === "codeCheck") onClose();
                    });
                    return;
                  }
                  goToSettings("hosts");
                }}
              >
                {row.name}
              </MenuItem>
            );
          })
        )}
        {/* With two or more computers each row says its own path, and one
            line under the list would read as the last row's detail. */}
        {computers < 2 ? <MenuNote className="q-hp-conn">{connectionLine}</MenuNote> : null}
      </MenuGroup>
      {renameTarget ? (
        <MenuItem icon={<PencilIcon />} onSelect={() => onRename(renameTarget)}>
          {t("hosts.rename", { name: renameTarget.name })}
        </MenuItem>
      ) : null}
      {stored ? (
        <MenuItem icon={<WifiOffIcon />} onSelect={() => forgetMachine(stored.machineId)}>
          {t("hosts.removeHere", { name: stored.machineName })}
        </MenuItem>
      ) : null}
      <MenuSeparator />
      {user ? null : (
        <MenuItem icon={<LogInIcon />} onSelect={() => goToSettings("devices")}>
          {t("hosts.signIn")}
        </MenuItem>
      )}
      <MenuItem icon={<QrCodeIcon />} onSelect={() => goToSettings("devices")}>
        {t("hosts.pair")}
      </MenuItem>
      <MenuItem icon={<ServerIcon />} onSelect={() => goToSettings("hosts")}>
        {t("hosts.manage")}
      </MenuItem>
    </MenuContent>
  );
}

const NO_SKILLS: never[] = [];

/**
 * MCP servers, skills and memory live under Settings, so none has a button of
 * its own (ADR-166).
 */
type Destination = "pr" | "issues" | "usage" | "settings";

/** Each destination's name is `sidebar:footer.<key>`. */
const DESTINATIONS: Array<{
  key: Destination;
  icon: LucideIcon;
  path: string;
  command?: CommandId;
}> = [
  {
    key: "pr",
    icon: GitPullRequestIcon,
    path: "/pulls",
    command: "nav.pulls",
  },
  {
    key: "issues",
    icon: CircleDotIcon,
    path: "/issues",
    command: "nav.issues",
  },
  {
    key: "usage",
    icon: ChartNoAxesColumnIcon,
    path: "/usage",
    command: "nav.usage",
  },
  {
    key: "settings",
    icon: SettingsIcon,
    path: settingsPath("general"),
    command: "settings.open",
  },
];

/** What each footer button opens, loaded when a pointer or focus reaches it. */
const DESTINATION_CODE: Record<Destination, ReturnType<typeof warmOn>> = {
  pr: warmOn(() => preloadPanes.pullRequests()),
  issues: warmOn(() => preloadPanes.issues()),
  usage: warmOn(() => preloadPanes.usage()),
  settings: warmOn(() => preloadPanes.settings()),
};

function SidebarFooter({
  destination,
  loading,
  offline,
  rows,
  connection,
}: {
  destination: Destination | null;
  loading: boolean;
  offline: boolean;
  rows: HostRow[];
  connection: { status: string; latencyMs: number | null; transport: string };
}) {
  const { t } = useTranslation("sidebar");
  const [popoverOpen, setPopoverOpen] = useState(false);
  const [renaming, setRenaming] = useState<RenameComputerTarget | null>(null);
  const noComputer = useApp((state) => state.noComputer);
  const hostLine = hostStatus({ loading, offline, rows, noComputer });

  return (
    <>
      <McpApprovalsAway />
      <div className="q-side-ft">
        <Menu open={popoverOpen} onOpenChange={setPopoverOpen}>
          <Tip label={t("footer.hostsButton")}>
            <MenuTrigger className={cn("q-hostbtn", popoverOpen && "on")}>
              {hostLine.icon === "orb" ? (
                <AgentGlyph
                  glyph={{
                    kind: "orb",
                    state: "breathing",
                    speed: 0.35,
                    label: t("footer.connecting"),
                  }}
                  size={14}
                />
              ) : hostLine.icon === "off" ? (
                <span className="q-faint" style={{ display: "inline-flex" }}>
                  <WifiOffIcon className="q-icon s14" aria-hidden />
                </span>
              ) : (
                <span className="q-dot on" />
              )}
              <span>{hostLine.text}</span>
              <ChevronDownIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
            </MenuTrigger>
          </Tip>
          <HostsMenuContent
            rows={rows}
            connection={connection}
            onClose={() => setPopoverOpen(false)}
            onRename={setRenaming}
          />
        </Menu>
        <RenameComputerDialog target={renaming} onClose={() => setRenaming(null)} />
        {DESTINATIONS.map((item) => (
          <Tip
            key={item.key}
            label={t(`footer.${item.key}`)}
            {...(item.command ? { command: item.command } : {})}
          >
            <button
              type="button"
              className={cn("q-ibtn q-side-dest", destination === item.key && "on")}
              aria-current={destination === item.key ? "page" : undefined}
              aria-label={t(`footer.${item.key}`)}
              {...DESTINATION_CODE[item.key]}
              onClick={() =>
                navigate({
                  kind: "placeholder",
                  surface:
                    item.key === "pr"
                      ? "pulls"
                      : item.key === "issues"
                        ? "issues"
                        : item.key === "usage"
                          ? "usage"
                          : "settings",
                  path: item.path,
                })
              }
            >
              <item.icon className="q-icon" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
        ))}
      </div>
    </>
  );
}

function OfflineNotice({
  connection,
  remoteName,
  onReconnect,
}: {
  connection: { lastConnectedAt: number | null };
  remoteName: string | null;
  onReconnect: () => void;
}) {
  const { t } = useTranslation("sidebar");
  return (
    <div className="q-banner q-side-banner">
      <span className="ic">
        <WifiOffIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      </span>
      <span className="grow">
        {remoteName ? (
          <b>{t("offline.cantReach", { name: remoteName })}</b>
        ) : (
          <>
            <b>{t("offline.title")}</b>
            {connection.lastConnectedAt
              ? ` · ${t("offline.asOf", {
                  time: absoluteTime(new Date(connection.lastConnectedAt).toISOString()),
                })}`
              : null}
          </>
        )}
      </span>
      {remoteName ? (
        <UseThisMachineButton compact />
      ) : (
        <button
          type="button"
          className="q-btn ghost q-inline-end"
          style={{ height: 24 }}
          onClick={onReconnect}
        >
          {t("offline.reconnect")}
        </button>
      )}
    </div>
  );
}

function useNeedsYouCount(): number {
  // Every connected computer's threads (ADR-115).
  const threads = useInboxInput().threads;
  const approvals = usePendingMcpApprovals().length;
  const now = useInboxNow(Object.values(threads));
  return useMemo(
    () =>
      Object.values(threads).filter(
        (thread) => !isSnoozed(thread, now) && needsAttention(thread, now),
      ).length + approvals,
    [threads, approvals, now],
  );
}

function ThreadsSidebar() {
  const { t } = useTranslation(["sidebar", "common"]);
  const route = useApp((state) => state.ui.route);
  const hosts = useApp((state) => state.hosts);
  const query = useApp((state) => state.ui.query);
  const frontLoading = useApp((state) => state.loadingThreads);
  const error = useApp((state) => state.threadsError);
  const selectedId = useApp((state) => state.ui.selectedThreadId);
  const layout = useApp((state) => state.ui.layout);
  const connection = useSidebarConnection();
  const lastConnectedAt = useApp((state) => state.connection.lastConnectedAt);
  // Said once: a blocked reason belongs to the banner (ADR-092).
  const showOfflineNotice = useSidebarOfflineNotice();
  // A phone with no computer is not offline (ADR-083).
  const noComputer = useApp((state) => state.noComputer);
  const inboxInput = useInboxInput();
  // Every connected computer's hosts, for the rows (ADR-115).
  const rowHosts = inboxInput.hosts;
  const settings = useThreadSettings();
  // Every connected computer's threads, one list (ADR-134).
  const mergedList = useMemo(() => Object.values(inboxInput.threads), [inboxInput.threads]);
  // Advances the moment a snooze wakes, so the thread leaves Snoozed on time.
  const now = useInboxNow(mergedList);
  const rows = useHostRows();
  const stored = useRemote((state) => state.active);
  // A computer that is often offline is not warned about while another one
  // is up, and the app is offline only when no computer answers (ADR-115).
  const frontAsleep = useFrontAsleep();
  const anyOnline = useAnyMachineOnline();

  const grouped = settings.groupByProject;
  // Thread groups (ADR-145): a grouped thread stays with its group in Active.
  const inGroups = useInGroups();
  const parts = useMemo(
    () =>
      inboxForState(inboxInput, now, {
        workingSection: settings.workingSection,
        groupByProject: grouped,
        inGroup: (thread) => groupOf(thread, inGroups) !== null,
      }),
    [inboxInput, now, settings.workingSection, grouped, inGroups],
  );
  const [dragging, setDragging] = useProjectDrag();
  // Empty folders are entry points before the first thread. Once a thread
  // exists, the flat list leaves project selection to the draft chooser.
  const groups = useProjectGroups(parts.active, mergedList, true);
  const idle = useMemo(() => (grouped ? [] : idleProjects(groups)), [grouped, groups]);
  const anyProject = useAnyProject();
  const groupKeys = useMemo(() => groups.map((group) => group.key), [groups]);
  // Saved project names, for a row's project label outside its folder.
  const projectNames = useProjectNames();
  // A host is named on a row only while one computer runs threads on more
  // than one; the computer itself is named by the row already (ADR-115).
  const showHost = useMemo(() => manyHostsOnOneMachine(mergedList), [mergedList]);
  const revealId = routeThreadId(route, selectedId);
  const listed = inboxOrder(parts).length;
  // Keyed on every computer: an empty computer in front never hides another
  // one's threads, and none shows "No projects" while one is still loading.
  const threadsLoading = useApp(
    (state) =>
      state.loadingThreads || Object.values(state.elsewhere).some((slice) => slice.loadingThreads),
  );
  // A project list still on its way keeps the skeleton only while nothing
  // else is known; an empty list shows nothing until every one answered.
  const projectsLoading = useProjectListsLoading();
  const anyLoading = threadsLoading || (projectsLoading && !anyProject && mergedList.length === 0);
  const allEmpty = mergedList.length === 0 && !anyProject && !threadsLoading && !projectsLoading;
  const destination: Destination | null =
    route.kind === "placeholder"
      ? route.surface === "pulls"
        ? "pr"
        : route.surface === "issues"
          ? "issues"
          : route.surface === "usage"
            ? "usage"
            : route.surface === "settings"
              ? "settings"
              : null
      : null;

  // Settings takes the sidebar over; coming back lands where the list was left.
  const list = useRef<HTMLDivElement | null>(null);
  useKeptScroll(list, "sidebar", "data-thread-id");
  const side = useRef<HTMLElement | null>(null);
  useRowReveal(side, revealId);

  return (
    <nav ref={side} className="q-side" aria-label={t("label")}>
      <div className="q-side-hd">
        <div className="q-side-top">
          <span className="q-word">rein</span>
          <span className="grow" />
          <Tip label={t("hide")} command="sidebar.toggle">
            <button type="button" className="q-ibtn" aria-label={t("hide")} onClick={toggleSidebar}>
              <PanelLeftCloseIcon className="q-icon" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
          {/* A new thread needs a computer to run on (ADR-083). */}
          {noComputer ? null : (
            <Tip label={t("newThread")} command="thread.new">
              <button
                type="button"
                className="q-ibtn"
                aria-label={t("newThread")}
                onClick={() => openNewThread()}
              >
                <SquarePenIcon className="q-icon" strokeWidth={1.5} aria-hidden />
              </button>
            </Tip>
          )}
        </div>
        <div className="q-side-search-row">
          <button
            type="button"
            className="q-side-search"
            onClick={() => setUi({ paletteOpen: true })}
          >
            <SearchIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            <span>{t("search")}</span>
            <ShortcutCaps command="palette.toggle" />
          </button>
          {grouped && !noComputer && !allEmpty ? <ProjectActions /> : null}
        </div>
      </div>

      <div ref={list} className="q-side-list q-scroll">
        {noComputer ? // The main pane says "No computer connected" and offers Add a computer,
        // and the footer names the state; projects and threads live on a
        // computer, so there is nothing to list or add here yet.
        null : anyLoading && mergedList.length === 0 ? (
          <FilterGroupSkeleton />
        ) : allEmpty ? (
          <div className="q-empty q-side-empty">
            <h3>{t("empty.noProjects")}</h3>
            <p>{t("empty.noProjectsBody")}</p>
            <button type="button" className="q-btn secondary" onClick={openAddProject}>
              <FolderPlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("empty.addProject")}
            </button>
          </div>
        ) : query && listed === 0 ? (
          <div className="q-empty q-side-empty">
            <h3>{t("empty.noMatch")}</h3>
            <p>{t("empty.noMatchBody")}</p>
            <button type="button" className="q-btn secondary" onClick={() => setUi({ query: "" })}>
              {t("empty.clearSearch")}
            </button>
          </div>
        ) : (
          <ThreadSections
            variant="side"
            parts={parts}
            hosts={rowHosts}
            selectedId={selectedId}
            revealId={revealId}
            now={now}
            showHost={showHost}
            projectNames={projectNames}
            folders={
              grouped ? (
                <>
                  {groups.map((group) => (
                    <ProjectGroupSection
                      key={group.key}
                      group={group}
                      order={groupKeys}
                      dragging={dragging}
                      onDragging={setDragging}
                      hosts={rowHosts}
                      selectedId={selectedId}
                      revealId={revealId}
                      closed={isFolderClosed(layout.closedProjects, group)}
                      now={now}
                    />
                  ))}
                  <ProjectsTail order={groupKeys} dragging={dragging} onDragging={setDragging} />
                </>
              ) : undefined
            }
            afterActive={
              !query && mergedList.length === 0 && idle.length > 0
                ? idle.map((group) => (
                    <ProjectGroupSection
                      key={group.key}
                      group={group}
                      order={groupKeys}
                      dragging={dragging}
                      onDragging={setDragging}
                      hosts={rowHosts}
                      selectedId={selectedId}
                      revealId={revealId}
                      closed={isFolderClosed(layout.closedProjects, group)}
                      now={now}
                    />
                  ))
                : undefined
            }
          />
        )}
        <UnreadableEnd isListed={!anyLoading || mergedList.length > 0} />
      </div>

      <UnreadableDialogHost />

      {/* With no computer left as well: what was written for the last one is here. */}
      <HiddenComputers />

      {/* With the other late notices, so only the end of the list gives way and
          no row moves under the pointer. */}
      {!error && !noComputer && !frontAsleep && showOfflineNotice ? (
        <OfflineNotice
          connection={{ lastConnectedAt }}
          remoteName={stored?.machineName ?? null}
          onReconnect={() => void loadThreads()}
        />
      ) : null}

      {error ? (
        <div className="q-banner err q-side-banner">
          <span className="ic">
            <CircleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </span>
          <span className="grow">
            <b>{unreachableHostLine(hosts, t)}</b>{" "}
            {errorWords(error).hint ?? t("unreachable.cached")}
          </span>
          {connection.status === "offline" && stored ? (
            <UseThisMachineButton compact />
          ) : (
            <button
              type="button"
              className="q-btn ghost q-inline-end"
              style={{ height: 24 }}
              onClick={() => void loadThreads()}
            >
              {t("common:retry")}
            </button>
          )}
        </div>
      ) : null}

      <SidebarLoadGate />

      <SidebarHarnessPill
        onOpen={() =>
          navigate({ kind: "placeholder", surface: "settings", path: settingsPath("harnesses") })
        }
      />

      <SidebarUpdatePill />

      <SidebarFooter
        destination={destination}
        loading={frontLoading}
        offline={connection.status === "offline" && !anyOnline}
        rows={rows}
        connection={connection}
      />
    </nav>
  );
}

function SettingsSidebar() {
  const { t } = useTranslation(["sidebar", "common"]);
  const route = useApp((state) => state.ui.route);
  const layout = useApp((state) => state.ui.layout);
  const connection = useSidebarConnection();
  const loading = useApp((state) => state.loadingThreads);
  const rows = useHostRows();
  const mcpServers = useMcp((state) => state.servers);
  // Blank until the list was read once: a count never claims 0 while it loads.
  const mcpKnown = useMcp((state) => state.checkedAt !== null || state.servers.length > 0);
  const hosts = useApp((state) => state.hosts);
  const skillInventory = useSkills((state) => state.inventory);
  const skills = skillInventory?.skills ?? NO_SKILLS;
  const daemonHost = useApp((state) => state.localHostId);
  // A computer and the rein app on it count once (ADR-100); removed ones not at all.
  const deviceCount = useRemote((state) => accountDeviceCount(state.devices, state.machines));
  // Settings → Memory exists only on a daemon that has memory.
  const memorySupported = useMemory((state) => state.supported === true);
  useHarnessVersions();
  const harnessUpdates = useHarnesses(harnessUpdateCount);
  // The Tools group shows counts for both halves, so read them once the daemon
  // has reported its host rather than leaving a misleading zero. Two computers can
  // have the same host name.
  const owner = useApp(() => frontOwner());
  // biome-ignore lint/correctness/useExhaustiveDependencies: each computer has its own lists.
  useEffect(() => {
    if (!daemonHost) return;
    void loadMcpServers();
    void loadSkills();
  }, [daemonHost, owner]);
  const library = route.kind === "placeholder" && route.surface === "library";
  // The route decides which half of Tools is open; selection only picks a server.
  const skillsActive =
    route.kind === "placeholder" && route.path.replace(/\/+$/, "").endsWith("/skills");
  // Workflows sit under Tools while Labs → Workflows is on (ADR-152).
  const workflowsActive =
    route.kind === "placeholder" && route.path.startsWith("/library/workflows");
  const workflowsOn = useWorkflowsOn();
  const workflowAsks = useWorkflows((state) => state.asks.length);
  // The memory pages (`/memory`, `/memory/<id>`) are Settings → Memory's (ADR-166).
  const section =
    route.kind !== "placeholder"
      ? "hosts"
      : route.surface === "memory"
        ? "memory"
        : (route.path.split("/")[2] ?? "hosts");
  const destination: Destination = "settings";
  const anyOnline = rows.some((row) => row.online);
  const [query, setQuery] = useState("");
  const needle = fold(query.trim());

  const go = (path: string) => navigate({ kind: "placeholder", surface: "settings", path });
  const goLibrary = (path: string) => navigate({ kind: "placeholder", surface: "library", path });
  const openMcp = (name: string) => {
    setLibrarySelected(name);
    if (!library) goLibrary("/library");
    else pushLibraryPath("/library");
  };
  /** Keep the address bar on the MCP side once a subrow is picked. */
  const pushLibraryPath = (path: string) => {
    if (route.kind === "placeholder" && route.path !== path) goLibrary(path);
  };

  const allSections = SETTINGS_SECTIONS.filter(
    (item) =>
      (item.key !== "memory" || memorySupported) &&
      (item.key !== "capture" || windowCaptureOffered()),
  );
  const visibleSections = needle
    ? allSections.filter((item) => {
        const label = fold(t(`settingsNav.sections.${item.key}`));
        const groupLabel = item.group ? fold(t(`settingsNav.groups.${item.group}`)) : "";
        return (
          label.includes(needle) ||
          item.key.toLowerCase().includes(needle) ||
          groupLabel.includes(needle)
        );
      })
    : allSections;
  const beforeAccount = visibleSections.filter((item) => item.group !== "Account");
  const accountSections = visibleSections.filter((item) => item.group === "Account");

  const toolsGroupMatch = needle !== "" && fold(t("settingsNav.tools")).includes(needle);
  const matchingMcpServers = needle
    ? mcpServers.filter((server) => fold(server.name).includes(needle))
    : mcpServers;
  const mcpLabelMatch =
    !needle ||
    toolsGroupMatch ||
    fold(t("settingsNav.mcpServers")).includes(needle) ||
    "mcp".includes(needle);
  const showMcp = mcpLabelMatch || matchingMcpServers.length > 0;
  const showSkills =
    !needle ||
    toolsGroupMatch ||
    fold(t("settingsNav.skills")).includes(needle) ||
    "skills".includes(needle) ||
    skills.some((skill) => fold(skill.name).includes(needle));
  const showWorkflows =
    workflowsOn &&
    (!needle ||
      toolsGroupMatch ||
      fold(t("settingsNav.workflows")).includes(needle) ||
      "workflows".includes(needle));
  const showTools = showMcp || showSkills || showWorkflows;
  const showMcpSubrows = needle !== "" && !mcpLabelMatch && matchingMcpServers.length > 0;
  const emptySearch = needle !== "" && visibleSections.length === 0 && !showTools;

  const openFirstMatch = () => {
    if (beforeAccount[0]) {
      go(settingsPath(beforeAccount[0].key));
      return;
    }
    if (showMcp) {
      if (needle && !mcpLabelMatch && matchingMcpServers[0]) {
        openMcp(matchingMcpServers[0].name);
      } else {
        setLibrarySelected("");
        goLibrary("/library");
      }
      return;
    }
    if (showSkills) {
      setLibrarySelected("");
      goLibrary("/library/skills");
      return;
    }
    if (showWorkflows) {
      goLibrary("/library/workflows");
      return;
    }
    if (accountSections[0]) go(settingsPath(accountSections[0].key));
  };

  let group: SettingsGroup | undefined;
  const renderSection = (item: (typeof allSections)[number]) => {
    const header = item.group && item.group !== group ? item.group : null;
    group = item.group ?? group;
    return (
      <div key={item.key} style={{ display: "contents" }}>
        {header ? (
          <div className="q-side-h">
            <span>{t(`settingsNav.groups.${header}`)}</span>
          </div>
        ) : null}
        <button
          type="button"
          className="q-nav"
          aria-current={
            !library && (section === "devices" ? "hosts" : section) === item.key
              ? "page"
              : undefined
          }
          onClick={() => go(settingsPath(item.key))}
        >
          <span className="lbl">{t(`settingsNav.sections.${item.key}`)}</span>
          {item.key === "harnesses" && harnessUpdates > 0 ? (
            <Tip label={t("settingsNav.harnessUpdates")}>
              <span className="ct q-num inline-flex items-center gap-1">
                <CircleArrowUpIcon className="size-3.5 shrink-0" strokeWidth={1.5} aria-hidden />
                {harnessUpdates}
              </span>
            </Tip>
          ) : null}
          {item.key === "hosts" ? (
            <span
              className="ct q-num"
              title={t("settingsNav.hostsCount", {
                hosts: t("settingsNav.hostCount", { count: rows.length }),
                devices: t("settingsNav.deviceCount", { count: deviceCount }),
              })}
            >
              {rows.length}
            </span>
          ) : null}
        </button>
      </div>
    );
  };

  return (
    <nav className="q-side q-set-side" aria-label={t("footer.settings")}>
      <div className="q-side-hd">
        <div className="q-side-top">
          <Tip label={t("settingsNav.backTitle")}>
            <button
              type="button"
              className="q-ibtn"
              aria-label={t("settingsNav.back")}
              onClick={() => goUp({ kind: "inbox" })}
            >
              <ChevronLeftIcon className="q-icon" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
          <span className="q-word">{t("footer.settings")}</span>
        </div>
        <label className="q-side-search">
          <SearchIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          <input
            value={query}
            placeholder={t("settingsNav.search")}
            aria-label={t("settingsNav.search")}
            spellCheck={false}
            autoCapitalize="none"
            autoCorrect="off"
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              // The key that confirms or cancels a Japanese or Chinese word.
              if (isImeKey(event)) return;
              if (event.key === "Escape" && query) {
                event.preventDefault();
                event.stopPropagation();
                setQuery("");
              } else if (event.key === "Enter" && needle) {
                event.preventDefault();
                openFirstMatch();
              }
            }}
          />
          {query ? (
            <button
              type="button"
              className="inline-flex size-4 items-center justify-center rounded-sm text-muted-foreground hover:text-foreground"
              aria-label={t("settingsNav.clearSearch")}
              onClick={() => setQuery("")}
            >
              <XIcon className="q-icon s12" strokeWidth={1.75} aria-hidden />
            </button>
          ) : null}
        </label>
      </div>

      <div className="q-side-list setnav">
        {beforeAccount.map(renderSection)}
        {showTools ? (
          <>
            <div className="q-side-h">
              <span>{t("settingsNav.tools")}</span>
            </div>
            {showMcp ? (
              <>
                <button
                  type="button"
                  className="q-nav"
                  aria-current={library && !skillsActive && !workflowsActive ? "page" : undefined}
                  onClick={() => {
                    setLibrarySelected("");
                    goLibrary("/library");
                  }}
                >
                  <span className="lbl">{t("settingsNav.mcpServers")}</span>
                  <span className="ct q-num">{mcpKnown ? mcpServers.length : ""}</span>
                </button>
                {/* Empty, the list would still add its padding and a flex gap and nudge Skills down. */}
                {showMcpSubrows ? (
                  <div className="q-set-sub">
                    {matchingMcpServers.map((server) => {
                      const status = serverStatus(
                        server,
                        server.runs_on ? hosts[server.runs_on]?.name : undefined,
                      );
                      return (
                        <button
                          key={server.name}
                          type="button"
                          className="q-set-subrow"
                          aria-current={layout.librarySelected === server.name ? "true" : undefined}
                          onClick={() => openMcp(server.name)}
                        >
                          <span>{server.name}</span>
                          <McpHealthGlyph status={status} />
                        </button>
                      );
                    })}
                  </div>
                ) : null}
              </>
            ) : null}
            {showSkills ? (
              <button
                type="button"
                className="q-nav"
                aria-current={skillsActive ? "page" : undefined}
                onClick={() => {
                  setLibrarySelected("");
                  goLibrary("/library/skills");
                }}
              >
                <span className="lbl">{t("settingsNav.skills")}</span>
                <span className="ct q-num">{skillInventory ? skills.length : ""}</span>
              </button>
            ) : null}
            {showWorkflows ? (
              <button
                type="button"
                className="q-nav"
                aria-current={workflowsActive ? "page" : undefined}
                onClick={() => goLibrary("/library/workflows")}
              >
                <span className="lbl">{t("settingsNav.workflows")}</span>
                {/* Questions waiting are the person's: the count is the accent. */}
                {workflowAsks > 0 ? (
                  <span className="ct q-num" style={{ color: "var(--accent-tx)" }}>
                    {workflowAsks}
                  </span>
                ) : null}
              </button>
            ) : null}
          </>
        ) : null}
        {accountSections.map(renderSection)}
        {emptySearch ? (
          <p className="px-2 py-3 text-xs text-muted-foreground">{t("settingsNav.searchEmpty")}</p>
        ) : null}
      </div>

      <SidebarFooter
        destination={destination}
        loading={loading}
        offline={connection.status === "offline" && !anyOnline}
        rows={rows}
        connection={connection}
      />
    </nav>
  );
}

/** Health as a glyph plus an accessible word, never colour alone (DESIGN rule 3). */
export function McpHealthGlyph({ status }: { status: ReturnType<typeof serverStatus> }) {
  const common = { className: "q-icon s14", strokeWidth: 1.5, role: "img" } as const;
  const label = status.label;
  if (status.tone === "ok")
    return <CircleCheckIcon {...common} aria-label={label} style={{ color: "var(--fg-3)" }} />;
  if (status.tone === "danger")
    return <CircleXIcon {...common} aria-label={label} style={{ color: "var(--danger)" }} />;
  if (status.tone === "warn")
    return status.kind === "needsCredential" || status.kind === "signIn" ? (
      <KeyRoundIcon {...common} aria-label={label} style={{ color: "var(--warn)" }} />
    ) : (
      <CircleAlertIcon {...common} aria-label={label} style={{ color: "var(--warn)" }} />
    );
  return <CircleIcon {...common} aria-label={label} style={{ color: "var(--fg-3)" }} />;
}

/** Names the host that is actually down; several read as a count, none known as the daemon. */
function unreachableHostLine(
  hosts: Record<string, { name: string; online: boolean; enabled?: boolean }>,
  t: TFunction<["sidebar", "common"]>,
): string {
  const down = Object.values(hosts).filter((host) => hostEnabled(host) && !host.online);
  if (down.length === 1) {
    const name = down[0]?.name;
    return name ? t("unreachable.host", { name }) : t("unreachable.aHost");
  }
  if (down.length > 1) return t("unreachable.hosts", { count: down.length });
  return t("unreachable.daemon");
}

export function Sidebar() {
  const route = useApp((state) => state.ui.route);
  const settingsMode = isSettingsRoute(route);
  return settingsMode ? <SettingsSidebar /> : <ThreadsSidebar />;
}

/**
 * How many headers show their own Show sidebar button right now. The thread
 * and IDE headers carry one; every other page has none, so the shell shows
 * the collapsed rail there instead (`SidebarRail`), and never both.
 */
let headerReveals = 0;
const headerRevealListeners = new Set<() => void>();

function subscribeHeaderReveals(listener: () => void): () => void {
  headerRevealListeners.add(listener);
  return () => headerRevealListeners.delete(listener);
}

function countHeaderReveal(delta: 1 | -1): void {
  headerReveals += delta;
  for (const listener of headerRevealListeners) listener();
}

function useHeaderRevealShown(): boolean {
  return useSyncExternalStore(
    subscribeHeaderReveals,
    () => headerReveals > 0,
    () => false,
  );
}

/**
 * The way back to a collapsed sidebar, with New thread beside it: inline at
 * the start of a page header (`header`), or stacked in the collapsed rail
 * (`rail`).
 */
export function SidebarReveal({ variant = "header" }: { variant?: "header" | "rail" }) {
  const { t } = useTranslation("sidebar");
  const layout = useApp((state) => state.ui.layout);
  const needsYou = useNeedsYouCount();
  const noComputer = useApp((state) => state.noComputer);
  // A window for one conversation has no sidebar to bring back.
  const shown = !layout.sidebarOpen && !isConversationWindow();
  // Layout effect: the rail must give way before the first paint, or a
  // header's button and the rail's would both flash on screen.
  useLayoutEffect(() => {
    if (variant !== "header" || !shown) return;
    countHeaderReveal(1);
    return () => countHeaderReveal(-1);
  }, [variant, shown]);
  if (!shown) return null;
  const rail = variant === "rail";
  const side = rail ? "right" : "bottom";
  return (
    <div className={rail ? "q-side-rail" : "q-hd-l"}>
      <Tip label={t("show")} command="sidebar.toggle" side={side}>
        <button
          type="button"
          className="q-ibtn"
          aria-label={needsYou > 0 ? t("showNeedsYou", { count: needsYou }) : t("show")}
          onClick={toggleSidebar}
        >
          <PanelLeftIcon className="q-icon" strokeWidth={1.5} aria-hidden />
          {needsYou > 0 ? <span className="q-pip" aria-hidden="true" /> : null}
        </button>
      </Tip>
      {noComputer ? null : (
        <Tip label={t("newThread")} command="thread.new" side={side}>
          <button
            type="button"
            className="q-ibtn"
            aria-label={t("newThread")}
            onClick={() => openNewThread()}
          >
            <SquarePenIcon className="q-icon" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
      )}
      {rail ? null : <span className="q-vsep" />}
    </div>
  );
}

/**
 * The collapsed sidebar's rail, on desktop pages whose header has no Show
 * sidebar button of its own (the inbox, pull requests, issues, usage,
 * settings, a thread still loading): without it a collapsed sidebar could
 * only come back through the shortcut or the command palette.
 */
export function SidebarRail() {
  const open = useApp((state) => state.ui.layout.sidebarOpen);
  const headerShowsIt = useHeaderRevealShown();
  if (open || headerShowsIt) return null;
  return <SidebarReveal variant="rail" />;
}
