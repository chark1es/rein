import {
  AlertCircleIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  KeyRoundIcon,
  LoaderIcon,
  ScanLineIcon,
  TerminalSquareIcon,
} from "lucide-react";
import { type FormEvent, type RefObject, useEffect, useId, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Trans, useTranslation } from "react-i18next";

import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { RefreshButton } from "@/components/common/RefreshButton";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "@/components/ui/collapsible";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { ADD_SSH_ROUTE } from "@/features/ssh/routes";
import type { MachineSummary } from "@/gen";
import { useNow } from "@/hooks/use-now";
import { DEFAULT_WS_URL } from "@/lib/client/config";
import { machineSeed } from "@/lib/entities";
import { machineEnabled } from "@/lib/host-switch";
import { formatRelativeTime, i18n } from "@/lib/i18n";
import { useBackLayer } from "@/lib/platform/backStack";
import { isHostedWeb } from "@/lib/platform/hosted";
import { DEV_CONNECT } from "@/lib/platform/phoneStart";
import {
  CameraDeniedError,
  cancelScan,
  describeScanError,
  openCameraSettings,
  ScanCancelledError,
  ScanUnavailableError,
  scannerAvailable,
  scanQrCode,
} from "@/lib/platform/scanner";
import { sshAvailable } from "@/lib/platform/sshShell";
import { navigate, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

import { type AddInput, applyAddInput, readAddInput } from "./addComputer";
import {
  busyText,
  DeviceCodePanel,
  providerLabel,
  relayHost,
  useConnectProviders,
} from "./ConnectSignIn";
import { LinkOfferCard } from "./LinkOfferCard";
import { remoteErrorText } from "./remoteError";
import {
  type CodeCheckRecord,
  continuePairing,
  DEFAULT_CONNECT_URL,
  dropResumePairing,
  machineLink,
  machineVerified,
  parseConnectPairing,
  pendingCodeCheckFor,
  pickMachine,
  refresh,
  returnToCodeCheck,
  type SasConfirm,
  setAsideCodeCheck,
  setConnectUrl,
  signIn,
  signInWithDeviceCode,
  useRemote,
} from "./remoteStore";

/** What `reind` prints a direct LAN/Tailscale pairing with. Not translated. */
const DIRECT_COMMAND = "reind pair --direct";

/** What `reind` prints a rein-connect pairing (QR and code) with. Not translated. */
const PAIR_COMMAND = "reind pair";

/**
 * Turns a classified value into the words shown under its field, or acts on
 * it. Resolves an error to show, or null once the value was handed on.
 */
function useSubmit(): (input: AddInput) => Promise<string | null> {
  const { t } = useTranslation(["pairing", "shell"]);
  const signedIn = useRemote((state) => state.user !== null);
  return async (input) => {
    if (input.kind === "empty") return null;
    if (input.kind === "invalid") {
      if (input.reason === "missingDaemonOrToken") {
        return t("shell:pairingErrors.missingDaemonOrToken");
      }
      // The hosted app never sends anyone to `reind pair --direct` (ADR-098).
      if (input.reason === "daemonLinkDevOnly") {
        return t(
          isHostedWeb()
            ? "shell:pairingLinkErrors.daemonLinkHosted"
            : "shell:pairingLinkErrors.daemonLinkDevOnly",
        );
      }
      if (input.reason === "notPairingLink") {
        return t("shell:pairingLinkErrors.notPairingLink");
      }
      return t("add.errors.notCode");
    }
    // A typed code carries no relay of its own; the claim needs this
    // device's rein-connect session.
    if (input.kind === "code" && !signedIn) return t("add.errors.signInForCode");
    try {
      await applyAddInput(input);
      return null;
    } catch (error) {
      return error instanceof Error ? error.message : String(error);
    }
  };
}

function goBack(): void {
  // Opened from home or Hosts: go back there. Opened by a link with nothing
  // behind it: home.
  if (window.history.state !== null && window.history.length > 1) {
    window.history.back();
    return;
  }
  navigate({ kind: "inbox" });
}

// ---------------------------------------------------------------------------
// Scanning
// ---------------------------------------------------------------------------

type Scan = {
  start: () => Promise<void>;
  scanning: boolean;
  /** The camera preview is up, behind the see-through page. */
  cameraOpen: boolean;
  denied: boolean;
  error: string | null;
};

/**
 * One scanner for the screen: the QR section and an unpaired computer's
 * "Scan QR code" both start it. Closing the camera is not an error.
 */
function useScan(): Scan {
  const { t } = useTranslation(["pairing", "common", "shell"]);
  const submit = useSubmit();
  const [scanning, setScanning] = useState(false);
  const [cameraOpen, setCameraOpen] = useState(false);
  const [denied, setDenied] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Leaving the screen closes a camera left open.
  const open = useRef(false);
  open.current = cameraOpen;
  useEffect(
    () => () => {
      if (open.current) void cancelScan();
    },
    [],
  );

  const start = async () => {
    setScanning(true);
    setDenied(false);
    setError(null);
    try {
      const content = await scanQrCode({ onOpen: () => setCameraOpen(true) });
      setCameraOpen(false);
      const input = readAddInput(content);
      setError(
        input.kind === "invalid" && input.reason !== "daemonLinkDevOnly"
          ? t("shell:pairingErrors.notPairingLink")
          : await submit(input),
      );
    } catch (failure) {
      if (failure instanceof ScanCancelledError) setError(null);
      else if (failure instanceof CameraDeniedError) setDenied(true);
      else if (failure instanceof ScanUnavailableError) setError(t("add.scan.unavailable"));
      else setError(describeScanError(failure));
    } finally {
      setCameraOpen(false);
      setScanning(false);
    }
  };

  return { start, scanning, cameraOpen, denied, error };
}

/**
 * Drawn over the camera while it runs: the page goes see-through (the
 * preview is behind the webview), leaving a frame to aim with and a way out.
 */
function ScanOverlay() {
  const { t } = useTranslation(["pairing", "common", "shell"]);
  const titleId = useId();
  const cancelRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    const root = document.documentElement;
    root.classList.add("q-scanning");
    cancelRef.current?.focus();
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") void cancelScan();
    };
    window.addEventListener("keydown", onKey);
    return () => {
      root.classList.remove("q-scanning");
      window.removeEventListener("keydown", onKey);
    };
  }, []);
  useBackLayer(true, () => void cancelScan());

  return createPortal(
    <div className="q-scan" role="dialog" aria-modal="true" aria-labelledby={titleId}>
      <div className="q-scan-frame" aria-hidden />
      <p id={titleId} className="q-scan-hint">
        {t("add.scan.aim")}
      </p>
      <button
        ref={cancelRef}
        type="button"
        className="q-btn lg q-scan-cancel"
        onClick={() => void cancelScan()}
      >
        {t("common:cancel")}
      </button>
    </div>,
    document.body,
  );
}

// ---------------------------------------------------------------------------
// rein-connect
// ---------------------------------------------------------------------------

function ServerRow() {
  const { t } = useTranslation(["pairing", "settings", "common"]);
  const connectUrl = useRemote((state) => state.connectUrl);
  const busy = useRemote((state) => state.busy);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(connectUrl);
  const fieldId = useId();
  useEffect(() => setDraft(connectUrl), [connectUrl]);

  const use = () => {
    // `demo.example.com` starts the demo for app review (ADR-069).
    setConnectUrl(draft.trim() || DEFAULT_CONNECT_URL);
    setEditing(false);
  };

  if (!editing) {
    return (
      <div className="q-ph-li q-ac-server">
        <span className="grow">{t("add.connect.server")}</span>
        <span className="q-ac-server-url">{relayHost(connectUrl)}</span>
        {/* The hosted app signs in only to the relay that serves it (ADR-098). */}
        {isHostedWeb() ? null : (
          <button
            type="button"
            className="q-btn ghost q-inline-end q-ac-link"
            disabled={busy !== null}
            onClick={() => setEditing(true)}
          >
            {t("add.connect.change")}
          </button>
        )}
      </div>
    );
  }
  return (
    <form
      className="q-ph-li q-ac-server editing"
      onSubmit={(event) => {
        event.preventDefault();
        use();
      }}
    >
      <label className="sr-only" htmlFor={fieldId}>
        {t("settings:connect.urlLabel")}
      </label>
      <input
        id={fieldId}
        className="q-ac-input q-mono"
        value={draft}
        inputMode="url"
        autoCapitalize="none"
        autoComplete="off"
        autoCorrect="off"
        spellCheck={false}
        // biome-ignore lint/a11y/noAutofocus: the person just asked to edit this field
        autoFocus
        onChange={(event) => setDraft(event.target.value)}
      />
      <button
        type="button"
        className="q-btn ghost q-ac-link"
        onClick={() => {
          setDraft(connectUrl);
          setEditing(false);
        }}
      >
        {t("common:cancel")}
      </button>
      <button type="submit" className="q-btn secondary sm" disabled={!draft.trim()}>
        {t("settings:connect.use")}
      </button>
    </form>
  );
}

function SignInCard() {
  const { t } = useTranslation(["pairing", "settings", "common"]);
  const phase = useRemote((state) => state.phase);
  const connectUrl = useRemote((state) => state.connectUrl);
  const busy = useRemote((state) => state.busy);
  const login = useRemote((state) => state.login);
  const { providers, providersError, probing, retry } = useConnectProviders(connectUrl);
  const primary = providers[0];
  const signingIn = phase === "signing_in" || busy !== null;

  if (login) {
    return (
      <div className="q-ph-group q-ac-devcode">
        <DeviceCodePanel login={login} busy={busy} />
      </div>
    );
  }

  return (
    <div className="q-ph-group">
      <div className="q-ac-signin">
        <div className="q-ac-signin-title">{t("add.connect.signInTitle")}</div>
        <p className="q-ac-signin-body">{t("add.connect.signInBody")}</p>
        {providersError ? (
          <div className="q-ac-alert" role="alert">
            <AlertCircleIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            <span className="grow">
              <Trans
                t={t}
                i18nKey="settings:connect.unreachable"
                values={{ host: relayHost(connectUrl) }}
                components={{ b: <b /> }}
              />
            </span>
            <button type="button" className="q-btn secondary sm" disabled={probing} onClick={retry}>
              {probing ? t("settings:connect.retrying") : t("common:retry")}
            </button>
          </div>
        ) : null}
        <button
          type="button"
          className="q-btn primary lg q-ac-wide"
          disabled={!primary || signingIn}
          onClick={() => (primary ? void signIn(primary.id) : undefined)}
        >
          {signingIn ? (
            <LoaderIcon className="q-icon q-spin" strokeWidth={1.5} aria-hidden />
          ) : (
            <KeyRoundIcon className="q-icon" strokeWidth={1.5} aria-hidden />
          )}
          {primary
            ? t("settings:connect.signInWith", { provider: providerLabel(primary) })
            : t("settings:connect.signIn")}
        </button>
        {probing && !primary ? (
          <LoadingState label={t("settings:connect.checkingProviders")} className="q-ac-probe">
            <Skeleton width={160} height={9} />
          </LoadingState>
        ) : null}
        {busy ? (
          <p className="q-ac-busy" role="status">
            {busyText(busy)}
          </p>
        ) : null}
        {primary?.device_grant ? (
          <button
            type="button"
            className="q-btn ghost q-ac-link q-ac-other"
            disabled={signingIn}
            onClick={() => void signInWithDeviceCode(primary.id)}
          >
            {t("settings:connect.otherDevice")}
          </button>
        ) : null}
      </div>
      <ServerRow />
    </div>
  );
}

/** A machine's line under its name, in the settings page's words. */
function machineStatus(
  machine: MachineSummary,
  state: {
    active: boolean;
    connecting: boolean;
    connection: string;
    now: number;
    paired: boolean;
    /** An open code check with it (`pendingCodeCheckFor`). */
    codeCheck: boolean;
    /** Linked, but this device never compared its code (`machineVerified`). */
    unverified: boolean;
  },
): { tone: "on" | "off" | "wait"; text: string } {
  if (!machineEnabled(machine)) return { tone: "off", text: i18n.t("settings:hosts.disabled") };
  if ((state.codeCheck || state.unverified) && !state.active) {
    return { tone: "wait", text: i18n.t("pairing:add.connect.codeNotCompared") };
  }
  if (!state.paired) {
    const key = isHostedWeb() ? "notPairedWeb" : "notPaired";
    return { tone: "off", text: i18n.t(`pairing:add.connect.${key}`) };
  }
  // `degraded` is still reaching it, the way the relay fallback does.
  const dialing =
    state.active && (state.connection === "connecting" || state.connection === "degraded");
  if (state.connecting || dialing) {
    return { tone: "wait", text: i18n.t("settings:hosts.connecting") };
  }
  if (state.active) {
    // In use is a choice, not a connection: it is green only while connected.
    if (state.connection === "online") {
      return { tone: "on", text: i18n.t("pairing:add.connect.inUse") };
    }
    return {
      tone: "off",
      text: `${i18n.t("pairing:add.connect.inUse")} · ${i18n.t("settings:hosts.offline")}`,
    };
  }
  if (machine.online) return { tone: "on", text: i18n.t("settings:hosts.online") };
  const seen = machine.last_seen ? Date.parse(machine.last_seen) : Number.NaN;
  return {
    tone: "off",
    text: Number.isFinite(seen)
      ? `${i18n.t("settings:hosts.offline")} · ${formatRelativeTime(seen, state.now)}`
      : i18n.t("settings:hosts.offline"),
  };
}

/**
 * Why a computer cannot be picked yet; Add a computer shows the way into
 * pairing. `pairAgain`: this device is linked to it but never compared its
 * code (`verified.ts`), and no check with it is open here.
 */
type PairReason = "unpaired" | "unconfirmed" | "pairAgain";

function MachineRow({
  machine,
  onUnpaired,
}: {
  machine: MachineSummary;
  /** Tapping a computer this phone is not (known to be) paired with explains how to pair. */
  onUnpaired: (machine: MachineSummary, reason: PairReason) => void;
}) {
  // Subscribes the row to language changes; the words come from `i18n.t`.
  useTranslation(["pairing", "settings"]);
  const activeId = useRemote((state) => state.activeMachineId);
  const busy = useRemote((state) => state.busy);
  // The relay only opens a session to a computer this device is linked to.
  // An unknown link is checked again when tapped, never assumed. The computer
  // in use was confirmed linked when it was picked, so a cached linked list
  // that lacks it (not re-read yet) does not call it unpaired.
  const paired = useRemote(
    (state) =>
      state.activeMachineId === machine.id || machineLink(state, machine.id) !== "unlinked",
  );
  // The same answers the pick asks: an open code check, then the allowlist.
  const codeCheck = useRemote((state) => pendingCodeCheckFor(state, machine.id) !== null);
  // A computer the account vouches for (ADR-097) has no code to compare.
  const unverified = useRemote(
    (state) =>
      machine.account_trusted !== true &&
      machineLink(state, machine.id) === "linked" &&
      machineVerified(state, machine.id) === "no",
  );
  const connection = useApp((state) => state.connection.status);
  const noComputer = useApp((state) => state.noComputer);
  const now = useNow();
  const active = machine.id === activeId && !noComputer;
  const connecting = busy?.kind === "connecting" && busy.machineId === machine.id;
  const status = machineStatus(machine, {
    active,
    connecting,
    connection,
    now,
    paired,
    codeCheck,
    unverified,
  });
  // An offline one can still be picked: rein-connect's presence can lag, and
  // the computer may answer on its LAN or tailnet address. Home's connection
  // line says if it does not.
  const enabled = machineEnabled(machine);
  // A computer with a code to compare is tapped to compare it, never used.
  const pickable = enabled && (paired || codeCheck) && !active;
  const tappable = pickable || (enabled && !paired);

  return (
    <button
      type="button"
      className={cn("q-ph-li q-ac-machine", (!pickable || !machine.online) && !active && "off")}
      aria-current={active ? "true" : undefined}
      disabled={!tappable || busy !== null}
      onClick={() => {
        if (!paired && !codeCheck) {
          onUnpaired(machine, "unpaired");
          return;
        }
        void pickMachine(machine.id, { quiet: true }).then((outcome) => {
          if (outcome === "connected") navigate({ kind: "inbox" }, { replace: true });
          else if (outcome === "unpaired" || outcome === "unconfirmed" || outcome === "pairAgain")
            onUnpaired(machine, outcome);
        });
      }}
    >
      <EntityAvatar seed={machineSeed(machine.id)} kind="machine" label={machine.name} size={28} />
      <span className="grow">
        <span className="q-ac-machine-name">{machine.name}</span>
        <span className="s q-ac-sub">
          <span
            className={cn("q-dot", status.tone === "on" ? "on" : status.tone === "off" && "off")}
            aria-hidden
          />
          {status.text}
        </span>
      </span>
      {connecting ? (
        <LoaderIcon className="q-icon q-spin q-ac-chev" strokeWidth={1.5} aria-hidden />
      ) : tappable ? (
        <ChevronRightIcon className="q-icon q-ac-chev" strokeWidth={1.5} aria-hidden />
      ) : null}
    </button>
  );
}

/**
 * The account's computers. Nothing is picked for the person, not even the
 * only one: this phone uses a computer once someone taps it (ADR-083).
 */
function MachinePicker({
  scan,
  pasteRef,
}: {
  scan: Scan;
  pasteRef: RefObject<HTMLInputElement | null>;
}) {
  const { t } = useTranslation(["pairing", "settings"]);
  const machines = useRemote((state) => state.machines);
  const user = useRemote((state) => state.user);
  const connectUrl = useRemote((state) => state.connectUrl);
  const error = useRemote((state) => state.error);
  const account = user ? (user.email ?? user.display_name ?? user.id) : "";
  const [unpaired, setUnpaired] = useState<{
    machine: MachineSummary;
    reason: PairReason;
  } | null>(null);

  return (
    <>
      {machines.length > 0 ? (
        <div className="q-ph-group">
          {machines.map((machine) => (
            <MachineRow
              key={machine.id}
              machine={machine}
              onUnpaired={(next, reason) => setUnpaired({ machine: next, reason })}
            />
          ))}
        </div>
      ) : (
        <div className="q-ph-group">
          <p className="q-ac-empty">
            {isHostedWeb() ? (
              // Computers signed in to this account appear by themselves
              // (ADR-097); the downloads are the website's, at `/` (ADR-098).
              <Trans
                t={t}
                i18nKey="add.connect.noMachinesWeb"
                components={{
                  // biome-ignore lint/a11y/useAnchorContent: Trans fills in the link text
                  a: <a href="/#download" target="_blank" rel="noopener noreferrer" />,
                }}
              />
            ) : (
              <Trans
                t={t}
                i18nKey="settings:hosts.noMachines"
                values={{ command: `reind login --connect ${connectUrl}` }}
                components={{ code: <span className="q-mono" /> }}
              />
            )}
          </p>
        </div>
      )}
      {unpaired ? (
        <PairFirst
          machine={unpaired.machine}
          reason={unpaired.reason}
          scan={scan}
          onType={() => pasteRef.current?.focus()}
          onClose={() => setUnpaired(null)}
        />
      ) : null}
      {error ? (
        <p className="q-pair-note q-danger" role="alert">
          {remoteErrorText(error)}
        </p>
      ) : null}
      <p className="q-pair-note">
        {t(isHostedWeb() ? "add.connect.pickAsWeb" : "add.connect.pickAs", { account })}
      </p>
    </>
  );
}

/**
 * A computer on the account that this phone was never paired with. The relay
 * would refuse the session, so the way in is a pairing made on that computer:
 * its QR code or its code, then the code check and the host's approval. A
 * computer this device is linked to but never compared a code with
 * (`pairAgain`) takes the same way: its code is compared before it is used.
 */
function PairFirst({
  machine,
  reason,
  scan,
  onType,
  onClose,
}: {
  machine: MachineSummary;
  /**
   * `unconfirmed`: the link could not be checked, so pairing is offered with a
   * retry. `pairAgain`: linked, but its code was never compared here.
   */
  reason: PairReason;
  scan: Scan;
  onType: () => void;
  onClose: () => void;
}) {
  const { t } = useTranslation(["pairing", "common", "sidebar", "settings"]);
  const titleId = useId();
  const busy = useRemote((state) => state.busy);
  const [retrying, setRetrying] = useState(false);
  // Where the desktop app makes a pairing code, in the app's own words, so
  // the path matches what the person sees there.
  const pairingPath = [
    t("sidebar:footer.settings"),
    t("sidebar:settingsNav.sections.hosts"),
    t("settings:hosts.pairThroughRelay"),
  ].join(" → ");
  const retry = async () => {
    setRetrying(true);
    const outcome = await pickMachine(machine.id, { quiet: true });
    setRetrying(false);
    if (outcome === "connected") {
      onClose();
      navigate({ kind: "inbox" }, { replace: true });
    }
  };
  return (
    <section className="q-ac-note" role="status" aria-labelledby={titleId}>
      <div className="q-ac-note-head">
        <h3 id={titleId}>
          {reason === "unconfirmed"
            ? t("add.connect.unconfirmedTitle", { name: machine.name })
            : reason === "pairAgain"
              ? t("add.connect.pairAgainTitle", { name: machine.name })
              : t("add.connect.pairFirstTitle", { name: machine.name })}
        </h3>
        <button type="button" className="q-btn ghost q-ac-link" onClick={onClose}>
          {t("add.connect.pairFirstClose")}
        </button>
      </div>
      <p className="q-ac-note-body">
        <Trans
          t={t}
          i18nKey={`${
            reason === "unconfirmed"
              ? "add.connect.unconfirmedBody"
              : reason === "pairAgain"
                ? "add.connect.pairAgainBody"
                : "add.connect.pairFirstBody"
            // A browser has no scanner and is not a phone (ADR-098).
          }${isHostedWeb() ? "Web" : ""}`}
          values={{ name: machine.name, command: PAIR_COMMAND, path: pairingPath }}
          components={{ code: <span className="q-mono" /> }}
        />
      </p>
      <div className="q-ac-note-acts">
        {scannerAvailable() ? (
          <button
            type="button"
            className="q-btn primary"
            disabled={scan.scanning}
            onClick={() => void scan.start()}
          >
            <ScanLineIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("add.connect.pairFirstScan")}
          </button>
        ) : null}
        <button type="button" className="q-btn secondary" onClick={onType}>
          <KeyRoundIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("add.connect.pairFirstType")}
        </button>
        {reason === "unconfirmed" ? (
          <button
            type="button"
            className="q-btn ghost"
            disabled={retrying || busy !== null}
            onClick={() => void retry()}
          >
            {t("common:retry")}
          </button>
        ) : null}
      </div>
    </section>
  );
}

/**
 * Code checks left before they were finished: the one on screen (Back from
 * `/pairing`), and every other one this page load showed and kept
 * (`codeChecks`). "Not now" stops offering one here; its computer still
 * cannot be used before its code is compared (`verified.ts`), and its row
 * says so. Once confirmed, a check waits for the host and can only be
 * returned to.
 */
function CodeCheckNotes() {
  const shown = useRemote((state) => state.sasConfirm);
  const codeChecks = useRemote((state) => state.codeChecks);
  const offered = Object.values(codeChecks).filter(
    (record) => !record.setAside && record.active.machineId !== shown?.active.machineId,
  );
  return (
    <>
      {shown ? <CodeCheckNote pending={shown} /> : null}
      {offered.map((record) => (
        <KeptCheckNote key={record.active.machineId} record={record} />
      ))}
    </>
  );
}

/** A kept code check's note: open it again, or set it aside. */
function KeptCheckNote({ record }: { record: CodeCheckRecord }) {
  const { t } = useTranslation(["pairing", "common", "shell"]);
  const machineId = record.active.machineId;
  // A check kept for another device key or relay cannot be shown again.
  const resumable = useRemote((state) => pendingCodeCheckFor(state, machineId) !== null);
  const titleId = useId();
  const name = record.active.machineName;
  if (!resumable) return null;
  return (
    <section className="q-ac-note lead" aria-labelledby={titleId}>
      <div className="q-ac-note-head">
        <h3 id={titleId}>{t("add.check.title", { name })}</h3>
      </div>
      <p className="q-ac-note-body">{t("add.check.body", { name })}</p>
      <div className="q-ac-note-acts">
        <button
          type="button"
          className="q-btn primary"
          onClick={() => returnToCodeCheck(machineId)}
        >
          {t("add.check.open")}
        </button>
        <button type="button" className="q-btn ghost" onClick={() => setAsideCodeCheck(machineId)}>
          {t("add.check.setAside")}
        </button>
      </div>
    </section>
  );
}

/** The code check on screen, left before it was finished. */
function CodeCheckNote({ pending }: { pending: SasConfirm }) {
  const { t } = useTranslation(["pairing", "common", "shell"]);
  const titleId = useId();
  const name = pending.machineName;
  return (
    <section className="q-ac-note lead" aria-labelledby={titleId}>
      <div className="q-ac-note-head">
        <h3 id={titleId}>
          {pending.waiting ? t("add.check.waitingTitle", { name }) : t("add.check.title", { name })}
        </h3>
      </div>
      <p className="q-ac-note-body">
        {pending.waiting
          ? t(isHostedWeb() ? "add.check.waitingBodyWeb" : "add.check.waitingBody", { name })
          : t("add.check.body", { name })}
      </p>
      <div className="q-ac-note-acts">
        <button
          type="button"
          className="q-btn primary"
          onClick={() => returnToCodeCheck(pending.active.machineId)}
        >
          {t("add.check.open")}
        </button>
        {pending.waiting ? null : (
          <button
            type="button"
            className="q-btn ghost"
            onClick={() => setAsideCodeCheck(pending.active.machineId)}
          >
            {t("add.check.setAside")}
          </button>
        )}
      </div>
    </section>
  );
}

/**
 * A rein-connect pairing link opened while signed out. Signed in now, the
 * claim goes on from here: the claim screen, then the code check.
 */
function ResumePairing({ raw }: { raw: string }) {
  const { t } = useTranslation(["pairing", "common", "shell"]);
  const machines = useRemote((state) => state.machines);
  const payload = parseConnectPairing(raw);
  const name = payload
    ? (machines.find((machine) => machine.id === payload.machineId)?.name ?? null)
    : null;
  const titleId = useId();
  return (
    <section className="q-ac-note lead" aria-labelledby={titleId}>
      <div className="q-ac-note-head">
        <h3 id={titleId}>{name ? t("add.resume.titleNamed", { name }) : t("add.resume.title")}</h3>
      </div>
      <p className="q-ac-note-body">{t("add.resume.body")}</p>
      <div className="q-ac-note-acts">
        <button type="button" className="q-btn primary" onClick={continuePairing}>
          {t("add.resume.continue")}
        </button>
        <button type="button" className="q-btn ghost" onClick={dropResumePairing}>
          {t("add.resume.dismiss")}
        </button>
      </div>
    </section>
  );
}

function ConnectSection({
  scan,
  pasteRef,
}: {
  scan: Scan;
  pasteRef: RefObject<HTMLInputElement | null>;
}) {
  const { t } = useTranslation(["pairing", "common", "shell"]);
  const signedIn = useRemote((state) => state.user !== null);
  const phase = useRemote((state) => state.phase);
  const error = useRemote((state) => state.error);
  const resume = useRemote((state) => state.resumePairing);
  return (
    <section className="q-ac-sec" aria-labelledby="add-connect">
      <div className="q-ac-gh">
        <h2 id="add-connect">{t("add.connect.heading")}</h2>
        {signedIn ? <RefreshButton onRefresh={refresh} /> : null}
      </div>
      <CodeCheckNotes />
      {signedIn && resume ? <ResumePairing raw={resume} /> : null}
      {signedIn ? (
        <MachinePicker scan={scan} pasteRef={pasteRef} />
      ) : phase === "loading" ? (
        <LoadingState label={t("add.connect.loading")} bodyClassName="q-ph-group q-ac-signin">
          <Skeleton width="58%" height={12} />
          <Skeleton width="86%" height={10} />
          <Skeleton width="100%" height={44} style={{ marginTop: 6, borderRadius: 8 }} />
        </LoadingState>
      ) : (
        <>
          <SignInCard />
          {/* A sign-in that failed (denied, expired, unreachable) says so even
              with a link kept; only "scan it again" is replaced, since the
              link is kept and scanning again would be the wrong advice. */}
          {error && !(resume && error.kind === "signInToScan") ? (
            <p className="q-pair-note q-danger" role="alert">
              {remoteErrorText(error)}
            </p>
          ) : null}
          {resume ? (
            <p className="q-pair-note" role="status">
              {t("add.resume.signedOut")}
            </p>
          ) : null}
        </>
      )}
    </section>
  );
}

// ---------------------------------------------------------------------------
// QR code
// ---------------------------------------------------------------------------

function ScanSection({ scan }: { scan: Scan }) {
  const { t } = useTranslation(["pairing", "common", "shell"]);
  const { scanning, denied, error } = scan;

  return (
    <section className="q-ac-sec" aria-labelledby="add-scan">
      <div className="q-ac-gh">
        <h2 id="add-scan">{t("add.scan.heading")}</h2>
      </div>
      <div className="q-ph-group">
        <button
          type="button"
          className="q-ph-li q-ac-row"
          disabled={scanning}
          onClick={() => void scan.start()}
        >
          <span className="q-ac-glyph" aria-hidden>
            {scanning ? (
              <LoaderIcon className="q-icon s20 q-spin" strokeWidth={1.5} />
            ) : (
              <ScanLineIcon className="q-icon s20" strokeWidth={1.5} />
            )}
          </span>
          <span className="grow">
            {t("add.scan.action")}
            <span className="s block">
              <Trans
                t={t}
                i18nKey="add.scan.hint"
                values={{ command: DIRECT_COMMAND }}
                components={{ code: <span className="q-mono" /> }}
              />
            </span>
          </span>
          <ChevronRightIcon className="q-icon q-ac-chev" strokeWidth={1.5} aria-hidden />
        </button>
      </div>
      {denied ? (
        <div className="q-ac-alert q-ac-alert-block" role="alert">
          <span className="grow">
            <b>{t("add.scan.deniedTitle")}</b>
            <span className="block">{t("add.scan.deniedBody")}</span>
          </span>
          <button
            type="button"
            className="q-btn secondary sm"
            onClick={() => void openCameraSettings()}
          >
            {t("add.scan.openSettings")}
          </button>
        </div>
      ) : null}
      {error ? (
        <p className="q-pair-note q-danger" role="alert">
          {error}
        </p>
      ) : null}
    </section>
  );
}

// ---------------------------------------------------------------------------
// Over SSH (desktop only, ADR-142)
// ---------------------------------------------------------------------------

function SshSection() {
  const { t } = useTranslation(["pairing"]);
  return (
    <section className="q-ac-sec" aria-labelledby="add-ssh">
      <div className="q-ac-gh">
        <h2 id="add-ssh">{t("add.ssh.heading")}</h2>
      </div>
      <div className="q-ph-group">
        <button type="button" className="q-ph-li q-ac-row" onClick={() => navigate(ADD_SSH_ROUTE)}>
          <span className="q-ac-glyph" aria-hidden>
            <TerminalSquareIcon className="q-icon s20" strokeWidth={1.5} />
          </span>
          <span className="grow">
            {t("add.ssh.action")}
            <span className="s block">{t("add.ssh.hint")}</span>
          </span>
          <ChevronRightIcon className="q-icon q-ac-chev" strokeWidth={1.5} aria-hidden />
        </button>
      </div>
    </section>
  );
}

// ---------------------------------------------------------------------------
// Link or code
// ---------------------------------------------------------------------------

function PasteSection({ inputRef }: { inputRef: RefObject<HTMLInputElement | null> }) {
  const { t } = useTranslation(["pairing", "common", "shell"]);
  const submit = useSubmit();
  const busy = useRemote((state) => state.busy);
  const [value, setValue] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [sending, setSending] = useState(false);
  const fieldId = useId();
  const errorId = useId();
  const ready = value.trim().length > 0;

  const onSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (!ready || sending) return;
    setSending(true);
    setError(await submit(readAddInput(value)));
    setSending(false);
  };

  return (
    <section className="q-ac-sec" aria-labelledby="add-paste">
      <div className="q-ac-gh">
        <h2 id="add-paste">{t("add.paste.heading")}</h2>
      </div>
      <form className="q-ph-group q-ac-paste" onSubmit={(event) => void onSubmit(event)}>
        <label className="sr-only" htmlFor={fieldId}>
          {t("add.paste.label")}
        </label>
        <input
          ref={inputRef}
          id={fieldId}
          className="q-ac-input"
          value={value}
          placeholder={t("add.paste.placeholder")}
          autoCapitalize="none"
          autoComplete="off"
          autoCorrect="off"
          spellCheck={false}
          aria-invalid={error ? true : undefined}
          aria-describedby={error ? errorId : undefined}
          onChange={(event) => {
            setValue(event.target.value);
            setError(null);
          }}
        />
        <button
          type="submit"
          className={cn("q-btn sm", ready ? "primary" : "secondary")}
          disabled={!ready || sending || busy !== null}
        >
          {sending || busy?.kind === "claimingPairing" ? (
            <LoaderIcon className="q-icon s14 q-spin" strokeWidth={1.5} aria-hidden />
          ) : null}
          {t("add.paste.submit")}
        </button>
      </form>
      {error ? (
        <p id={errorId} className="q-pair-note q-danger" role="alert">
          {error}
        </p>
      ) : null}
      <p className="q-pair-note">
        {isHostedWeb() ? (
          // The hosted app's `connect-src 'self' wss:` blocks the `ws://`
          // socket a `reind pair --direct` link offers (ADR-098).
          t("add.paste.helpHosted")
        ) : (
          <Trans
            t={t}
            i18nKey="add.paste.help"
            values={{ command: DIRECT_COMMAND }}
            components={{ code: <span className="q-mono" /> }}
          />
        )}
      </p>
      <p className="q-pair-note">{t("add.paste.routes")}</p>
    </section>
  );
}

// ---------------------------------------------------------------------------
// Connect by URL (debug builds only)
// ---------------------------------------------------------------------------

/**
 * The daemon URL and access token form. Debug builds only: `DEV_CONNECT` is a
 * build-time constant, so a release bundle does not contain this screen.
 */
function AdvancedSection() {
  const { t } = useTranslation(["pairing", "common", "shell"]);
  const [daemon, setDaemon] = useState(DEFAULT_WS_URL);
  const [token, setToken] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const daemonId = useId();
  const tokenId = useId();

  const onSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (saving) return;
    setSaving(true);
    setError(null);
    try {
      await applyAddInput({ kind: "daemon", daemon, token: token.trim() });
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Collapsible className="q-ac-sec q-ac-adv">
      <CollapsibleTrigger className="q-ac-adv-trigger">
        {t("add.advanced.title")}
        <span className="q-ac-adv-tag">{t("add.advanced.tag")}</span>
      </CollapsibleTrigger>
      <CollapsiblePanel>
        <form className="q-ph-group q-ac-adv-form" onSubmit={(event) => void onSubmit(event)}>
          <label className="q-ac-field" htmlFor={daemonId}>
            {t("add.advanced.daemonUrl")}
          </label>
          <input
            id={daemonId}
            className="q-ac-input q-ac-boxed q-mono"
            value={daemon}
            inputMode="url"
            autoCapitalize="none"
            autoComplete="off"
            autoCorrect="off"
            spellCheck={false}
            onChange={(event) => setDaemon(event.target.value)}
          />
          <label className="q-ac-field" htmlFor={tokenId}>
            {t("add.advanced.accessToken")}
          </label>
          <input
            id={tokenId}
            type="password"
            className="q-ac-input q-ac-boxed q-mono"
            value={token}
            placeholder={t("add.advanced.tokenPlaceholder")}
            autoCapitalize="none"
            autoComplete="off"
            spellCheck={false}
            onChange={(event) => setToken(event.target.value)}
          />
          <button
            type="submit"
            className="q-btn secondary lg q-ac-wide"
            disabled={saving || !daemon.trim() || !token.trim()}
          >
            {saving ? t("add.advanced.saving") : t("add.advanced.connect")}
          </button>
        </form>
        {error ? (
          <p className="q-pair-note q-danger" role="alert">
            {error}
          </p>
        ) : null}
        <p className="q-pair-note">
          <Trans
            t={t}
            i18nKey="add.advanced.hint"
            values={{
              script: "scripts/mobile-android.sh run",
              reverse: "adb reverse tcp:47800 tcp:47800",
            }}
            components={{ code: <span className="q-mono" /> }}
          />
        </p>
      </CollapsiblePanel>
    </Collapsible>
  );
}

// ---------------------------------------------------------------------------
// The screen
// ---------------------------------------------------------------------------

/**
 * Add a computer (ADR-083), after T3 Code's Add environment screen: home's
 * empty state and Settings → Hosts open it. rein-connect comes first, then a
 * QR, then a pasted link or typed code; Tailscale is not a separate choice,
 * because rein reaches a computer over its LAN or tailnet address whenever it
 * can. A claimed QR or code goes on to the code check (`/pairing`): the claim
 * opens it once (`openCodeCheck`), and this screen never redirects there on
 * its own, so Back from the code check stays here.
 */
export function AddComputerPage() {
  const { t } = useTranslation(["pairing", "common", "shell"]);
  const scan = useScan();
  const pasteRef = useRef<HTMLInputElement>(null);

  return (
    <main className="q-main q-ac" aria-labelledby="add-title">
      <div className="q-ph-nav">
        <button type="button" className="navbtn" onClick={goBack}>
          <ChevronLeftIcon className="q-icon s22 -ms-1" strokeWidth={1.5} aria-hidden />
          {t("add.back")}
        </button>
        <h1 id="add-title" className="ttl">
          {t("add.title")}
        </h1>
        <span />
      </div>
      <div className="q-ph-body">
        <div className="q-ac-body">
          <LinkOfferCard />
          <ConnectSection scan={scan} pasteRef={pasteRef} />
          {sshAvailable() ? <SshSection /> : null}
          {scannerAvailable() ? <ScanSection scan={scan} /> : null}
          <PasteSection inputRef={pasteRef} />
          {DEV_CONNECT ? <AdvancedSection /> : null}
        </div>
      </div>
      {scan.cameraOpen ? <ScanOverlay /> : null}
    </main>
  );
}
