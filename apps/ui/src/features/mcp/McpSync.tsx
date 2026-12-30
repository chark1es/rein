/**
 * MCP sync between the account's computers on the MCP page (ADR-136).
 *
 * Sync runs by itself on the computer; this only says where it stands, links
 * to the account switch when it is off, lets the person settle a conflict,
 * and asks before secrets go to or come from a computer the person has not
 * confirmed here ("Send MCP secrets to …?" when it needs them, "Accept MCP
 * secrets from …?" when it confirmed this one), comparing a key fingerprint
 * shown on both screens. Secrets flow between two computers once each
 * confirmed the other. Secret values never reach the app: a server whose
 * values have not arrived says it is waiting for them, and on what.
 */

import {
  CloudOffIcon,
  KeyRoundIcon,
  RotateCwIcon,
  TriangleAlertIcon,
  WifiOffIcon,
} from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Button } from "@/components/ui/button";
import { attachedToLocalDaemon } from "@/features/remote/computerSignIn";
import type { McpServerView, McpSyncConflict, McpSyncHold, McpSyncMachine } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { useNow } from "@/hooks/use-now";
import { readBootConfig } from "@/lib/client/config";
import { formatList, i18n } from "@/lib/i18n";
import { formatRelativeTime } from "@/lib/i18n/durations";
import { navigate, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { transportSummary } from "./labels";
import { confirmMcpMachine, resolveMcpSync, useMcp } from "./store";

function openAccountSettings() {
  navigate({ kind: "placeholder", surface: "settings", path: "/settings/account" });
}

/** One quiet line: synced, syncing, off (with the way to turn it on), offline. */
export function McpSyncLine() {
  const sync = useMcp((state) => state.sync);
  const waitingOn = useNames("waiting_on");
  const acceptHere = useNames("accept_here");
  const connection = useApp((state) => state.connection.status);
  const now = useNow();
  const { t } = useTranslation(["library"]);
  // Nothing to say before the daemon answered, or while it is signed out
  // (servers simply stay on this computer).
  if (!sync || sync.state === "signed_out" || connection === "offline") return null;

  let icon = <RotateCwIcon className="q-icon s14" aria-hidden />;
  let tone = "q-faint";
  let text: React.ReactNode;
  if (sync.state === "off") {
    icon = <CloudOffIcon className="q-icon s14" aria-hidden />;
    text = (
      <>
        {t("mcp.sync.off")}{" "}
        <button type="button" className="q-link" onClick={openAccountSettings}>
          {t("mcp.sync.openSettings")}
        </button>
      </>
    );
  } else if (sync.state === "needs_update") {
    icon = <CloudOffIcon className="q-icon s14" aria-hidden />;
    text = t("mcp.sync.needsUpdate");
  } else if (sync.state === "offline") {
    icon = <WifiOffIcon className="q-icon s14" aria-hidden />;
    text = t("mcp.sync.offline");
  } else if (sync.state === "syncing") {
    text = t("mcp.sync.syncing");
  } else if (sync.last_sync) {
    tone = "q-ok";
    text = t("mcp.sync.synced", { when: formatRelativeTime(sync.last_sync, now) });
  } else {
    text = t("mcp.sync.first");
  }
  return (
    <div className="q-skill-sync" role="status">
      <span className={cn("inline-flex", tone)}>{icon}</span>
      <span className="grow">
        {text}
        {sync.waiting > 0 ? (
          <span>
            {" "}
            · {t("mcp.sync.waitingCount", { count: sync.waiting })}
            {acceptHere
              ? ` · ${t("mcp.sync.acceptHere", { machines: acceptHere })}`
              : waitingOn
                ? ` · ${t("mcp.sync.needsOnline", { machines: waitingOn })}`
                : null}
          </span>
        ) : null}
        {sync.fingerprint && sync.state !== "off" ? (
          <span className="block q-faint">
            {t("mcp.sync.thisKey")} <span className="q-mono">{sync.fingerprint}</span>
          </span>
        ) : null}
      </span>
    </div>
  );
}

const NO_NAMES: string[] = [];

/**
 * Computers named by one of the status' wait lists, joined the way the
 * language joins alternatives ("desk or studio"); null when it names none:
 * - `waiting_on`: confirmed on both sides, the secrets come once one is
 *   online;
 * - `accept_here`: they confirmed this computer, accepting one here helps;
 * - `confirm_on`: confirmed here, accepting this computer there helps.
 */
function useNames(list: "waiting_on" | "accept_here" | "confirm_on"): string | null {
  const names = useMcp((state) => state.sync?.[list] ?? NO_NAMES);
  return names.length > 0 ? formatList(names, "disjunction") : null;
}

/**
 * Whether this app may answer "Send MCP secrets to …?": only the app on the
 * computer itself (the daemon refuses a remote client), or the mock daemon.
 */
function canConfirmHere(): boolean {
  return attachedToLocalDaemon() || readBootConfig().mock;
}

function ConfirmMachine({ machine, local }: { machine: McpSyncMachine; local: boolean }) {
  const { t } = useTranslation(["library"]);
  const busy = useMcp((state) => Boolean(state.pending[`${machine.device_id}:confirm`]));
  // It confirmed this computer ("Accept …?"), or needs what this one holds
  // ("Send …?"); answering yes means the same either way: both directions,
  // for the key shown.
  const accept = machine.ask === "accept";
  return (
    <div className="q-conflict q-ask">
      <KeyRoundIcon className="q-icon q-faint" aria-hidden />
      <div className="grow min-w-0">
        <div className="t">
          {accept
            ? t("mcp.sync.acceptTitle", { name: machine.name })
            : t("mcp.sync.confirmTitle", { name: machine.name })}
        </div>
        <div className="q-muted text-xs mt-0.5">
          {accept
            ? t("mcp.sync.acceptBody", { name: machine.name })
            : t("mcp.sync.confirmBody", { name: machine.name })}
        </div>
        {machine.key_changed ? (
          <div className="q-warn text-xs mt-1">{t("mcp.sync.keyChanged")}</div>
        ) : null}
        <div className="q-fingerprint mt-2">
          <span className="sr-only">{t("mcp.sync.fingerprintLabel")}: </span>
          {machine.fingerprint}
        </div>
        {local ? (
          <div className="q-acts">
            <Button
              variant="secondary"
              disabled={busy}
              onClick={() => void confirmMcpMachine(machine.device_id, machine.fingerprint, false)}
            >
              {t("mcp.sync.confirmDecline")}
            </Button>
            <Button
              disabled={busy}
              onClick={() => void confirmMcpMachine(machine.device_id, machine.fingerprint, true)}
            >
              <SwapLabel
                labels={[t("mcp.sync.confirmSend"), t("mcp.sync.confirmAccept")]}
                on={accept}
              />
            </Button>
          </div>
        ) : (
          <div className="q-faint text-xs mt-2">{t("mcp.sync.confirmLocalOnly")}</div>
        )}
      </div>
    </div>
  );
}

const NO_MACHINES: McpSyncMachine[] = [];

/**
 * Computers the person has not decided about here that need secrets this
 * one holds, or that confirmed this one, each with its fingerprint; and, on
 * a computer no other one has confirmed yet, what to do on another one (on
 * the ones confirmed here, when there are some).
 */
export function McpConfirmMachines() {
  const machines = useMcp((state) => state.sync?.confirm ?? NO_MACHINES);
  const awaiting = useMcp((state) => Boolean(state.sync?.awaiting_confirmation));
  const fingerprint = useMcp((state) => state.sync?.fingerprint ?? null);
  const confirmOn = useNames("confirm_on");
  const isPhone = useIsPhone();
  const { t } = useTranslation(["library"]);
  if (machines.length === 0 && !awaiting) return null;
  const local = canConfirmHere();
  return (
    <div className="q-sec" style={{ marginTop: 0 }}>
      {machines.length > 0 ? (
        <>
          <div className="q-sec-h">
            <h2>{t("mcp.sync.confirmSection")}</h2>
            {isPhone ? null : <span className="aside">{t("mcp.sync.confirmAside")}</span>}
          </div>
          <div className="grid gap-2">
            {machines.map((machine) => (
              <ConfirmMachine key={machine.device_id} machine={machine} local={local} />
            ))}
          </div>
        </>
      ) : null}
      {awaiting ? (
        <div className="q-conflict q-ask" role="status">
          <KeyRoundIcon className="q-icon q-faint" aria-hidden />
          <div className="grow min-w-0">
            <div className="t">
              {confirmOn
                ? t("mcp.sync.awaitingOnTitle", { machines: confirmOn })
                : t("mcp.sync.awaitingTitle")}
            </div>
            <div className="q-muted text-xs mt-0.5">
              {confirmOn
                ? t("mcp.sync.awaitingOnBody", { machines: confirmOn })
                : t("mcp.sync.awaitingBody")}
            </div>
            {fingerprint ? (
              <div className="q-fingerprint mt-2">
                <span className="sr-only">{t("mcp.sync.fingerprintLabel")}: </span>
                {fingerprint}
              </div>
            ) : null}
          </div>
        </div>
      ) : null}
    </div>
  );
}

/** Where a server's synced state comes from, for its header. */
export function syncNote(server: McpServerView): string | null {
  const machine = server.sync?.from_machine;
  return machine ? i18n.t("library:mcp.sync.from", { machine }) : null;
}

const HELD_KEYS = {
  missing_value: "mcp.sync.heldMissing",
  values_too_large: "mcp.sync.heldValuesTooLarge",
  definition_too_large: "mcp.sync.heldDefinitionTooLarge",
} as const satisfies Record<McpSyncHold, string>;

/** The names in one of a waiting server's lists, as one phrase. */
function namesOf(list: readonly string[] | undefined): string | null {
  return list && list.length > 0 ? formatList(list, "disjunction") : null;
}

/**
 * A server synced here whose secrets have not arrived from another computer,
 * or one of this computer's that does not sync, and why. A waiting server
 * names what helps for the very revision it waits on (review round 8): the
 * computers that hold it, by what each lacks (accepting one here, one coming
 * online, or this computer being accepted on one). Without that, it says
 * only that it waits; the sync card above says what the account lacks.
 */
export function McpWaitingBanner({ server }: { server: McpServerView }) {
  const { t } = useTranslation(["library"]);
  if (server.sync?.held_back) {
    const reason = server.sync.held_reason;
    return (
      <div className="q-banner wrap" role="status">
        <span className="ic">
          <TriangleAlertIcon className="q-icon s14" aria-hidden />
        </span>
        <span className="grow">{t(reason ? HELD_KEYS[reason] : "mcp.sync.heldBack")}</span>
      </div>
    );
  }
  if (!server.sync?.waiting) return null;
  const wait = server.sync.wait;
  const acceptHere = namesOf(wait?.accept_here);
  const waitingOn = namesOf(wait?.waiting_on);
  const confirmOn = namesOf(wait?.confirm_on);
  const running = server.status !== "waiting";
  let text: string;
  if (running) text = t("mcp.sync.updateWaiting");
  else if (acceptHere) text = t("mcp.sync.waitingAccept", { machines: acceptHere });
  else if (waitingOn) text = t("mcp.sync.waitingOn", { machines: waitingOn });
  else if (confirmOn) text = t("mcp.sync.waitingConfirmOn", { machines: confirmOn });
  else text = t("mcp.sync.waitingBody");
  return (
    <div className="q-banner wrap" role="status">
      <span className="ic">
        <RotateCwIcon className="q-icon s14" aria-hidden />
      </span>
      <span className="grow">{text}</span>
    </div>
  );
}

function KeepBoth({ conflict, close }: { conflict: McpSyncConflict; close: () => void }) {
  const { t } = useTranslation(["library", "common"]);
  const [name, setName] = useState(`${conflict.server}-2`);
  const busy = useMcp((state) => Boolean(state.pending[`${conflict.id}:resolve`]));
  return (
    <form
      className="grid gap-2"
      onSubmit={(event) => {
        event.preventDefault();
        void resolveMcpSync(conflict.id, { action: "keep_both", name: name.trim() }).then(
          (done) => {
            if (done) close();
          },
        );
      }}
    >
      <label className="grid gap-1 text-xs">
        <span className="q-muted">{t("mcp.sync.keepBothName")}</span>
        <input
          className="q-input q-mono"
          value={name}
          onChange={(event) => setName(event.target.value)}
          spellCheck={false}
          autoCapitalize="none"
          autoCorrect="off"
          autoComplete="off"
        />
      </label>
      <div className="flex justify-end">
        <Button type="submit" disabled={busy || name.trim().length === 0}>
          {t("mcp.sync.keepBoth")}
        </Button>
      </div>
    </form>
  );
}

function ConflictRow({ conflict }: { conflict: McpSyncConflict }) {
  const { t } = useTranslation(["library", "common"]);
  const busy = useMcp((state) => Boolean(state.pending[`${conflict.id}:resolve`]));
  const [renaming, setRenaming] = useState(false);
  const sameName = conflict.kind === "same_name";
  return (
    <div className="q-conflict">
      <TriangleAlertIcon className="q-icon q-warn" aria-hidden />
      <div className="grow min-w-0">
        <div className="t">
          {sameName
            ? t("mcp.sync.sameNameTitle", { name: conflict.server })
            : t("mcp.sync.changedTitle", { name: conflict.server })}
        </div>
        <div className="q-muted text-xs mt-0.5">
          {sameName ? t("mcp.sync.sameNameBody") : t("mcp.sync.changedBody")}
        </div>
        <div className="q-faint text-xs mt-1 truncate">
          {t("mcp.sync.mine")} <span className="q-mono">{transportSummary(conflict.mine)}</span>
        </div>
        {conflict.theirs ? (
          <div className="q-faint text-xs truncate">
            {t("mcp.sync.theirs")}{" "}
            <span className="q-mono">{transportSummary(conflict.theirs)}</span>
          </div>
        ) : null}
        <div className="q-acts">
          <Button
            variant="secondary"
            disabled={busy}
            onClick={() => void resolveMcpSync(conflict.id, { action: "keep_mine" })}
          >
            {t("mcp.sync.keepMine")}
          </Button>
          <Button
            variant="secondary"
            disabled={busy}
            onClick={() => void resolveMcpSync(conflict.id, { action: "use_synced" })}
          >
            {t("mcp.sync.useSynced")}
          </Button>
          <Button
            variant="secondary"
            disabled={busy}
            aria-expanded={renaming}
            aria-label={
              renaming ? t("common:cancel") : t("mcp.sync.keepBothLabel", { name: conflict.server })
            }
            onClick={() => setRenaming(!renaming)}
          >
            <SwapLabel labels={[t("mcp.sync.keepBothTrigger"), t("common:cancel")]} on={renaming} />
          </Button>
        </div>
        {renaming ? (
          <div className="mt-2">
            <KeepBoth conflict={conflict} close={() => setRenaming(false)} />
          </div>
        ) : null}
      </div>
    </div>
  );
}

const NO_CONFLICTS: McpSyncConflict[] = [];

/** Conflicts sync found, each with what to keep. */
export function McpSyncConflicts() {
  const conflicts = useMcp((state) => state.sync?.conflicts ?? NO_CONFLICTS);
  const isPhone = useIsPhone();
  const { t } = useTranslation(["library"]);
  if (conflicts.length === 0) return null;
  return (
    <div className="q-sec" style={{ marginTop: 0 }}>
      <div className="q-sec-h">
        <h2>{t("mcp.sync.conflictsTitle")}</h2>
        {isPhone ? null : <span className="aside">{t("mcp.sync.conflictsAside")}</span>}
      </div>
      <div className="grid gap-2">
        {conflicts.map((conflict) => (
          <ConflictRow key={conflict.id} conflict={conflict} />
        ))}
      </div>
    </div>
  );
}
