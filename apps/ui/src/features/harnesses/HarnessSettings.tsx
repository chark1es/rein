import {
  CheckIcon,
  CircleArrowUpIcon,
  CopyIcon,
  MoreHorizontalIcon,
  PencilIcon,
  PlusIcon,
  RefreshCwIcon,
  ScrollTextIcon,
  Trash2Icon,
  UnplugIcon,
} from "lucide-react";
import {
  createContext,
  type ReactNode,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import { BusyIcon } from "@/components/common/BusyIcon";
import { ChipSelect } from "@/components/common/ChipSelect";
import { RefreshButton } from "@/components/common/RefreshButton";
import { SwapLabel } from "@/components/common/SwapLabel";
import { HarnessIcon } from "@/components/thread/HarnessIcon";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import {
  Popover,
  PopoverContent,
  PopoverDescription,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import {
  heldProps,
  LoadingAnnouncement,
  LoadingState,
  Skeleton,
  SkeletonFields,
} from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import { frontSkip, useReachInputs } from "@/features/remote/machineReach";
import { useRemote } from "@/features/remote/remoteStore";
import { storeGeneration } from "@/features/settingsScope/perComputer";
import { EachComputer, type SettingsComputer } from "@/features/settingsScope/ScopedPage";
import { useResolvedSettingsScope } from "@/features/settingsScope/scope";
import { useReadWhileOnline } from "@/features/settingsScope/sectionLink";
import type {
  AcpAgent,
  HarnessKind,
  HarnessVersionInfo,
  MachineSummary,
  ManagedPolicySummary,
} from "@/gen";
import { HARNESS_LABELS } from "@/lib/entities";
import { formatList, i18n } from "@/lib/i18n";
import { useApp } from "@/lib/store/appStore";
import { machineIdOf } from "@/lib/store/machines";
import { cn } from "@/lib/utils";
import {
  type AcpAgentForm,
  acpAgentSpecFromForm,
  EMPTY_ACP_FORM,
  formFromAcpAgent,
  validateAcpAgentForm,
} from "./acpForm";
import { CopyCommand } from "./CopyCommand";
import {
  everywherePlan,
  frontKey,
  frontMachineId,
  installMachineHarness,
  loadMachine,
  providersSignature,
  providersSkip,
  retryMachine,
  setProviderScope,
  syncProviderSessions,
  THIS_MACHINE,
  updatableOn,
  updateAllOnMachine,
  updateEverywhere,
  updateMachineHarness,
  useFleetProviders,
  watchProviders,
} from "./fleetHarnessStore";
import {
  frontHarnessStore,
  type HarnessResult,
  type HarnessStore,
  harnessInstallOffer,
  harnessRunnable,
  harnessUpdatable,
  useHarnessStoreOf,
} from "./harnessStore";
import { harnessResultBad, harnessResultDetail, harnessResultText } from "./harnessText";
import { ProviderCatalog } from "./ProviderCatalog";

/** One sentence naming where the row stands; the version numbers sit beside it. */
export function statusText(row: HarnessVersionInfo): string {
  if (row.installed === null && row.version_timed_out) {
    return i18n.t("settings:harnesses.status.versionUnavailable");
  }
  if (row.installed === null) return i18n.t("settings:harnesses.status.notInstalled");
  if (row.update_available) {
    return row.latest
      ? i18n.t("settings:harnesses.status.updateAvailableTo", { version: row.latest })
      : i18n.t("settings:harnesses.status.updateAvailable");
  }
  if (row.latest === null) return i18n.t("settings:harnesses.status.latestUnknown");
  return i18n.t("settings:harnesses.status.upToDate");
}

/** Why rein cannot run this row's update itself, in plain words. */
function manualReason(row: HarnessVersionInfo): string {
  if (row.method.kind === "manual" && row.method.reason) {
    return i18n.t(`settings:harnesses.manualReason.${row.method.reason}`);
  }
  return i18n.t("settings:harnesses.manualReason.unknown");
}

/** The command a person would run instead, for an update rein cannot run. */
function manualCommand(row: HarnessVersionInfo): string | null {
  return row.method.kind === "unavailable" ? null : row.method.command;
}

/**
 * What one provider row shows and does, whichever machine it lives on: the
 * connected one (`harnessStore`) or another on the account
 * (`fleetHarnessStore`, ADR-138).
 */
export type RowSource = {
  /** Running, or waiting in the machine's install queue. */
  updating: boolean;
  /** Waiting for its turn in the machine's install queue. */
  queued?: boolean;
  output: string[] | undefined;
  result: HarnessResult | undefined;
  /** The session may update here; `false` leaves only the manual command. */
  allowed: boolean;
  /** The machine answers now; Update now waits for it otherwise. */
  online: boolean;
  update: () => void;
  /** An install of this missing harness runs there (ADR-161). */
  installing?: boolean | undefined;
  /** Whether `output` and `result` describe an install or an update. */
  lastRun?: "update" | "install" | undefined;
  /** Install, for a missing harness (ADR-161). */
  install?: (() => void) | undefined;
};

/**
 * The arrow beside a version with an update. It opens the details: what to
 * install, Update now when rein can run it, and the command to run by hand.
 */
function UpdateAdvisory({ row, source }: { row: HarnessVersionInfo; source: RowSource }) {
  const { t } = useTranslation(["settings", "common"]);
  const name = HARNESS_LABELS[row.harness];
  const { updating } = source;
  // Something rein runs itself; only the admin scope may still hold it back.
  const managed = harnessRunnable(row);
  const runnable = harnessUpdatable(row) && source.allowed;
  const command = managed ? null : manualCommand(row);
  const title = t("harnesses.status.updateAvailable");

  return (
    <Popover>
      <Tip label={updating ? t("harnesses.updating") : title} type="description">
        <PopoverTrigger
          className="q-btn ghost q-harness-adv"
          aria-label={t("harnesses.detailsLabel", {
            harness: name,
            status: updating ? t("harnesses.updating") : title,
          })}
        >
          {updating ? (
            <BusyIcon />
          ) : (
            <CircleArrowUpIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          )}
        </PopoverTrigger>
      </Tip>
      <PopoverContent side="bottom" align="start" className="grid gap-3">
        <div className="grid gap-0.5">
          <PopoverTitle>{title}</PopoverTitle>
          <PopoverDescription>
            {managed
              ? row.latest
                ? t("harnesses.install", { harness: name, version: row.latest })
                : t("harnesses.installLatest", { harness: name })
              : manualReason(row)}
          </PopoverDescription>
        </div>
        {runnable ? (
          <button
            type="button"
            className="q-btn secondary q-harness-now"
            disabled={updating || !source.online}
            onClick={source.update}
          >
            <SwapLabel labels={[t("harnesses.updateNow"), t("harnesses.updating")]} on={updating} />
          </button>
        ) : null}
        {command ? (
          // What rein cannot run stays a detail: the reason above leads.
          <div className="grid gap-1">
            <span className="q-muted" style={{ fontSize: 12 }}>
              {t("harnesses.manualCommand")}
            </span>
            <CopyCommand command={command} />
          </div>
        ) : null}
      </PopoverContent>
    </Popover>
  );
}

/** The update's output in a dialog, following new lines while it runs. */
function UpdateLogDialog({
  kind,
  source,
  open,
  onOpenChange,
}: {
  kind: HarnessKind;
  source: RowSource;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const { output, result } = source;
  const installing = source.installing === true;
  const updating = source.updating || installing;
  const install = installing || source.lastRun === "install";
  const scroller = useRef<HTMLElement | null>(null);
  const [copied, setCopied] = useState(false);
  const copyTimer = useRef<number | null>(null);
  const name = HARNESS_LABELS[kind];
  const lines = output?.length ?? 0;

  useEffect(
    () => () => {
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
    },
    [],
  );

  // New lines keep the end in view, as a terminal would.
  useEffect(() => {
    if (!open || lines === 0) return;
    const node = scroller.current;
    if (node) node.scrollTop = node.scrollHeight;
  }, [open, lines]);

  const copyLog = () => {
    if (!output?.length) return;
    void navigator.clipboard?.writeText(output.join("\n")).then(() => {
      setCopied(true);
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => setCopied(false), 2000);
    });
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent size="lg">
        <DialogHeader>
          <DialogTitle>
            {install
              ? t("harnesses.installLogTitle", { harness: name })
              : t("harnesses.logTitle", { harness: name })}
          </DialogTitle>
          <DialogDescription
            className={cn(result && harnessResultBad(result) && "text-destructive")}
          >
            {updating
              ? installing
                ? t("harnesses.installing")
                : t("harnesses.updating")
              : result
                ? harnessResultText(result)
                : install
                  ? t("harnesses.installLogLead")
                  : t("harnesses.logLead")}
          </DialogDescription>
          {!updating && result && harnessResultDetail(result) ? (
            <p className="q-muted" style={{ fontSize: 12 }}>
              {harnessResultDetail(result)}
            </p>
          ) : null}
        </DialogHeader>
        <DialogBody>
          <section
            ref={scroller}
            // biome-ignore lint/a11y/noNoninteractiveTabindex: A scrollable log needs keyboard focus.
            tabIndex={0}
            aria-label={
              install
                ? t("harnesses.installLogTitle", { harness: name })
                : t("harnesses.logTitle", { harness: name })
            }
            className="q-harness-logbox"
          >
            <pre className="q-mono">{lines > 0 ? output?.join("\n") : t("harnesses.logEmpty")}</pre>
          </section>
        </DialogBody>
        <DialogFooter>
          <Button type="button" variant="secondary" disabled={lines === 0} onClick={copyLog}>
            {copied ? (
              <CheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            ) : (
              <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            )}
            <SwapLabel labels={[t("common:copy"), t("common:copied")]} on={copied} />
          </Button>
          <Button type="button" variant="ghost" onClick={() => onOpenChange(false)}>
            {t("common:close")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** The line under a harness's name: progress, the last result, or where it stands. */
function RowStatus({ row, source }: { row: HarnessVersionInfo; source: RowSource }) {
  const { t } = useTranslation(["settings", "common"]);
  const { updating, result } = source;
  const last = source.output?.at(-1);

  if (source.installing) {
    return (
      <div className="s" role="status">
        {last ? t("harnesses.installingLine", { line: last }) : t("harnesses.installing")}
      </div>
    );
  }
  if (updating) {
    return (
      <div className="s" role="status">
        {source.queued
          ? t("harnesses.queued")
          : last
            ? t("harnesses.updatingLine", { line: last })
            : t("harnesses.updating")}
      </div>
    );
  }
  if (result?.interrupted) {
    // Not a failure: the end was not heard. The row below says where it is.
    return (
      <div className="s" role="status">
        {result.message}
      </div>
    );
  }
  if (result) {
    return (
      <div className={result.ok ? "s" : "s bad"} role="status">
        {result.ok ? null : <span className="q-harness-dot" aria-hidden />}
        {harnessResultText(result)}
      </div>
    );
  }
  const offer = harnessInstallOffer(row);
  if (offer === "unknown") return <div className="s">{t("harnesses.installUnknown")}</div>;
  if (offer === "older") {
    return (
      <div className="s">
        {statusText(row)} · {t("harnesses.installNeedsNewer")}
      </div>
    );
  }
  return <div className="s">{statusText(row)}</div>;
}

/**
 * One harness, as T3 Code lists providers: the name with its version and, when
 * a newer one exists, an arrow that opens the update; where it stands below;
 * View log once an update has printed anything.
 */
export function HarnessRow({ row, source }: { row: HarnessVersionInfo; source: RowSource }) {
  const { t } = useTranslation(["settings", "common"]);
  const kind: HarnessKind = row.harness;
  const name = HARNESS_LABELS[kind];
  const hasLog = Boolean(source.output?.length);
  const [logOpen, setLogOpen] = useState(false);
  const installing = source.installing === true;
  const offer = harnessInstallOffer(row);
  const installLog = installing || source.lastRun === "install";
  // A missing harness gets one Install button. Older daemons cannot be
  // asked; their status line says to update rein there first.
  const canInstall = offer === "available" && source.install !== undefined;
  // One labelled Update, as T3 Code's provider rows have; the arrow and its
  // details stay for an update rein cannot run here.
  const canUpdate = row.update_available && harnessUpdatable(row) && source.allowed;
  const updating = source.updating;

  return (
    <div className="q-harness-row">
      <div className="q-field q-field-inline">
        <div className="lab">
          <div className="t q-harness-name">
            <HarnessIcon harness={kind} className="size-4 shrink-0" />
            <span>{name}</span>
            {row.installed ? <code className="q-mono q-muted">{row.installed}</code> : null}
            {row.update_available && !canUpdate ? (
              <UpdateAdvisory row={row} source={source} />
            ) : null}
          </div>
          <RowStatus row={row} source={source} />
        </div>
        {hasLog || updating || installing || canInstall || canUpdate ? (
          <div className="ctl q-harness-ctl">
            {hasLog || source.updating || installing ? (
              <button
                type="button"
                className="q-btn ghost"
                aria-label={
                  installLog
                    ? t("harnesses.viewInstallLogLabel", { harness: name })
                    : t("harnesses.viewLogLabel", { harness: name })
                }
                onClick={() => setLogOpen(true)}
              >
                <ScrollTextIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {t("harnesses.viewLog")}
              </button>
            ) : null}
            {canUpdate ? (
              <button
                type="button"
                className="q-btn secondary"
                aria-label={
                  row.latest
                    ? t("harnesses.updateToLabel", { harness: name, version: row.latest })
                    : t("harnesses.updateLabel", { harness: name })
                }
                disabled={updating || !source.online}
                onClick={source.update}
              >
                <SwapLabel
                  labels={[t("harnesses.update"), t("harnesses.updating")]}
                  on={updating}
                />
              </button>
            ) : null}
            {canInstall ? (
              <Tip
                label={t("harnesses.installNeedsAdmin")}
                type="description"
                disabled={source.allowed}
              >
                <button
                  type="button"
                  className="q-btn secondary"
                  aria-label={t("harnesses.installLabel", { harness: name })}
                  disabled={installing || !source.online}
                  // Still focusable: the tip says why it does nothing.
                  aria-disabled={!source.allowed || undefined}
                  onClick={source.allowed ? source.install : undefined}
                >
                  <SwapLabel
                    labels={[t("harnesses.installButton"), t("harnesses.installing")]}
                    on={installing}
                  />
                </button>
              </Tip>
            ) : null}
          </div>
        ) : null}
      </div>
      <UpdateLogDialog kind={kind} source={source} open={logOpen} onOpenChange={setLogOpen} />
    </div>
  );
}

function AgentProbeLine({ id }: { id: string }) {
  const harnesses = useHarnessStore();
  const probe = harnesses.useHarnesses((state) => state.probes[id]);
  const probing = harnesses.useHarnesses((state) => state.probing[id] === true);
  const { t } = useTranslation(["settings", "common"]);
  if (probing) {
    return (
      <LoadingState label={t("harnesses.acp.probing")} className="q-harness-manual">
        <Skeleton width={220} height={9} style={{ marginBlock: 3 }} />
      </LoadingState>
    );
  }
  if (!probe) return null;
  if (probe.error) {
    return (
      <p className="q-harness-manual" style={{ color: "var(--danger)" }}>
        {probe.error}
      </p>
    );
  }
  const parts = [
    probe.version ? t("harnesses.acp.version", { version: probe.version }) : null,
    probe.models.length > 0
      ? t("harnesses.acp.models", { count: probe.models.length })
      : t("harnesses.acp.noModels"),
    probe.modes.length > 0
      ? formatList(
          probe.modes.map((mode) => mode.name),
          "conjunction",
          "narrow",
        )
      : null,
  ].filter(Boolean);
  return <p className="q-harness-manual">{parts.join(" · ")}</p>;
}

function AgentRow({
  agent,
  onEdit,
  managedBy,
}: {
  agent: AcpAgent;
  onEdit: () => void;
  managedBy: string | null;
}) {
  const harnesses = useHarnessStore();
  const { t } = useTranslation(["settings", "common"]);
  const probing = harnesses.useHarnesses((state) => state.probing[agent.id] === true);
  const [removing, setRemoving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  return (
    <>
      <div className="q-field">
        <div className="lab">
          <div className="t">
            {agent.name} <span className="q-mono q-faint">{agent.id}</span>
          </div>
          <div className="s">
            {agent.installed
              ? `${agent.version ? `${t("harnesses.acp.version", { version: agent.version })} · ` : ""}${agent.path ?? agent.command}`
              : t("harnesses.acp.notFound")}
          </div>
        </div>
        <div className="ctl">
          <span className="q-faint" style={{ fontSize: 12 }}>
            {managedBy !== null
              ? t("managed.by", { organization: managedBy })
              : t(
                  agent.registry_id ? "harnesses.acp.fromRegistry" : "harnesses.acp.managedOutside",
                )}
          </span>
          <button
            type="button"
            className="q-btn secondary"
            disabled={probing}
            aria-busy={probing || undefined}
            onClick={() => void harnesses.probeAcpAgent(agent.id).then(setError)}
          >
            <RefreshCwIcon
              className={cn("q-icon s14", probing && "q-spin")}
              strokeWidth={1.5}
              aria-hidden
            />
            <SwapLabel
              labels={[t("harnesses.checkAgain"), t("harnesses.acp.check")]}
              on={agent.installed}
            />
          </button>
          {managedBy === null ? (
            <Menu>
              <MenuTrigger
                className="q-ibtn"
                aria-label={t("proxy.keys.actions", { label: agent.name })}
              >
                <MoreHorizontalIcon className="q-icon" aria-hidden />
              </MenuTrigger>
              <MenuContent align="end" className="w-44">
                <MenuItem
                  icon={<PencilIcon />}
                  aria-label={t("harnesses.acp.editLabel", { name: agent.name })}
                  onSelect={onEdit}
                >
                  {t("common:edit")}
                </MenuItem>
                <MenuSeparator />
                <MenuItem
                  icon={<Trash2Icon />}
                  destructive
                  disabled={removing}
                  aria-label={t("harnesses.acp.removeLabel", { name: agent.name })}
                  onSelect={() => {
                    setRemoving(true);
                    void harnesses.removeAcpAgent(agent.id).then((message) => {
                      setRemoving(false);
                      setError(message);
                    });
                  }}
                >
                  {t("common:remove")}
                </MenuItem>
              </MenuContent>
            </Menu>
          ) : null}
        </div>
      </div>
      <AgentProbeLine id={agent.id} />
      {error ? (
        <p className="q-harness-manual" style={{ color: "var(--danger)" }}>
          {error}
        </p>
      ) : null}
    </>
  );
}

function AgentForm({
  agent,
  existingIds,
  onDone,
}: {
  agent: AcpAgent | "new";
  existingIds: string[];
  onDone: () => void;
}) {
  const harnesses = useHarnessStore();
  const { t } = useTranslation(["settings", "common"]);
  const [form, setForm] = useState<AcpAgentForm | null>(agent === "new" ? EMPTY_ACP_FORM : null);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  // The list masks environment values. The edit form asks the admin-scoped
  // request for the real configuration once it opens.
  useEffect(() => {
    if (agent === "new") return;
    let cancelled = false;
    harnesses
      .loadAcpAgentSpec(agent.id)
      .then((spec) => {
        if (!cancelled) setForm(formFromAcpAgent(spec));
      })
      .catch((reason: unknown) => {
        if (!cancelled) {
          setError(
            reason instanceof Error ? reason.message : i18n.t("settings:harnesses.acp.readFailed"),
          );
        }
      });
    return () => {
      cancelled = true;
    };
  }, [agent, harnesses]);

  const patch = (next: Partial<AcpAgentForm>) =>
    setForm((current) => (current ? { ...current, ...next } : current));

  const save = async () => {
    if (!form) return;
    const message = validateAcpAgentForm(form, {
      existingIds,
      ...(agent === "new" ? {} : { editingId: agent.id }),
    });
    if (message) {
      setError(message);
      return;
    }
    setSaving(true);
    const spec = acpAgentSpecFromForm(form);
    const failed =
      agent === "new"
        ? await harnesses.addAcpAgent(spec)
        : await harnesses.updateAcpAgent(agent.id, spec);
    setSaving(false);
    if (failed) {
      setError(failed);
      return;
    }
    onDone();
  };

  if (!form) {
    return (
      <div className="q-group">
        <h2>
          {agent === "new"
            ? t("harnesses.acp.editAgent")
            : t("harnesses.acp.editLabel", { name: agent.name })}
        </h2>
        {error ? (
          <p className="q-harness-manual" style={{ color: "var(--danger)" }} role="alert">
            {error}
          </p>
        ) : (
          <LoadingState label={t("harnesses.acp.reading")}>
            <SkeletonFields rows={3} control="input" />
          </LoadingState>
        )}
        <div className="flex justify-end mt-3">
          <button type="button" className="q-btn ghost" onClick={onDone}>
            {t("common:close")}
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className="q-group">
      <h2>
        {agent === "new"
          ? t("harnesses.acp.addTitle")
          : t("harnesses.acp.editLabel", { name: agent.name })}
      </h2>
      <p className="desc">{t("harnesses.acp.formHint")}</p>

      <div className="q-field">
        <div className="lab">
          <div className="t">{t("harnesses.acp.displayName")}</div>
          <div className="s">{t("harnesses.acp.displayNameHint")}</div>
        </div>
        <div className="ctl">
          <input
            className="q-input"
            value={form.name}
            onChange={(event) => patch({ name: event.target.value })}
            aria-label={t("harnesses.acp.displayNameLabel")}
          />
        </div>
      </div>

      <div className="q-field">
        <div className="lab">
          <div className="t">{t("harnesses.acp.instanceId")}</div>
          <div className="s">{t("harnesses.acp.instanceIdHint")}</div>
        </div>
        <div className="ctl">
          <input
            className="q-input q-mono"
            value={form.id}
            disabled={agent !== "new"}
            onChange={(event) => patch({ id: event.target.value })}
            aria-label={t("harnesses.acp.instanceIdLabel")}
          />
        </div>
      </div>

      <div className="q-field">
        <div className="lab">
          <div className="t">{t("harnesses.acp.command")}</div>
          <div className="s">{t("harnesses.acp.commandHint")}</div>
        </div>
        <div className="ctl">
          <input
            className="q-input q-mono"
            value={form.command}
            onChange={(event) => patch({ command: event.target.value })}
            aria-label={t("harnesses.acp.commandLabel")}
            placeholder="deepseek-acp"
          />
        </div>
      </div>

      <div className="q-field" style={{ alignItems: "flex-start" }}>
        <div className="lab">
          <div className="t">{t("harnesses.acp.arguments")}</div>
          <div className="s">{t("harnesses.acp.argumentsHint")}</div>
        </div>
        <div
          className="ctl q-ctl-list"
          style={{ flexDirection: "column", alignItems: "stretch", gap: 6 }}
        >
          {form.args.map((argument, index) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: rows are ordered form fields, not keyed data
            <div key={index} className="q-acp-row">
              <input
                className="q-input q-mono q-acp-value"
                value={argument}
                onChange={(event) => {
                  const args = [...form.args];
                  args[index] = event.target.value;
                  patch({ args });
                }}
                aria-label={t("harnesses.acp.argumentLabel", { row: index + 1 })}
              />
              <button
                type="button"
                className="q-btn ghost danger"
                aria-label={t("harnesses.acp.removeArgument", { row: index + 1 })}
                onClick={() => patch({ args: form.args.filter((_, at) => at !== index) })}
              >
                {t("common:remove")}
              </button>
            </div>
          ))}
          <button
            type="button"
            className="q-btn secondary"
            style={{ alignSelf: "flex-start" }}
            onClick={() => patch({ args: [...form.args, ""] })}
          >
            <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("harnesses.acp.addArgument")}
          </button>
        </div>
      </div>

      <div className="q-field" style={{ alignItems: "flex-start" }}>
        <div className="lab">
          <div className="t">{t("harnesses.acp.environment")}</div>
          <div className="s">{t("harnesses.acp.environmentHint")}</div>
        </div>
        <div
          className="ctl q-ctl-list"
          style={{ flexDirection: "column", alignItems: "stretch", gap: 6 }}
        >
          {form.env.map((row, index) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: rows are ordered form fields, not keyed data
            <div key={index} className="q-acp-row">
              <input
                className="q-input q-mono q-acp-name"
                value={row.key}
                onChange={(event) => {
                  const env = [...form.env];
                  env[index] = { ...row, key: event.target.value };
                  patch({ env });
                }}
                aria-label={t("harnesses.acp.envNameLabel", { row: index + 1 })}
                placeholder="NAME"
              />
              <input
                className="q-input q-mono q-acp-value"
                value={row.value}
                onChange={(event) => {
                  const env = [...form.env];
                  env[index] = { ...row, value: event.target.value };
                  patch({ env });
                }}
                aria-label={t("harnesses.acp.envValueLabel", { row: index + 1 })}
              />
              <button
                type="button"
                className="q-btn ghost danger"
                aria-label={t("harnesses.acp.removeEnv", { row: index + 1 })}
                disabled={form.env.length === 1 && row.key === "" && row.value === ""}
                onClick={() => patch({ env: form.env.filter((_, at) => at !== index) })}
              >
                {t("common:remove")}
              </button>
            </div>
          ))}
          <button
            type="button"
            className="q-btn secondary"
            style={{ alignSelf: "flex-start" }}
            onClick={() => patch({ env: [...form.env, { key: "", value: "" }] })}
          >
            <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("harnesses.acp.addVariable")}
          </button>
        </div>
      </div>

      <div className="q-field">
        <div className="lab">
          <div className="t">{t("harnesses.acp.workingDir")}</div>
          <div className="s">{t("harnesses.acp.workingDirHint")}</div>
        </div>
        <div className="ctl" style={{ gap: 8 }}>
          <ChipSelect
            id="acp-working-dir"
            label={t("harnesses.acp.workingDir")}
            value={form.workingDir}
            options={[
              { value: "thread_workspace", label: t("harnesses.acp.threadWorkspace") },
              { value: "fixed_path", label: t("harnesses.acp.fixedPath") },
            ]}
            onChange={(value) => patch({ workingDir: value as "thread_workspace" | "fixed_path" })}
          />
          {form.workingDir === "fixed_path" ? (
            <input
              className="q-input q-mono"
              value={form.path}
              onChange={(event) => patch({ path: event.target.value })}
              aria-label={t("harnesses.acp.fixedPathLabel")}
              placeholder="/home/you/project"
            />
          ) : null}
        </div>
      </div>

      <div className="q-savebar">
        {error ? (
          <span className="note err" role="alert">
            {error}
          </span>
        ) : null}
        <button type="button" className="q-btn ghost" onClick={onDone} disabled={saving}>
          {t("common:cancel")}
        </button>
        <button
          type="button"
          className="q-btn primary"
          onClick={() => void save()}
          disabled={saving}
        >
          <SwapLabel
            labels={[t("common:saveChanges"), t("common:saving"), t("harnesses.acp.addAgent")]}
            on={saving ? 1 : agent === "new" ? 2 : 0}
          />
        </button>
      </div>
    </div>
  );
}

/** Update all for one machine's list, swapping its label while it runs. */
function UpdateAllButton({
  updatable,
  running,
  disabled,
  onClick,
}: {
  updatable: HarnessKind[];
  running: boolean;
  disabled: boolean;
  onClick: () => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  if (updatable.length === 0 && !running) return null;
  return (
    <Tip
      label={formatList(
        updatable.map((kind) => HARNESS_LABELS[kind]),
        "conjunction",
        "narrow",
      )}
      type="description"
    >
      <button
        type="button"
        className="q-btn secondary"
        disabled={running || disabled}
        aria-label={running ? t("harnesses.updating") : t("harnesses.updateAll")}
        onClick={onClick}
      >
        <span className="q-swap">
          <span className="q-swap-i" data-on={!running || undefined}>
            {t("harnesses.updateAll")}
          </span>
          <span className="q-swap-i" data-on={running || undefined}>
            {t("harnesses.updating")}
          </span>
        </span>
      </button>
    </Tip>
  );
}

/**
 * A row of one machine, its run read from that machine's controller
 * (ADR-138): the one in front over the app's own connection, any other over
 * a session of its own. Update now waits while that connection reconnects,
 * and stays off where this device may not update.
 */
function MachineHarnessRow({
  machineKey,
  row,
  takesWork = true,
}: {
  machineKey: string;
  row: HarnessVersionInfo;
  /** `false` where the machine takes no new installs (turned off, removed here). */
  takesWork?: boolean;
}) {
  const kind = row.harness;
  const running = useFleetProviders((state) => state.machines[machineKey]?.updating[kind] === true);
  const queued = useFleetProviders((state) => state.machines[machineKey]?.queued[kind] === true);
  const output = useFleetProviders((state) => state.machines[machineKey]?.output[kind]);
  const result = useFleetProviders((state) => state.machines[machineKey]?.results[kind]);
  const allowed = useFleetProviders((state) => state.machines[machineKey]?.canUpdate !== false);
  const online = useFleetProviders((state) => state.machines[machineKey]?.online === true);
  const installing = useFleetProviders(
    (state) => state.machines[machineKey]?.installing?.[kind] === true,
  );
  const lastRun = useFleetProviders((state) => state.machines[machineKey]?.lastRun?.[kind]);
  return (
    <HarnessRow
      row={row}
      source={{
        updating: running || queued,
        queued: queued && !running,
        output,
        result,
        allowed: allowed && takesWork,
        online,
        update: () => void updateMachineHarness(machineKey, kind),
        installing,
        lastRun,
        install: () => void installMachineHarness(machineKey, kind),
      }}
    />
  );
}

/** The agents every computer lists, each up to date, as most answers say. */
const HELD_HARNESSES = (["claude_code", "codex", "opencode", "antigravity"] as const).map(
  (harness): HarnessVersionInfo => ({
    harness,
    installed: "0.0.0",
    latest: "0.0.0",
    update_available: false,
    method: { kind: "unavailable" },
    path: null,
  }),
);
const HELD_SOURCE: RowSource = {
  updating: false,
  output: undefined,
  result: undefined,
  allowed: false,
  online: false,
  update: () => undefined,
};

/** The rows themselves, their versions as bars, while a computer is asked. */
function HeldHarnesses() {
  const { t } = useTranslation("common");
  return (
    <>
      <LoadingAnnouncement label={t("loading")} />
      <div {...heldProps(true)}>
        {HELD_HARNESSES.map((row) => (
          <HarnessRow key={row.harness} row={row} source={HELD_SOURCE} />
        ))}
      </div>
    </>
  );
}

/**
 * Another machine on the account: its providers through a session of its
 * own, or why it is not asked. Only versions, updates and their log: setup
 * and ACP agents stay with the machine the app is connected to.
 */
function OtherMachineGroup({
  machine,
  titled = true,
}: {
  machine: MachineSummary;
  /** Named by its own heading; under a computer's section it says "CLI versions". */
  titled?: boolean;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const entry = useFleetProviders((state) => state.machines[machine.id]);
  const skip = providersSkip(machine);
  const updatable = updatableOn(entry);
  const reachable = skip === null && entry?.phase === "ready";

  let body: ReactNode;
  if (skip !== null) {
    body = <p className="q-muted">{t(`harnesses.machines.skip.${skip}`)}</p>;
  } else if (!entry || (entry.phase === "connecting" && entry.rows.length === 0)) {
    body = <HeldHarnesses />;
  } else if (entry.phase === "connecting") {
    // Asked again: the rows it last read stay until it answers.
    body = (
      <>
        <p className="desc" role="status">
          {t("common:loading")}
        </p>
        {entry.rows.map((row) => (
          <MachineHarnessRow key={row.harness} machineKey={machine.id} row={row} />
        ))}
      </>
    );
  } else if (entry.phase === "unreachable") {
    // A session that stopped keeps the rows it read, with how their updates
    // ended, under its Retry.
    body = (
      <>
        <div className="q-field">
          <div className="lab">
            <div className="s">{t("harnesses.machines.unreachable")}</div>
          </div>
          <div className="ctl">
            <button
              type="button"
              className="q-btn secondary"
              onClick={() => retryMachine(machine.id)}
            >
              {t("common:retry")}
            </button>
          </div>
        </div>
        {entry.rows.map((row) => (
          <MachineHarnessRow key={row.harness} machineKey={machine.id} row={row} />
        ))}
      </>
    );
  } else if (entry.phase === "failed") {
    body = <p className="q-muted">{entry.error}</p>;
  } else {
    body = (
      <>
        {entry.canUpdate === false ? (
          <p className="desc">{t("harnesses.machines.needsAdmin", { name: machine.name })}</p>
        ) : null}
        {entry.error ? (
          <p className="desc">{t("harnesses.machines.stale", { error: entry.error })}</p>
        ) : null}
        {entry.rows.map((row) => (
          <MachineHarnessRow key={row.harness} machineKey={machine.id} row={row} />
        ))}
      </>
    );
  }

  return (
    <section className="q-group" aria-label={titled ? machine.name : undefined}>
      <div className="q-group-head">
        <h2>{titled ? machine.name : t("harnesses.cliVersions")}</h2>
        {reachable ? (
          <div className="q-harness-head">
            <UpdateAllButton
              updatable={updatable}
              running={entry.updatingAll}
              disabled={!entry.online}
              onClick={() => void updateAllOnMachine(machine.id)}
            />
            <RefreshButton
              label={t("harnesses.checkAgain")}
              disabled={entry.loading}
              onRefresh={() => loadMachine(machine.id)}
            />
          </div>
        ) : null}
      </div>
      {body}
    </section>
  );
}

/**
 * "All machines": how many provider updates rein can run across every
 * machine it reaches, and one button that runs them all.
 */
function EveryMachineField({ frontName }: { frontName: string | null }) {
  const { t } = useTranslation(["settings", "common"]);
  const everywhere = useFleetProviders((state) => state.everywhere);
  const fleetMachines = useFleetProviders((state) => state.machines);
  const machines = useRemote((state) => state.machines);
  const reach = useReachInputs();
  // biome-ignore lint/correctness/useExhaustiveDependencies: the plan reads these stores; they say when to read it again.
  const plan = useMemo(() => everywherePlan(), [fleetMachines, machines, reach]);
  // A machine in front that is on no account is named by its host, never
  // by its internal key.
  const hostName = useApp((state) =>
    state.localHostId ? (state.hosts[state.localHostId]?.name ?? null) : null,
  );
  const names = plan.machineIds.map((id) =>
    id === THIS_MACHINE
      ? (hostName ?? t("harnesses.machines.connectedMachine"))
      : (machines.find((machine) => machine.id === id)?.name ??
        frontName ??
        t("harnesses.machines.connectedMachine")),
  );
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t">{t("harnesses.machines.every")}</div>
        <div className="s" role="status">
          {plan.checking
            ? t("harnesses.machines.checking")
            : plan.count > 0
              ? t("harnesses.machines.everyUpdates", {
                  count: plan.count,
                  machines: formatList(names, "conjunction", "long"),
                })
              : t("harnesses.machines.everyCurrent")}
        </div>
      </div>
      <div className="ctl">
        {/* Always there, and off with nothing to update: it is known late. */}
        <button
          type="button"
          className="q-btn secondary"
          disabled={everywhere || plan.checking || plan.count === 0}
          onClick={() => void updateEverywhere()}
        >
          <SwapLabel
            labels={[t("harnesses.machines.updateEverywhere"), t("harnesses.updating")]}
            on={everywhere}
          />
        </button>
      </div>
    </div>
  );
}

/**
 * The machines on the account, with a controller for each reachable one
 * while this page is open (ADR-138). `active` is the machine in front, when
 * the account lists it: over loopback on a desktop that is its own daemon,
 * which its hello names, so it is never listed a second time.
 */
function useOtherMachines(scopeIds: (key: string) => string): {
  active: MachineSummary | null;
  others: MachineSummary[];
  key: string;
} {
  const machines = useRemote((state) => state.machines);
  const activeId = useRemote((state) => state.activeMachineId);
  const frontId = useApp((state) => frontMachineId(state));
  const key = useApp((state) => frontKey(state));
  // A removal or Add back, a code compared, the account's links or devices:
  // the eligibility rule reads them too (`machineReach.ts`), and each group
  // re-reads its skip reason on the render this causes.
  const reach = useReachInputs();
  // The Settings scope is in place before the page starts watching, so the
  // first controllers already go only to the computers in scope (ADR-159).
  const ids = scopeIds(key);
  useEffect(() => {
    setProviderScope(new Set(ids === "" ? [] : ids.split("\u0000")));
  }, [ids]);
  useEffect(() => watchProviders(), []);
  useEffect(() => () => setProviderScope(null), []);
  // biome-ignore lint/correctness/useExhaustiveDependencies: these decide which machines a controller goes to.
  const signature = useMemo(
    () => providersSignature(machines),
    [machines, activeId, frontId, reach],
  );
  // biome-ignore lint/correctness/useExhaustiveDependencies: a machine that came, went or changed connection opens or closes its controller.
  useEffect(() => {
    syncProviderSessions();
  }, [signature, machines]);
  return useMemo(
    () => ({
      active: machines.find((machine) => machine.id === frontId) ?? null,
      others: machines.filter((machine) => machine.id !== frontId),
      key,
    }),
    [machines, frontId, key],
  );
}

/**
 * The computer whose configured agents this part of the page shows
 * (ADR-159); outside a computer's section it is the computer in front's.
 */
const HarnessStoreContext = createContext<HarnessStore | null>(null);

function useHarnessStore(): HarnessStore {
  return useContext(HarnessStoreContext) ?? frontHarnessStore;
}

/**
 * Settings → Harnesses (ADR-138, ADR-159): installed versus latest, with an
 * Update action, and the configured agents, for each computer in the
 * Settings scope. Under All computers each connected computer has its own
 * section, and one action updates every computer rein reaches.
 */
export function HarnessSettings() {
  const { t } = useTranslation(["settings", "common"]);
  const scope = useResolvedSettingsScope();
  // Only the computers in scope are asked for their versions (ADR-159): one
  // chosen computer is the only one read, and an offline one is not waited for.
  const machines = useOtherMachines((frontKey) =>
    scope.targets
      .map((computer) => (computer.front ? frontKey : machineIdOf(computer.key)))
      .filter((id): id is string => id !== null)
      .join("\u0000"),
  );
  const many = scope.computers.length > 1;
  return (
    <div className="q-form">
      <h1>{t("harnesses.title")}</h1>
      <p className="lead">{many ? t("harnesses.leadMachines") : t("harnesses.lead")}</p>
      {/* "Every machine" is All computers' own action: one computer's
          section updates only that computer. */}
      {many && scope.scope.kind === "all" ? (
        <div className="q-group">
          <EveryMachineField frontName={machines.active?.name ?? null} />
        </div>
      ) : null}
      <EachComputer>{(part) => <ComputerHarnesses part={part} machines={machines} />}</EachComputer>
    </div>
  );
}

/** One computer's CLI versions and configured agents. */
function ComputerHarnesses({
  part,
  machines,
}: {
  part: SettingsComputer;
  machines: ReturnType<typeof useOtherMachines>;
}) {
  // The computer's one store, the same the app's own screens use for it
  // while it is in front; a new client (switched off and on) is a new store.
  const store = useHarnessStoreOf(part.computer.key);
  // Every section on All computers must use its own daemon's policy.
  const policy = useApp(() => part.slice()?.managedPolicy ?? null);
  const accountId = machineIdOf(part.computer.key);
  const machine = part.computer.front
    ? null
    : (machines.others.find((candidate) => candidate.id === accountId) ?? null);
  return (
    // Built afresh on a new store, so its reads go through the new client.
    <HarnessStoreContext.Provider value={store} key={storeGeneration(store)}>
      {part.computer.front ? (
        <FrontVersions active={machines.active} frontKey={machines.key} />
      ) : machine ? (
        <OtherMachineGroup machine={machine} titled={false} />
      ) : (
        // On no account (an SSH computer, a directly paired one): its own
        // client reads its versions.
        <ClientVersions computer={part.computer.key} />
      )}
      <AcpAgents computer={part.computer.key} policy={policy} />
      {policy?.user_agents === false ? null : <KnownProviders computer={part.computer.key} />}
    </HarnessStoreContext.Provider>
  );
}

/**
 * A computer on no account, read through its own client: its versions and
 * the command to update each, with Check again. Updates from here run only
 * through an account computer's controller.
 */
function ClientVersions({ computer }: { computer: string }) {
  const { t } = useTranslation(["settings", "common"]);
  const harnesses = useHarnessStore();
  const rows = harnesses.useHarnesses((state) => state.rows);
  const loaded = harnesses.useHarnesses((state) => state.loaded);
  const loading = harnesses.useHarnesses((state) => state.loading);
  const error = harnesses.useHarnesses((state) => state.error);
  useReadWhileOnline(harnesses.loadHarnessVersions);
  const source: RowSource = {
    updating: false,
    output: undefined,
    result: undefined,
    allowed: false,
    online: true,
    update: () => undefined,
  };
  return (
    <section className="q-group" data-computer={computer}>
      <div className="q-group-head">
        <h2>{t("harnesses.cliVersions")}</h2>
        <div className="q-harness-head">
          <RefreshButton
            label={t("harnesses.checkAgain")}
            disabled={loading}
            onRefresh={() => harnesses.loadHarnessVersions()}
          />
        </div>
      </div>
      {!loaded ? (
        <HeldHarnesses />
      ) : error ? (
        <p className="q-muted">{error.message}</p>
      ) : (
        rows.map((row) => <HarnessRow key={row.harness} row={row} source={source} />)
      )}
    </section>
  );
}

/** The computer in front's versions, read through its controller (ADR-138). */
function FrontVersions({
  active,
  frontKey: key,
}: {
  active: MachineSummary | null;
  frontKey: string;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const connection = useApp((state) => state.connection.status);
  // The machine in front reads, renders and plans from its controller's
  // list, like every other machine (ADR-138).
  const front = useFleetProviders((state) => state.machines[key]);
  const frontOnline = front?.online ?? connection === "online";
  const rows = front?.rows ?? [];
  // The same rule as every other machine's: the app is connected to it, so
  // only the account's switch or a removal here stops new installs.
  const skip = frontSkip(active ?? undefined);
  const updatable = skip === null ? updatableOn(front) : [];
  const frontRow = (row: HarnessVersionInfo) => (
    <MachineHarnessRow key={row.harness} machineKey={key} row={row} takesWork={skip === null} />
  );
  return (
    <section className="q-group">
      <div className="q-group-head">
        <h2>{t("harnesses.cliVersions")}</h2>
        <div className="q-harness-head">
          {/* Always offered: a front that could not be read is asked afresh. */}
          <UpdateAllButton
            updatable={updatable}
            running={front?.updatingAll === true}
            disabled={!frontOnline || skip !== null}
            onClick={() => void updateAllOnMachine(key)}
          />
          <RefreshButton
            label={t("harnesses.checkAgain")}
            disabled={front?.loading === true}
            onRefresh={() => loadMachine(key)}
          />
        </div>
      </div>
      {skip !== null ? (
        <p className="desc">{t(`harnesses.machines.skip.${skip}`)}</p>
      ) : front?.canUpdate === false ? (
        <p className="desc">
          {active
            ? t("harnesses.machines.needsAdmin", { name: active.name })
            : t("harnesses.machines.needsAdminHere")}
        </p>
      ) : null}
      {!front || (front.phase === "connecting" && rows.length === 0) ? (
        <HeldHarnesses />
      ) : front.phase === "connecting" ? (
        rows.map(frontRow)
      ) : front.phase === "failed" || front.phase === "unreachable" ? (
        <p className="q-muted">{front.error ?? t("harnesses.machines.unreachable")}</p>
      ) : (
        <>
          {front.error ? (
            <p className="desc">{t("harnesses.machines.stale", { error: front.error })}</p>
          ) : null}
          {rows.map(frontRow)}
        </>
      )}
    </section>
  );
}

/** One computer's agents rein knows by name, started over for another computer. */
function KnownProviders({ computer }: { computer: string }) {
  const harnesses = useHarnessStore();
  return <ProviderCatalog key={computer} harnesses={harnesses} />;
}

/** One computer's configured ACP agents, read and changed through its own client. */
function AcpAgents({
  computer,
  policy,
}: {
  computer: string;
  policy: ManagedPolicySummary | null;
}) {
  const harnesses = useHarnessStore();
  const { t } = useTranslation(["settings", "common"]);
  harnesses.useAcpAgents();
  const agents = harnesses.useHarnesses((state) => state.agents);
  const agentsLoaded = harnesses.useHarnesses((state) => state.agentsLoaded);
  const agentsError = harnesses.useHarnesses((state) => state.agentsError);
  const [editing, setEditing] = useState<AcpAgent | "new" | null>(null);
  // Another machine came to the front: an open editor was for the last
  // one's agents, so it closes (its list is read again from the new one).
  const [editingOn, setEditingOn] = useState(computer);
  const mayAdd = policy?.user_agents !== false;
  const mayEdit = (agent: AcpAgent) => !policy?.managed_agents.includes(agent.id);
  if (
    editingOn !== computer ||
    (editing !== null && (!mayAdd || (editing !== "new" && !mayEdit(editing))))
  ) {
    setEditingOn(computer);
    setEditing(null);
  }
  return (
    <div className="q-group">
      <div className="q-group-head">
        <h2>{t("harnesses.acp.title")}</h2>
        {mayAdd && editing === null ? (
          <button type="button" className="q-btn secondary" onClick={() => setEditing("new")}>
            <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("harnesses.acp.addButton")}
          </button>
        ) : null}
      </div>
      <p className="desc">{t(mayAdd ? "harnesses.acp.hint" : "managed.noOwnAgents")}</p>
      {!agentsLoaded ? (
        <LoadingState label={t("common:loading")}>
          <SkeletonFields rows={1} />
        </LoadingState>
      ) : agentsError ? (
        <p className="q-muted">{agentsError.message}</p>
      ) : agents.length === 0 && !mayAdd ? null : agents.length === 0 ? (
        <p className="q-field q-muted">
          <UnplugIcon className="q-icon s14 shrink-0" strokeWidth={1.5} aria-hidden />
          {t("harnesses.acp.empty")}
        </p>
      ) : (
        agents.map((agent) => (
          <AgentRow
            key={agent.id}
            agent={agent}
            managedBy={policy && !mayEdit(agent) ? policy.organization : null}
            onEdit={() => setEditing(agent)}
          />
        ))
      )}
      {editing === null ? null : (
        <AgentForm
          key={editing === "new" ? "new" : editing.id}
          agent={editing}
          existingIds={agents.map((agent) => agent.id)}
          onDone={() => setEditing(null)}
        />
      )}
    </div>
  );
}
