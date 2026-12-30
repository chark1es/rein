import "@/styles/viewParts.css";

/**
 * The Welcome page (ADR-116): set up an agent, put rein on your phone, bring
 * your projects. It opens by itself once on a fresh desktop install and stays
 * reachable from Settings → General.
 *
 * Every command runs on the computer, through the daemon; the page shows the
 * exact command, its output, and the sign-in link or code the CLI produced.
 */
import "./welcome.css";
import { CheckIcon, CopyIcon, ExternalLinkIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import { PhoneBackBar } from "@/components/shell/PhoneBack";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import { CopyCommand } from "@/features/harnesses/CopyCommand";
import { ImportPanel } from "@/features/projects/ImportPanel";
import { vouchedForByAccount } from "@/features/remote/accountTrust";
import { ConnectSignIn } from "@/features/remote/ConnectSignIn";
import { attachedToLocalDaemon, useComputerSignInControls } from "@/features/remote/computerSignIn";
import { QrCode } from "@/features/remote/QrCode";
import { RelayLinkRow } from "@/features/remote/RelayLinkRow";
import { useRemote } from "@/features/remote/remoteStore";
import { WslWelcomeSection } from "@/features/wsl/WslWelcomeSection";
import type { HarnessSetupInfo, HarnessSignInPrompt } from "@/gen";
import { useNow } from "@/hooks/use-now";
import { harnessLabel } from "@/lib/entities";
import { goUp } from "@/lib/platform/goBack";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { frontMachine, useApp } from "@/lib/store/appStore";
import { markWelcomeSeen, PHONE_RELEASES_URL, webAppUrl } from "./welcome";
import {
  cancelHarnessSetup,
  harnessNeed,
  harnessReady,
  installHarness,
  loadHarnessSetup,
  type SetupResult,
  setUpAllCount,
  setUpAllHarnesses,
  signInHarness,
  submitSignInCode,
  useWelcome,
} from "./welcomeStore";

/** Output lines shown under a running step; the rest scrolls off. */
const VISIBLE_LINES = 6;

export function WelcomePage() {
  const { t } = useTranslation("welcome");
  const rows = useWelcome((state) => state.rows);
  const localHostId = useApp((state) => state.localHostId);
  const ready = rows.some(harnessReady);

  useEffect(() => {
    if (localHostId) void loadHarnessSetup();
  }, [localHostId]);

  const finish = () => {
    markWelcomeSeen();
    goUp({ kind: "inbox" });
  };

  return (
    <main className="q-main" aria-label={t("label")}>
      <PhoneBackBar />
      <div className="q-page">
        <div className="q-form q-welcome">
          <h1>{t("title")}</h1>
          <p className="lead">{t("lead")}</p>
          <AgentsSection />
          <WslWelcomeSection />
          <PhoneSection />
          {localHostId ? <ProjectsSection /> : null}
          <div className="q-welcome-foot">
            <button
              type="button"
              className={ready ? "q-btn primary" : "q-btn secondary"}
              onClick={finish}
            >
              <SwapLabel labels={[t("startWithout"), t("start")]} on={ready} />
            </button>
            {ready ? null : <span className="q-welcome-note">{t("startWithoutHint")}</span>}
          </div>
        </div>
      </div>
    </main>
  );
}

function AgentsSection() {
  const { t } = useTranslation("welcome");
  const rows = useWelcome((state) => state.rows);
  const loaded = useWelcome((state) => state.loaded);
  const error = useWelcome((state) => state.error);
  const settingUpAll = useWelcome((state) => state.settingUpAll);
  const count = setUpAllCount(rows);
  const sameMachine = attachedToLocalDaemon();

  return (
    <section className="q-group" aria-labelledby="welcome-agents">
      <div className="q-group-head">
        <h2 id="welcome-agents">{t("agents.title")}</h2>
        {count > 0 || settingUpAll ? (
          <button
            type="button"
            className="q-btn primary"
            disabled={settingUpAll}
            onClick={() => void setUpAllHarnesses(sameMachine)}
          >
            <SwapLabel
              labels={[t("agents.setUpAll"), t("agents.settingUpAll")]}
              on={settingUpAll}
            />
          </button>
        ) : null}
      </div>
      <p className="desc">{t("agents.lead")}</p>
      {error ? (
        <p className="q-welcome-error" role="alert">
          {error.message}{" "}
          <button type="button" className="q-btn ghost" onClick={() => void loadHarnessSetup()}>
            {t("retry")}
          </button>
        </p>
      ) : !loaded ? (
        <LoadingState className="q-welcome-agents" label={t("agents.loading")}>
          {[0, 1, 2].map((index) => (
            <div key={index} className="q-field">
              <div className="lab">
                <Skeleton width={120} height={12} />
                <Skeleton width={180} height={10} className="mt-1.5" />
              </div>
            </div>
          ))}
        </LoadingState>
      ) : rows.length === 0 ? (
        <p className="q-welcome-note">{t("agents.none")}</p>
      ) : (
        <div className="q-welcome-agents">
          {rows.map((row) => (
            <AgentRow key={row.harness} row={row} sameMachine={sameMachine} />
          ))}
        </div>
      )}
    </section>
  );
}

function statusKey(row: HarnessSetupInfo) {
  switch (harnessNeed(row)) {
    case "running":
      return row.running === "install" ? "agents.installing" : "agents.signingIn";
    case "install":
    case "install_manually":
      return "agents.notInstalled";
    case "sign_in":
    case "sign_in_terminal":
      return "agents.signedOut";
    case "ready":
      return row.signed_in === true ? "agents.ready" : "agents.installed";
  }
}

function AgentRow({ row, sameMachine }: { row: HarnessSetupInfo; sameMachine: boolean }) {
  const { t } = useTranslation("welcome");
  const pending = useWelcome((state) => state.pending[row.harness] === true);
  const result = useWelcome((state) => state.results[row.harness]);
  const command = useWelcome((state) => state.commands[row.harness]);
  const output = useWelcome((state) => state.output[row.harness]);
  const need = harnessNeed(row);
  const name = harnessLabel(row.harness);

  let action: React.ReactNode = null;
  if (need === "running") {
    action = (
      <button
        type="button"
        className="q-btn ghost"
        onClick={() => void cancelHarnessSetup(row.harness)}
      >
        {t("cancel")}
      </button>
    );
  } else if (need === "install") {
    action = (
      <button
        type="button"
        className="q-btn secondary"
        disabled={pending}
        onClick={() => void installHarness(row.harness)}
      >
        {t("agents.install")}
      </button>
    );
  } else if (need === "sign_in") {
    action = (
      <button
        type="button"
        className="q-btn secondary"
        disabled={pending}
        onClick={() => void signInHarness(row.harness, sameMachine)}
      >
        {t("agents.signIn")}
      </button>
    );
  } else if (need === "ready") {
    action = (
      <span className="q-welcome-ok">
        <CheckIcon className="q-icon s14" strokeWidth={1.75} aria-hidden />
      </span>
    );
  }

  return (
    <div className="q-welcome-agent">
      <div className="q-field">
        <div className="lab">
          <div className="t q-harness-name">
            {name}
            {row.version ? <code className="q-mono q-muted">{row.version}</code> : null}
          </div>
          <div className="s">{t(statusKey(row))}</div>
        </div>
        <div className="ctl q-harness-ctl">{action}</div>
      </div>
      <AgentDetail row={row} result={result} command={command} output={output} />
    </div>
  );
}

function AgentDetail({
  row,
  result,
  command,
  output,
}: {
  row: HarnessSetupInfo;
  result: SetupResult | undefined;
  command: string | undefined;
  output: string[] | undefined;
}) {
  const { t } = useTranslation("welcome");
  const need = harnessNeed(row);
  // What the command said as it failed. Only windows with `admin` are sent
  // output, so a view-only device gets rein's sentence alone (ADR-116).
  const lastWords = output && output.length > 0 ? output.slice(-VISIBLE_LINES) : null;
  const failure =
    result && result.outcome === "failed" && need !== "running" ? (
      <>
        <p className="q-welcome-error" role="alert">
          {result.message}
        </p>
        {lastWords ? (
          <pre className="q-welcome-log q-mono" role="log" aria-label={t("agents.output")}>
            {lastWords.join("\n")}
          </pre>
        ) : null}
      </>
    ) : null;

  if (need === "running") {
    const lines = output ?? [];
    return (
      <div className="q-welcome-detail">
        {row.prompt ? <SignInPromptView harness={row} prompt={row.prompt} /> : null}
        {command ? (
          <p className="q-welcome-runs">
            {t("agents.runs")} <code className="q-mono">{command}</code>
          </p>
        ) : null}
        {lines.length > 0 ? (
          <pre className="q-welcome-log q-mono" role="log" aria-label={t("agents.output")}>
            {lines.slice(-VISIBLE_LINES).join("\n")}
          </pre>
        ) : null}
      </div>
    );
  }
  if (need === "install" && row.install_command) {
    return (
      <div className="q-welcome-detail">
        <CopyCommand command={row.install_command} />
        {failure}
      </div>
    );
  }
  if (need === "install_manually") {
    return (
      <div className="q-welcome-detail">
        <p className="q-welcome-runs">{t("agents.noInstaller")}</p>
      </div>
    );
  }
  if (need === "sign_in_terminal" && row.sign_in.kind === "terminal") {
    return (
      <div className="q-welcome-detail">
        <p className="q-welcome-runs">{t("agents.terminalSignIn")}</p>
        <CopyCommand command={row.sign_in.command} />
      </div>
    );
  }
  if (need === "ready" && row.signed_in === undefined && row.sign_in.kind === "terminal") {
    return (
      <div className="q-welcome-detail">
        <p className="q-welcome-runs">{t("agents.terminalUnknown")}</p>
        <CopyCommand command={row.sign_in.command} />
      </div>
    );
  }
  return failure ? <div className="q-welcome-detail">{failure}</div> : null;
}

function SignInPromptView({
  harness,
  prompt,
}: {
  harness: HarnessSetupInfo;
  prompt: HarnessSignInPrompt;
}) {
  const { t } = useTranslation("welcome");
  const [code, setCode] = useState("");
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1_500);
    return () => window.clearTimeout(timer);
  }, [copied]);

  const submit = async () => {
    const value = code.trim();
    if (!value) return;
    setSending(true);
    setError(null);
    const failure = await submitSignInCode(harness.harness, value);
    setSending(false);
    if (failure) setError(failure);
  };

  return (
    <div className="q-welcome-prompt">
      {prompt.user_code ? (
        <div className="q-welcome-code">
          <span className="q-welcome-runs">{t("signIn.enterCode")}</span>
          <span className="q-welcome-code-row">
            <code className="q-mono">{prompt.user_code}</code>
            <Tip lazy label={copied ? t("copied") : t("signIn.copyCode")}>
              <button
                type="button"
                className="q-btn ghost q-harness-copy"
                aria-label={copied ? t("copied") : t("signIn.copyCode")}
                onClick={() => {
                  void navigator.clipboard?.writeText(prompt.user_code ?? "").then(
                    () => setCopied(true),
                    () => undefined,
                  );
                }}
              >
                {copied ? (
                  <CheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                ) : (
                  <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                )}
              </button>
            </Tip>
          </span>
        </div>
      ) : null}
      <div className="q-welcome-actions">
        <button
          type="button"
          className="q-btn primary"
          onClick={() => void openExternalUrl(prompt.url)}
        >
          <ExternalLinkIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("signIn.open")}
        </button>
        {prompt.accepts_code ? null : <span className="q-welcome-note">{t("signIn.waiting")}</span>}
      </div>
      {prompt.accepts_code ? (
        <form
          className="q-welcome-paste"
          onSubmit={(event) => {
            event.preventDefault();
            void submit();
          }}
        >
          <label className="q-welcome-runs" htmlFor={`welcome-code-${harness.harness}`}>
            {t("signIn.pasteLabel")}
          </label>
          <span className="q-welcome-paste-row">
            <input
              id={`welcome-code-${harness.harness}`}
              className="q-input q-mono"
              value={code}
              autoComplete="off"
              spellCheck={false}
              autoCapitalize="none"
              autoCorrect="off"
              onChange={(event) => setCode(event.target.value)}
            />
            <button type="submit" className="q-btn secondary" disabled={sending || !code.trim()}>
              {t("signIn.finish")}
            </button>
          </span>
          {error ? (
            <span className="q-welcome-error" role="alert">
              {error}
            </span>
          ) : null}
        </form>
      ) : null}
    </div>
  );
}

function PhoneSection() {
  const { t } = useTranslation("welcome");
  const phase = useRemote((state) => state.phase);
  const user = useRemote((state) => state.user);
  const connectUrl = useRemote((state) => state.connectUrl);
  const machines = useRemote((state) => state.machines);
  const daemonMachineId = useApp((state) => state.daemonMachineId);
  const now = useNow();
  const computerSignIn = useComputerSignInControls();
  const local = attachedToLocalDaemon();
  const web = webAppUrl(connectUrl);
  const signedIn = phase === "signed_in" && user !== null;

  return (
    <section className="q-group" aria-labelledby="welcome-phone">
      <h2 id="welcome-phone">{t("phone.title")}</h2>
      <p className="desc">{t("phone.lead")}</p>
      <div className="q-welcome-card">
        <div className="q-welcome-phone">
          <QrCode value={PHONE_RELEASES_URL} label={t("phone.qrLabel")} size={132} />
          <div className="q-welcome-phone-text">
            <p>
              <strong>{t("phone.android")}</strong> {t("phone.androidBody")}{" "}
              <button
                type="button"
                className="q-link"
                onClick={() => void openExternalUrl(PHONE_RELEASES_URL)}
              >
                {t("phone.androidLink")}
              </button>
            </p>
            <p>
              <strong>{t("phone.iphone")}</strong> {t("phone.iphoneBody")}{" "}
              {web ? (
                <button type="button" className="q-link" onClick={() => void openExternalUrl(web)}>
                  {web.replace(/^https?:\/\//, "")}
                </button>
              ) : null}
            </p>
          </div>
        </div>
        {signedIn ? (
          <div className="q-welcome-account">
            <div className="q-field">
              <div className="lab">
                <div className="t">
                  {t("phone.signedIn", { name: user.email ?? user.display_name ?? user.id })}
                </div>
                <div className="s">{t("phone.signedInBody")}</div>
              </div>
            </div>
            {local ? (
              <RelayLinkRow
                now={now}
                connectUrl={connectUrl}
                signIn={computerSignIn}
                accountTrusted={vouchedForByAccount(machines, daemonMachineId)}
              />
            ) : null}
          </div>
        ) : (
          <div className="q-welcome-account">
            <p className="q-welcome-runs">{t("phone.signInFirst")}</p>
            <ConnectSignIn />
          </div>
        )}
      </div>
    </section>
  );
}

function ProjectsSection() {
  const { t } = useTranslation("welcome");
  // The computer in front's saved conversations (ADR-134).
  const machine = useApp((state) => frontMachine(state));
  return (
    <section className="q-group" aria-labelledby="welcome-projects">
      <h2 id="welcome-projects">{t("projects.title")}</h2>
      <p className="desc">{t("projects.lead")}</p>
      <ImportPanel machine={machine} />
    </section>
  );
}
