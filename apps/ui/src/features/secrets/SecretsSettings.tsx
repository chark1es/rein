/*
 * Classic JSX runtime: this lazy chunk then shares only `react` with the
 * startup bundle, not `react/jsx-runtime`, which would otherwise be split
 * into a startup chunk of its own (ADR-151).
 */
/** @jsxRuntime classic */
/** @jsx React.createElement */
/** @jsxFrag React.Fragment */
// biome-ignore lint/correctness/noUnusedImports: the classic JSX pragma above compiles to React.createElement.
import * as React from "react";
import "@/styles/secrets.css";

import { type FormEvent, useCallback, useEffect, useState } from "react";
import type { OnePasswordStatus, SecretReferenceCheck, SecretsStatus } from "@/gen";
import { errorWords, ReinRequestError } from "@/lib/client/errors";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { getClient, useApp } from "@/lib/store/appStore";
import { AlertGlyph, CheckGlyph, ExternalGlyph } from "./icons";
import { useSecretsWords } from "./words";

const CLI_INSTALL_URL = "https://developer.1password.com/docs/cli/get-started/";
/** Reference syntax, the same in every language. */
const REFERENCE_SHAPE = "op://vault/item/field";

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
  const t = useSecretsWords();
  const focus = useApp((state) => state.focus);
  const [status, setStatus] = useState<SecretsStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const response = await getClient().request({ type: "get_secrets_status" });
      setStatus(response.status);
    } catch (caught) {
      setStatus(null);
      setError(words(caught));
    } finally {
      setLoading(false);
    }
  }, []);

  // biome-ignore lint/correctness/useExhaustiveDependencies: read again for each computer brought to the front.
  useEffect(() => {
    void load();
  }, [load, focus]);

  return (
    <div className="q-form">
      <h1>{t("settings.title")}</h1>
      <p className="lead">{t("settings.lead")}</p>

      {error ? (
        <div className="q-banner err" role="alert">
          {error}
        </div>
      ) : null}

      <div className="q-group">
        <h2>{t("settings.onePassword")}</h2>
        {loading && !status ? (
          <p className="desc" role="status">
            {t("settings.checking")}
          </p>
        ) : status ? (
          <OnePasswordRows status={status.one_password} />
        ) : null}
        <div className="q-field">
          <div className="lab">
            <div className="s">{t("settings.headless")}</div>
          </div>
          <div className="ctl">
            <button
              type="button"
              className="q-btn secondary"
              disabled={loading}
              onClick={() => void load()}
            >
              {t("settings.refresh")}
            </button>
          </div>
        </div>
      </div>

      <div className="q-group">
        <h2>{t("settings.references")}</h2>
        <p className="desc">{t("settings.referencesBody")}</p>
        <ReferenceTest disabled={!status} />
      </div>

      <div className="q-group">
        <h2>{t("settings.cards")}</h2>
        <p className="desc">{t("settings.cardsBody")}</p>
        {status ? (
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
    </div>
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
  return (
    <span className={`q-secret-status ${ok ? "ok" : "bad"}${start ? " start" : ""}`}>
      {ok ? <CheckGlyph /> : <AlertGlyph />}
      <span>{children}</span>
    </span>
  );
}

function OnePasswordRows({ status }: { status: OnePasswordStatus }) {
  const t = useSecretsWords();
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
              <ExternalGlyph />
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

function ReferenceTest({ disabled }: { disabled: boolean }) {
  const t = useSecretsWords();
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
      const response = await getClient().request({
        type: "check_secret_reference",
        reference: trimmed,
      });
      setResult(response.check);
    } catch (caught) {
      setResult({ ok: false, problem: words(caught) });
    } finally {
      setBusy(false);
    }
  };

  return (
    <form className="q-field" onSubmit={test} style={{ flexWrap: "wrap" }}>
      <div className="lab">
        <div className="t">{t("settings.test")}</div>
        <div className="s">{t("settings.testHint")}</div>
      </div>
      <div className="ctl q-secret-test" style={{ flex: "1 1 260px" }}>
        <input
          className="q-input q-mono"
          aria-label={t("settings.test")}
          placeholder={REFERENCE_SHAPE}
          value={reference}
          autoComplete="off"
          spellCheck={false}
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
          {busy ? t("settings.testing") : t("settings.testButton")}
        </button>
      </div>
      {result ? (
        <div role="status" style={{ flexBasis: "100%", marginTop: 8 }}>
          <StatusValue ok={result.ok} start>
            {result.ok ? t("settings.testOk") : (result.problem ?? "")}
          </StatusValue>
        </div>
      ) : null}
    </form>
  );
}
