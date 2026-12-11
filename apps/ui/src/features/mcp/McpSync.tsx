/**
 * MCP sync between the account's computers on the MCP page (ADR-136).
 *
 * Sync runs by itself on the computer; this only says where it stands, links
 * to the account switch when it is off, and lets the person settle a
 * conflict. Secret values never reach the app: a server whose values have not
 * arrived says it is waiting for them.
 */
import { CloudOffIcon, RotateCwIcon, TriangleAlertIcon, WifiOffIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Popover } from "@/components/common/Popover";
import { Button } from "@/components/ui/button";
import type { McpServerView, McpSyncConflict } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { useNow } from "@/hooks/use-now";
import { formatRelativeTime, i18n } from "@/lib/i18n";
import { navigate, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { transportSummary } from "./labels";
import { resolveMcpSync, useMcp } from "./store";

function openAccountSettings() {
  navigate({ kind: "placeholder", surface: "settings", path: "/settings/account" });
}

/** One quiet line: synced, syncing, off (with the way to turn it on), offline. */
export function McpSyncLine() {
  const sync = useMcp((state) => state.sync);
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
          <span> · {t("mcp.sync.waitingCount", { count: sync.waiting })}</span>
        ) : null}
      </span>
    </div>
  );
}

/** Where a server's synced state comes from, for its header. */
export function syncNote(server: McpServerView): string | null {
  const machine = server.sync?.from_machine;
  return machine ? i18n.t("library:mcp.sync.from", { machine }) : null;
}

/** A server synced here whose secrets have not arrived from another computer. */
export function McpWaitingBanner({ server }: { server: McpServerView }) {
  const { t } = useTranslation(["library"]);
  if (!server.sync?.waiting) return null;
  const running = server.status !== "waiting";
  return (
    <div className="q-banner" style={{ margin: "0 0 16px" }} role="status">
      <span className="ic">
        <RotateCwIcon className="q-icon s14" aria-hidden />
      </span>
      <span className="grow">
        {running ? t("mcp.sync.updateWaiting") : t("mcp.sync.waitingBody")}
      </span>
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
        <div className="mt-2 flex flex-wrap gap-2">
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
          <Popover
            label={t("mcp.sync.keepBothLabel", { name: conflict.server })}
            align="start"
            width={300}
            trigger={() => t("mcp.sync.keepBothTrigger")}
          >
            {({ close }) => <KeepBoth conflict={conflict} close={close} />}
          </Popover>
        </div>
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
