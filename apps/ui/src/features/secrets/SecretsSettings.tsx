import { SwapLabel } from "@/components/common/SwapLabel";
import "@/styles/secrets.css";

import { CircleAlertIcon, CircleCheckIcon, ExternalLinkIcon } from "lucide-react";
import { type FormEvent, useCallback, useState } from "react";
import { useTranslation } from "react-i18next";
import { RefreshButton } from "@/components/common/RefreshButton";
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import { EachComputer } from "@/features/settingsScope/ScopedPage";
import { useReadWhileOnline } from "@/features/settingsScope/sectionLink";
import type { OnePasswordStatus, SecretReferenceCheck, SecretsStatus } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, ReinRequestError } from "@/lib/client/errors";
import { openExternalUrl } from "@/lib/platform/openExternal";

const CLI_INSTALL_URL = "https://developer.1password.com/docs/cli/get-started/";
/** Reference syntax, the same in every language. */
const REFERENCE_SHAPE = "op://vault/item/field";
/**
 * The daemon ends a reference check within 45 seconds, waiting behind
 * another read included, so the person has time to approve 1Password's
 * prompt. The app waits that long plus a little for the round trip.
 */
export const SECRET_CHECK_TIMEOUT_MS = 50_000;
/** The status probe runs `op` twice, ten seconds each at most. */
export const SECRET_STATUS_TIMEOUT_MS = 25_000;

function words(error: unknown): string {
  if (error instanceof ReinRequestError) {
    const { message, hint } = errorWords(error.proto);
    return hint ? `${message} ${hint}` : message;
  }
  return error instanceof Error ? error.message : String(error);
}

/**
 * Settings → Secrets (ADR-151): whether the computer in front can read
 * `op://` references, a one-off test of a reference, and what secret cards
 * do. Nothing here ever shows a value.
 */
export function SecretsSettings() {
  const { t } = useTranslation("secrets");
  return (
    <div className="q-form">
      <h1>{t("settings.title")}</h1>
      <p className="lead">{t("settings.lead")}</p>
      {/* Each computer keeps its own secrets: one section per computer (ADR-159). */}
      <EachComputer>{({ client }) => <ComputerSecrets client={client} />}</EachComputer>
    </div>
  );
}

/** One computer's secret sources, read and checked through its own client. */
function ComputerSecrets({ client }: { client: ReinClient }) {
  const { t } = useTranslation("secrets");
  const [status, setStatus] = useState<SecretsStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const response = await client.request(
        { type: "get_secrets_status" },
        { timeoutMs: SECRET_STATUS_TIMEOUT_MS },
      );
      setStatus(response.status);
      return true;
    } catch (caught) {
      setStatus(null);
      setError(words(caught));
      return false;
    } finally {
      setLoading(false);
    }
  }, [client]);

  useReadWhileOnline(load);

  return (
    <>
      {error ? (
        <div className="q-banner err" role="alert">
          {error}
        </div>
      ) : null}

      <div className="q-group">
        <div className="q-group-head">
          <h2>{t("settings.onePassword")}</h2>
          <RefreshButton label={t("settings.refresh")} disabled={loading} onRefresh={load} />
        </div>
        {loading && !status ? (
          <LoadingState label={t("settings.checking")}>
            <SkeletonFields rows={3} />
          </LoadingState>
        ) : status ? (
          <OnePasswordRows status={status.one_password} />
        ) : null}
        {loading && !status ? null : (
          <div className="q-field">
            <div className="lab">
              <div className="s">{t("settings.headless")}</div>
            </div>
          </div>
        )}
      </div>

      {/* Under a list whose length only the computer knows: they come with it. */}
      {loading && !status ? null : (
        <>
          <div className="q-group">
            <h2>{t("settings.references")}</h2>
            <p className="desc">{t("settings.referencesBody")}</p>
            <ReferenceTest client={client} disabled={!status} />
          </div>

          <div className="q-group">
            <h2>{t("settings.cards")}</h2>
            <p className="desc">{t("settings.cardsBody")}</p>
            {status?.files_problem ? (
              <p className="q-secret-off" role="status">
                {t("settings.filesOff")}
                <span className="why">{status.files_problem}</span>
              </p>
            ) : null}
            {status && !status.files_problem ? (
              <div className="q-field">
                <div className="lab">
                  <div className="t">{t("settings.liveFiles")}</div>
                </div>
                <div className="ctl q-num">
                  {t("settings.liveFilesCount", { count: status.delivered_files })}
                </div>
              </div>
            ) : null}
          </div>
        </>
      )}
    </>
  );
}

function StatusValue({
  ok,
  start = false,
  children,
}: {
  ok: boolean;
  /** Left-aligned, for a result under a field rather than a row's value. */
  start?: boolean;
  children: string;
}) {
  const Icon = ok ? CircleCheckIcon : CircleAlertIcon;
  return (
    <span className={`q-secret-status ${ok ? "ok" : "bad"}${start ? " start" : ""}`}>
      <Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      <span>{children}</span>
    </span>
  );
}

function OnePasswordRows({ status }: { status: OnePasswordStatus }) {
  const { t } = useTranslation("secrets");
  const signIn =
    status.mode === "connect"
      ? null
      : status.signed_in === true
        ? status.account
          ? t("settings.signedInTo", { account: status.account })
          : t("settings.signedIn")
        : t("settings.notSignedIn");
  return (
    <>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("settings.cli")}</div>
          {!status.installed ? (
            <button
              type="button"
              className="q-btn ghost"
              style={{ marginTop: 6, paddingLeft: 0 }}
              onClick={() => void openExternalUrl(CLI_INSTALL_URL)}
            >
              <ExternalLinkIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("settings.install")}
            </button>
          ) : null}
        </div>
        <div className="ctl">
          <StatusValue ok={status.installed}>
            {status.installed
              ? status.version
                ? t("settings.installed", { version: status.version })
                : t("settings.installedNoVersion")
              : t("settings.notInstalled")}
          </StatusValue>
        </div>
      </div>
      {status.installed ? (
        <>
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("settings.mode")}</div>
            </div>
            <div className="ctl" style={{ fontSize: 13, textAlign: "right" }}>
              {t(`settings.modes.${status.mode}`)}
            </div>
          </div>
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("settings.signIn")}</div>
              {status.problem ? <div className="s">{status.problem}</div> : null}
            </div>
            <div className="ctl">
              {signIn === null ? (
                <span className="q-muted" style={{ fontSize: 13 }}>
                  {t("settings.connectNoCheck")}
                </span>
              ) : (
                <StatusValue ok={status.signed_in === true}>{signIn}</StatusValue>
              )}
            </div>
          </div>
        </>
      ) : null}
    </>
  );
}

function ReferenceTest({ client, disabled }: { client: ReinClient; disabled: boolean }) {
  const { t } = useTranslation("secrets");
  const [reference, setReference] = useState("");
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<SecretReferenceCheck | null>(null);

  const test = async (event: FormEvent) => {
    event.preventDefault();
    const trimmed = reference.trim();
    if (!trimmed || busy) return;
    setBusy(true);
    setResult(null);
    try {
      const response = await client.request(
        { type: "check_secret_reference", reference: trimmed },
        { timeoutMs: SECRET_CHECK_TIMEOUT_MS },
      );
      setResult(response.check);
    } catch (caught) {
      setResult({ ok: false, problem: words(caught) });
    } finally {
      setBusy(false);
    }
  };

  return (
    <form className="q-field" onSubmit={test}>
      <div className="lab">
        <div className="t">{t("settings.test")}</div>
        <div className="s">{t("settings.testHint")}</div>
      </div>
      <div className="ctl q-secret-test">
        <input
          className="q-input q-mono"
          aria-label={t("settings.test")}
          placeholder={REFERENCE_SHAPE}
          value={reference}
          autoComplete="off"
          spellCheck={false}
          autoCapitalize="none"
          autoCorrect="off"
          onChange={(event) => {
            setReference(event.target.value);
            setResult(null);
          }}
        />
        <button
          type="submit"
          className="q-btn secondary"
          disabled={disabled || busy || !reference.trim()}
        >
          <SwapLabel labels={[t("settings.testButton"), t("settings.testing")]} on={busy} />
        </button>
      </div>
      {result ? (
        <div role="status" style={{ gridColumn: "1 / -1", marginTop: 8 }}>
          <StatusValue ok={result.ok} start>
            {result.ok ? t("settings.testOk") : (result.problem ?? "")}
          </StatusValue>
        </div>
      ) : null}
    </form>
  );
}
