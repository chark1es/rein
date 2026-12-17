import {
  CheckIcon,
  CopyIcon,
  LaptopIcon,
  LoaderIcon,
  MonitorIcon,
  PencilIcon,
  PlusIcon,
  QrCodeIcon,
  RefreshCwIcon,
  ServerIcon,
  SmartphoneIcon,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { ChipSelect } from "@/components/common/ChipSelect";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { RefreshButton } from "@/components/common/RefreshButton";
import { SshComputersSection } from "@/components/shell/lazyPanes";
import { LoadingAnnouncement, Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { Tip } from "@/components/ui/tooltip";
import {
  HarnessRunNotice,
  HostUpdateConfirm,
  HostVersionAction,
  HostVersionCell,
  UpdateAllButton,
  useFleet,
} from "@/features/hostUpdates/HostUpdates";
import { probeMachines } from "@/features/hostUpdates/hostUpdateStore";
import { WslSection } from "@/features/wsl/WslSection";
import type {
  ConnectDevice,
  HostSummary,
  MachineHost,
  MachineSummary,
  PairingConfirmation,
  PairScope,
} from "@/gen";
import { hostSeed } from "@/hooks/use-host-seed";
import { useIsPhone } from "@/hooks/use-media-query";
import { useNow } from "@/hooks/use-now";
import { harnessLabel, machineSeed } from "@/lib/entities";
import { rememberNeighbours } from "@/lib/focus";
import { hostEnabled, machineEnabled, mainHost } from "@/lib/host-switch";
import { formatList, formatNumber, formatRelativeTime, i18n } from "@/lib/i18n";
import { hasLocalDaemon } from "@/lib/platform/phoneStart";
import { sshAvailable } from "@/lib/platform/sshShell";
import { ADD_COMPUTER_ROUTE } from "@/lib/router";
import {
  getState as getAppState,
  getClient,
  navigate,
  pushToast,
  useApp,
} from "@/lib/store/appStore";
import { LOCAL_MACHINE } from "@/lib/store/machines";
import { cn } from "@/lib/utils";
import { visibleInterval } from "@/lib/visibleInterval";
import { vouchedForByAccount } from "./accountTrust";
import { ConnectSignIn, SignOutButton } from "./ConnectSignIn";
import {
  COMPUTER_NAME_MAX,
  COMPUTER_NAME_MAX_WIDE,
  checkComputerName,
  connectedKeyFor,
  renameComputer,
} from "./computerName";
import { useComputerSignIn, useComputerSignInControls } from "./computerSignIn";
import { DeleteAccountButton } from "./DeleteAccount";
import { computerOfRow, entryHolds, entryLastSeen, groupDevices } from "./deviceGroups";
import { UseThisMachineButton } from "./LocalMachineAction";
import { connectionOf, keyForMachine, presenceOf, useMachineStateSignature } from "./machineStatus";
import { machinesOverSsh, withoutSshTwins } from "./machineSync";
import { NetworkAccessSettings, networkAccessVisible } from "./NetworkAccess";
import { localClient } from "./networkAccessStore";
import { useOwnDaemon } from "./ownDaemon";
import { scopeLabel, scopeSub, scopesLabel } from "./pairingScopeLabels";
import {
  DEFAULT_PAIR_SCOPES,
  formatShortCode,
  orderedScopes,
  SCOPE_OPTIONS,
  toggleScope,
} from "./pairingScopes";
import { QrCode } from "./QrCode";
import { RelayLinkRow } from "./RelayLinkRow";
import { RenameComputerDialog, type RenameComputerTarget } from "./RenameComputerDialog";
import { type RemoteError, signedInErrorText } from "./remoteError";
import {
  activateMachine,
  createPairing,
  dismissPairing,
  type RemoteBusy,
  refresh,
  removeMachine,
  renameDevice,
  revokeDevice,
  setHostEnabled,
  setLibrarySync,
  setRequireDeviceApproval,
  shellKind,
  useRemote,
} from "./remoteStore";
import { addMachineBack, useRemovedMachines } from "./removedMachines";

/** A presence word after a 6px dot, so every state's word starts on one column. */
function Health({ tone, children }: { tone: "on" | "off" | "danger"; children: React.ReactNode }) {
  return (
    <span className={cn("q-health", tone === "danger" && "q-danger")}>
      <span className={cn("q-dot", tone === "danger" ? "off bad" : tone)} aria-hidden />
      {children}
    </span>
  );
}

function pathLabel(transport: string): string {
  if (transport === "tailscale") return "Tailscale";
  if (transport === "relay") return i18n.t("settings:hosts.path.relay");
  return i18n.t("settings:hosts.path.direct");
}

function latencyText(ms: number | null | undefined): string {
  return typeof ms === "number" && Number.isFinite(ms)
    ? formatNumber(Math.round(ms), { style: "unit", unit: "millisecond", unitDisplay: "short" })
    : "—";
}

function relativeSeen(iso: string | null | undefined, now: number): string {
  if (!iso) return i18n.t("settings:about.never");
  const then = Date.parse(iso);
  if (!Number.isFinite(then)) return "—";
  if (now - then < 60_000) return i18n.t("settings:about.justNow");
  return formatRelativeTime(then, now);
}

function signedIn(user: unknown): boolean {
  return user !== null;
}

/**
 * A quiet line instead of an unexplained empty list: signed in, but the relay
 * is unreachable, so the machine count says nothing about the world.
 */
function RelayUnreachable({ connectUrl, error }: { connectUrl: string; error: RemoteError }) {
  // Subscribes to the language so the line follows a switch.
  useTranslation(["settings", "common"]);
  return (
    <p className="q-muted text-xs mt-0 mx-0 mb-2.5" role="status">
      {signedInErrorText(error, connectUrl)}
    </p>
  );
}

// ---------------------------------------------------------------------------
// Hosts
// ---------------------------------------------------------------------------

/**
 * A host's account-wide switch (ADR-057). Its accessible name says which host;
 * the switch itself says on or off.
 */
function HostSwitch({
  host,
  onChange,
}: {
  host: MachineHost;
  onChange: (enabled: boolean) => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  return (
    <Switch
      checked={hostEnabled(host)}
      aria-label={t("hosts.switch.label", { name: host.name })}
      onCheckedChange={onChange}
    />
  );
}

/**
 * Every host on the account, one row each: a machine's main host first, its
 * WSL distributions indented under it. Each row has its own switch; a host
 * switched off stays here, muted, so it can be switched back on.
 */
export function MachineRows({
  machines,
  activeId,
  connection,
  busy,
  now,
}: {
  machines: MachineSummary[];
  activeId: string | null;
  connection: { status: string; latencyMs: number | null; transport: string };
  busy: RemoteBusy | null;
  now: number;
}) {
  const { t } = useTranslation(["settings", "common"]);
  // A phone card keeps every action on the row's action line, so Update
  // leaves the Version stat and joins Connect there.
  const isPhone = useIsPhone();
  const [confirming, setConfirming] = useState<{
    machineId: string;
    hostId: string;
    name: string;
  } | null>(null);
  const [renaming, setRenaming] = useState<RenameComputerTarget | null>(null);
  const toggle = (machine: MachineSummary, host: MachineHost, enabled: boolean) => {
    // Switching off the machine this device is connected to ends the session,
    // so it asks first. Everything else moves at once.
    if (!enabled && machine.id === activeId && mainHost(machine)?.id === host.id) {
      setConfirming({ machineId: machine.id, hostId: host.id, name: machine.name });
      return;
    }
    void setHostEnabled(machine.id, host.id, enabled);
  };
  // Each machine's rein version, and updating it from here (ADR-095).
  const { list: fleet, target } = useFleet(machines);
  // Every computer connected here reports its own state (ADR-115).
  useMachineStateSignature();
  const removed = useRemovedMachines();
  const app = getAppState();
  return (
    <div className="q-group">
      <div className="q-group-head">
        <h2>{t("hosts.machines")}</h2>
        <div className="q-harness-head">
          <UpdateAllButton list={fleet} target={target} />
          <RefreshButton
            onRefresh={async () => {
              const ok = await refresh();
              // A manual refresh asks every machine for its version again.
              if (ok) await probeMachines(true);
              return ok;
            }}
          />
        </div>
      </div>
      <table className="q-tbl q-tbl-pairs">
        <thead>
          <tr>
            <th>{t("hosts.table.machine")}</th>
            <th>{t("hosts.table.connection")}</th>
            <th>{t("hosts.table.presence")}</th>
            <th>{t("hostUpdate.version")}</th>
            <th className="r">{t("hosts.table.latency")}</th>
            <th />
            <th className="r">{t("hosts.table.enabled")}</th>
          </tr>
        </thead>
        <tbody>
          {machines.flatMap((machine, index) => {
            const key = keyForMachine(app, machine.id);
            const own = connectionOf(app, key);
            const thisComputer = key === LOCAL_MACHINE;
            // In front: its threads open with no switch, like every other
            // connected computer's; this only marks the one last opened.
            const active = key === app.focus || (own === null && machine.id === activeId);
            const ownConnection = active && own === null ? connection : own;
            const facts = fleet[index];
            const on = machineEnabled(machine);
            const removedHere = removed.has(machine.id);
            const online = ownConnection ? ownConnection.status === "online" : machine.online;
            const asleep = !online && presenceOf(app, key) === "asleep";
            const main = mainHost(machine);
            const rows = [
              <tr
                key={machine.id}
                className={cn("hov", !on && "q-host-off")}
                aria-current={active ? "true" : undefined}
              >
                <td>
                  <span className="q-cell-id">
                    <span className="q-host-mark grid size-6 shrink-0 place-items-center">
                      <EntityAvatar
                        seed={machineSeed(machine.id)}
                        kind="machine"
                        label={machine.name}
                        size={24}
                      />
                    </span>
                    <span className="font-medium">{machine.name}</span>
                  </span>
                </td>
                <td data-label={t("hosts.table.connection")} className="q-muted">
                  {!on
                    ? "—"
                    : removedHere
                      ? t("hosts.removedHere")
                      : ownConnection && online
                        ? pathLabel(ownConnection.transport)
                        : machine.online
                          ? t("hosts.reachable")
                          : "—"}
                </td>
                <td data-label={t("hosts.table.presence")}>
                  {!on ? (
                    <Health tone="off">{t("hosts.disabled")}</Health>
                  ) : online ? (
                    <Health tone="on">{t("hosts.online")}</Health>
                  ) : asleep ? (
                    // Often offline while another computer is up: its usual
                    // state, said quietly (T3's rule).
                    <Health tone="off">
                      {t("hosts.asleep")} · {relativeSeen(machine.last_seen, now)}
                    </Health>
                  ) : (
                    <Health tone="danger">
                      {t("hosts.offline")} · {relativeSeen(machine.last_seen, now)}
                    </Health>
                  )}
                </td>
                <td data-label={t("hostUpdate.version")}>
                  {facts && on ? (
                    <HostVersionCell machine={facts} target={target} withAction={!isPhone} />
                  ) : (
                    "—"
                  )}
                </td>
                <td data-label={t("hosts.table.latency")} className="r q-num q-muted">
                  {ownConnection && online && on ? latencyText(ownConnection.latencyMs) : "—"}
                </td>
                <td className="r">
                  <span className="q-tbl-actions">
                    {/* A labelled button on the phone, where a bare pencil
                        reads as decoration beside "This computer"; the
                        desktop's table keeps the quiet icon. */}
                    <button
                      type="button"
                      className={isPhone ? "q-btn ghost q-host-rename" : "q-ibtn q-host-rename"}
                      aria-label={t("hosts.rename.button", { name: machine.name })}
                      title={isPhone ? undefined : t("hosts.rename.button", { name: machine.name })}
                      onClick={() =>
                        setRenaming({
                          key: own !== null ? key : null,
                          machineId: machine.id,
                          name: machine.name,
                        })
                      }
                    >
                      <PencilIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                      {isPhone ? <span aria-hidden>{t("hosts.rename.label")}</span> : null}
                    </button>
                    {isPhone && facts && on ? (
                      <HostVersionAction machine={facts} target={target} />
                    ) : null}
                    {!on ? null : thisComputer ? (
                      <span className="q-muted">{t("hosts.thisComputer")}</span>
                    ) : removedHere ? (
                      <button
                        type="button"
                        className="q-btn secondary"
                        onClick={() => addMachineBack(machine.id)}
                      >
                        {t("hosts.addBack")}
                      </button>
                    ) : own !== null || active ? (
                      <button
                        type="button"
                        className="q-btn ghost"
                        onClick={() => removeMachine(machine.id)}
                      >
                        {t("hosts.removeHere")}
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="q-btn secondary"
                        disabled={!machine.online || busy !== null}
                        onClick={() => void activateMachine(machine.id)}
                      >
                        {busy?.kind === "connecting" && busy.machineId === machine.id ? (
                          <LoaderIcon className="q-icon s14 q-spin" strokeWidth={1.5} aria-hidden />
                        ) : null}
                        {t("hosts.connect")}
                      </button>
                    )}
                  </span>
                </td>
                <td className="r pr-0">
                  {main ? (
                    <HostSwitch
                      host={main}
                      onChange={(enabled) => toggle(machine, main, enabled)}
                    />
                  ) : null}
                </td>
              </tr>,
            ];
            for (const host of machine.hosts) {
              if (host.id === main?.id) continue;
              const hostOn = hostEnabled(host);
              rows.push(
                <tr key={host.id} className={cn("hov", !hostOn && "q-host-off")}>
                  <td>
                    {/* A distro sits under its machine, its smaller avatar in
                        the same 24px slot so the names line up. */}
                    <span className="q-cell-id q-cell-sub">
                      <span className="q-host-mark grid size-6 shrink-0 place-items-center">
                        <EntityAvatar
                          seed={machineSeed(host.id)}
                          kind="machine"
                          label={host.name}
                          size={20}
                        />
                      </span>
                      <span className="font-medium">{host.name}</span>
                    </span>
                  </td>
                  <td data-label={t("hosts.table.connection")} className="q-muted">
                    —
                  </td>
                  <td data-label={t("hosts.table.presence")}>
                    {hostOn ? (
                      <span className="q-muted">—</span>
                    ) : (
                      <Health tone="off">{t("hosts.disabled")}</Health>
                    )}
                  </td>
                  <td data-label={t("hostUpdate.version")} className="q-muted">
                    —
                  </td>
                  <td data-label={t("hosts.table.latency")} className="r q-num q-muted">
                    —
                  </td>
                  <td />
                  <td className="r pr-0">
                    <HostSwitch
                      host={host}
                      onChange={(enabled) => toggle(machine, host, enabled)}
                    />
                  </td>
                </tr>,
              );
            }
            return rows;
          })}
        </tbody>
      </table>
      <HarnessRunNotice />
      <ConfirmDialog
        open={confirming !== null}
        title={t("hosts.switch.confirmTitle", { name: confirming?.name ?? "" })}
        description={t("hosts.switch.confirmBody")}
        confirmLabel={t("hosts.switch.confirm")}
        onOpenChange={(open) => {
          if (!open) setConfirming(null);
        }}
        onConfirm={() => {
          if (confirming) void setHostEnabled(confirming.machineId, confirming.hostId, false);
        }}
      />
      <HostUpdateConfirm />
      <RenameComputerDialog target={renaming} onClose={() => setRenaming(null)} />
    </div>
  );
}

/**
 * Hosts and the devices that supervise them, on one page. `/settings/devices`
 * opens it with the pairing code showing.
 */
export function LiveHostsForm({ pairing: pairFirst = false }: { pairing?: boolean }) {
  const { t } = useTranslation(["settings", "common", "sidebar", "shell"]);
  const hosts = useApp((state) => state.hosts);
  const connection = useApp((state) => state.connection);
  const phase = useRemote((state) => state.phase);
  const machines = useRemote((state) => state.machines);
  const activeId = useRemote((state) => state.activeMachineId);
  const busy = useRemote((state) => state.busy);
  const user = useRemote((state) => state.user);
  const active = useRemote((state) => state.active);
  const connectUrl = useRemote((state) => state.connectUrl);
  const error = useRemote((state) => state.error);
  // The phone and the hosted web app have no local daemon (ADR-098).
  const mobile = !hasLocalDaemon();
  const phoneApp = mobile;
  const noComputer = useApp((state) => state.noComputer);
  const now = useNow();
  const computerSignIn = useComputerSignInControls();
  const rows = useMemo(
    () =>
      Object.values(hosts).sort(
        (a, b) =>
          Number(b.online) - Number(a.online) ||
          a.platform.localeCompare(b.platform) ||
          a.name.localeCompare(b.name),
      ),
    [hosts],
  );
  const isSignedIn = signedIn(user);
  // A computer on the account that this desktop also added over SSH is
  // listed once, as the SSH one (ADR-142).
  const overSsh = useApp((state) => [...machinesOverSsh(state).keys()].sort().join(","));
  const accountMachines = useMemo(() => withoutSshTwins(machines, overSsh), [machines, overSsh]);
  // Devices signed in to this account reach this computer on their own
  // (ADR-097), so a phone needs no pairing code from here; an older relay or
  // daemon does not say so, and the code stays on offer.
  const daemonMachineId = useApp((state) => state.daemonMachineId);
  const thisComputerTrusted = vouchedForByAccount(machines, daemonMachineId);
  const hostId = rows[0]?.host_id;
  const [pairOpen, setPairOpen] = useState(pairFirst);
  useEffect(() => setPairOpen(pairFirst), [pairFirst]);
  const openPairing = () => {
    setPairOpen(true);
    requestAnimationFrame(() =>
      document.getElementById("pair-device")?.scrollIntoView({ block: "nearest" }),
    );
  };

  return (
    <div className="q-form wide">
      <div className="q-form-head">
        <div className="flex-1">
          <h1>{t("hosts.title")}</h1>
          <p className="lead">{t("hosts.lead")}</p>
        </div>
        <button
          type="button"
          className="q-btn secondary"
          onClick={() =>
            // The phone adds a computer to use (ADR-083), and so does the
            // desktop app, which can also add one over SSH (ADR-142); a page
            // served by a daemon adds a host by signing that machine in.
            phoneApp || sshAvailable()
              ? navigate(ADD_COMPUTER_ROUTE)
              : pushToast({
                  variant: "info",
                  title: t("hosts.addHostToast"),
                  description: t("hosts.addHostToastHint"),
                })
          }
        >
          <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {phoneApp ? t("sidebar:noComputer.add") : t("hosts.addHost")}
        </button>
        <button
          type="button"
          className="q-btn primary"
          aria-expanded={pairOpen}
          aria-controls="pair-device"
          onClick={() => {
            if (!isSignedIn) {
              pushToast({
                variant: "info",
                title: t("hosts.signInToPair"),
                description: t("hosts.signInToPairHint"),
              });
              return;
            }
            openPairing();
          }}
        >
          <QrCodeIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("hosts.pairThroughRelay")}
        </button>
      </div>

      <NetworkAccessSettings />

      {!phoneApp && sshAvailable() ? <SshComputersSection /> : null}
      {!phoneApp ? <WslSection /> : null}

      {active ? (
        <div className="q-group">
          <h2>{t("hosts.connectedMachine")}</h2>
          <div className="q-field">
            <div className="lab">
              <div className="t">
                {connection.status === "online"
                  ? t("hosts.connectedTo", { machine: active.machineName })
                  : connection.status === "connecting"
                    ? t("hosts.connectingTo", { machine: active.machineName })
                    : t("shell:remoteErrors.cantReach", { target: active.machineName })}
              </div>
              <div className="s">
                {connection.status === "online"
                  ? mobile
                    ? t("hosts.onlineMobile")
                    : t("hosts.onlineDesktop")
                  : mobile
                    ? t("hosts.downMobile")
                    : t("hosts.downDesktop")}
              </div>
            </div>
            <div className="ctl">
              <UseThisMachineButton verb={connection.status === "online" ? "disconnect" : "use"} />
            </div>
          </div>
        </div>
      ) : null}

      {!isSignedIn ? (
        <div className="q-group">
          <h2>{t("hosts.remoteAccess")}</h2>
          <p className="desc">{t("hosts.remoteAccessHint")}</p>
          <ConnectSignIn />
        </div>
      ) : null}

      {isSignedIn && pairOpen ? <PairDeviceGroup onClose={() => setPairOpen(false)} /> : null}
      {isSignedIn ? <PairingConfirmations /> : null}

      {isSignedIn ? (
        accountMachines.length > 0 ? (
          <>
            {error ? <RelayUnreachable connectUrl={connectUrl} error={error} /> : null}
            <MachineRows
              machines={accountMachines}
              activeId={activeId}
              connection={connection}
              busy={busy}
              now={now}
            />
          </>
        ) : (
          <div className="q-group">
            <h2>{t("hosts.machines")}</h2>
            {error ? (
              <RelayUnreachable connectUrl={connectUrl} error={error} />
            ) : (
              <p className="desc">
                <Trans
                  t={t}
                  i18nKey="hosts.noMachines"
                  values={{ command: `reind login --connect ${connectUrl}` }}
                  components={{ code: <span className="q-mono" /> }}
                />
              </p>
            )}
          </div>
        )
      ) : null}

      <div className="q-group" style={{ marginBottom: 0 }}>
        <h2>{t("hosts.table.hosts")}</h2>
      </div>
      {/* Announced beside the busy table, not from a hidden row inside it. */}
      {rows.length === 0 && phase === "loading" ? (
        <LoadingAnnouncement label={t("hosts.loadingHosts")} />
      ) : null}
      <table
        className="q-tbl mb-9"
        aria-busy={(rows.length === 0 && phase === "loading") || undefined}
      >
        <thead>
          <tr>
            <th>{t("hosts.table.host")}</th>
            <th>{t("hosts.table.system")}</th>
            <th>{t("hosts.table.connection")}</th>
            <th>{t("hosts.table.presence")}</th>
            <th>{t("hosts.table.harnesses")}</th>
            <th className="r">{t("hosts.table.latency")}</th>
          </tr>
        </thead>
        <tbody>
          {rows.length === 0 && phase === "loading" ? (
            ["40%", "56%"].map((width) => (
              <tr key={width} className="q-skel-wait">
                <td>
                  <span className="q-cell-id">
                    <Skeleton shape="circle" width={18} height={18} />
                    <Skeleton width={96} height={10} />
                  </span>
                </td>
                <td>
                  <Skeleton width={72} height={9} />
                </td>
                <td>
                  <Skeleton width={56} height={9} />
                </td>
                <td>
                  <Skeleton width={52} height={9} />
                </td>
                <td>
                  <Skeleton width={width} height={9} />
                </td>
                <td className="r">
                  <Skeleton width={32} height={9} style={{ marginLeft: "auto" }} />
                </td>
              </tr>
            ))
          ) : rows.length === 0 ? (
            <tr>
              <td colSpan={6} className="q-muted py-4 px-0">
                {t("hosts.noHostsYet")}
              </td>
            </tr>
          ) : null}
          {rows.map((host: HostSummary) => {
            // The daemon keeps its own host listed when it is switched off,
            // marked so; Machines above has its switch.
            const on = hostEnabled(host);
            const online = on && host.online && connection.status === "online";
            const isActiveHost = host.host_id === hostId;
            return (
              <tr key={host.host_id} className={cn("hov", !on && "q-host-off")}>
                <td>
                  <span className="q-cell-id">
                    {/* A WSL host's smaller avatar sits in the same 24px slot, so
                        every name starts on one column. */}
                    <span className="q-host-mark grid size-6 shrink-0 place-items-center">
                      <EntityAvatar
                        seed={hostSeed(host, machines)}
                        kind="machine"
                        label={host.name}
                        size={host.platform.startsWith("wsl:") ? 20 : 24}
                      />
                    </span>
                    <span className="font-medium">{host.name}</span>
                  </span>
                </td>
                <td data-label={t("hosts.table.system")} className="q-muted">
                  {host.platform}
                </td>
                <td data-label={t("hosts.table.connection")} className="q-muted">
                  {online ? pathLabel(host.path ?? connection.transport) : "—"}
                </td>
                <td data-label={t("hosts.table.presence")}>
                  {!on ? (
                    <Health tone="off">{t("hosts.disabled")}</Health>
                  ) : online ? (
                    <Health tone="on">{t("hosts.online")}</Health>
                  ) : (
                    <Health tone="off">
                      {connection.status === "connecting"
                        ? t("hosts.connecting")
                        : t("hosts.offline")}
                    </Health>
                  )}
                </td>
                <td data-label={t("hosts.table.harnesses")} className="q-muted">
                  {host.harnesses.length === 0
                    ? t("hosts.noneInstalled")
                    : formatList(host.harnesses.map(harnessLabel), "conjunction", "narrow")}
                </td>
                <td data-label={t("hosts.table.latency")} className="r q-num q-muted">
                  {online
                    ? latencyText(host.latency_ms ?? (isActiveHost ? connection.latencyMs : null))
                    : "—"}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>

      {isSignedIn ? <PairedDevicesGroup /> : null}

      <div className="q-group">
        <h2>{t("hosts.table.connection")}</h2>
        {noComputer ? null : (
          <RelayLinkRow
            now={now}
            connectUrl={connectUrl}
            signIn={computerSignIn}
            onPair={isSignedIn && !thisComputerTrusted ? openPairing : undefined}
            accountTrusted={thisComputerTrusted}
          />
        )}
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("hosts.transport")}</div>
            <div className="s">{t("hosts.transportHint")}</div>
          </div>
          <div className="ctl">
            {noComputer ? (
              // Nothing to connect to is not a failure (ADR-083).
              <span className="q-muted">{t("sidebar:noComputer.title")}</span>
            ) : connection.status === "online" ? (
              <Health tone="on">
                {pathLabel(connection.transport)} · {latencyText(connection.latencyMs)} ·{" "}
                {t("hosts.encrypted")}
              </Health>
            ) : connection.status === "connecting" ? (
              <span className="q-muted">{t("hosts.connecting")}</span>
            ) : (
              <Health tone="danger">{t("hosts.offline")}</Health>
            )}
            <RefreshButton
              onRefresh={async () => {
                const [latency, relayOk] = await Promise.all([
                  getClient().measureLatency(),
                  refresh(),
                ]);
                return latency !== null && relayOk;
              }}
            />
          </div>
        </div>
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Devices + pairing
// ---------------------------------------------------------------------------

function deviceIcon(device: ConnectDevice) {
  if (device.kind === "mobile") return SmartphoneIcon;
  if (device.kind === "daemon") return ServerIcon;
  if (device.platform === "macos" || device.platform === "windows" || device.platform === "linux") {
    return LaptopIcon;
  }
  return MonitorIcon;
}

function deviceKindLabel(device: ConnectDevice, withApp = false): string {
  // A computer with the rein app on it is a computer, whatever signed in.
  if (withApp) return i18n.t("settings:devices.kind.computer");
  if (device.kind === "daemon") return i18n.t("settings:devices.kind.daemon");
  if (device.kind === "mobile") return i18n.t("settings:devices.kind.phone");
  return i18n.t("settings:devices.kind.computer");
}

/** The relay's limit for a device name, in UTF-8 bytes. */
const DEVICE_NAME_MAX_BYTES = 120;

export function DeviceRow({
  device,
  apps = [],
  lastSeen = device.last_seen,
  current,
  now,
  onRename,
  onRevoke,
  computer = false,
}: {
  device: ConnectDevice;
  /**
   * The rein desktop apps on this computer, shown as part of it (ADR-100).
   * Removing the row removes them too; on that computer, the row's action
   * signs only the app out.
   */
  apps?: readonly ConnectDevice[];
  /** When any part of the row was last seen. */
  lastSeen?: string | null;
  current: boolean;
  now: number;
  onRename: (name: string) => Promise<boolean>;
  onRevoke: () => Promise<boolean>;
  /** Only the current daemon's row can reset the computer's name (ADR-141). */
  computer?: boolean;
}) {
  const withApp = apps.length > 0;
  const { t } = useTranslation(["settings", "common"]);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(device.name);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const restoreFocus = useRef<(() => Promise<void>) | null>(null);
  const Icon = deviceIcon(device);

  const nameInput = useRef<HTMLInputElement>(null);
  const renameButton = useRef<HTMLButtonElement>(null);
  const [saving, setSaving] = useState(false);
  const trimmed = draft.trim();
  const check = computer ? checkComputerName(trimmed) : null;
  const error =
    check && !check.ok
      ? t(`hosts.rename.${check.reason}`, { max: COMPUTER_NAME_MAX, wide: COMPUTER_NAME_MAX_WIDE })
      : !computer && new TextEncoder().encode(trimmed).length > DEVICE_NAME_MAX_BYTES
        ? t("devices.nameTooLong")
        : null;
  const reset = computer && !trimmed;
  const canSave = (reset || (trimmed !== "" && trimmed !== device.name)) && !error && !saving;
  const hintId = `device-name-hint-${device.id}`;

  useEffect(() => {
    if (editing) {
      nameInput.current?.focus();
      nameInput.current?.select();
    }
  }, [editing]);

  const cancel = () => {
    setDraft(device.name);
    setEditing(false);
    requestAnimationFrame(() => renameButton.current?.focus());
  };
  const save = () => {
    if (!canSave) return;
    setSaving(true);
    void onRename(draft)
      .then((ok) => {
        if (!ok) {
          if (computer) setDraft(device.name);
          requestAnimationFrame(() => nameInput.current?.focus());
          return;
        }
        setEditing(false);
        requestAnimationFrame(() => renameButton.current?.focus());
      })
      .finally(() => setSaving(false));
  };

  // Editing puts the field, Cancel and Save together in the name cell, the
  // first column, so they stay on screen however wide the table gets; the
  // row's own actions step aside until the edit ends.
  return (
    <tr className={current || editing ? undefined : "hov"} data-editing={editing || undefined}>
      <td>
        <span className="q-cell-id">
          <Icon className="q-icon" strokeWidth={1.5} aria-hidden />
          {editing ? (
            <span className="q-tbl-edit">
              <span className="q-tbl-edit-row">
                <input
                  className="q-input q-tbl-input"
                  value={draft}
                  aria-label={t("devices.rename", { name: device.name })}
                  aria-invalid={error ? true : undefined}
                  aria-describedby={error || reset ? hintId : undefined}
                  aria-busy={saving || undefined}
                  readOnly={saving}
                  ref={nameInput}
                  onChange={(event) => setDraft(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === "Enter") {
                      event.preventDefault();
                      save();
                    }
                    if (event.key === "Escape") {
                      event.preventDefault();
                      cancel();
                    }
                  }}
                />
                <button type="button" className="q-btn ghost" disabled={saving} onClick={cancel}>
                  {t("common:cancel")}
                </button>
                <button
                  type="button"
                  className="q-btn primary"
                  aria-label={t("devices.saveName")}
                  disabled={!canSave}
                  onClick={save}
                >
                  {saving ? t("common:saving") : t("common:save")}
                </button>
              </span>
              {error ? (
                <span id={hintId} className="q-tbl-edit-error" role="alert">
                  {error}
                </span>
              ) : reset ? (
                <span id={hintId} className="q-muted text-xs">
                  {t("hosts.rename.hintNoHost")}
                </span>
              ) : null}
            </span>
          ) : (
            <span>
              <span className="font-medium">{device.name}</span>
              {current ? <span className="q-faint"> · {t("devices.thisDevice")}</span> : null}
              {withApp ? (
                <span className="q-faint block text-xs">{t("devices.includesApp")}</span>
              ) : null}
            </span>
          )}
        </span>
      </td>
      <td data-label={t("devices.table.kind")} className="q-muted">
        {deviceKindLabel(device, withApp)}
      </td>
      <td data-label={t("devices.table.scopes")} className="q-muted">
        {scopesLabel(device.scopes)}
      </td>
      <td data-label={t("devices.table.lastSeen")}>
        {lastSeen ? (
          <Health tone="on">{relativeSeen(lastSeen, now)}</Health>
        ) : (
          <span className="q-muted">{t("devices.neverConnected")}</span>
        )}
      </td>
      <td className="r pr-0">
        <span className="q-tbl-actions">
          {editing ? null : (
            <>
              <button
                type="button"
                className="q-ibtn"
                ref={renameButton}
                aria-label={t("devices.rename", { name: device.name })}
                onClick={() => {
                  // A reset or a rename elsewhere may have changed the saved name.
                  setDraft(device.name);
                  setEditing(true);
                }}
              >
                <PencilIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              </button>
              <button
                type="button"
                className="q-btn danger"
                disabled={busy}
                onClick={(event) => {
                  restoreFocus.current = rememberNeighbours(event.currentTarget);
                  setConfirming(true);
                }}
              >
                {current ? t("devices.signOut") : t("common:revoke")}
              </button>
            </>
          )}
        </span>
        <ConfirmDialog
          open={confirming}
          title={
            current
              ? t("devices.confirmSignOut")
              : device.kind === "daemon"
                ? t("devices.confirmDisconnect")
                : t("devices.confirmRevoke", { name: device.name })
          }
          description={
            current
              ? t(
                  shellKind() === "desktop"
                    ? "devices.confirmDescription.signOutDesktop"
                    : "devices.confirmDescription.signOut",
                )
              : withApp
                ? t("devices.confirmDescription.removeComputer", { name: device.name })
                : device.kind === "daemon"
                  ? t("devices.confirmDescription.disconnect", { name: device.name })
                  : t("devices.confirmDescription.revoke", { name: device.name })
          }
          confirmLabel={current ? t("devices.signOut") : t("common:revoke")}
          onOpenChange={setConfirming}
          onConfirm={() => {
            if (busy) return;
            setBusy(true);
            void onRevoke().finally(() => {
              setBusy(false);
              void restoreFocus.current?.();
            });
          }}
        />
      </td>
    </tr>
  );
}

/**
 * Typed-code pairings the daemon is waiting on a person to check. The code is
 * derived by the daemon in Rust from the keys it holds; this only displays it.
 */
function usePairingConfirmations(enabled: boolean): {
  entries: PairingConfirmation[];
  decide: (deviceId: string, confirm: boolean) => Promise<void>;
} {
  const [entries, setEntries] = useState<PairingConfirmation[]>([]);
  useEffect(() => {
    if (!enabled) return;
    let cancelled = false;
    const load = async () => {
      try {
        const client = localClient();
        if (!client) return;
        const response = await client.request({ type: "pairing_confirmations" });
        if (!cancelled && response.type === "pairing_confirmations") {
          setEntries(response.confirmations);
        }
      } catch {
        // A daemon without the request (or a revoked session) just shows none.
      }
    };
    void load();
    const stop = visibleInterval(() => void load(), 2_000);
    return () => {
      cancelled = true;
      stop();
    };
  }, [enabled]);

  const decide = async (deviceId: string, confirm: boolean) => {
    // This computer's own daemon answers, never the one in front.
    const client = localClient();
    if (!client) return;
    // Hide the card immediately; the next poll confirms the daemon's answer.
    setEntries((current) => current.filter((entry) => entry.device_id !== deviceId));
    try {
      await client.request({ type: "confirm_pairing", device_id: deviceId, confirm });
      pushToast({
        variant: "success",
        title: confirm
          ? i18n.t("settings:devices.pairing.approved")
          : i18n.t("settings:devices.pairing.rejected"),
        description: confirm
          ? i18n.t("settings:devices.pairing.approvedHint")
          : i18n.t("settings:devices.pairing.rejectedHint"),
      });
    } catch (error) {
      pushToast({
        variant: "error",
        title: i18n.t("settings:devices.pairing.decisionFailed"),
        description: error instanceof Error ? error.message : String(error),
      });
      const response = await client.request({ type: "pairing_confirmations" }).catch(() => null);
      if (response?.type === "pairing_confirmations") setEntries(response.confirmations);
    }
  };

  return { entries, decide };
}

/** Incoming pairing requests waiting for the owner to compare codes. */
function PairingConfirmations() {
  const { t } = useTranslation(["settings", "common"]);
  const isSignedIn = useRemote((state) => state.user !== null);
  const remoteActive = useRemote((state) => state.active !== null);
  const own = useOwnDaemon();
  // Only this computer's own daemon asks its owner to compare codes, and
  // only its local app may answer (`admin`), over its own connection even
  // while another computer is in front: proven, never assumed (ADR-142). A
  // phone or browser reaching a computer through the account would be
  // refused every two seconds.
  const local = own !== null && networkAccessVisible(own.transport, remoteActive);
  const { entries: confirmations, decide: decidePairing } = usePairingConfirmations(
    isSignedIn && local,
  );
  if (confirmations.length === 0) return null;
  return (
    <div className="q-group">
      {confirmations.map((entry) => (
        <fieldset key={entry.device_id} className="q-sas-host">
          <legend className="q-muted text-xs">
            {t("devices.pairing.wantsToConnect", { name: entry.device_name })}
          </legend>
          <div className="q-sas-code num" data-testid="host-sas">
            {entry.sas}
          </div>
          <div className="q-faint" style={{ fontSize: 12 }}>
            {t("devices.pairing.compare")}
          </div>
          <div className="flex gap-2 mt-2.5">
            <button
              type="button"
              className="q-btn primary"
              data-testid="confirm-pairing"
              onClick={() => void decidePairing(entry.device_id, true)}
            >
              {t("devices.pairing.confirm")}
            </button>
            <button
              type="button"
              className="q-btn danger"
              data-testid="reject-pairing"
              onClick={() => void decidePairing(entry.device_id, false)}
            >
              {t("devices.pairing.reject")}
            </button>
          </div>
        </fieldset>
      ))}
    </div>
  );
}

/** QR code and short code for adding a phone or computer. */
function PairDeviceGroup({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation(["settings", "common"]);
  const user = useRemote((state) => state.user);
  const machines = useRemote((state) => state.machines);
  const activeId = useRemote((state) => state.activeMachineId);
  const pairing = useRemote((state) => state.pairing);
  const phase = useRemote((state) => state.phase);
  const now = useNow(1_000);
  const isSignedIn = user !== null;
  const available = machines;
  // This computer, when the app knows its entry: a sign-in the app just did
  // names it, and a signed-in daemon says it in its hello.
  const signIn = useComputerSignIn();
  const daemonMachineId = useApp((state) => state.daemonMachineId);
  const local =
    (signIn.kind === "reachable" ? signIn.machineId : undefined) ?? daemonMachineId ?? null;
  const [machineId, setMachineId] = useState(
    () =>
      activeId ?? available.find((machine) => machine.id === local)?.id ?? available[0]?.id ?? "",
  );
  const [copied, setCopied] = useState(false);
  const [scopes, setScopes] = useState<PairScope[]>(() => [...DEFAULT_PAIR_SCOPES]);
  const expiring = useRef(false);

  // A computer that joined the list since (this one, just signed in) is
  // picked as soon as the list has it.
  useEffect(() => {
    if (machineId || !available[0]) return;
    setMachineId(available.find((machine) => machine.id === local)?.id ?? available[0].id);
  }, [available, machineId, local]);

  useEffect(() => {
    if (!isSignedIn || pairing || !machineId) return;
    void createPairing(machineId, scopes);
  }, [isSignedIn, pairing, machineId, scopes]);

  // The scopes are baked into the pairing when connect creates it, so changing
  // a checkbox asks for a new code. The wait keeps a run of clicks to one call.
  const offeredScopes = pairing?.scopes.join(",");
  useEffect(() => {
    if (!pairing || !machineId || offeredScopes === orderedScopes(scopes).join(",")) return;
    const timer = window.setTimeout(() => void createPairing(machineId, scopes), 350);
    return () => window.clearTimeout(timer);
  }, [scopes, offeredScopes, pairing, machineId]);

  const pairingExpired = pairing !== null && pairing.expiresAt <= now;
  const [codeCopied, setCodeCopied] = useState(false);
  const codeCopyTimer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (codeCopyTimer.current !== null) window.clearTimeout(codeCopyTimer.current);
    },
    [],
  );

  useEffect(() => {
    if (!pairing) {
      expiring.current = false;
      return;
    }
    if (!pairingExpired || expiring.current) return;
    expiring.current = true;
    void createPairing(machineId, scopes);
  }, [pairing, pairingExpired, machineId, scopes]);

  const pairingMachine = available.find((machine) => machine.id === machineId);
  const remaining = pairing ? Math.max(0, pairing.expiresAt - now) : 0;
  const remainingText = `${Math.floor(remaining / 60_000)}:${String(
    Math.floor((remaining % 60_000) / 1_000),
  ).padStart(2, "0")}`;

  return (
    <div className="q-group" id="pair-device">
      <h2>
        {t("hosts.pairThroughRelay")} <span className="grow" />
        {pairing ? (
          <span className="q-faint q-num" style={{ fontSize: 12, fontWeight: 400 }}>
            <Trans
              t={t}
              i18nKey="devices.pairing.expiresIn"
              values={{ time: remainingText }}
              components={{ countdown: <span data-countdown="pair" /> }}
            />
          </span>
        ) : null}
        <button type="button" className="q-btn secondary ml-2" onClick={onClose}>
          {t("common:done")}
        </button>
      </h2>
      {/* Cancels the heading's bottom margin: the heading row is as tall as its
          Done button, so the rule already sits a normal gap below the words. */}
      <div className="-mt-1">
        <div className="q-field" style={{ borderTop: "1px solid var(--line)" }}>
          <div className="lab">
            <div className="t">{t("hosts.table.machine")}</div>
            <div className="s">{t("devices.pairing.machineHint")}</div>
          </div>
          <div className="ctl">
            <ChipSelect
              label={t("devices.pairing.machineLabel")}
              value={machineId}
              placeholder={t("devices.pairing.noMachines")}
              className="w-50"
              options={available.map((machine) => ({
                value: machine.id,
                label: machine.name,
              }))}
              onChange={(next) => {
                setMachineId(next);
                dismissPairing();
              }}
            />
          </div>
        </div>
        {pairing ? (
          <div className="q-pair-panel">
            <div className="q-qr">
              <QrCode
                value={pairing.qr}
                label={t("devices.pairing.qrLabel", {
                  machine: pairingMachine?.name ?? t("devices.pairing.thisMachine"),
                })}
                size={148}
              />
            </div>
            <div className="flex-1 min-w-0">
              <div className="q-muted text-xs">{t("devices.pairing.scan")}</div>
              <Tip label={codeCopied ? t("common:copied") : t("common:copy")}>
                <button
                  type="button"
                  className="q-code-big -mx-1 mt-1 mb-0.5 inline-flex items-center gap-2 rounded-sm px-1 text-left transition-colors hover:bg-hover"
                  onClick={() => {
                    const formatted = formatShortCode(pairing.shortCode);
                    void navigator.clipboard?.writeText(formatted).then(() => {
                      setCodeCopied(true);
                      if (codeCopyTimer.current !== null) {
                        window.clearTimeout(codeCopyTimer.current);
                      }
                      codeCopyTimer.current = window.setTimeout(() => setCodeCopied(false), 1_500);
                    });
                  }}
                >
                  <span>{formatShortCode(pairing.shortCode)}</span>
                  {codeCopied ? (
                    <CheckIcon
                      className="q-icon s14 text-muted-foreground"
                      strokeWidth={2}
                      aria-hidden
                    />
                  ) : (
                    <CopyIcon
                      className="q-icon s14 text-muted-foreground"
                      strokeWidth={1.5}
                      aria-hidden
                    />
                  )}
                </button>
              </Tip>
              <div className="q-faint" style={{ fontSize: 12, marginBottom: 14 }}>
                {t("devices.pairing.worksOnce", {
                  machine: pairingMachine?.name ?? t("devices.pairing.thisMachine"),
                })}
              </div>
              <div className="q-pair-scopes">
                {SCOPE_OPTIONS.map((scope) => (
                  <label key={scope.id} className="q-pair-scope">
                    <input
                      type="checkbox"
                      className="sr-only"
                      checked={scope.locked || scopes.includes(scope.id)}
                      disabled={scope.locked}
                      onChange={() => setScopes((current) => toggleScope(current, scope.id))}
                    />
                    <span
                      className={`q-check${scope.locked || scopes.includes(scope.id) ? " on" : ""}`}
                      aria-hidden
                    >
                      {scope.locked || scopes.includes(scope.id) ? (
                        <CheckIcon className="q-icon s14" strokeWidth={2} />
                      ) : null}
                    </span>
                    <span>
                      <span className="font-medium">{scopeLabel(scope.id)}</span>
                      {scopeSub(scope.id) ? (
                        <span className="q-faint sub">{scopeSub(scope.id)}</span>
                      ) : null}
                    </span>
                  </label>
                ))}
              </div>
              <div className="flex gap-1.5 mt-3 flex-wrap">
                <button
                  type="button"
                  className="q-btn secondary"
                  onClick={() => {
                    void navigator.clipboard?.writeText(pairing.qr).then(() => {
                      setCopied(true);
                      window.setTimeout(() => setCopied(false), 1_500);
                    });
                  }}
                >
                  {copied ? (
                    <CheckIcon className="q-icon s14" strokeWidth={2} aria-hidden />
                  ) : (
                    <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  )}
                  {copied ? t("common:copied") : t("devices.pairing.copyLink")}
                </button>
                <button
                  type="button"
                  className="q-btn secondary"
                  onClick={() => void createPairing(machineId, scopes)}
                >
                  <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  {t("devices.pairing.newCode")}
                </button>
              </div>
            </div>
          </div>
        ) : (
          <div className="q-field">
            <div className="lab">
              <div className="t">
                {phase === "signing_in"
                  ? t("devices.pairing.preparing")
                  : t("devices.pairing.noCode")}
              </div>
            </div>
            <div className="ctl">
              <button
                type="button"
                className="q-btn secondary"
                disabled={!machineId}
                onClick={() => void createPairing(machineId, scopes)}
              >
                {t("devices.pairing.generate")}
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}

/** Phones and computers that supervise the hosts. */
function PairedDevicesGroup() {
  const { t } = useTranslation(["settings", "common"]);
  const device = useRemote((state) => state.device);
  const devices = useRemote((state) => state.devices);
  // Which daemon rows are their computer's current daemon (ADR-141).
  const machines = useRemote((state) => state.machines);
  const now = useNow();
  // One entry per computer: its daemon and the rein app on it (ADR-100).
  const entries = useMemo(() => groupDevices(devices), [devices]);
  return (
    <div className="q-group">
      <h2>
        {t("devices.title")}{" "}
        <span className="q-faint q-num" style={{ fontSize: 12, fontWeight: 400 }}>
          {entries.length}
        </span>
      </h2>
      <p className="desc">{t("devices.hint")}</p>
      <table className="q-tbl">
        <thead>
          <tr>
            <th>{t("devices.table.device")}</th>
            <th>{t("devices.table.kind")}</th>
            <th>{t("devices.table.scopes")}</th>
            <th>{t("devices.table.lastSeen")}</th>
            <th />
          </tr>
        </thead>
        <tbody>
          {entries.length === 0 ? (
            <tr>
              <td colSpan={5} className="q-muted py-4 px-0">
                {t("devices.empty")}
              </td>
            </tr>
          ) : null}
          {entries.map((entry) => {
            const current = entryHolds(entry, device?.id);
            const computer = computerOfRow(entry.device, machines);
            return (
              <DeviceRow
                key={entry.device.id}
                device={entry.device}
                apps={entry.apps}
                lastSeen={entryLastSeen(entry)}
                current={current}
                now={now}
                // A computer's row renames the computer, on every device
                // (ADR-141); any other device, an old install's daemon row
                // among them, is renamed on rein-connect.
                onRename={(name) =>
                  computer
                    ? renameComputer(
                        { key: connectedKeyFor(computer), machineId: computer },
                        name,
                        entry.device.name,
                      )
                    : renameDevice(entry.device.id, name)
                }
                computer={computer !== null}
                // On the computer itself the row signs this app out and keeps
                // the computer reachable (ADR-096); elsewhere it removes the
                // computer, and the relay takes its app with it.
                onRevoke={() => revokeDevice(current && device ? device.id : entry.device.id)}
              />
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Account
// ---------------------------------------------------------------------------

/** The account's "Require approval for new devices" (ADR-121). */
function RequireApprovalField() {
  const { t } = useTranslation(["settings", "common"]);
  const on = useRemote((state) => state.requireDeviceApproval);
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t">{t("devices.approval.require")}</div>
        <div className="s">{t("devices.approval.requireHint")}</div>
      </div>
      <div className="ctl">
        <Switch
          checked={on}
          aria-label={t("devices.approval.require")}
          onCheckedChange={(next) => void setRequireDeviceApproval(next)}
        />
      </div>
    </div>
  );
}

/** The account's "Sync skills and MCP servers" (ADR-135). */
function LibrarySyncField() {
  const { t } = useTranslation(["settings", "common"]);
  const on = useRemote((state) => state.librarySync);
  // Offered only where the relay has the switch: an older one always syncs
  // and would drop the change (ADR-135).
  const supported = useRemote((state) => state.librarySyncSupported);
  return (
    <div className="q-field" id="library-sync">
      <div className="lab">
        <div className="t">{t("account.librarySync.label")}</div>
        <div className="s">
          {supported === false
            ? t("account.librarySync.needsRelay")
            : t("account.librarySync.hint")}
        </div>
      </div>
      {supported === false ? null : (
        <div className="ctl">
          <Switch
            checked={on}
            disabled={supported !== true}
            aria-label={t("account.librarySync.label")}
            onCheckedChange={(next) => void setLibrarySync(next)}
          />
        </div>
      )}
    </div>
  );
}

export function LiveAccountForm() {
  const user = useRemote((state) => state.user);
  const device = useRemote((state) => state.device);
  const connectUrl = useRemote((state) => state.connectUrl);
  const connection = useApp((state) => state.connection);
  const hostName = useApp((state) =>
    state.localHostId ? (state.hosts[state.localHostId]?.name ?? null) : null,
  );
  const machines = useRemote((state) => state.machines);
  const active = useRemote((state) => state.active);
  const error = useRemote((state) => state.error);
  const { t } = useTranslation(["settings", "common"]);

  return (
    <div className="q-form">
      <h1>{t("account.title")}</h1>
      <p className="lead">{t("account.lead")}</p>

      {user ? (
        <>
          <div className="q-group">
            <h2>{t("account.relay")}</h2>
            <div className="q-field">
              <div className="lab">
                <div className="t">{t("hosts.table.connection")}</div>
              </div>
              <div className="ctl">
                {connection.status === "online" ? (
                  <Health tone="on">
                    {hostName
                      ? t("account.pathTo", {
                          path: pathLabel(connection.transport),
                          host: hostName,
                        })
                      : pathLabel(connection.transport)}{" "}
                    · {latencyText(connection.latencyMs)} · {t("hosts.encrypted")}
                  </Health>
                ) : connection.status === "connecting" ? (
                  <span className="q-muted">{t("hosts.connecting")}</span>
                ) : (
                  <>
                    <Health tone="danger">{t("hosts.offline")}</Health>
                    {active ? <UseThisMachineButton /> : null}
                  </>
                )}
              </div>
            </div>
            <div className="q-field">
              <div className="lab">
                <div className="t">{t("account.relayUrl")}</div>
              </div>
              <div className="ctl">
                <span className="q-faint q-mono" style={{ fontSize: 12 }}>
                  {connectUrl}
                </span>
              </div>
            </div>
            <div className="q-field">
              <div className="lab">
                <div className="t">{t("account.pairedMachines")}</div>
                <div className="s">{t("account.pairedMachinesHint")}</div>
              </div>
              <div className="ctl">
                {error ? (
                  <span className="q-muted text-xs" role="status">
                    {signedInErrorText(error, connectUrl)}
                  </span>
                ) : (
                  <span className="q-muted q-num">
                    {t("account.onlineOf", {
                      online: machines.filter((machine) => machine.online).length,
                      count: machines.length,
                    })}
                  </span>
                )}
                <button
                  type="button"
                  className="q-btn secondary"
                  onClick={() =>
                    navigate({
                      kind: "placeholder",
                      surface: "settings",
                      path: "/settings/hosts",
                    })
                  }
                >
                  {t("account.manageHosts")}
                </button>
              </div>
            </div>
          </div>

          <div className="q-group">
            <h2>{t("account.account")}</h2>
            <div className="q-field">
              <div className="lab">
                <div className="t">{user.display_name ?? t("account.signedIn")}</div>
                <div className="s">{user.email ?? user.id}</div>
              </div>
              <div className="ctl">
                <SignOutButton
                  onDone={() =>
                    navigate({ kind: "placeholder", surface: "settings", path: "/settings/hosts" })
                  }
                />
              </div>
            </div>
            <div className="q-field">
              <div className="lab">
                <div className="t">{t("account.thisDevice")}</div>
                <div className="s">{device?.name ?? t("account.unknownDevice")}</div>
              </div>
              <div className="ctl">
                <span className="q-faint" style={{ fontSize: 12 }}>
                  {device?.platform ?? "web"} · {device?.kind ?? "web"}
                </span>
                <button
                  type="button"
                  className="q-btn secondary"
                  onClick={() =>
                    navigate({
                      kind: "placeholder",
                      surface: "settings",
                      path: "/settings/devices",
                    })
                  }
                >
                  {t("account.manageDevices")}
                </button>
              </div>
            </div>
            <LibrarySyncField />
            <RequireApprovalField />
            <div className="q-field">
              <div className="lab">
                <div className="t">{t("devices.approval.approveComputer")}</div>
                <div className="s">{t("devices.approval.approveComputerHint")}</div>
              </div>
              <div className="ctl">
                <button
                  type="button"
                  className="q-btn secondary"
                  onClick={() =>
                    navigate({ kind: "placeholder", surface: "approve", path: "/approve" })
                  }
                >
                  {t("devices.approval.approveComputerOpen")}
                </button>
              </div>
            </div>
            <div className="q-field">
              <div className="lab">
                <div className="t">{t("account.delete.label")}</div>
                <div className="s">{t("account.delete.hint")}</div>
              </div>
              <div className="ctl">
                <DeleteAccountButton
                  onDone={() =>
                    navigate({ kind: "placeholder", surface: "settings", path: "/settings/hosts" })
                  }
                />
              </div>
            </div>
          </div>
        </>
      ) : (
        <ConnectSignIn />
      )}
    </div>
  );
}
