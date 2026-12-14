import { PlusIcon, TerminalSquareIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import type { SshComputer, SshFailureKind, SshForwardState } from "@/lib/platform/sshShell";
import { isSshFailure, sshShell } from "@/lib/platform/sshShell";
import { navigate, useApp } from "@/lib/store/appStore";
import { sshMachineKey } from "@/lib/store/machines";
import { pushToast } from "@/lib/toast";
import { cn } from "@/lib/utils";
import { installMockSshShell } from "./mockSshShell";
import { ADD_SSH_ROUTE } from "./routes";
import { pairAgain, removeSshComputer } from "./sshActions";
import { startSshComputers, useSshComputers } from "./sshComputers";

type Tone = "on" | "off" | "wait";

/** A row's status, as a kind the row words. */
export type SshRowStatus =
  | { tone: "on"; kind: "connected" }
  | { tone: "wait"; kind: "connecting" }
  | { tone: "off"; kind: "stopped" }
  | { tone: "off"; kind: "retrying"; seconds: number; reason: SshFailureKind };

/** The app's connection while the tunnel is up, else the tunnel's own state. */
export function sshRowStatus(
  forward: SshForwardState,
  connection: string | undefined,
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
  return { tone: "wait", kind: "connecting" };
}

function useStatus(computer: SshComputer): { tone: Tone; text: string } {
  const { t } = useTranslation(["ssh"]);
  const key = sshMachineKey(computer.id);
  const connection = useApp((state) =>
    state.focus === key ? state.connection.status : state.elsewhere[key]?.connection.status,
  );
  const status = sshRowStatus(computer.forward, connection);
  switch (status.kind) {
    case "connected":
      return { tone: status.tone, text: t("settings.status.connected") };
    case "connecting":
      return { tone: status.tone, text: t("settings.status.connecting") };
    case "stopped":
      return { tone: status.tone, text: t("settings.status.stopped") };
    case "retrying":
      return {
        tone: status.tone,
        text: `${t(`failure.${status.reason}.title`)} · ${t("settings.status.retrying", { seconds: status.seconds })}`,
      };
  }
}

function Row({ computer }: { computer: SshComputer }) {
  const { t } = useTranslation(["ssh", "common"]);
  const status = useStatus(computer);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const name = computer.label;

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
      const failure = isSshFailure(error)
        ? error
        : {
            kind: "other" as const,
            detail: error instanceof Error ? error.message : String(error),
          };
      pushToast({
        variant: "error",
        title: t(`failure.${failure.kind}.title`),
        description: failure.detail || t(`failure.${failure.kind}.hint`),
      });
      setBusy(false);
    }
  };

  const again = async () => {
    setBusy(true);
    try {
      await pairAgain(computer.id);
      pushToast({ variant: "success", title: t("settings.pairedAgain", { name }) });
    } catch (error) {
      const kind =
        typeof error === "object" && error !== null && "kind" in error
          ? String((error as { kind: unknown }).kind)
          : "other";
      pushToast({
        variant: "error",
        title: t(`failure.${kind as SshFailureKind}.title`),
        description: t(`failure.${kind as SshFailureKind}.hint`),
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="q-field q-ssh-host">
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
        {confirming ? <p className="s q-ssh-confirm">{t("settings.removeBody")}</p> : null}
      </div>
      <div className="ctl">
        {confirming ? (
          <>
            <button
              type="button"
              className="q-btn ghost sm"
              disabled={busy}
              onClick={() => setConfirming(false)}
            >
              {t("common:cancel")}
            </button>
            <button
              type="button"
              className="q-btn danger sm"
              disabled={busy}
              onClick={() => void remove()}
            >
              {t("settings.removeConfirm", { name })}
            </button>
          </>
        ) : (
          <>
            {typeof computer.forward === "object" ? (
              <button
                type="button"
                className="q-btn ghost sm"
                onClick={() => void sshShell()?.reconnect(computer.id)}
              >
                {t("settings.reconnect")}
              </button>
            ) : null}
            <button
              type="button"
              className="q-btn ghost sm"
              disabled={busy}
              onClick={() => void again()}
            >
              {t("settings.pairAgain")}
            </button>
            <button
              type="button"
              className="q-btn ghost sm"
              disabled={busy}
              onClick={() => setConfirming(true)}
            >
              {t("settings.remove")}
            </button>
          </>
        )}
      </div>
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
        computers.map((computer) => <Row key={computer.id} computer={computer} />)
      )}
    </div>
  );
}
