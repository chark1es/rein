import {
  AlertCircleIcon,
  CheckIcon,
  ChevronLeftIcon,
  CircleIcon,
  KeyRoundIcon,
  LoaderIcon,
  MinusIcon,
} from "lucide-react";
import { type FormEvent, useEffect, useId, useRef, useState } from "react";
import { Trans, useTranslation } from "react-i18next";

import { SuggestInput } from "@/components/ui/autocomplete";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "@/components/ui/collapsible";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { formatList } from "@/lib/i18n";
import {
  isSshFailure,
  type SshAdded,
  type SshFailure,
  type SshFingerprint,
  type SshHostReport,
  type SshStage,
  sshShell,
} from "@/lib/platform/sshShell";
import { windowPlatform } from "@/lib/platform/windowChrome";
import { ADD_COMPUTER_ROUTE } from "@/lib/router";
import { navigate } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

import { installMockSshShell, mockSshActive } from "./mockSshShell";
import { adoptAdded, openSshComputer } from "./sshActions";
import { noteSshComputerAdded } from "./sshComputers";
import { composeTarget, copyKeyCommand, splitServer } from "./target";

/**
 * The command that prints the host's own fingerprint for the key type shown,
 * so the two can be compared. Not translated.
 */
export function fingerprintCommand(keyType: string | undefined): string {
  const file =
    keyType?.toUpperCase() === "RSA"
      ? "rsa"
      : keyType?.toUpperCase() === "ECDSA"
        ? "ecdsa"
        : "ed25519";
  return `ssh-keygen -lf /etc/ssh/ssh_host_${file}_key.pub`;
}

/** What keeps rein running while the person is signed out. Not translated. */
const LINGER_COMMAND = "loginctl enable-linger";

/** The login-shell check the brief names. Not translated. */
const PATH_COMMAND = "sh -lc 'command -v claude codex opencode'";

/** How a port other than 22 is typed. Not translated. */
const PORT_EXAMPLE = "host:2222";

/** The stages an add walks, in order. */
const STAGES = ["checking", "fetching", "uploading", "starting", "pairing", "forwarding"] as const;
type StageName = (typeof STAGES)[number];

type SignIn = "key" | "password";

/**
 * What one Test or Add sends: taken from the form when it starts and used to
 * its end, so a password only ever goes to the server it was typed for.
 * `password` is absent when signing in with keys.
 */
type Attempt = { target: string; password?: string };

type Phase =
  | { kind: "idle" }
  | { kind: "testing" }
  | {
      kind: "hostKey";
      token: string;
      host: string;
      fingerprints: SshFingerprint[];
      then: "test" | "add";
      attempt: Attempt;
    }
  | { kind: "trusting"; host: string; fingerprints: SshFingerprint[] }
  | { kind: "report"; report: SshHostReport; target: string; withPassword: boolean }
  | { kind: "adding"; reached: StageName[] }
  | { kind: "done"; added: SshAdded; reached: StageName[] }
  | {
      kind: "failed";
      failure: SshFailure;
      reached: StageName[] | null;
      withPassword: boolean;
    };

function asFailure(error: unknown): SshFailure {
  if (isSshFailure(error)) return error;
  return { kind: "other", detail: error instanceof Error ? error.message : String(error) };
}

function stageName(stage: SshStage): StageName | null {
  return typeof stage === "string" && (STAGES as readonly string[]).includes(stage)
    ? (stage as StageName)
    : null;
}

function goBack(): void {
  if (window.history.state !== null && window.history.length > 1) {
    window.history.back();
    return;
  }
  navigate(ADD_COMPUTER_ROUTE);
}

function FailureNote({
  failure,
  withPassword,
  onRetry,
  onUsePassword,
}: {
  failure: SshFailure;
  withPassword: boolean;
  onRetry: () => void;
  onUsePassword: () => void;
}) {
  const { t } = useTranslation(["ssh", "common"]);
  const signIn = failure.kind === "auth_needed";
  // A refused password is cleared: the form asks for another, not a retry.
  const refused = signIn && withPassword;
  return (
    <div className="q-ssh-failure" role="alert">
      <AlertCircleIcon className="q-icon s16 q-ssh-failure-icon" strokeWidth={1.5} aria-hidden />
      <div className="grow min-w-0">
        <div className="q-ssh-failure-title">
          {refused ? t("auth.refused.title") : t(`failure.${failure.kind}.title`)}
        </div>
        <p className="q-ssh-failure-hint">
          {refused ? t("auth.refused.hint") : t(`failure.${failure.kind}.hint`)}
        </p>
        {failure.detail ? (
          <Collapsible className="q-ssh-details">
            <CollapsibleTrigger className="q-ssh-details-trigger">
              {t("details")}
            </CollapsibleTrigger>
            <CollapsiblePanel>
              <pre className="q-ssh-detail">{failure.detail}</pre>
            </CollapsiblePanel>
          </Collapsible>
        ) : null}
        {refused ? null : (
          <div className="q-ssh-retry">
            <button type="button" className="q-btn secondary sm" onClick={onRetry}>
              {t("retry")}
            </button>
            {signIn ? (
              <button type="button" className="q-btn ghost sm" onClick={onUsePassword}>
                {t("auth.usePassword")}
              </button>
            ) : null}
          </div>
        )}
      </div>
    </div>
  );
}

function HostKeyCard({
  host,
  fingerprints,
  busy,
  onTrust,
  onCancel,
}: {
  host: string;
  fingerprints: SshFingerprint[];
  busy: boolean;
  onTrust: () => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation(["ssh", "common"]);
  const titleId = useId();
  return (
    <section className="q-ac-sec" aria-labelledby={titleId}>
      <div className="q-ph-group q-ssh-card">
        <div className="q-ssh-card-head">
          <KeyRoundIcon className="q-icon s16" strokeWidth={1.5} aria-hidden />
          <h2 id={titleId}>{t("hostKey.title", { host })}</h2>
        </div>
        <p className="q-ssh-card-body">{t("hostKey.body")}</p>
        <ul className="q-ssh-prints">
          {fingerprints.map((print) => (
            <li key={print.sha256}>
              <span className="q-ssh-print-type">{print.key_type}</span>
              <span className="q-mono q-ssh-print">{print.sha256}</span>
            </li>
          ))}
        </ul>
        <p className="q-ssh-card-note">
          <Trans
            t={t}
            i18nKey="hostKey.compare"
            values={{ command: fingerprintCommand(fingerprints[0]?.key_type) }}
            components={{ code: <span className="q-mono" /> }}
          />
        </p>
        <div className="q-ssh-acts">
          <button type="button" className="q-btn ghost" onClick={onCancel} disabled={busy}>
            {t("hostKey.cancel")}
          </button>
          <button type="button" className="q-btn primary" onClick={onTrust} disabled={busy}>
            {busy ? (
              <LoaderIcon className="q-icon s14 q-spin" strokeWidth={1.5} aria-hidden />
            ) : null}
            {busy ? t("hostKey.trusting") : t("hostKey.trust")}
          </button>
        </div>
      </div>
    </section>
  );
}

function ReportRow({ label, value, ok }: { label: string; value: string; ok: boolean }) {
  return (
    <li className="q-ph-li q-ssh-row">
      <span className={cn("q-ssh-mark", ok ? "ok" : "warn")} aria-hidden>
        {ok ? (
          <CheckIcon className="q-icon s14" strokeWidth={2} />
        ) : (
          <AlertCircleIcon className="q-icon s14" strokeWidth={1.5} />
        )}
      </span>
      <span className="q-ssh-row-label">{label}</span>
      <span className="q-ssh-row-value">{value}</span>
    </li>
  );
}

/** Says rein stops when the person signs out of `host`, where systemd says so. */
function LingerNote({ host, className = "q-pair-note" }: { host: string; className?: string }) {
  const { t } = useTranslation(["ssh"]);
  return (
    <p className={className}>
      <Trans
        t={t}
        i18nKey="report.lingerNote"
        values={{ host, command: LINGER_COMMAND }}
        components={{ code: <span className="q-mono" /> }}
      />
    </p>
  );
}

function Report({
  report,
  host,
  withPassword,
}: {
  report: SshHostReport;
  host: string;
  withPassword: boolean;
}) {
  const { t } = useTranslation(["ssh"]);
  const titleId = useId();
  const kept = report.reind.find((existing) => existing.version !== null);
  const found = formatList(report.harnesses_found, "conjunction", "narrow");
  const missing = formatList(report.harnesses_missing, "conjunction", "narrow");
  const harnesses =
    report.harnesses_found.length === 0
      ? t("report.harnessesNone")
      : report.harnesses_missing.length === 0
        ? t("report.harnessesAll", { names: found })
        : t("report.harnessesSome", { found, missing });
  return (
    <section className="q-ac-sec" aria-labelledby={titleId}>
      <div className="q-ac-gh">
        <h2 id={titleId}>{t("report.title")}</h2>
      </div>
      <ul className="q-ph-group q-ssh-list">
        <ReportRow
          label={t("report.ssh")}
          value={withPassword ? t("report.sshOkPassword") : t("report.sshOk")}
          ok
        />
        <ReportRow
          label={t("report.system")}
          value={
            report.target
              ? `${report.os} ${report.arch}`
              : `${report.os} ${report.arch}${report.libc ? ` (${report.libc})` : ""} · ${t("report.unsupported")}`
          }
          ok={report.target !== null}
        />
        <ReportRow
          label={t("report.harnesses")}
          value={harnesses}
          ok={report.harnesses_missing.length === 0}
        />
        <ReportRow
          label={t("report.rein")}
          value={
            kept?.version
              ? t("report.reinFound", { version: kept.version })
              : t("report.reinInstall")
          }
          ok
        />
        {report.linger === false || report.linger === true ? (
          <ReportRow
            label={t("report.linger")}
            value={report.linger ? t("report.lingerOn") : t("report.lingerOff")}
            ok={report.linger}
          />
        ) : null}
      </ul>
      {report.linger === false ? <LingerNote host={host} /> : null}
      {report.harnesses_missing.length > 0 ? (
        <p className="q-pair-note">
          <Trans
            t={t}
            i18nKey="report.pathHint"
            values={{ command: PATH_COMMAND }}
            components={{ code: <span className="q-mono" /> }}
          />
        </p>
      ) : null}
    </section>
  );
}

function Stages({
  reached,
  failed,
  done,
}: {
  reached: StageName[];
  failed: boolean;
  done: boolean;
}) {
  const { t } = useTranslation(["ssh"]);
  const last = reached[reached.length - 1];
  const lastIndex = last ? STAGES.indexOf(last) : -1;
  return (
    <ol className="q-ph-group q-ssh-list" aria-live="polite">
      {STAGES.map((stage, index) => {
        const isCurrent = stage === last && !done;
        const passed = index < lastIndex || (done && index <= lastIndex);
        const skipped = passed && !reached.includes(stage);
        const state = isCurrent
          ? failed
            ? "failed"
            : "current"
          : skipped
            ? "skipped"
            : passed
              ? "done"
              : "pending";
        return (
          <li key={stage} className={cn("q-ph-li q-ssh-row q-ssh-stage", state)}>
            <span className={cn("q-ssh-mark", state)} aria-hidden>
              {state === "done" ? (
                <CheckIcon className="q-icon s14" strokeWidth={2} />
              ) : state === "current" ? (
                <LoaderIcon className="q-icon s14 q-spin" strokeWidth={1.5} />
              ) : state === "failed" ? (
                <AlertCircleIcon className="q-icon s14" strokeWidth={1.5} />
              ) : state === "skipped" ? (
                <MinusIcon className="q-icon s14" strokeWidth={1.5} />
              ) : (
                <CircleIcon className="q-icon s14" strokeWidth={1.5} />
              )}
            </span>
            <span className="q-ssh-row-label grow">{t(`stages.${stage}`)}</span>
            {state === "skipped" ? (
              <span className="q-ssh-row-value">{t("stages.skipped")}</span>
            ) : null}
          </li>
        );
      })}
    </ol>
  );
}

/**
 * Add a computer over SSH (ADR-142): the desktop runs the person's own ssh,
 * installs or keeps a signed reind there, and connects through a tunnel it
 * owns. Test connection checks SSH, the system and the harnesses first.
 *
 * Signs in with the person's keys unless they choose a password. A password
 * lives only in this page's state: it is cleared when the target or the
 * sign-in changes, when the server refuses it and when the computer is added.
 */
export function AddSshPage() {
  const { t } = useTranslation(["ssh", "common"]);
  const [server, setServer] = useState("");
  const [username, setUsername] = useState("");
  // Hosts of the person's SSH config, for the server field (ADR-271).
  const [hosts, setHosts] = useState<readonly string[]>([]);
  const [signIn, setSignIn] = useState<SignIn>("key");
  const [password, setPassword] = useState("");
  const [phase, setPhase] = useState<Phase>({ kind: "idle" });
  const fieldId = useId();
  const passwordRef = useRef<HTMLInputElement>(null);
  const focusPassword = useRef(false);
  const reachedRef = useRef<StageName[]>([]);
  const targetRef = useRef("");

  installMockSshShell();
  const shell = sshShell();

  const hasShell = shell !== null;
  useEffect(() => {
    if (!hasShell) return;
    let gone = false;
    // An older desktop app has none to offer; the field works all the same.
    sshShell()
      ?.suggestions()
      .then(
        (names) => {
          if (!gone) setHosts(names);
        },
        () => undefined,
      );
    return () => {
      gone = true;
    };
  }, [hasShell]);

  // Each stage the shell reports for this add.
  useEffect(() => {
    if (!shell) return;
    let stop: (() => void) | null = null;
    let gone = false;
    void shell
      .onProgress((progress) => {
        if (progress.target !== targetRef.current) return;
        const stage = stageName(progress.stage);
        if (!stage || reachedRef.current.includes(stage)) return;
        reachedRef.current = [...reachedRef.current, stage];
        setPhase((current) =>
          current.kind === "adding" ? { kind: "adding", reached: reachedRef.current } : current,
        );
      })
      .then((unlisten) => {
        if (gone) unlisten();
        else stop = unlisten;
      });
    return () => {
      gone = true;
      stop?.();
    };
  }, [shell]);

  const busy = phase.kind === "testing" || phase.kind === "adding" || phase.kind === "trusting";
  const locked = !shell || busy || phase.kind === "done";
  const target = composeTarget(server, username);
  const confirmingHost = phase.kind === "hostKey" || phase.kind === "trusting";
  const showProgress = phase.kind === "adding" || phase.kind === "done";
  const ready =
    target !== "" && (signIn === "key" || password !== "") && !locked && !confirmingHost;

  // Once the field is there and enabled: Use a password, or one refused.
  useEffect(() => {
    if (!focusPassword.current || locked || signIn !== "password") return;
    focusPassword.current = false;
    passwordRef.current?.focus();
  }, [locked, signIn]);

  const reset = () => {
    if (phase.kind !== "idle") setPhase({ kind: "idle" });
  };

  const editTarget = (nextServer: string, nextUsername: string) => {
    setServer(nextServer);
    setUsername(nextUsername);
    if (composeTarget(nextServer, nextUsername) === target) return;
    // A password belongs to the server it was typed for.
    setPassword("");
    reset();
  };

  const chooseSignIn = (next: SignIn) => {
    if (next === signIn) return;
    setSignIn(next);
    setPassword("");
    reset();
  };

  const fail = (error: unknown, attempt: Attempt, reached: StageName[] | null) => {
    const failure = asFailure(error);
    const withPassword = attempt.password !== undefined;
    if (withPassword && failure.kind === "auth_needed") {
      setPassword("");
      focusPassword.current = true;
    }
    setPhase({ kind: "failed", failure, reached, withPassword });
  };

  /** Starts a Test or an Add with what the form says now. */
  const start = (then: "test" | "add") => {
    if (ready) void test(signIn === "password" ? { target, password } : { target }, then);
  };

  const test = async (attempt: Attempt, then: "test" | "add") => {
    if (!shell) return;
    setPhase({ kind: "testing" });
    try {
      const result = await shell.check(attempt.target, attempt.password);
      if (result.kind === "host_key") {
        setPhase({
          kind: "hostKey",
          token: result.token,
          host: result.host,
          fingerprints: result.fingerprints,
          then,
          attempt,
        });
        return;
      }
      if (then === "add" && result.report.target !== null) {
        await add(attempt);
        return;
      }
      setPhase({
        kind: "report",
        report: result.report,
        target: attempt.target,
        withPassword: attempt.password !== undefined,
      });
    } catch (error) {
      fail(error, attempt, null);
    }
  };

  const add = async (attempt: Attempt) => {
    if (!shell) return;
    targetRef.current = attempt.target;
    reachedRef.current = [];
    setPhase({ kind: "adding", reached: [] });
    try {
      const added = await shell.add(attempt.target, attempt.password);
      // The dev mock's computer has no real pairing to keep.
      if (mockSshActive()) noteSshComputerAdded(added.computer);
      else await adoptAdded(added);
      setPassword("");
      setPhase({ kind: "done", added, reached: reachedRef.current });
    } catch (error) {
      fail(error, attempt, reachedRef.current);
    }
  };

  const trust = async () => {
    if (!shell || phase.kind !== "hostKey") return;
    const { token, host, fingerprints, then, attempt } = phase;
    setPhase({ kind: "trusting", host, fingerprints });
    try {
      await shell.trustHostKey(token);
      await test(attempt, then);
    } catch (error) {
      fail(error, attempt, null);
    }
  };

  const onSubmit = (event: FormEvent) => {
    event.preventDefault();
    start("add");
  };

  const name = phase.kind === "done" ? phase.added.computer.label : "";

  return (
    <main className="q-main q-ac" aria-labelledby="add-ssh-title">
      <div className="q-ph-nav">
        <button type="button" className="navbtn" onClick={goBack}>
          <ChevronLeftIcon className="q-icon s22 -ms-1" strokeWidth={1.5} aria-hidden />
          {t("back")}
        </button>
        <h1 id="add-ssh-title" className="ttl">
          {t("title")}
        </h1>
        <span />
      </div>
      <div className="q-ph-body">
        <div className="q-ac-body">
          <p className="q-ssh-lead">
            {showProgress ? <span className="q-mono">{target}</span> : t("lead")}
          </p>
          {shell ? null : (
            <p className="q-pair-note" role="status">
              {t("unavailable")}
            </p>
          )}
          <form className="q-ac-sec q-ssh-form" onSubmit={onSubmit} hidden={showProgress}>
            <div className="q-ssh-target">
              <div className="q-ssh-field">
                <label htmlFor={`${fieldId}-server`}>{t("field.server")}</label>
                <SuggestInput
                  id={`${fieldId}-server`}
                  className="q-ssh-server"
                  inputClassName="q-ac-input q-ac-boxed q-mono"
                  value={server}
                  suggestions={hosts}
                  showLabel={t("common:showSuggestions")}
                  placeholder={t("field.serverPlaceholder")}
                  mono
                  disabled={locked}
                  aria-describedby={`${fieldId}-hint`}
                  onValueChange={(next) => editTarget(next, username)}
                  onBlur={() => {
                    const split = splitServer(server);
                    if (split) editTarget(split.server, split.username);
                  }}
                />
              </div>
              <div className="q-ssh-field">
                <label htmlFor={`${fieldId}-username`}>{t("field.username")}</label>
                <input
                  id={`${fieldId}-username`}
                  className="q-ac-input q-ac-boxed q-mono"
                  value={username}
                  placeholder={t("field.usernamePlaceholder")}
                  autoCapitalize="none"
                  autoComplete="off"
                  autoCorrect="off"
                  spellCheck={false}
                  disabled={locked}
                  aria-describedby={`${fieldId}-hint`}
                  onChange={(event) => editTarget(server, event.target.value)}
                />
              </div>
            </div>
            <p id={`${fieldId}-hint`} className="q-ssh-field-hint">
              <Trans
                t={t}
                i18nKey="field.hint"
                values={{ example: PORT_EXAMPLE }}
                components={{ code: <span className="q-mono" /> }}
              />
            </p>

            <div className="q-ssh-field q-ssh-signin">
              <span id={`${fieldId}-signin`}>{t("auth.label")}</span>
              <SegmentedControl
                width="full"
                aria-labelledby={`${fieldId}-signin`}
                value={signIn}
                disabled={locked}
                onValueChange={(next) => {
                  if (next) chooseSignIn(next as SignIn);
                }}
              >
                <SegmentedControlItem value="key">{t("auth.key")}</SegmentedControlItem>
                <SegmentedControlItem value="password">{t("auth.password")}</SegmentedControlItem>
              </SegmentedControl>
            </div>
            {signIn === "password" ? (
              <div className="q-ssh-field q-ssh-password">
                <label htmlFor={`${fieldId}-password`}>{t("auth.passwordLabel")}</label>
                <input
                  ref={passwordRef}
                  id={`${fieldId}-password`}
                  type="password"
                  className="q-ac-input q-ac-boxed"
                  value={password}
                  autoCapitalize="none"
                  autoComplete="off"
                  autoCorrect="off"
                  spellCheck={false}
                  disabled={locked}
                  aria-describedby={`${fieldId}-password-hint`}
                  onChange={(event) => {
                    setPassword(event.target.value);
                    reset();
                  }}
                />
                <p id={`${fieldId}-password-hint`} className="q-ssh-field-hint">
                  {t("auth.passwordHint")}
                </p>
              </div>
            ) : (
              <p className="q-ssh-field-hint">
                <Trans
                  t={t}
                  i18nKey={windowPlatform() === "windows" ? "auth.keyHintWindows" : "auth.keyHint"}
                  values={{ command: copyKeyCommand(target), path: "~/.ssh/authorized_keys" }}
                  components={{ code: <span className="q-mono" /> }}
                />
              </p>
            )}
            {confirmingHost || phase.kind === "done" ? null : (
              <div className="q-ssh-acts q-ssh-main-acts">
                <button
                  type="button"
                  className="q-btn secondary"
                  disabled={!ready}
                  onClick={() => start("test")}
                >
                  {phase.kind === "testing" ? (
                    <LoaderIcon className="q-icon s14 q-spin" strokeWidth={1.5} aria-hidden />
                  ) : null}
                  {phase.kind === "testing" ? t("testing") : t("test")}
                </button>
                <button type="submit" className="q-btn primary" disabled={!ready}>
                  {phase.kind === "adding" ? t("adding") : t("add")}
                </button>
              </div>
            )}
          </form>

          {confirmingHost ? (
            <HostKeyCard
              host={phase.host}
              fingerprints={phase.fingerprints}
              busy={phase.kind === "trusting"}
              onTrust={() => void trust()}
              onCancel={() => setPhase({ kind: "idle" })}
            />
          ) : null}

          {phase.kind === "report" ? (
            <Report report={phase.report} host={phase.target} withPassword={phase.withPassword} />
          ) : null}

          {showProgress || (phase.kind === "failed" && phase.reached !== null) ? (
            <section className="q-ac-sec">
              <Stages
                reached={phase.reached ?? []}
                failed={phase.kind === "failed"}
                done={phase.kind === "done"}
              />
            </section>
          ) : null}

          {phase.kind === "failed" ? (
            <section className="q-ac-sec">
              <FailureNote
                failure={phase.failure}
                withPassword={phase.withPassword}
                onRetry={() => start(phase.reached !== null ? "add" : "test")}
                onUsePassword={() => {
                  focusPassword.current = true;
                  chooseSignIn("password");
                }}
              />
            </section>
          ) : null}

          {phase.kind === "done" ? (
            <section className="q-ac-sec q-ssh-done" aria-live="polite">
              <h2 className="q-ssh-done-title">{t("done.title", { name })}</h2>
              <p className="q-ssh-done-body">{t("done.body")}</p>
              {phase.added.report.linger === false ? (
                <LingerNote host={phase.added.computer.target} className="q-ssh-done-note" />
              ) : null}
              <div className="q-ssh-acts">
                <button type="button" className="q-btn ghost" onClick={goBack}>
                  {t("done.close")}
                </button>
                <button
                  type="button"
                  className="q-btn primary"
                  onClick={() => {
                    openSshComputer(phase.added.computer.id);
                    navigate({ kind: "inbox" });
                  }}
                >
                  {t("done.open", { name })}
                </button>
              </div>
            </section>
          ) : null}
        </div>
      </div>
    </main>
  );
}
