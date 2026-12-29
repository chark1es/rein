import {
  AlertCircleIcon,
  CheckIcon,
  CopyIcon,
  ExternalLinkIcon,
  KeyRoundIcon,
  LogOutIcon,
  SmartphoneIcon,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { BusyIcon } from "@/components/common/BusyIcon";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "@/components/ui/collapsible";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import type { ProviderInfo } from "@/gen";
import { useNow } from "@/hooks/use-now";
import { rememberNeighbours } from "@/lib/focus";
import { i18n } from "@/lib/i18n";
import { isHostedWeb } from "@/lib/platform/hosted";
import { isImeKey } from "@/lib/softwareKeyboard";
import { QrCode } from "./QrCode";
import { remoteErrorText } from "./remoteError";
import {
  cancelLogin,
  connectProviders,
  DEFAULT_CONNECT_URL,
  type DeviceCodeLogin,
  type RemoteBusy,
  setConnectUrl,
  shellKind,
  signIn,
  signInWithDeviceCode,
  useRemote,
} from "./remoteStore";

export function relayHost(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}

/** The store's current step, in the reader's language. */
export function busyText(busy: RemoteBusy): string {
  return busy.kind === "connecting"
    ? i18n.t("settings:connect.busy.connecting", { name: busy.machineName })
    : i18n.t(`settings:connect.busy.${busy.kind}`);
}

export function providerLabel(provider: ProviderInfo): string {
  return provider.display_name || provider.id;
}

/**
 * The relay's sign-in providers, probed when the relay changes and again on
 * `retry`. An unreachable relay leaves the list empty with its error.
 */
export function useConnectProviders(connectUrl: string): {
  providers: ProviderInfo[];
  providersError: string | null;
  probing: boolean;
  retry: () => void;
} {
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [providersError, setProvidersError] = useState<string | null>(null);
  const [probing, setProbing] = useState(false);
  const [attempt, setAttempt] = useState(0);

  // `attempt` is not read in the effect: bumping it re-probes on Retry.
  // biome-ignore lint/correctness/useExhaustiveDependencies: attempt only re-runs the probe
  useEffect(() => {
    let cancelled = false;
    setProbing(true);
    setProvidersError(null);
    connectProviders(connectUrl)
      .then((list) => {
        if (!cancelled) setProviders(list);
      })
      .catch((failure: unknown) => {
        if (!cancelled) {
          setProviders([]);
          setProvidersError(failure instanceof Error ? failure.message : String(failure));
        }
      })
      .finally(() => {
        if (!cancelled) setProbing(false);
      });
    return () => {
      cancelled = true;
    };
  }, [connectUrl, attempt]);

  return { providers, providersError, probing, retry: () => setAttempt((count) => count + 1) };
}

/**
 * Connect sign-in: choose a deployment, then use OIDC or a device code.
 *
 * The browser redirect and the apps' `rein://callback` deep link both
 * resolve back into `remoteStore`, so this form never handles a token.
 */
export function ConnectSignIn() {
  const { t } = useTranslation(["settings", "common"]);
  const phase = useRemote((state) => state.phase);
  const connectUrl = useRemote((state) => state.connectUrl);
  const busy = useRemote((state) => state.busy);
  const error = useRemote((state) => state.error);
  const login = useRemote((state) => state.login);
  const [draftUrl, setDraftUrl] = useState(connectUrl);
  const { providers, providersError, probing, retry } = useConnectProviders(connectUrl);

  useEffect(() => setDraftUrl(connectUrl), [connectUrl]);

  const primary = providers[0];
  const signInLabel = primary
    ? t("connect.signInWith", { provider: providerLabel(primary) })
    : t("connect.signIn");
  const signingIn = phase === "signing_in" || busy !== null;

  return (
    <div className="q-group">
      <h2>rein-connect</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("account.relay")}</div>
          <div className="s">{t("connect.relayHint")}</div>
        </div>
        {isHostedWeb() ? (
          // The hosted app signs in only to the relay that serves it (ADR-098).
          <div className="ctl">
            <span className="q-mono" style={{ fontSize: 12 }}>
              {relayHost(connectUrl)}
            </span>
          </div>
        ) : (
          <div className="ctl">
            <input
              className="q-input q-mono"
              value={draftUrl}
              aria-label={t("connect.urlLabel")}
              spellCheck={false}
              autoCapitalize="none"
              autoCorrect="off"
              style={{ maxWidth: 320, fontSize: 12 }}
              // A sign-in in progress belongs to the relay it started on.
              disabled={signingIn}
              onChange={(event) => setDraftUrl(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && !isImeKey(event) && draftUrl.trim()) {
                  setConnectUrl(draftUrl.trim() || DEFAULT_CONNECT_URL);
                }
              }}
            />
            <button
              type="button"
              className="q-btn secondary"
              disabled={signingIn || !draftUrl.trim() || draftUrl.trim() === connectUrl}
              onClick={() => setConnectUrl(draftUrl.trim() || DEFAULT_CONNECT_URL)}
            >
              {t("connect.use")}
            </button>
          </div>
        )}
      </div>

      {login ? (
        <DeviceCodePanel login={login} busy={busy} />
      ) : (
        <>
          {providersError ? (
            <div className="q-banner err wrap q-signin-err" role="alert">
              <AlertCircleIcon className="q-icon s14 ic" strokeWidth={1.5} aria-hidden />
              <div className="grow">
                <Trans
                  t={t}
                  i18nKey="connect.unreachable"
                  values={{ host: relayHost(connectUrl) }}
                  components={{ b: <b /> }}
                />
                <Collapsible className="q-signin-details">
                  <CollapsibleTrigger className="text-xs">
                    {t("proxy.probe.details")}
                  </CollapsibleTrigger>
                  <CollapsiblePanel>
                    <span className="q-mono">{providersError}</span>
                  </CollapsiblePanel>
                </Collapsible>
              </div>
              <button type="button" className="q-btn secondary" disabled={probing} onClick={retry}>
                <SwapLabel labels={[t("common:retry"), t("connect.retrying")]} on={probing} />
              </button>
            </div>
          ) : null}
          <div className="q-field q-field-auto">
            <div className="lab">
              <div className="t">{t("connect.signIn")}</div>
              <div className="s">
                {busy ? (
                  busyText(busy)
                ) : probing ? (
                  <LoadingState label={t("connect.checkingProviders")}>
                    <Skeleton width={180} height={9} style={{ marginBlock: 4 }} />
                  </LoadingState>
                ) : primary ? (
                  t("connect.providerAt", {
                    provider: providerLabel(primary),
                    host: new URL(primary.issuer).host,
                  })
                ) : providersError ? (
                  t("connect.availableOnceReachable")
                ) : (
                  t("connect.noProvider")
                )}
              </div>
            </div>
            <div className="ctl">
              {primary?.device_grant ? (
                <button
                  type="button"
                  className="q-btn secondary"
                  disabled={signingIn}
                  onClick={() => void signInWithDeviceCode(primary.id)}
                >
                  <SmartphoneIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  {t("connect.otherDevice")}
                </button>
              ) : null}
              <button
                type="button"
                className="q-btn primary"
                disabled={!primary || signingIn}
                onClick={() => (primary ? void signIn(primary.id) : undefined)}
              >
                {signingIn ? (
                  <BusyIcon />
                ) : (
                  <KeyRoundIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                )}
                {signInLabel}
              </button>
            </div>
          </div>
        </>
      )}

      {error ? (
        <div className="q-field" style={{ alignItems: "flex-start" }}>
          <div className="lab">
            <div className="t">{t("connect.failed")}</div>
          </div>
          <div className="ctl">
            <span className="q-danger text-xs">{remoteErrorText(error)}</span>
          </div>
        </div>
      ) : null}
    </div>
  );
}

/**
 * "expires in m:ss", ticking every second. Its own component, so the tick
 * re-renders only this line and not the QR code beside it.
 */
function ExpiryCountdown({ expiresAt }: { expiresAt: number }) {
  const { t } = useTranslation(["settings", "common"]);
  const now = useNow(1_000);
  const remaining = Math.max(0, expiresAt - now);
  const time = `${Math.floor(remaining / 60_000)}:${String(
    Math.floor((remaining % 60_000) / 1_000),
  ).padStart(2, "0")}`;
  return (
    <span className="q-num" aria-hidden>
      · {t("connect.expiresIn", { time })}
    </span>
  );
}

/**
 * The device-code step: a QR code a phone can scan, the code to type, and
 * what the app is waiting for. The QR opens the provider's approval page with
 * the code filled in, so a phone that is already signed in approves in a tap.
 */
export function DeviceCodePanel({
  login,
  busy,
}: {
  login: DeviceCodeLogin;
  busy: RemoteBusy | null;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const [copied, setCopied] = useState(false);
  const approvalUrl = login.verificationUriComplete ?? login.verificationUri;
  const host = relayHost(login.verificationUri);

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1_500);
    return () => window.clearTimeout(timer);
  }, [copied]);

  return (
    <div className="q-devcode">
      <div className="q-qr">
        <QrCode value={approvalUrl} label={t("connect.qrLabel", { host })} size={148} />
      </div>
      <div className="q-devcode-body">
        <div className="q-devcode-label">{t("connect.approvalCode")}</div>
        <div className="q-code-big" data-testid="device-code">
          {login.userCode}
        </div>
        <p className="q-devcode-hint">{t("connect.scanOrEnter", { host })}</p>
        <div className="q-devcode-actions">
          <a className="q-btn primary" href={approvalUrl} target="_blank" rel="noreferrer">
            <ExternalLinkIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("connect.openApproval")}
          </a>
          <button
            type="button"
            className="q-btn secondary"
            onClick={() =>
              void navigator.clipboard?.writeText(login.userCode).then(() => setCopied(true))
            }
          >
            {copied ? (
              <CheckIcon className="q-icon s14" strokeWidth={2} aria-hidden />
            ) : (
              <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            )}
            <SwapLabel labels={[t("connect.copyCode"), t("common:copied")]} on={copied} />
          </button>
          <button type="button" className="q-btn ghost" onClick={cancelLogin}>
            {t("common:cancel")}
          </button>
        </div>
        <p className="q-devcode-status">
          <BusyIcon />
          {/* Only the approval state is announced; the countdown ticks every
              second and would flood a screen reader. */}
          <span role="status">{busy ? busyText(busy) : t("connect.waiting")}</span>
          <ExpiryCountdown expiresAt={login.expiresAt} />
        </p>
      </div>
    </div>
  );
}

export function SignOutButton({ onDone }: { onDone?: () => void }) {
  const { t } = useTranslation(["settings", "common"]);
  const [confirming, setConfirming] = useState(false);
  const restoreFocus = useRef<(() => Promise<void>) | null>(null);
  const busy = useRemote((state) => state.busy);
  return (
    <>
      <button
        type="button"
        className="q-btn danger"
        disabled={busy !== null}
        onClick={(event) => {
          restoreFocus.current = rememberNeighbours(event.currentTarget);
          setConfirming(true);
        }}
      >
        <LogOutIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        {t("devices.signOut")}
      </button>
      <ConfirmDialog
        open={confirming}
        title={t("connect.forgetDevice")}
        description={t(
          shellKind() === "desktop"
            ? "devices.confirmDescription.signOutDesktop"
            : "devices.confirmDescription.signOut",
        )}
        confirmLabel={t("devices.signOut")}
        onOpenChange={setConfirming}
        onConfirm={async () => {
          if (busy !== null) return;
          const { signOut } = await import("./remoteStore");
          await signOut();
          onDone?.();
          void restoreFocus.current?.();
        }}
      />
    </>
  );
}
