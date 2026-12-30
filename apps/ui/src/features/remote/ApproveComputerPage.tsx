import "@/styles/connect.css";
import "@/styles/viewParts.css";

/**
 * Approve a computer (ADR-121): the page `reind up`'s link opens. A person
 * signed in to their account on a phone, browser or desktop checks which
 * computer is waiting with the code it printed, and lets it in.
 */
import { MonitorIcon } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { PhoneBackButton } from "@/components/shell/PhoneNav";
import type { DeviceGrantLookupResponse } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { useNow } from "@/hooks/use-now";
import { goUp } from "@/lib/platform/goBack";
import {
  type ApproveFailure,
  approve,
  approveFailure,
  cleanCode,
  codeFromSearch,
  lookUp,
  secondsLeft,
} from "./approveComputer";
import { ConnectSignIn } from "./ConnectSignIn";
import { RemoteFailure } from "./remoteError";
import { getRemoteState, refreshMachines, useRemote } from "./remoteStore";
import { currentConnectClient, loadConnectClient } from "./session";

type Step =
  | { kind: "enter" }
  | { kind: "looking" }
  | { kind: "found"; grant: DeviceGrantLookupResponse }
  | { kind: "approving"; grant: DeviceGrantLookupResponse }
  | { kind: "approved"; name: string };

export function ApproveComputerPage() {
  const { t } = useTranslation(["pairing", "settings", "sidebar"]);
  const isPhone = useIsPhone();
  const phase = useRemote((state) => state.phase);
  const user = useRemote((state) => state.user);
  const [code, setCode] = useState(() =>
    typeof window === "undefined" ? "" : codeFromSearch(window.location.search),
  );
  const [step, setStep] = useState<Step>({ kind: "enter" });
  const [failure, setFailure] = useState<ApproveFailure | null>(null);
  const signedIn = phase === "signed_in" && user !== null;
  const account = user ? (user.email ?? user.display_name ?? user.id) : "";

  const mounted = useRef(true);
  const requestSeq = useRef(0);
  const followUpTimers = useRef<ReturnType<typeof setTimeout>[]>([]);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      requestSeq.current += 1;
      for (const timer of followUpTimers.current) clearTimeout(timer);
      followUpTimers.current = [];
    };
  }, []);

  const find = useCallback(async (value: string) => {
    const clean = cleanCode(value);
    if (!clean) return;
    const seq = ++requestSeq.current;
    setFailure(null);
    setStep({ kind: "looking" });
    try {
      const client = currentConnectClient() ?? (await loadConnectClient());
      if (!client) throw new RemoteFailure({ kind: "connectStatus", params: { status: 401 } });
      const found = await lookUp(client, clean);
      if (!mounted.current || seq !== requestSeq.current) return;
      setStep({ kind: "found", grant: found });
    } catch (error) {
      if (!mounted.current || seq !== requestSeq.current) return;
      setFailure(approveFailure(error));
      setStep({ kind: "enter" });
    }
  }, []);

  // A link that carried its code looks it up once, when the account is
  // ready. Typing into the box afterwards never triggers a lookup by itself.
  const linkCode = useRef(code);
  const lookedUpLink = useRef(false);
  useEffect(() => {
    if (!signedIn || lookedUpLink.current) return;
    lookedUpLink.current = true;
    if (!linkCode.current) return;
    let settled = false;
    void find(linkCode.current).finally(() => {
      settled = true;
    });
    return () => {
      // Under React StrictMode the initial effect runs setup → cleanup → setup;
      // if cleanup invalidated the in-flight lookup, allow the remount to retry.
      if (!settled) lookedUpLink.current = false;
    };
  }, [signedIn, find]);

  const confirm = async (grant: DeviceGrantLookupResponse) => {
    const seq = ++requestSeq.current;
    setFailure(null);
    setStep({ kind: "approving", grant });
    try {
      const client = currentConnectClient() ?? (await loadConnectClient());
      if (!client) throw new RemoteFailure({ kind: "connectStatus", params: { status: 401 } });
      const approvedMachineId = await approve(client, grant.user_code);
      if (!mounted.current || seq !== requestSeq.current) return;
      void refreshMachines();
      // `reind up` finishes its relay dial shortly after approval lands; follow
      // up a few bounded times so the new computer appears connected without a
      // reload, stopping as soon as it is already online.
      for (const timer of followUpTimers.current) clearTimeout(timer);
      followUpTimers.current = [800, 2_000, 4_000].map((delayMs) =>
        setTimeout(() => {
          if (!mounted.current) return;
          if (
            approvedMachineId &&
            getRemoteState().machines.some(
              (machine) => machine.id === approvedMachineId && machine.online,
            )
          ) {
            return;
          }
          void refreshMachines();
        }, delayMs),
      );
      setStep({ kind: "approved", name: grant.machine_name ?? t("approve.unnamed") });
    } catch (error) {
      if (!mounted.current || seq !== requestSeq.current) return;
      setFailure(approveFailure(error));
      setStep({ kind: "found", grant });
    }
  };

  return (
    <main className="q-main" aria-label={t("approve.title")}>
      {/* On a phone this is a pushed screen with no tab bar under it, opened
          from Account & relay (or a link); it goes back there. */}
      {isPhone ? (
        <div className="q-ph-nav">
          <PhoneBackButton
            label={t("sidebar:settingsNav.sections.account")}
            onClick={() =>
              goUp({ kind: "placeholder", surface: "settings", path: "/settings/account" })
            }
          />
          <span className="ttl" />
          <span className="q-ph-nav-actions" />
        </div>
      ) : null}
      <div className="q-page">
        <div className="q-form q-approve">
          <h1>{t("approve.title")}</h1>
          <p className="lead">{t("approve.lead")}</p>
          {!signedIn ? (
            <div className="q-approve-signin">
              <p className="q-approve-note">{t("approve.signInFirst")}</p>
              <ConnectSignIn />
            </div>
          ) : step.kind === "approved" ? (
            <div className="q-approve-card" role="status">
              <p className="q-approve-done">{t("approve.done", { name: step.name })}</p>
              <p className="q-approve-note">{t("approve.doneBody", { account })}</p>
              <div className="q-approve-actions">
                <button
                  type="button"
                  className="q-btn primary"
                  onClick={() => goUp({ kind: "inbox" })}
                >
                  {t("approve.close")}
                </button>
              </div>
            </div>
          ) : step.kind === "found" || step.kind === "approving" ? (
            <GrantCard
              grant={step.grant}
              account={account}
              busy={step.kind === "approving"}
              failure={failure}
              onApprove={() => void confirm(step.grant)}
              onReject={() => {
                setStep({ kind: "enter" });
                setCode("");
                setFailure(null);
              }}
            />
          ) : (
            <form
              className="q-approve-enter"
              onSubmit={(event) => {
                event.preventDefault();
                void find(code);
              }}
            >
              <label className="q-approve-note" htmlFor="approve-code">
                {t("approve.codeLabel")}
              </label>
              <span className="q-approve-row">
                <input
                  id="approve-code"
                  className="q-input q-mono"
                  value={code}
                  autoComplete="off"
                  autoCapitalize="characters"
                  spellCheck={false}
                  placeholder={t("approve.codePlaceholder")}
                  onChange={(event) => setCode(cleanCode(event.target.value))}
                />
                <button
                  type="submit"
                  className="q-btn secondary"
                  disabled={!code || step.kind === "looking"}
                >
                  {t("approve.find")}
                </button>
              </span>
              {failure ? (
                <p className="q-approve-error" role="alert">
                  {t(`approve.errors.${failure}`)}
                </p>
              ) : null}
            </form>
          )}
        </div>
      </div>
    </main>
  );
}

function GrantCard({
  grant,
  account,
  busy,
  failure,
  onApprove,
  onReject,
}: {
  grant: DeviceGrantLookupResponse;
  account: string;
  busy: boolean;
  failure: ApproveFailure | null;
  onApprove: () => void;
  onReject: () => void;
}) {
  const { t } = useTranslation("pairing");
  const now = useNow(1_000);
  const left = secondsLeft(grant, now);
  const minutes = Math.floor(left / 60);
  const seconds = String(left % 60).padStart(2, "0");
  const name = grant.machine_name ?? t("approve.unnamed");

  return (
    <div className="q-approve-card">
      <div className="q-approve-who">
        <MonitorIcon className="q-icon s16" strokeWidth={1.5} aria-hidden />
        <span>
          <span className="q-approve-name">{name}</span>
          {grant.platform ? <span className="q-approve-meta">{grant.platform}</span> : null}
        </span>
      </div>
      <div className="q-approve-code">
        <span className="q-approve-note">{t("approve.matchCode")}</span>
        <code className="q-mono">{grant.user_code}</code>
      </div>
      <p className="q-approve-note">{t("approve.consequence", { account })}</p>
      <p className="q-approve-warn">{t("approve.warning")}</p>
      {left > 0 ? (
        <p className="q-approve-meta q-num">
          {t("approve.expires", { time: `${minutes}:${seconds}` })}
        </p>
      ) : (
        <p className="q-approve-error">{t("approve.errors.expired")}</p>
      )}
      {failure ? (
        <p className="q-approve-error" role="alert">
          {t(`approve.errors.${failure}`)}
        </p>
      ) : null}
      <div className="q-approve-actions">
        <button
          type="button"
          className="q-btn primary"
          disabled={busy || left === 0}
          onClick={onApprove}
        >
          {t("approve.approve", { name })}
        </button>
        <button type="button" className="q-btn ghost" disabled={busy} onClick={onReject}>
          {t("approve.reject")}
        </button>
      </div>
    </div>
  );
}
