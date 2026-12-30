import "@/styles/ssh.css";

import { PlusIcon, TerminalSquareIcon } from "lucide-react";
import { type FormEvent, useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import { TwoStepNote, useTwoStep } from "@/components/common/twoStep";
import type { SshComputer, SshFailureKind, SshForwardState } from "@/lib/platform/sshShell";
import { isSshFailure, sshShell } from "@/lib/platform/sshShell";
import { navigate, sliceFor, useApp } from "@/lib/store/appStore";
import { sshMachineKey } from "@/lib/store/machines";
import { pushToast } from "@/lib/toast";
import { cn } from "@/lib/utils";
import { installMockSshShell, mockSshConnection } from "./mockSshShell";
import { ADD_SSH_ROUTE } from "./routes";
import { pairAgain, removeSshComputer } from "./sshActions";
import { SSH_REFUSED_CODES, startSshComputers, useSshComputers } from "./sshComputers";

type Tone = "on" | "off" | "wait";

/** A row's status, as a kind the row words. */
export type SshRowStatus =
  | { tone: "on"; kind: "connected" }
  | { tone: "wait"; kind: "connecting" }
  | { tone: "off"; kind: "stopped" }
  | { tone: "off"; kind: "refused" }
  | { tone: "off"; kind: "retrying"; seconds: number; reason: SshFailureKind };

/**
 * The app's connection while the tunnel is up, else the tunnel's own state.
 * A computer that refused this device's key over a healthy tunnel (revoked
 * there, or a pairing that never finished) is "refused": the connection
 * stops dialing it, so only Pair again helps.
 */
export function sshRowStatus(
  forward: SshForwardState,
  connection: string | undefined,
  errorCode: string | null = null,
): SshRowStatus {
  if (forward === "stopped") return { tone: "off", kind: "stopped" };
  if (typeof forward === "object") {
    return {
      tone: "off",
      kind: "retrying",
      seconds: Math.max(1, Math.round(forward.waiting.retry_in_ms / 1000)),
      reason: forward.waiting.reason,
    };
  }
  if (forward === "up" && connection === "online") return { tone: "on", kind: "connected" };
  if (connection === "offline" && errorCode !== null && SSH_REFUSED_CODES.has(errorCode)) {
    return { tone: "off", kind: "refused" };
  }
  return { tone: "wait", kind: "connecting" };
}

function useStatus(computer: SshComputer): { tone: Tone; text: string; refused: boolean } {
  const { t } = useTranslation(["ssh"]);
  const key = sshMachineKey(computer.id);
  const connection = useApp((state) => sliceFor(key, state)?.connection.status);
  const errorCode = useApp((state) => sliceFor(key, state)?.connection.error?.code ?? null);
  // The dev mock's demo computer is never dialed; it says how it would answer.
  const mocked = mockSshConnection(computer.id);
  const status = mocked
    ? sshRowStatus(computer.forward, mocked.status, mocked.code)
    : sshRowStatus(computer.forward, connection, errorCode);
  const refused = status.kind === "refused";
  switch (status.kind) {
    case "connected":
      return { tone: status.tone, text: t("settings.status.connected"), refused };
    case "refused":
      return { tone: status.tone, text: t("settings.status.refused"), refused };
    case "connecting":
      return { tone: status.tone, text: t("settings.status.connecting"), refused };
    case "stopped":
      return { tone: status.tone, text: t("settings.status.stopped"), refused };
    case "retrying":
      return {
        tone: status.tone,
        // Signing in waits for the person, not for a timer.
        text:
          status.reason === "auth_needed"
            ? t("failure.auth_needed.title")
            : `${t(`failure.${status.reason}.title`)} · ${t("settings.status.retrying", { seconds: status.seconds })}`,
        refused,
      };
  }
}

/**
 * Signs in to one computer with a password. It lives in this form's state
 * only and goes when the form does: sent, cancelled or left.
 */
function PasswordForm({
  target,
  refused,
  onSubmit,
  onCancel,
}: {
  target: string;
  refused: boolean;
  onSubmit: (password: string) => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation(["ssh", "common"]);
  const id = useId();
  const [password, setPassword] = useState("");
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (password !== "") onSubmit(password);
  };
  return (
    <form className="q-ssh-signin-form" onSubmit={submit}>
      <label htmlFor={id}>{t("settings.passwordFor", { target })}</label>
      <div className="q-ssh-signin-row">
        <input
          id={id}
          // Only when the person opened it: a refusal arrives later, and must
          // not take the focus from what they are doing then.
          // biome-ignore lint/a11y/noAutofocus: opened to type here.
          autoFocus={!refused}
          type="password"
          className="q-input q-ssh-signin-input"
          value={password}
          autoCapitalize="none"
          autoComplete="off"
          autoCorrect="off"
          spellCheck={false}
          aria-invalid={refused || undefined}
          aria-describedby={`${id}-hint`}
          onChange={(event) => setPassword(event.target.value)}
        />
        <button type="button" className="q-btn ghost sm" onClick={onCancel}>
          {t("common:cancel")}
        </button>
        <button type="submit" className="q-btn primary sm" disabled={password === ""}>
          {t("settings.signIn")}
        </button>
      </div>
      {refused ? (
        <p className="q-ssh-signin-note q-danger" role="alert">
          {t("auth.refused.title")}
        </p>
      ) : null}
      <p id={`${id}-hint`} className="q-ssh-signin-note">
        {t("auth.passwordHint")}
      </p>
    </form>
  );
}

function Row({ computer }: { computer: SshComputer }) {
  const { t } = useTranslation(["ssh", "common"]);
  const status = useStatus(computer);
  const removal = useTwoStep<"remove">(computer.id);
  const confirming = removal.armed !== null;
  const [busy, setBusy] = useState(false);
  const name = computer.label;

  // The shell has no way to sign in: the keys were refused, or a password it
  // held only in memory went with the last quit.
  const { forward } = computer;
  const needsSignIn = typeof forward === "object" && forward.waiting.reason === "auth_needed";
  const [signingIn, setSigningIn] = useState<"forward" | "pair" | "pairRefused" | null>(null);
  // A password sent from here: once the forward dialed with it and still waits
  // to sign in, the server refused it.
  const [sent, setSent] = useState<"no" | "sent" | "dialed">("no");
  const refused =
    signingIn === "pairRefused" ||
    (needsSignIn && forward.waiting.retry_in_ms === 0 && sent === "dialed");

  useEffect(() => {
    if (forward === "connecting") setSent((now) => (now === "sent" ? "dialed" : now));
    if (forward !== "up") {
      setSigningIn((now) => (now === "forward" ? now : null));
    }
    if (forward === "up" || forward === "stopped") {
      setSigningIn(null);
      setSent("no");
    }
  }, [forward]);

  const closeSignIn = () => {
    setSigningIn(null);
    setSent("no");
  };

  const toastFailure = (error: unknown) => {
    const failure = isSshFailure(error)
      ? error
      : {
          kind: "other" as const,
          detail: error instanceof Error ? error.message : String(error),
        };
    pushToast({
      variant: "error",
      title: t(`failure.${failure.kind}.title`),
      // A keychain that could not be read says what to do, not its error.
      description:
        failure.kind === "keys_unreadable"
          ? t("failure.keys_unreadable.hint")
          : failure.detail || t(`failure.${failure.kind}.hint`),
    });
  };

  /** Dials now: with `password`, or with the person's keys. */
  const reconnect = async (password?: string) => {
    setSigningIn(null);
    setSent(password === undefined ? "no" : forward === "connecting" ? "dialed" : "sent");
    try {
      await sshShell()?.reconnect(computer.id, password);
    } catch (error) {
      setSent("no");
      toastFailure(error);
    }
  };

  const remove = async () => {
    setBusy(true);
    try {
      const { revoked } = await removeSshComputer(computer.id);
      pushToast(
        revoked
          ? { variant: "success", title: t("settings.removed", { name }) }
          : {
              variant: "info",
              title: t("settings.removed", { name }),
              description: t("settings.notRevoked", { name }),
            },
      );
    } catch (error) {
      // The computer stays listed, so Remove can be tried again.
      toastFailure(error);
      setBusy(false);
    }
  };

  const askRemove = removal.button("remove", () => void remove());

  const again = async (password?: string) => {
    setBusy(true);
    closeSignIn();
    try {
      await pairAgain(computer.id, password);
      pushToast({ variant: "success", title: t("settings.pairedAgain", { name }) });
    } catch (error) {
      // The tunnel can still be healthy after the server's SSH login changed.
      if (isSshFailure(error) && error.kind === "auth_needed") {
        setSigningIn(password === undefined ? "pair" : "pairRefused");
      } else {
        toastFailure(error);
      }
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="q-field q-field-auto q-ssh-host">
      <div className="lab">
        <div className="t">{name}</div>
        <div className="s q-ssh-host-sub">
          <span className="q-mono">{computer.target}</span>
          <span
            className={cn(
              "q-dot",
              status.tone === "on" ? "on" : status.tone === "wait" ? "warn" : "off",
            )}
            aria-hidden
          />
          <span>{status.text}</span>
        </div>
        <TwoStepNote id={removal.noteId("remove")} className="s q-ssh-confirm">
          {confirming ? t("settings.removeBody") : null}
        </TwoStepNote>
      </div>
      <div className="ctl">
        {confirming ? (
          <button
            key="cancel"
            type="button"
            className="q-btn ghost sm"
            disabled={busy}
            {...removal.cancel}
          >
            {t("common:cancel")}
          </button>
        ) : null}
        <button
          key="remove"
          type="button"
          className={confirming ? "q-btn danger sm" : "q-btn ghost danger sm"}
          disabled={busy}
          {...askRemove}
          onClick={(event) => {
            closeSignIn();
            askRemove.onClick(event);
          }}
        >
          <SwapLabel
            labels={[t("settings.remove"), t("settings.removeConfirm", { name })]}
            on={confirming}
          />
        </button>
        {confirming ? null : (
          <>
            {typeof forward === "object" ? (
              <button type="button" className="q-btn secondary sm" onClick={() => void reconnect()}>
                <SwapLabel
                  labels={[t("settings.reconnect"), t("settings.tryKey")]}
                  on={needsSignIn}
                />
              </button>
            ) : null}
            {needsSignIn && !signingIn && !refused ? (
              <button
                type="button"
                className="q-btn secondary sm"
                onClick={() => setSigningIn("forward")}
              >
                {t("auth.usePassword")}
              </button>
            ) : null}
            {status.refused ? (
              <button
                type="button"
                className="q-btn secondary sm"
                disabled={busy}
                onClick={() => void again()}
              >
                {t("settings.pairAgain")}
              </button>
            ) : null}
          </>
        )}
      </div>
      {(signingIn || refused) && !confirming ? (
        <PasswordForm
          target={computer.target}
          refused={refused}
          onSubmit={(password) => {
            if (signingIn === "pair" || signingIn === "pairRefused") void again(password);
            else void reconnect(password);
          }}
          onCancel={closeSignIn}
        />
      ) : null}
    </div>
  );
}

/**
 * Settings → Hosts → Over SSH (ADR-142): the computers this desktop added
 * over SSH, the state of each one's tunnel, and pair again or remove.
 */
export function SshComputersSection() {
  const { t } = useTranslation(["ssh"]);
  installMockSshShell();
  useEffect(() => startSshComputers(), []);
  const { computers } = useSshComputers();
  return (
    <div className="q-group">
      <div className="q-ssh-group-head">
        <h2>{t("settings.heading")}</h2>
        <button
          type="button"
          className="q-btn secondary sm"
          onClick={() => navigate(ADD_SSH_ROUTE)}
        >
          <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("settings.add")}
        </button>
      </div>
      {computers.length === 0 ? (
        <div className="q-ssh-empty">
          <TerminalSquareIcon className="q-icon s16" strokeWidth={1.5} aria-hidden />
          <p className="desc">{t("settings.empty")}</p>
        </div>
      ) : (
        computers.map((computer) => (
          // A changed target is another row: nothing typed for the old one stays.
          <Row key={`${computer.id} ${computer.target}`} computer={computer} />
        ))
      )}
    </div>
  );
}
