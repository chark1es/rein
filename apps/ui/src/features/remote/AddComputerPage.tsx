import {
  AlertCircleIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  KeyRoundIcon,
  LoaderIcon,
  ScanLineIcon,
} from "lucide-react";
import { type FormEvent, useEffect, useId, useState } from "react";
import { Trans, useTranslation } from "react-i18next";

import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { RefreshButton } from "@/components/common/RefreshButton";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "@/components/ui/collapsible";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import type { MachineSummary } from "@/gen";
import { useNow } from "@/hooks/use-now";
import { DEFAULT_WS_URL } from "@/lib/client/config";
import { machineSeed } from "@/lib/entities";
import { machineEnabled } from "@/lib/host-switch";
import { formatRelativeTime, i18n } from "@/lib/i18n";
import { DEV_CONNECT } from "@/lib/platform/phoneStart";
import {
  CameraDeniedError,
  describeScanError,
  openCameraSettings,
  ScanUnavailableError,
  scanQrCode,
} from "@/lib/platform/scanner";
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
import { remoteErrorText } from "./remoteError";
import {
  activateMachine,
  DEFAULT_CONNECT_URL,
  refresh,
  setConnectUrl,
  signIn,
  signInWithDeviceCode,
  useRemote,
} from "./remoteStore";

/** What `reind` prints a direct LAN/Tailscale pairing with. Not translated. */
const DIRECT_COMMAND = "reind pair --direct";

/**
 * Turns a classified value into the words shown under its field, or acts on
 * it. Resolves an error to show, or null once the value was handed on.
 */
function useSubmit(): (input: AddInput) => Promise<string | null> {
  const { t } = useTranslation("pairing");
  const signedIn = useRemote((state) => state.user !== null);
  return async (input) => {
    if (input.kind === "empty") return null;
    if (input.kind === "invalid") {
      return input.reason === "missingDaemonOrToken"
        ? t("errors.missingDaemonOrToken")
        : t(`add.errors.${input.reason}`);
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
        <button
          type="button"
          className="q-btn ghost q-inline-end q-ac-link"
          disabled={busy !== null}
          onClick={() => setEditing(true)}
        >
          {t("add.connect.change")}
        </button>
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
  state: { active: boolean; connecting: boolean; connection: string; now: number },
): { tone: "on" | "off" | "wait"; text: string } {
  if (!machineEnabled(machine)) return { tone: "off", text: i18n.t("settings:hosts.disabled") };
  const dialing = state.active && state.connection !== "online" && state.connection !== "offline";
  if (state.connecting || dialing) {
    return { tone: "wait", text: i18n.t("settings:hosts.connecting") };
  }
  if (state.active) return { tone: "on", text: i18n.t("pairing:add.connect.inUse") };
  if (machine.online) return { tone: "on", text: i18n.t("settings:hosts.online") };
  const seen = machine.last_seen ? Date.parse(machine.last_seen) : Number.NaN;
  return {
    tone: "off",
    text: Number.isFinite(seen)
      ? `${i18n.t("settings:hosts.offline")} · ${formatRelativeTime(seen, state.now)}`
      : i18n.t("settings:hosts.offline"),
  };
}

function MachineRow({ machine }: { machine: MachineSummary }) {
  // Subscribes the row to language changes; the words come from `i18n.t`.
  useTranslation(["pairing", "settings"]);
  const activeId = useRemote((state) => state.activeMachineId);
  const busy = useRemote((state) => state.busy);
  const connection = useApp((state) => state.connection.status);
  const noComputer = useApp((state) => state.noComputer);
  const now = useNow();
  const active = machine.id === activeId && !noComputer;
  const connecting = busy?.kind === "connecting" && busy.machineId === machine.id;
  const status = machineStatus(machine, { active, connecting, connection, now });
  const pickable = machineEnabled(machine) && machine.online && !active;

  return (
    <button
      type="button"
      className={cn("q-ph-li q-ac-machine", !pickable && !active && "off")}
      aria-current={active ? "true" : undefined}
      disabled={!pickable || busy !== null}
      onClick={() => {
        void activateMachine(machine.id).then((ok) => {
          if (ok) navigate({ kind: "inbox" });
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
      ) : pickable ? (
        <ChevronRightIcon className="q-icon q-ac-chev" strokeWidth={1.5} aria-hidden />
      ) : null}
    </button>
  );
}

/**
 * The account's computers. Nothing is picked for the person, not even the
 * only one: this phone uses a computer once someone taps it (ADR-083).
 */
function MachinePicker() {
  const { t } = useTranslation(["pairing", "settings"]);
  const machines = useRemote((state) => state.machines);
  const user = useRemote((state) => state.user);
  const connectUrl = useRemote((state) => state.connectUrl);
  const error = useRemote((state) => state.error);
  const account = user ? (user.email ?? user.display_name ?? user.id) : "";

  return (
    <>
      {machines.length > 0 ? (
        <div className="q-ph-group">
          {machines.map((machine) => (
            <MachineRow key={machine.id} machine={machine} />
          ))}
        </div>
      ) : (
        <div className="q-ph-group">
          <p className="q-ac-empty">
            <Trans
              t={t}
              i18nKey="settings:hosts.noMachines"
              values={{ command: `reind login --connect ${connectUrl}` }}
              components={{ code: <span className="q-mono" /> }}
            />
          </p>
        </div>
      )}
      {error ? (
        <p className="q-pair-note q-danger" role="alert">
          {remoteErrorText(error)}
        </p>
      ) : null}
      <p className="q-pair-note">{t("add.connect.pickAs", { account })}</p>
    </>
  );
}

function ConnectSection() {
  const { t } = useTranslation(["pairing", "common"]);
  const signedIn = useRemote((state) => state.user !== null);
  const phase = useRemote((state) => state.phase);
  const error = useRemote((state) => state.error);
  return (
    <section className="q-ac-sec" aria-labelledby="add-connect">
      <div className="q-ac-gh">
        <h2 id="add-connect">{t("add.connect.heading")}</h2>
        {signedIn ? <RefreshButton variant="ghost" onRefresh={refresh} /> : null}
      </div>
      {signedIn ? (
        <MachinePicker />
      ) : phase === "loading" ? (
        <LoadingState label={t("add.connect.loading")} bodyClassName="q-ph-group q-ac-signin">
          <Skeleton width="58%" height={12} />
          <Skeleton width="86%" height={10} />
          <Skeleton width="100%" height={44} style={{ marginTop: 6, borderRadius: 8 }} />
        </LoadingState>
      ) : (
        <>
          <SignInCard />
          {error ? (
            <p className="q-pair-note q-danger" role="alert">
              {remoteErrorText(error)}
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

function ScanSection() {
  const { t } = useTranslation(["pairing", "common"]);
  const submit = useSubmit();
  const [scanning, setScanning] = useState(false);
  const [denied, setDenied] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const scan = async () => {
    setScanning(true);
    setDenied(false);
    setError(null);
    try {
      const content = await scanQrCode();
      const input = readAddInput(content);
      setError(
        input.kind === "invalid" && input.reason !== "daemonLinkDevOnly"
          ? t("errors.notPairingLink")
          : await submit(input),
      );
    } catch (failure) {
      if (failure instanceof CameraDeniedError) setDenied(true);
      else if (failure instanceof ScanUnavailableError) setError(t("add.scan.unavailable"));
      else setError(describeScanError(failure));
    } finally {
      setScanning(false);
    }
  };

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
          onClick={() => void scan()}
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
// Link or code
// ---------------------------------------------------------------------------

function PasteSection() {
  const { t } = useTranslation(["pairing", "common"]);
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
        <Trans
          t={t}
          i18nKey="add.paste.help"
          values={{ command: DIRECT_COMMAND }}
          components={{ code: <span className="q-mono" /> }}
        />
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
  const { t } = useTranslation(["pairing", "common"]);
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
 * can. A claimed QR or code goes on to the code check (`/pairing`).
 */
export function AddComputerPage() {
  const { t } = useTranslation(["pairing", "common"]);
  const sasConfirm = useRemote((state) => state.sasConfirm);

  useEffect(() => {
    if (sasConfirm) navigate({ kind: "placeholder", surface: "pairing", path: "/pairing" });
  }, [sasConfirm]);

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
          <ConnectSection />
          <ScanSection />
          <PasteSection />
          {DEV_CONNECT ? <AdvancedSection /> : null}
        </div>
      </div>
    </main>
  );
}
