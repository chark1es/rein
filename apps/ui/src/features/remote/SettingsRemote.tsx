import {
  CheckIcon,
  CopyIcon,
  LaptopIcon,
  MonitorIcon,
  PencilIcon,
  PlusIcon,
  QrCodeIcon,
  RefreshCwIcon,
  ServerIcon,
  SmartphoneIcon,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { RefreshButton } from "@/components/common/RefreshButton";
import { SwapLabel } from "@/components/common/SwapLabel";
import { SshComputersSection } from "@/components/shell/lazyPanes";
import { LoadingAnnouncement, Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { Tip } from "@/components/ui/tooltip";
import { WslSection } from "@/features/wsl/WslSection";
import type { ConnectDevice, PairingConfirmation, PairScope } from "@/gen";
import { useNow } from "@/hooks/use-now";
import { AskingRow, aboveIn } from "@/hooks/use-press";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { rememberNeighbours } from "@/lib/focus";
import { i18n } from "@/lib/i18n";
import { hasLocalDaemon } from "@/lib/platform/phoneStart";
import { sshAvailable } from "@/lib/platform/sshShell";
import { ADD_COMPUTER_ROUTE } from "@/lib/router";
import { isImeKey } from "@/lib/softwareKeyboard";
import { connectedMachines, getClient, navigate, pushToast, useApp } from "@/lib/store/appStore";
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
import { HostMap } from "./HostMap";
import { latencyText, pathLabel, relativeSeen } from "./hostText";
import { UseThisMachineButton } from "./LocalMachineAction";
import { machinesOverSsh, withoutSshTwins } from "./machineSync";
import { NetworkAccessSettings, networkAccessVisible } from "./NetworkAccess";
import { localClient } from "./networkAccessStore";
import { useOwnDaemon } from "./ownDaemon";
import { PairPermissions } from "./PairPermissions";
import { scopesLabel } from "./pairingScopeLabels";
import {
  DEFAULT_PAIR_SCOPES,
  formatShortCode,
  grantableScopes,
  isPairScope,
  orderedScopes,
} from "./pairingScopes";
import { QrCode } from "./QrCode";
import { RelayLinkRow } from "./RelayLinkRow";
import { type RemoteError, signedInErrorText } from "./remoteError";
import {
  createPairing,
  dismissPairing,
  refresh,
  renameDevice,
  revokeDevice,
  setLibrarySync,
  setRequireDeviceApproval,
  shellKind,
  useRemote,
} from "./remoteStore";

/** A presence word after a 6px dot, so every state's word starts on one column. */
function Health({ tone, children }: { tone: "on" | "off" | "danger"; children: React.ReactNode }) {
  return (
    <span className={cn("q-health", tone === "danger" && "q-danger")}>
      <span className={cn("q-dot", tone === "danger" ? "off bad" : tone)} aria-hidden />
      {children}
    </span>
  );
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

/** The map's shape while the first host list is on its way. */
function HostMapLoading() {
  const { t } = useTranslation("settings");
  return (
    <div className="q-group q-settings-visual">
      <LoadingAnnouncement label={t("hosts.loadingHosts")} />
      <h2>{t("hosts.table.hosts")}</h2>
      <div className="q-settings-split q-skel-wait" aria-busy="true">
        <div className="q-hm q-settings-plot" data-tree>
          <div className="q-hm-hub">
            <Skeleton shape="circle" width={72} height={72} />
            <Skeleton width={88} height={12} />
          </div>
          <div className="q-hm-away">
            {["55%", "68%", "61%"].map((width) => (
              <div key={width} className="q-hm-host away">
                <Skeleton shape="circle" width={48} height={48} />
                <Skeleton width={width} height={10} />
              </div>
            ))}
          </div>
        </div>
        <div className="q-hm-panel">
          <header>
            <Skeleton shape="circle" width={28} height={28} />
            <Skeleton width={88} height={14} />
          </header>
          {["58%", "44%", "72%", "55%"].map((width) => (
            <div className="py-2.5" key={width}>
              <Skeleton width={width} height={11} />
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}

/**
 * Hosts and the devices that supervise them, on one page. `/settings/devices`
 * opens it with the pairing code showing.
 */
export function LiveHostsForm({ pairing: pairFirst = false }: { pairing?: boolean }) {
  const { t } = useTranslation(["settings", "common", "sidebar", "shell"]);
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
  // Something to draw: a computer on the account, or one connected without it.
  const connected = useApp((state) => connectedMachines(state).length > 0);
  const named = useApp((state) => Object.keys(state.hosts).length > 0);
  const mapped = accountMachines.length > 0 || (connected && named);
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
          <SwapLabel labels={[t("hosts.addHost"), t("sidebar:noComputer.add")]} on={phoneApp} />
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

      {isSignedIn && error ? <RelayUnreachable connectUrl={connectUrl} error={error} /> : null}
      {mapped ? (
        <HostMap
          machines={accountMachines}
          activeId={activeId}
          connection={connection}
          busy={busy}
          now={now}
        />
      ) : phase === "loading" ? (
        <HostMapLoading />
      ) : null}
      {isSignedIn && accountMachines.length === 0 && phase !== "loading" && !error ? (
        <p className="q-hm-none">
          <Trans
            t={t}
            i18nKey="hosts.noMachines"
            values={{ command: `reind login --connect ${connectUrl}` }}
            components={{ code: <span className="q-mono" /> }}
          />
        </p>
      ) : null}

      <NetworkAccessSettings />

      {!phoneApp && sshAvailable() ? <SshComputersSection /> : null}
      {!phoneApp ? <WslSection /> : null}

      {isSignedIn ? <PairedDevicesGroup /> : null}

      <div className="q-group">
        <div className="q-group-head">
          <h2>{t("hosts.table.connection")}</h2>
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
  previousInstall = false,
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
  /** The machine now names a different daemon. Only this old device will leave. */
  previousInstall?: boolean;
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
                    if (isImeKey(event)) return;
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
                  <SwapLabel labels={[t("common:save"), t("common:saving")]} on={saving} />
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
              {previousInstall ? (
                <span className="q-faint block text-xs">{t("devices.previousInstall")}</span>
              ) : null}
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
                className="q-btn ghost danger"
                disabled={busy}
                onClick={(event) => {
                  restoreFocus.current = rememberNeighbours(event.currentTarget);
                  setConfirming(true);
                }}
              >
                <SwapLabel labels={[t("common:revoke"), t("devices.signOut")]} on={current} />
              </button>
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
            </>
          )}
        </span>
        <ConfirmDialog
          open={confirming}
          title={
            current
              ? t("devices.confirmSignOut")
              : device.kind === "daemon" && !previousInstall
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
              : previousInstall
                ? t("devices.confirmDescription.previousInstall", { name: device.name })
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
  /** Devices whose digits are others than the ones that were on screen before. */
  changed: ReadonlySet<string>;
  decide: (entry: PairingConfirmation, confirm: boolean) => Promise<void>;
} {
  const [entries, setEntries] = useState<PairingConfirmation[]>([]);
  const [changed, setChanged] = useState<ReadonlySet<string>>(new Set());
  /** What was last shown for each device, also after its card was decided. */
  const shown = useRef(new Map<string, string>());
  /** Counts the reads: an answer from before a decision, or before one that landed, shows nothing. */
  const reads = useRef({ asked: 0, landed: 0 });
  const read = useCallback(async (client: ReinClient, isWanted: () => boolean = () => true) => {
    reads.current.asked += 1;
    const own = reads.current.asked;
    const response = await client.request({ type: "pairing_confirmations" });
    if (response.type !== "pairing_confirmations" || !isWanted()) return;
    if (own <= reads.current.landed) return;
    reads.current.landed = own;
    const others = response.confirmations.filter((entry) => {
      const before = shown.current.get(entry.device_id);
      return before !== undefined && before !== comparedBy(entry);
    });
    for (const entry of response.confirmations) {
      shown.current.set(entry.device_id, comparedBy(entry));
    }
    if (others.length > 0) {
      setChanged((known) => new Set([...known, ...others.map((entry) => entry.device_id)]));
    }
    setEntries(response.confirmations);
  }, []);
  useEffect(() => {
    if (!enabled) return;
    let cancelled = false;
    const load = async () => {
      try {
        const client = localClient();
        if (client) await read(client, () => !cancelled);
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
  }, [enabled, read]);

  const decide = async (entry: PairingConfirmation, confirm: boolean) => {
    // This computer's own daemon answers, never the one in front.
    const client = localClient();
    if (!client) return;
    // Hide the card immediately; the next poll confirms the daemon's answer.
    const { device_id: deviceId, confirmation_id: confirmationId } = entry;
    reads.current.landed = reads.current.asked;
    setEntries((current) => current.filter((each) => each.device_id !== deviceId));
    try {
      await client.request({
        type: "confirm_pairing",
        device_id: deviceId,
        confirm,
        // The yes is to these digits. An older daemon names none, and is only told no.
        ...(confirmationId === undefined ? {} : { confirmation_id: confirmationId }),
      });
      // Decided: paired again later, it is compared afresh and nothing changed.
      shown.current.delete(deviceId);
      setChanged((known) => new Set([...known].filter((id) => id !== deviceId)));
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
      const isOther = toProtoError(error).code === "conflict";
      pushToast({
        variant: "error",
        title: i18n.t(
          isOther
            ? "settings:devices.pairing.changedTitle"
            : "settings:devices.pairing.decisionFailed",
        ),
        description: isOther
          ? i18n.t("settings:devices.pairing.changed")
          : error instanceof Error
            ? error.message
            : String(error),
      });
      await read(client).catch(() => undefined);
    }
  };

  return { entries, changed, decide };
}

/** What a person compares, and the key it was made from where the daemon names it. */
const comparedBy = (entry: PairingConfirmation): string =>
  JSON.stringify([entry.sas, entry.confirmation_id ?? null]);

/** Incoming pairing requests waiting for the owner to compare codes. */
export function PairingConfirmations() {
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
  const {
    entries: confirmations,
    changed,
    decide: decidePairing,
  } = usePairingConfirmations(isSignedIn && local);
  if (confirmations.length === 0) return null;
  const above = aboveIn(confirmations.map((entry) => entry.device_id));
  return (
    <div className="q-group">
      {confirmations.map((entry) => (
        // The digits can change while a button is down: a press is a yes to those it began on,
        // and new ones are a new question, which the focus does not go along to.
        <AskingRow key={entry.device_id + comparedBy(entry)} above={above(entry.device_id)}>
          {(press) => (
            <fieldset className="q-sas-host">
              <legend className="q-muted text-xs">
                {t("devices.pairing.wantsToConnect", { name: entry.device_name })}
              </legend>
              <div className="q-sas-code num" data-testid="host-sas">
                {entry.sas}
              </div>
              <div className="q-faint" style={{ fontSize: 12 }}>
                {t("devices.pairing.compare")}
              </div>
              {changed.has(entry.device_id) ? (
                <p className="m-0 text-xs text-danger" role="alert">
                  {t("devices.pairing.changed")}
                </p>
              ) : null}
              {entry.confirmation_id === undefined ? (
                <p className="m-0 text-xs">{t("devices.pairing.outdated")}</p>
              ) : null}
              <div className="q-acts">
                <button
                  type="button"
                  className="q-btn danger"
                  data-testid="reject-pairing"
                  {...press.button(JSON.stringify(["reject", entry.device_id, comparedBy(entry)]), {
                    onClick: () => void decidePairing(entry, false),
                  })}
                >
                  {t("devices.pairing.reject")}
                </button>
                <button
                  type="button"
                  className="q-btn primary"
                  data-testid="confirm-pairing"
                  // It would take the yes for whichever key the device has by then.
                  disabled={entry.confirmation_id === undefined}
                  {...press.button(
                    JSON.stringify(["confirm", entry.device_id, comparedBy(entry)]),
                    {
                      onClick: () => void decidePairing(entry, true),
                    },
                  )}
                >
                  {t("devices.pairing.confirm")}
                </button>
              </div>
            </fieldset>
          )}
        </AskingRow>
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
  const offer = useRemote((state) => state.pairing);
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
  const pairingMachine = available.find((machine) => machine.id === machineId);
  const pairingMachineId = pairingMachine?.id;
  const pairing = offer?.machineId === pairingMachineId ? offer : null;
  const [copied, setCopied] = useState(false);
  // This device hands out only what it holds itself, as the relay lists it.
  // A string, so a refresh that changes nothing does not ask for a new code.
  const held = useRemote((state) =>
    (
      state.devices.find((device) => device.id === state.device?.id)?.scopes ??
      state.device?.scopes ??
      []
    ).join(","),
  );
  const grantable = useMemo(() => grantableScopes(held.split(",").filter(isPairScope)), [held]);
  const [picked, setPicked] = useState<PairScope[]>(() => [...DEFAULT_PAIR_SCOPES]);
  const scopes = useMemo(
    () => picked.filter((scope) => grantable.includes(scope)),
    [picked, grantable],
  );
  const expiring = useRef(false);

  // A computer that joined the list since (this one, just signed in) is
  // picked as soon as the list has it.
  useEffect(() => {
    if (pairingMachineId) return;
    // Removing the selected computer also invalidates its pairing code.
    if (machineId) dismissPairing();
    setMachineId(available.find((machine) => machine.id === local)?.id ?? available[0]?.id ?? "");
  }, [available, machineId, local, pairingMachineId]);

  useEffect(() => {
    if (!isSignedIn || pairing || !pairingMachineId) return;
    void createPairing(pairingMachineId, scopes);
  }, [isSignedIn, pairing, pairingMachineId, scopes]);

  // The scopes are baked into the pairing when connect creates it, so changing
  // a checkbox asks for a new code. The wait keeps a run of clicks to one call.
  const offeredScopes = pairing?.scopes.join(",");
  useEffect(() => {
    if (!pairing || !machineId || offeredScopes === orderedScopes(scopes).join(",")) return;
    const timer = window.setTimeout(() => void createPairing(machineId, scopes), 350);
    return () => window.clearTimeout(timer);
  }, [scopes, offeredScopes, pairing, machineId]);

  // The code on hand grants something else than what is ticked: a new one is on
  // its way, or could not be made. Showing it would hand out what the person
  // just took away.
  const stale = pairing !== null && offeredScopes !== orderedScopes(scopes).join(",");
  const generating = useRemote((state) => state.busy?.kind === "generatingCode");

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

  const remaining = pairing ? Math.max(0, pairing.expiresAt - now) : 0;
  const remainingText = `${Math.floor(remaining / 60_000)}:${String(
    Math.floor((remaining % 60_000) / 1_000),
  ).padStart(2, "0")}`;

  return (
    <div className="q-group" id="pair-device">
      <div className="q-group-head">
        <h2>{t("hosts.pairThroughRelay")}</h2>
        <div className="q-harness-head">
          {pairing ? (
            <span className="q-faint q-num" style={{ fontSize: 12 }}>
              <Trans
                t={t}
                i18nKey="devices.pairing.expiresIn"
                values={{ time: remainingText }}
                components={{ countdown: <span data-countdown="pair" /> }}
              />
            </span>
          ) : null}
          <button type="button" className="q-btn ghost" onClick={onClose}>
            {t("common:done")}
          </button>
        </div>
      </div>
      <div>
        <div className="q-field">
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
              {stale ? (
                <div style={{ width: 148, height: 148 }} aria-hidden />
              ) : (
                <QrCode
                  value={pairing.qr}
                  label={t("devices.pairing.qrLabel", {
                    machine: pairingMachine?.name ?? t("devices.pairing.thisMachine"),
                  })}
                  size={148}
                />
              )}
            </div>
            <div className="flex-1 min-w-0">
              <div className="q-muted text-xs">{t("devices.pairing.scan")}</div>
              {stale ? (
                <p className="q-muted m-0 mt-1 mb-0.5" role="status" data-pair-stale>
                  {generating ? t("connect.busy.generatingCode") : t("devices.pairing.noCode")}
                </p>
              ) : (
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
                        codeCopyTimer.current = window.setTimeout(
                          () => setCodeCopied(false),
                          1_500,
                        );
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
              )}
              <div className="q-faint" style={{ fontSize: 12, marginBottom: 14 }}>
                {t("devices.pairing.worksOnce", {
                  machine: pairingMachine?.name ?? t("devices.pairing.thisMachine"),
                })}
              </div>
              <PairPermissions
                scopes={scopes}
                grantable={grantable}
                host={pairingMachine?.name ?? t("devices.pairing.thisMachine")}
                onChange={setPicked}
              />
              <div className="flex gap-1.5 mt-3 flex-wrap">
                <button
                  type="button"
                  className="q-btn secondary"
                  disabled={stale}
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
                  <SwapLabel
                    labels={[t("devices.pairing.copyLink"), t("common:copied")]}
                    on={copied}
                  />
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
  const entries = useMemo(() => groupDevices(devices, machines), [devices, machines]);
  return (
    <div className="q-group">
      <h2>
        {t("devices.title")} <span className="q-hm-count q-num">{entries.length}</span>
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
            const previousInstall =
              entry.device.kind === "daemon" &&
              computer === null &&
              machines.some((machine) => machine.id === entry.device.machine_id);
            const revokeId = current && device ? device.id : entry.device.id;
            // Close an open confirmation if a refresh changes what it would remove.
            return (
              <DeviceRow
                key={`${entry.device.id}:${revokeId}:${previousInstall}`}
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
                previousInstall={previousInstall}
                // On the computer itself the row signs this app out and keeps
                // the computer reachable (ADR-096); elsewhere it removes the
                // computer, and the relay takes its app with it.
                onRevoke={() =>
                  revokeDevice(revokeId, previousInstall ? "previous-installation" : "device")
                }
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
