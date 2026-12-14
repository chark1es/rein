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

import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "@/components/ui/collapsible";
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
import { ADD_COMPUTER_ROUTE } from "@/lib/router";
import { navigate } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

import { installMockSshShell, mockSshActive } from "./mockSshShell";
import { adoptAdded, openSshComputer } from "./sshActions";
import { noteSshComputerAdded } from "./sshComputers";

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

/** The stages an add walks, in order. */
const STAGES = ["checking", "fetching", "uploading", "starting", "pairing", "forwarding"] as const;
type StageName = (typeof STAGES)[number];

type Phase =
  | { kind: "idle" }
  | { kind: "testing" }
  | {
      kind: "hostKey";
      token: string;
      host: string;
      fingerprints: SshFingerprint[];
      then: "test" | "add";
    }
  | { kind: "trusting"; host: string; fingerprints: SshFingerprint[] }
  | { kind: "report"; report: SshHostReport }
  | { kind: "adding"; reached: StageName[] }
  | { kind: "done"; added: SshAdded; reached: StageName[] }
  | { kind: "failed"; failure: SshFailure; reached: StageName[] | null };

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

function FailureNote({ failure, onRetry }: { failure: SshFailure; onRetry: () => void }) {
  const { t } = useTranslation(["ssh", "common"]);
  return (
    <div className="q-ssh-failure" role="alert">
      <AlertCircleIcon className="q-icon s16 q-ssh-failure-icon" strokeWidth={1.5} aria-hidden />
      <div className="grow min-w-0">
        <div className="q-ssh-failure-title">{t(`failure.${failure.kind}.title`)}</div>
        <p className="q-ssh-failure-hint">{t(`failure.${failure.kind}.hint`)}</p>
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
        <button type="button" className="q-btn secondary sm q-ssh-retry" onClick={onRetry}>
          {t("retry")}
        </button>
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

function Report({ report, host }: { report: SshHostReport; host: string }) {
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
        <ReportRow label={t("report.ssh")} value={t("report.sshOk")} ok />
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
 */
export function AddSshPage() {
  const { t } = useTranslation(["ssh", "common"]);
  const [value, setValue] = useState("");
  const [phase, setPhase] = useState<Phase>({ kind: "idle" });
  const fieldId = useId();
  const hintId = useId();
  const reachedRef = useRef<StageName[]>([]);
  const targetRef = useRef("");

  installMockSshShell();
  const shell = sshShell();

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
  const ready = value.trim().length > 0 && !busy;

  const test = async (then: "test" | "add" = "test") => {
    if (!shell) return;
    const target = value.trim();
    setPhase({ kind: "testing" });
    try {
      const result = await shell.check(target);
      if (result.kind === "host_key") {
        setPhase({
          kind: "hostKey",
          token: result.token,
          host: result.host,
          fingerprints: result.fingerprints,
          then,
        });
        return;
      }
      if (then === "add" && result.report.target !== null) {
        await add();
        return;
      }
      setPhase({ kind: "report", report: result.report });
    } catch (error) {
      setPhase({ kind: "failed", failure: asFailure(error), reached: null });
    }
  };

  const add = async () => {
    if (!shell) return;
    const target = value.trim();
    targetRef.current = target;
    reachedRef.current = [];
    setPhase({ kind: "adding", reached: [] });
    try {
      const added = await shell.add(target);
      // The dev mock's computer has no real pairing to keep.
      if (mockSshActive()) noteSshComputerAdded(added.computer);
      else await adoptAdded(added);
      setPhase({ kind: "done", added, reached: reachedRef.current });
    } catch (error) {
      setPhase({ kind: "failed", failure: asFailure(error), reached: reachedRef.current });
    }
  };

  const trust = async () => {
    if (!shell || phase.kind !== "hostKey") return;
    const { token, host, fingerprints, then } = phase;
    setPhase({ kind: "trusting", host, fingerprints });
    try {
      await shell.trustHostKey(token);
      await test(then);
    } catch (error) {
      setPhase({ kind: "failed", failure: asFailure(error), reached: null });
    }
  };

  const onSubmit = (event: FormEvent) => {
    event.preventDefault();
    if (ready) void test("add");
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
          <p className="q-ssh-lead">{t("lead")}</p>
          {shell ? null : (
            <p className="q-pair-note" role="status">
              {t("unavailable")}
            </p>
          )}
          <section className="q-ac-sec" aria-labelledby={fieldId}>
            <form className="q-ph-group q-ac-paste" onSubmit={onSubmit}>
              <label className="sr-only" id={`${fieldId}-label`} htmlFor={fieldId}>
                {t("field.label")}
              </label>
              <input
                id={fieldId}
                className="q-ac-input q-mono"
                value={value}
                placeholder={t("field.placeholder")}
                autoCapitalize="none"
                autoComplete="off"
                autoCorrect="off"
                spellCheck={false}
                disabled={!shell || busy || phase.kind === "done"}
                aria-describedby={hintId}
                onChange={(event) => {
                  setValue(event.target.value);
                  if (phase.kind !== "idle") setPhase({ kind: "idle" });
                }}
              />
            </form>
            <p id={hintId} className="q-pair-note">
              {t("field.hint")}
            </p>
            {phase.kind === "done" ? null : (
              <div className="q-ssh-acts q-ssh-main-acts">
                <button
                  type="button"
                  className="q-btn secondary"
                  disabled={!ready || !shell}
                  onClick={() => void test("test")}
                >
                  {phase.kind === "testing" ? (
                    <LoaderIcon className="q-icon s14 q-spin" strokeWidth={1.5} aria-hidden />
                  ) : null}
                  {phase.kind === "testing" ? t("testing") : t("test")}
                </button>
                <button
                  type="button"
                  className="q-btn primary"
                  disabled={!ready || !shell}
                  onClick={() => void test("add")}
                >
                  {phase.kind === "adding" ? t("adding") : t("add")}
                </button>
              </div>
            )}
          </section>

          {phase.kind === "hostKey" || phase.kind === "trusting" ? (
            <HostKeyCard
              host={phase.host}
              fingerprints={phase.fingerprints}
              busy={phase.kind === "trusting"}
              onTrust={() => void trust()}
              onCancel={() => setPhase({ kind: "idle" })}
            />
          ) : null}

          {phase.kind === "report" ? <Report report={phase.report} host={value.trim()} /> : null}

          {phase.kind === "adding" ||
          phase.kind === "done" ||
          (phase.kind === "failed" && phase.reached !== null) ? (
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
                onRetry={() => void test(phase.reached !== null ? "add" : "test")}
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
