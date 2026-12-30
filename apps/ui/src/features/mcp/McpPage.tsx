import "@/styles/pages.css";
import "@/styles/viewParts.css";

import { EmptyState } from "@/components/common/EmptyState";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Tip } from "@/components/ui/tooltip";
import "@/styles/settings.css";
import {
  CheckCircle2Icon,
  CheckIcon,
  ChevronRightIcon,
  KeyRoundIcon,
  PencilIcon,
  PlusIcon,
  RefreshCwIcon,
  SearchIcon,
  Share2Icon,
  Trash2Icon,
  TriangleAlertIcon,
  UploadIcon,
  WrenchIcon,
} from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import "./mcp.css";
import { TwoStepNote, useTwoStep } from "@/components/common/twoStep";
import { LibraryErrorBanner } from "@/components/pages/LibraryErrorBanner";
import { PhoneLargeTitle, PhoneNavButton, PhoneSettingsBack } from "@/components/shell/PhoneNav";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { LoadingState } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import type { HarnessKind, HostId, McpServerView } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { useNow } from "@/hooks/use-now";
import { HARNESS_LABELS, harnessSeed, machineSeed } from "@/lib/entities";
import { formatAge, i18n } from "@/lib/i18n";
import { formatClockUnit, formatRelativeTime } from "@/lib/i18n/durations";
import { setLibrarySelected, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import {
  CONFLICT_CHOICES,
  type ConflictChoice,
  callerLabel,
  conflictResolution,
  conflictText,
  deliveryLabel,
  enabledFor,
  harnessName,
  MCP_HARNESSES,
  machineEnabled,
  secretNames,
  serverStatus,
  transportKind,
  transportSummary,
} from "./labels";
import {
  McpImportDialog,
  McpRemoveDialog,
  McpServerDialog,
  McpShareDialog,
  McpTools,
} from "./McpDialogs";
import { McpSignedIn, McpSignInCard } from "./McpSignIn";
import {
  McpConfirmMachines,
  McpSyncConflicts,
  McpSyncLine,
  McpWaitingBanner,
  syncNote,
} from "./McpSync";
import {
  ensureMcpEvents,
  loadMcpServers,
  type McpDetected,
  resolveMcpConflict,
  setMcpAppsEnabled,
  setMcpEnabled,
  unshareMcpServer,
  useDetectedMcpImports,
  useMcp,
} from "./store";

const BANNER_STYLE = { margin: "0 0 16px" };

/** A conflict choice's name; the import dialog uses the same words. */
const CHOICE_LABELS = {
  keep_mine: "dialogs:mcp.import.keepMine",
  use_theirs: "dialogs:mcp.import.useTheirs",
  rename: "dialogs:mcp.import.renameTheirs",
  skip: "dialogs:mcp.import.skip",
} as const satisfies Record<ConflictChoice, string>;
function checkedLabel(checkedAt: number | null, now: number): string {
  if (!checkedAt) return i18n.t("library:mcp.checked.never");
  if (now - checkedAt < 60_000) return i18n.t("library:mcp.checked.justNow");
  return i18n.t("library:mcp.checked.ago", { when: formatRelativeTime(checkedAt, now) });
}

function Health({ status }: { status: ReturnType<typeof serverStatus> }) {
  return (
    <span
      className={cn(
        "q-health",
        status.tone === "ok" && "q-ok",
        status.tone === "warn" && "q-warn",
        status.tone === "danger" && "q-danger",
      )}
    >
      {status.tone === "ok" ? (
        <CheckCircle2Icon className="q-icon s14" aria-hidden />
      ) : status.tone === "danger" || status.tone === "warn" ? (
        <TriangleAlertIcon className="q-icon s14" aria-hidden />
      ) : null}
      <span>{status.label}</span>
    </span>
  );
}

function Toggle({
  checked,
  label,
  busy,
  onToggle,
}: {
  checked: boolean;
  label: string;
  busy?: boolean;
  onToggle: () => void;
}) {
  return (
    <Switch
      checked={checked}
      aria-label={label}
      disabled={busy ?? false}
      onCheckedChange={onToggle}
    />
  );
}

function ConflictCard({ server }: { server: McpServerView }) {
  const { t } = useTranslation(["library", "common"]);
  const [resolving, setResolving] = useState(false);
  const text = conflictText(server);
  if (!text) return null;
  return (
    <div className="q-conflict">
      <TriangleAlertIcon className="q-icon q-warn" aria-hidden />
      <div className="grow min-w-0">
        <div className="t">{text}</div>
        <div className="q-muted text-xs mt-0.5">{t("mcp.conflict.body")}</div>
        {resolving ? (
          <ResolvePanel server={server} close={() => setResolving(false)} />
        ) : (
          <Button
            variant="secondary"
            className="mt-2"
            aria-label={t("mcp.conflict.label", { name: server.name })}
            onClick={() => setResolving(true)}
          >
            {t("mcp.conflict.trigger")}
          </Button>
        )}
      </div>
    </div>
  );
}

function ResolvePanel({ server, close }: { server: McpServerView; close: () => void }) {
  const [harness, setHarness] = useState<HarnessKind>(
    MCP_HARNESSES.includes(server.imported_from as HarnessKind)
      ? (server.imported_from as HarnessKind)
      : "claude_code",
  );
  const { t } = useTranslation(["library", "dialogs", "common"]);
  const [choice, setChoice] = useState<ConflictChoice>("keep_mine");
  const [rename, setRename] = useState("");
  const [busy, setBusy] = useState(false);
  const target = conflictResolution(choice, rename);
  // The conflict names its harness; only an unattributed one asks which.
  const locked = MCP_HARNESSES.includes(server.imported_from as HarnessKind);

  const settle = async () => {
    if (!target) return;
    setBusy(true);
    const settled = await resolveMcpConflict(harness, server.name, target, null);
    setBusy(false);
    if (settled) close();
  };

  return (
    <form
      className="mt-3"
      onSubmit={(event) => {
        event.preventDefault();
        void settle();
      }}
    >
      <div className="font-semibold mb-0.5">{t("mcp.resolve.title", { name: server.name })}</div>
      <div className="q-muted text-xs mb-2.5">
        {t("mcp.resolve.choose", { harness: HARNESS_LABELS[harness] })}
      </div>
      {locked ? (
        <div className="q-faint" style={{ fontSize: 12, marginBottom: 8 }}>
          {t("mcp.resolve.otherCopy", { harness: HARNESS_LABELS[harness] })}
        </div>
      ) : (
        <fieldset className="mb-2 flex flex-wrap gap-x-3 gap-y-1">
          <legend className="sr-only">{t("mcp.resolve.harness")}</legend>
          {MCP_HARNESSES.map((entry) => (
            <label className="inline-flex items-center gap-1.5 min-h-7 phone:min-h-9" key={entry}>
              <input
                type="radio"
                name={`harness-${server.id}`}
                checked={entry === harness}
                onChange={() => setHarness(entry)}
              />
              {HARNESS_LABELS[entry]}
            </label>
          ))}
        </fieldset>
      )}
      <div role="radiogroup" aria-label={t("mcp.resolve.resolution")}>
        {CONFLICT_CHOICES.map((option) => (
          <label key={option.value} className="q-resolve-opt">
            <input
              type="radio"
              name={`resolve-${server.id}`}
              className="sr-only"
              checked={choice === option.value}
              onChange={() => setChoice(option.value)}
            />
            <span className={cn("q-radio", choice === option.value && "on")} aria-hidden />
            <span>
              <span className="font-medium">{t(CHOICE_LABELS[option.value])}</span>
              <span className="q-faint sub">{t(`mcp.resolve.hints.${option.value}`)}</span>
            </span>
          </label>
        ))}
      </div>
      {choice === "rename" ? (
        <input
          className="q-input mt-2"
          value={rename}
          spellCheck={false}
          autoCapitalize="none"
          autoCorrect="off"
          onChange={(event) => setRename(event.target.value)}
          placeholder={t("mcp.resolve.newName")}
          aria-label={t("dialogs:mcp.import.newNameFor", { name: server.name })}
        />
      ) : null}
      <div className="flex justify-end gap-1.5 mt-3">
        <button type="button" className="q-btn ghost" onClick={close}>
          {t("common:cancel")}
        </button>
        <button type="submit" className="q-btn primary" disabled={busy || !target}>
          <SwapLabel labels={[t("mcp.resolve.resolve"), t("mcp.resolve.resolving")]} on={busy} />
        </button>
      </div>
    </form>
  );
}

/** Each computer switch is independent of the harness overrides. */
function MachineSwitch({ server, machine }: { server: McpServerView; machine: HostId | null }) {
  const { t } = useTranslation("library");
  const host = useApp((state) => machine && (state.hosts[machine]?.name ?? machine));
  const busy = useMcp((state) => state.pending[`${server.name}:toggle:${machine}`]);
  const checked = machineEnabled(server, machine);
  return (
    <Toggle
      checked={checked}
      busy={!machine || busy || server.status === "waiting"}
      label={t("mcp.onComputer", { name: server.name, host: host || t("mcp.credential.thisHost") })}
      onToggle={() => {
        if (machine) void setMcpEnabled(server.name, { machine }, !checked);
      }}
    />
  );
}

function Targets({ server }: { server: McpServerView }) {
  const { t } = useTranslation(["library", "common"]);
  const hosts = useApp((state) => state.hosts);
  const local = useApp((state) => state.localHostId);
  const pending = useMcp((state) => state.pending);
  const unshare = useTwoStep<HostId>(server.id);
  const [unsharing, setUnsharing] = useState(false);
  const computers = new Set([
    ...server.shared_to,
    ...server.enabled.by_machine.map((entry) => entry.machine),
  ]);
  const localOff = !machineEnabled(server, local);
  const offNote = useId();
  const computer = (id: HostId) => (
    <span className="flex items-center gap-1.5 font-medium">
      <EntityAvatar seed={machineSeed(id)} kind="machine" label={hosts[id]?.name ?? id} size={16} />
      {id === local && localOff ? (
        <span id={offNote}>{t("mcp.where.offOn", { host: hosts[id]?.name ?? id })}</span>
      ) : (
        (hosts[id]?.name ?? id)
      )}
    </span>
  );
  return (
    <>
      <h3 className="font-medium">{t("mcp.where.title")}</h3>
      {local ? (
        <div className="mcp-target">
          {computer(local)}
          <div className="mcp-harnesses" data-off={localOff || undefined}>
            {MCP_HARNESSES.map((harness) => {
              const checked = enabledFor(server, harness, null);
              const delivery = deliveryLabel(harness);
              return (
                <Tip key={harness} label={delivery} type="description">
                  <button
                    type="button"
                    role="switch"
                    aria-checked={checked}
                    className="mcp-harness"
                    aria-describedby={localOff ? offNote : undefined}
                    aria-label={t(checked ? "mcp.where.turnOff" : "mcp.where.turnOn", {
                      name: server.name,
                      harness: harnessName(harness),
                      host: hosts[local]?.name ?? local,
                    })}
                    disabled={
                      server.status === "waiting" || pending[`${server.name}:toggle:${harness}`]
                    }
                    onClick={() => void setMcpEnabled(server.name, { harness }, !checked)}
                  >
                    <span className="flex flex-wrap items-center gap-x-1.5">
                      <EntityAvatar
                        seed={harnessSeed(local, harness)}
                        kind="harness"
                        label={harnessName(harness)}
                        size={14}
                      />
                      {harnessName(harness)}
                      {checked ? (
                        <CheckIcon className="q-icon s14 ms-auto" aria-hidden />
                      ) : (
                        <span className="q-faint ms-auto">{t("common:off")}</span>
                      )}
                    </span>
                    <span className="q-faint">{delivery}</span>
                  </button>
                </Tip>
              );
            })}
          </div>
        </div>
      ) : null}
      {[...computers]
        .filter((id) => id !== local)
        .map((id) => (
          <div className="mcp-target" key={id}>
            {computer(id)}
            <div className="flex flex-wrap items-center gap-2">
              {server.shared_to.includes(id) ? (
                <>
                  <span className="q-muted grow">{t("mcp.sharedFromHere.proxies")}</span>
                  {unshare.armed === id ? (
                    <Button key="cancel" size="sm" variant="ghost" {...unshare.cancel}>
                      {t("common:cancel")}
                    </Button>
                  ) : null}
                  <Button
                    key="unshare"
                    size="sm"
                    variant={unshare.armed === id ? "destructive" : "secondary"}
                    disabled={unsharing}
                    {...unshare.button(id, () => {
                      setUnsharing(true);
                      void unshareMcpServer(server.name, id).finally(() => setUnsharing(false));
                    })}
                  >
                    <SwapLabel
                      labels={[t("mcp.sharedFromHere.unshare"), t("mcp.confirmUnshare")]}
                      on={unshare.armed === id}
                    />
                  </Button>
                </>
              ) : null}
              <div className="ms-auto">
                <MachineSwitch server={server} machine={id} />
              </div>
              <TwoStepNote id={unshare.noteId(id)} className="q-muted m-0 basis-full text-xs">
                {unshare.armed === id
                  ? t("mcp.sharedFromHere.unshareEffect", {
                      host: hosts[id]?.name ?? id,
                      name: server.name,
                    })
                  : null}
              </TwoStepNote>
            </div>
          </div>
        ))}
      <ConflictCard server={server} />
    </>
  );
}

type ServerActionProps = {
  server: McpServerView;
  onEdit: () => void;
  onShare: () => void;
  onRemove: () => void;
};

function ServerActions({ server, onEdit, onShare, onRemove }: ServerActionProps) {
  const { t } = useTranslation(["library", "common", "dialogs"]);
  const [tools, setTools] = useState<"view" | "test" | null>(null);
  return (
    <>
      <div className="mcp-actions">
        <Button
          variant="secondary"
          aria-expanded={tools === "test"}
          onClick={() => setTools(tools === "test" ? null : "test")}
        >
          <RefreshCwIcon aria-hidden />
          {t("mcp.test")}
        </Button>
        <Button
          variant="secondary"
          aria-expanded={tools === "view"}
          onClick={() => setTools(tools === "view" ? null : "view")}
        >
          <WrenchIcon aria-hidden />
          {t("mcp.viewTools")}
        </Button>
        <Button variant="ghost" onClick={onEdit}>
          <PencilIcon aria-hidden />
          {t("common:edit")}
        </Button>
        {!server.runs_on ? (
          <Button variant="ghost" onClick={onShare}>
            <Share2Icon aria-hidden />
            {t("dialogs:mcp.share.share")}
          </Button>
        ) : null}
        <Button
          variant="ghost"
          className="text-destructive hover:bg-danger-soft hover:text-destructive"
          onClick={onRemove}
        >
          <Trash2Icon aria-hidden />
          {t("common:remove")}
        </Button>
      </div>
      {tools ? (
        <McpTools name={server.name} testing={tools === "test"} onTest={() => setTools("test")} />
      ) : null}
    </>
  );
}

function ServerDetails(props: ServerActionProps) {
  const { server } = props;
  const { t } = useTranslation("library");
  const checkedAt = useMcp((state) => state.checkedAt);
  const refreshing = useMcp((state) => state.refreshing);
  const appsBusy = useMcp((state) => state.pending[`${server.name}:apps`]);
  const now = useNow();
  const hosts = useApp((state) => state.hosts);
  const local = useApp((state) => state.localHostId);
  const owner = server.runs_on ?? local;
  const host = owner ? (hosts[owner]?.name ?? owner) : t("mcp.credential.thisHost");
  const env = server.transport.type === "stdio";
  const count = secretNames(server.transport).length;
  // A shared server signs in on the computer that runs it.
  const signIn = server.runs_on ? undefined : server.sign_in;
  return (
    <div className="mcp-details">
      {/* Upsert preserves the id. Local configuration writes change updated_at,
          while proxy timestamps are regenerated on every list request. */}
      {server.status !== "waiting" ? (
        <ServerActions
          key={JSON.stringify([server.runs_on ?? server.updated_at, server.transport])}
          {...props}
        />
      ) : null}
      {/* Another address is another server: a link for the one before is dead. */}
      {signIn === "needed" ? (
        <McpSignInCard key={JSON.stringify(server.transport)} server={server} host={host} />
      ) : null}
      {/* The card says it better, unless a configured header may be what is wrong. */}
      {server.last_error && !conflictText(server) && (signIn !== "needed" || count > 0) ? (
        <div className="q-banner err">
          <TriangleAlertIcon className="q-icon s14" aria-hidden />
          {server.last_error}
        </div>
      ) : null}
      <Targets server={server} />
      <dl>
        <div className="mcp-field">
          <dt>{t("mcp.credential.title")}</dt>
          <dd>
            {count > 0 || server.runs_on ? (
              <>
                <div className="flex flex-wrap items-center gap-x-2">
                  <KeyRoundIcon className="q-icon s14" aria-hidden />
                  {server.sync?.waiting && server.status === "waiting"
                    ? t("mcp.credential.notHereYet")
                    : t("mcp.credential.storedOn", { host })}
                  {count > 0 ? (
                    <span>
                      {t(env ? "mcp.credential.env" : "mcp.credential.headers", { count })}
                    </span>
                  ) : null}
                </div>
                <div className="q-faint">
                  {server.sync ? t("mcp.credential.syncedHint") : t("mcp.credential.hint")}
                </div>
              </>
            ) : (
              t(env ? "mcp.credential.noEnv" : "mcp.credential.noHeaders")
            )}
          </dd>
        </div>
        {signIn === "signed_in" ? <McpSignedIn server={server} host={host} /> : null}
        {typeof server.apps_enabled === "boolean" ? (
          <div className="mcp-field">
            <dt>{t("mcp.apps.title")}</dt>
            <dd className="flex items-center justify-between gap-3">
              <span title={t("mcp.apps.hint")}>{t("mcp.apps.label")}</span>
              <Toggle
                checked={server.apps_enabled}
                busy={appsBusy || server.sync?.waiting || server.status === "waiting"}
                label={t("mcp.apps.toggle", { name: server.name })}
                onToggle={() => void setMcpAppsEnabled(server.name, !server.apps_enabled)}
              />
            </dd>
          </div>
        ) : null}
        <div className="mcp-field">
          <dt>{t("mcp.config.title")}</dt>
          <dd>
            <div className="q-mono">{transportSummary(server.transport)}</div>
            {server.transport.type === "stdio" && server.transport.cwd ? (
              <div>{t("mcp.config.cwd", { path: server.transport.cwd })}</div>
            ) : null}
            <div className="q-faint">
              {server.runs_on
                ? t("mcp.sharedWithYou.runsOn", { host })
                : server.imported_from
                  ? t("mcp.config.importedFrom", { source: server.imported_from })
                  : t("mcp.config.managed")}
              {" · "}
              {checkedLabel(checkedAt, now)}{" "}
              {refreshing ? <RefreshCwIcon className="q-icon s14 inline" aria-hidden /> : null}
            </div>
          </dd>
        </div>
      </dl>
      {!server.runs_on ? <Activity server={server} /> : null}
    </div>
  );
}

function ServerRow({
  server,
  expanded,
  onEdit,
  onShare,
  onRemove,
}: {
  server: McpServerView;
  expanded: boolean;
  onEdit: () => void;
  onShare: () => void;
  onRemove: () => void;
}) {
  const { t } = useTranslation("library");
  const local = useApp((state) => state.localHostId);
  const row = useRef<HTMLLIElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const id = useId();
  const ownerName = useApp((state) =>
    server.runs_on ? state.hosts[server.runs_on]?.name : undefined,
  );
  const transport = transportSummary(server.transport);
  const summary =
    server.transport.type === "stdio" ? transport : transport.replace(/^https?:\/\//i, "");
  useEffect(() => {
    if (expanded) row.current?.scrollIntoView?.({ block: "nearest" });
  }, [expanded]);
  return (
    <li
      ref={row}
      className="mcp-server"
      onKeyDown={(event) => {
        if (
          expanded &&
          event.key === "Escape" &&
          !event.nativeEvent.isComposing &&
          !event.defaultPrevented
        ) {
          event.preventDefault();
          setLibrarySelected("");
          trigger.current?.focus();
        }
      }}
    >
      <div className="mcp-row">
        <button
          type="button"
          ref={trigger}
          className="mcp-summary"
          aria-expanded={expanded}
          aria-controls={expanded ? id : undefined}
          onClick={() => setLibrarySelected(expanded ? "" : server.name)}
        >
          <ChevronRightIcon
            className={cn("q-icon s14 q-faint", expanded && "rotate-90")}
            aria-hidden
          />
          <span className="mcp-name">{server.name}</span>
          <span className="mcp-transport q-faint truncate">
            {transportKind(server.transport)} ·{" "}
            {server.runs_on
              ? ownerName
                ? t("mcp.sharedWithYou.from", { host: ownerName })
                : t("mcp.delivery.proxied")
              : summary}
          </span>
          <Health status={serverStatus(server, ownerName)} />
          <span className="mcp-count q-muted q-num">
            {t("mcp.tools", { count: server.tool_count })}
          </span>
        </button>
        <MachineSwitch server={server} machine={local} />
      </div>
      {syncNote(server) ? <div className="mcp-source q-faint">{syncNote(server)}</div> : null}
      <McpWaitingBanner server={server} />
      {expanded ? (
        <div id={id}>
          <ServerDetails server={server} onEdit={onEdit} onShare={onShare} onRemove={onRemove} />
        </div>
      ) : null}
    </li>
  );
}

function Activity({ server }: { server: McpServerView }) {
  const { t } = useTranslation(["library", "common"]);
  const activity = useMcp((state) => state.activity);
  const now = useNow();
  const forServer = activity.filter((entry) => entry.server === server.name);
  if (forServer.length === 0) return null;
  return (
    <div className="q-sec">
      <div className="q-sec-h">
        <h2>{t("mcp.activity.title")}</h2>
        <span className="aside">{t("mcp.activity.aside")}</span>
      </div>
      <div className="q-list">
        {forServer.slice(0, 8).map((entry) => (
          <div className="q-li" key={entry.id}>
            <span className={entry.ok ? "q-ok" : "q-danger"}>
              {entry.ok ? (
                <CheckCircle2Icon className="q-icon s14" aria-hidden />
              ) : (
                <TriangleAlertIcon className="q-icon s14" aria-hidden />
              )}
            </span>
            <div className="grow">
              <div className="t q-mono" style={{ fontSize: 13 }}>
                {entry.qualifiedName}
              </div>
              <div className="s">
                {callerLabel(entry.caller)} ·{" "}
                {formatClockUnit(Number(entry.durationMs), "millisecond")}
                {entry.error ? ` · ${entry.error}` : ""}
              </div>
            </div>
            <span className="q-faint q-num" style={{ fontSize: 12 }}>
              {formatAge(entry.at, now)}
            </span>
          </div>
        ))}
      </div>
    </div>
  );
}

function NoServers({
  detected,
  onAdd,
  onImport,
}: {
  detected: McpDetected | null;
  onAdd: () => void;
  onImport: () => void;
}) {
  const { t } = useTranslation(["library", "dialogs", "common"]);
  const found = detected?.count ?? 0;
  return (
    <EmptyState
      fill
      title={t("mcp.empty.title")}
      description={t("mcp.empty.body")}
      action={
        <>
          <Button onClick={onAdd}>
            <PlusIcon className="q-icon s14" aria-hidden /> {t("dialogs:mcp.server.add")}
          </Button>
          <Button variant="secondary" onClick={onImport}>
            <UploadIcon className="q-icon s14" aria-hidden />{" "}
            <SwapLabel
              labels={[t("mcp.import"), t("mcp.empty.importFound", { count: found })]}
              on={found > 0}
            />
          </Button>
        </>
      }
    />
  );
}

/**
 * Servers, sign-ins and the dialogs about them are one computer's: another in
 * front starts afresh, so nothing open here ever reaches the wrong one.
 */
export function McpPage() {
  const machine = useApp((state) => state.focus);
  return <ComputerMcpServers key={machine ?? ""} />;
}

function ComputerMcpServers() {
  const servers = useMcp((state) => state.servers);
  const loading = useMcp((state) => state.loading);
  const error = useMcp((state) => state.error);
  const errorAction = useMcp((state) => state.errorAction);
  const isPhone = useIsPhone();
  const { t } = useTranslation(["library", "sidebar", "common"]);
  const daemonHost = useApp((state) => state.localHostId);
  const selected = useApp((state) => state.ui.layout.librarySelected);
  const [query, setQuery] = useState("");
  const [addOpen, setAddOpen] = useState(false);
  const [editing, setEditing] = useState<McpServerView | null>(null);
  const [importOpen, setImportOpen] = useState(false);
  const [shareServer, setShareServer] = useState<McpServerView | null>(null);
  const [removeServer, setRemoveServer] = useState<McpServerView | null>(null);
  const detected = useDetectedMcpImports(
    daemonHost && !loading && !error && servers.length === 0 ? daemonHost : null,
  );
  useEffect(() => {
    ensureMcpEvents();
  }, []);
  useEffect(() => {
    if (daemonHost) void loadMcpServers();
  }, [daemonHost]);
  const onAdd = () => {
    setQuery("");
    setAddOpen(true);
  };
  const closeAdd = () => {
    setAddOpen(false);
    setEditing(null);
  };
  const onImport = () => {
    setQuery("");
    setImportOpen(true);
  };
  const needle = query.trim().toLowerCase();
  const visible = servers.filter((server) => server.name.toLowerCase().includes(needle));
  // A Settings search result can select a row outside this filter.
  useEffect(() => {
    if (selected && !selected.toLowerCase().includes(needle)) setQuery("");
  }, [selected, needle]);
  const dialogs = (
    <>
      <McpServerDialog
        open={addOpen}
        server={editing}
        onClose={closeAdd}
        onSaved={setLibrarySelected}
        onImport={() => {
          closeAdd();
          setImportOpen(true);
        }}
      />
      <McpImportDialog
        open={importOpen}
        onClose={() => setImportOpen(false)}
        onImported={setLibrarySelected}
      />
      <McpShareDialog
        open={Boolean(shareServer)}
        server={shareServer}
        onClose={() => setShareServer(null)}
      />
      <McpRemoveDialog
        open={Boolean(removeServer)}
        server={removeServer}
        onClose={() => setRemoveServer(null)}
        onRemoved={() => setLibrarySelected("")}
      />
    </>
  );

  return (
    <>
      <main className="q-main" aria-label={t("sidebar:settingsNav.mcpServers")}>
        {isPhone ? (
          <PhoneLargeTitle
            title={t("sidebar:settingsNav.mcpServers")}
            back={<PhoneSettingsBack />}
            summary={t("mcp.summary", { count: servers.length })}
            actions={
              <>
                <PhoneNavButton label={t("mcp.import")} onClick={onImport}>
                  <UploadIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
                </PhoneNavButton>
                <PhoneNavButton label={t("sidebar:settingsNav.addMcp")} onClick={onAdd}>
                  <PlusIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
                </PhoneNavButton>
              </>
            }
          />
        ) : null}
        <div className="q-page">
          <div className="q-form wide">
            {isPhone ? null : (
              <div className="mb-5 flex flex-wrap items-start gap-3">
                <div className="grow basis-0">
                  <h1 className="text-xl font-semibold">{t("sidebar:settingsNav.mcpServers")}</h1>
                  <div className="q-muted mt-1">{t("mcp.summary", { count: servers.length })}</div>
                </div>
                <Button variant="secondary" onClick={onImport}>
                  <UploadIcon className="q-icon s14" aria-hidden /> {t("mcp.import")}
                </Button>
                <Button aria-label={t("sidebar:settingsNav.addMcp")} onClick={onAdd}>
                  <PlusIcon className="q-icon s14" aria-hidden /> {t("common:add")}
                </Button>
              </div>
            )}

            <LibraryErrorBanner
              error={error}
              action={errorAction}
              style={BANNER_STYLE}
              onRetry={() => void loadMcpServers({ force: true })}
            />
            <McpSyncLine />
            <McpConfirmMachines />
            <McpSyncConflicts />

            {loading && servers.length === 0 ? (
              <LoadingState label={t("mcp.loading")} bodyClassName="q-list">
                {[0, 1, 2].map((row) => (
                  <div className="q-li" key={row}>
                    <div className="q-skel" style={{ width: 20, height: 20, borderRadius: 6 }} />
                    <div className="grow">
                      <div className="q-skel" style={{ width: `${58 + row * 9}%`, height: 12 }} />
                      <div
                        className="q-skel"
                        style={{ width: `${36 + row * 7}%`, height: 9, marginTop: 6 }}
                      />
                    </div>
                  </div>
                ))}
              </LoadingState>
            ) : servers.length === 0 ? (
              <NoServers detected={detected} onAdd={onAdd} onImport={onImport} />
            ) : (
              <>
                {servers.length > 8 || query ? (
                  <div className="relative mb-3">
                    <SearchIcon
                      className="q-icon s14 q-faint pointer-events-none absolute start-2.5 top-1/2 -translate-y-1/2"
                      aria-hidden
                    />
                    <Input
                      className="ps-8 phone:ps-8"
                      type="search"
                      aria-label={t("mcp.search")}
                      placeholder={t("mcp.search")}
                      value={query}
                      onChange={(event) => {
                        setQuery(event.target.value);
                        if (
                          selected &&
                          !selected.toLowerCase().includes(event.target.value.trim().toLowerCase())
                        )
                          setLibrarySelected("");
                      }}
                    />
                  </div>
                ) : null}
                {visible.length === 0 ? (
                  <p className="q-muted" role="status">
                    {t("mcp.noMatch")}
                  </p>
                ) : null}
                <ul className="mcp-servers">
                  {visible.map((server) => (
                    <ServerRow
                      key={server.id}
                      server={server}
                      expanded={selected === server.name}
                      onEdit={() => {
                        setEditing(server);
                        setAddOpen(true);
                      }}
                      onShare={() => setShareServer(server)}
                      onRemove={() => setRemoveServer(server)}
                    />
                  ))}
                </ul>
              </>
            )}
          </div>
        </div>
      </main>
      {dialogs}
    </>
  );
}
