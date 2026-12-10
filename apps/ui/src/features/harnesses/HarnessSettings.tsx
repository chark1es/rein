import {
  CheckIcon,
  CircleArrowUpIcon,
  CopyIcon,
  DownloadIcon,
  LoaderCircleIcon,
  PencilIcon,
  PlusIcon,
  RefreshCwIcon,
  ScrollTextIcon,
  Trash2Icon,
  UnplugIcon,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { RefreshButton } from "@/components/common/RefreshButton";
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
import {
  Popover,
  PopoverContent,
  PopoverDescription,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import { LoadingState, Skeleton, SkeletonFields } from "@/components/ui/skeleton";
import type { AcpAgent, HarnessKind, HarnessVersionInfo } from "@/gen";
import { HARNESS_LABELS } from "@/lib/entities";
import { formatList, i18n } from "@/lib/i18n";
import { useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

import {
  type AcpAgentForm,
  acpAgentSpecFromForm,
  EMPTY_ACP_FORM,
  formFromAcpAgent,
  validateAcpAgentForm,
} from "./acpForm";
import {
  addAcpAgent,
  loadAcpAgentSpec,
  loadHarnessVersions,
  probeAcpAgent,
  removeAcpAgent,
  updateAcpAgent,
  updateAllHarnesses,
  updateHarness,
  useAcpAgents,
  useHarnesses,
  useHarnessVersions,
} from "./harnessStore";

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

/** Whether rein can run this harness's update itself (Update now). */
function canUpdate(row: HarnessVersionInfo): boolean {
  const runnable =
    row.method.kind === "self_update" || row.method.kind === "npm" || row.method.kind === "bun";
  return row.update_available && runnable;
}

/** The command a person would type to update, when there is one. */
function updateCommand(row: HarnessVersionInfo): string | null {
  return row.method.kind === "unavailable" ? null : row.method.command;
}

/** An update command with a Copy button that confirms for a moment. */
export function CopyCommand({ command }: { command: string }) {
  const { t } = useTranslation(["settings", "common"]);
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1_500);
    return () => window.clearTimeout(timer);
  }, [copied]);
  return (
    <div className="q-harness-cmd">
      <code className="q-mono">{command}</code>
      <button
        type="button"
        className="q-btn ghost q-harness-copy"
        aria-label={copied ? t("common:copied") : t("harnesses.copyCommand")}
        title={copied ? t("common:copied") : t("harnesses.copyCommand")}
        onClick={() => {
          void navigator.clipboard?.writeText(command).then(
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
    </div>
  );
}

/**
 * The arrow beside a version with an update. It opens the details: what to
 * install, Update now when rein can run it, and the command to run by hand.
 */
function UpdateAdvisory({ row }: { row: HarnessVersionInfo }) {
  const { t } = useTranslation(["settings", "common"]);
  const kind = row.harness;
  const name = HARNESS_LABELS[kind];
  const updating = useHarnesses((state) => state.updating[kind] === true);
  const online = useApp((state) => state.connection.status) === "online";
  const runnable = canUpdate(row);
  const command = updateCommand(row);
  const title = t("harnesses.status.updateAvailable");

  return (
    <Popover>
      <PopoverTrigger
        className="q-btn ghost q-harness-adv"
        aria-label={t("harnesses.detailsLabel", {
          harness: name,
          status: updating ? t("harnesses.updating") : title,
        })}
        title={updating ? t("harnesses.updating") : title}
      >
        {updating ? (
          <LoaderCircleIcon className="q-icon s14 q-spin" strokeWidth={1.5} aria-hidden />
        ) : (
          <CircleArrowUpIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        )}
      </PopoverTrigger>
      <PopoverContent side="bottom" align="start" className="grid gap-3">
        <div className="grid gap-0.5">
          <PopoverTitle>{title}</PopoverTitle>
          <PopoverDescription>
            {runnable
              ? row.latest
                ? t("harnesses.install", { harness: name, version: row.latest })
                : t("harnesses.installLatest", { harness: name })
              : t("harnesses.manual")}
          </PopoverDescription>
        </div>
        {runnable ? (
          <button
            type="button"
            className="q-btn secondary q-harness-now"
            disabled={updating || !online}
            onClick={() => void updateHarness(kind)}
          >
            {updating ? (
              <LoaderCircleIcon className="q-icon s14 q-spin" strokeWidth={1.5} aria-hidden />
            ) : (
              <DownloadIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            )}
            {updating ? t("harnesses.updating") : t("harnesses.updateNow")}
          </button>
        ) : null}
        {runnable && command ? (
          <div className="q-harness-or">
            <span className="q-harness-rule" aria-hidden />
            {t("harnesses.orManually")}
            <span className="q-harness-rule" aria-hidden />
          </div>
        ) : null}
        {command ? <CopyCommand command={command} /> : null}
      </PopoverContent>
    </Popover>
  );
}

/** The update's output in a dialog, following new lines while it runs. */
function UpdateLogDialog({
  kind,
  open,
  onOpenChange,
}: {
  kind: HarnessKind;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const output = useHarnesses((state) => state.output[kind]);
  const updating = useHarnesses((state) => state.updating[kind] === true);
  const result = useHarnesses((state) => state.results[kind]);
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
          <DialogTitle>{t("harnesses.logTitle", { harness: name })}</DialogTitle>
          <DialogDescription className={cn(result && !result.ok && "text-destructive")}>
            {updating
              ? t("harnesses.updating")
              : result
                ? result.ok
                  ? result.message
                  : `${t("harnesses.failed")} · ${result.message}`
                : t("harnesses.logLead")}
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          <section
            ref={scroller}
            // biome-ignore lint/a11y/noNoninteractiveTabindex: A scrollable log needs keyboard focus.
            tabIndex={0}
            aria-label={t("harnesses.logTitle", { harness: name })}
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
            {copied ? t("common:copied") : t("common:copy")}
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
function RowStatus({ row }: { row: HarnessVersionInfo }) {
  const { t } = useTranslation(["settings", "common"]);
  const kind = row.harness;
  const updating = useHarnesses((state) => state.updating[kind] === true);
  const last = useHarnesses((state) => state.output[kind]?.at(-1));
  const result = useHarnesses((state) => state.results[kind]);

  if (updating) {
    return (
      <div className="s" role="status">
        {last ? t("harnesses.updatingLine", { line: last }) : t("harnesses.updating")}
      </div>
    );
  }
  if (result) {
    return (
      <div className={result.ok ? "s" : "s bad"} role="status">
        {result.ok ? null : <span className="q-harness-dot" aria-hidden />}
        {result.ok ? result.message : `${t("harnesses.failed")} · ${result.message}`}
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
function HarnessRow({ row }: { row: HarnessVersionInfo }) {
  const { t } = useTranslation(["settings", "common"]);
  const kind: HarnessKind = row.harness;
  const name = HARNESS_LABELS[kind];
  const updating = useHarnesses((state) => state.updating[kind] === true);
  const hasLog = useHarnesses((state) => Boolean(state.output[kind]?.length));
  const [logOpen, setLogOpen] = useState(false);

  return (
    <div className="q-harness-row">
      <div className="q-field q-field-inline">
        <div className="lab">
          <div className="t q-harness-name">
            <span>{name}</span>
            {row.installed ? <code className="q-mono q-muted">{row.installed}</code> : null}
            {row.update_available ? <UpdateAdvisory row={row} /> : null}
          </div>
          <RowStatus row={row} />
        </div>
        {hasLog || updating ? (
          <div className="ctl q-harness-ctl">
            <button
              type="button"
              className="q-btn ghost"
              aria-label={t("harnesses.viewLogLabel", { harness: name })}
              onClick={() => setLogOpen(true)}
            >
              <ScrollTextIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("harnesses.viewLog")}
            </button>
          </div>
        ) : null}
      </div>
      <UpdateLogDialog kind={kind} open={logOpen} onOpenChange={setLogOpen} />
    </div>
  );
}

function AgentProbeLine({ id }: { id: string }) {
  const probe = useHarnesses((state) => state.probes[id]);
  const probing = useHarnesses((state) => state.probing[id] === true);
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

function AgentRow({ agent, onEdit }: { agent: AcpAgent; onEdit: () => void }) {
  const { t } = useTranslation(["settings", "common"]);
  const probing = useHarnesses((state) => state.probing[agent.id] === true);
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
            {t("harnesses.acp.managedOutside")}
          </span>
          <button
            type="button"
            className="q-btn secondary"
            disabled={probing}
            aria-busy={probing || undefined}
            onClick={() => void probeAcpAgent(agent.id).then(setError)}
          >
            <RefreshCwIcon
              className={cn("q-icon s14", probing && "q-spin")}
              strokeWidth={1.5}
              aria-hidden
            />
            {agent.installed ? t("harnesses.acp.check") : t("harnesses.checkAgain")}
          </button>
          <button
            type="button"
            className="q-btn secondary"
            onClick={onEdit}
            aria-label={t("harnesses.acp.editLabel", { name: agent.name })}
          >
            <PencilIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("common:edit")}
          </button>
          <button
            type="button"
            className="q-btn danger"
            disabled={removing}
            aria-label={t("harnesses.acp.removeLabel", { name: agent.name })}
            onClick={() => {
              setRemoving(true);
              void removeAcpAgent(agent.id).then((message) => {
                setRemoving(false);
                setError(message);
              });
            }}
          >
            <Trash2Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("common:remove")}
          </button>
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
  const { t } = useTranslation(["settings", "common"]);
  const [form, setForm] = useState<AcpAgentForm | null>(agent === "new" ? EMPTY_ACP_FORM : null);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  // The list masks environment values. The edit form asks the admin-scoped
  // request for the real configuration once it opens.
  useEffect(() => {
    if (agent === "new") return;
    let cancelled = false;
    loadAcpAgentSpec(agent.id)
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
  }, [agent]);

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
    const failed = agent === "new" ? await addAcpAgent(spec) : await updateAcpAgent(agent.id, spec);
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
        <div className="ctl" style={{ flexDirection: "column", alignItems: "stretch", gap: 6 }}>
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
                className="q-btn secondary"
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
        <div className="ctl" style={{ flexDirection: "column", alignItems: "stretch", gap: 6 }}>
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
                className="q-btn secondary"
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

      {error ? (
        <p className="q-harness-manual" style={{ color: "var(--danger)" }} role="alert">
          {error}
        </p>
      ) : null}

      <div className="flex justify-end gap-2 mt-3">
        <button type="button" className="q-btn ghost" onClick={onDone} disabled={saving}>
          {t("common:cancel")}
        </button>
        <button
          type="button"
          className="q-btn primary"
          onClick={() => void save()}
          disabled={saving}
        >
          {saving
            ? t("common:saving")
            : agent === "new"
              ? t("harnesses.acp.addAgent")
              : t("common:saveChanges")}
        </button>
      </div>
    </div>
  );
}

/** Settings → Harnesses: installed versus latest, with an Update action. */
export function HarnessSettings() {
  const { t } = useTranslation(["settings", "common"]);
  useHarnessVersions();
  useAcpAgents();
  const rows = useHarnesses((state) => state.rows);
  const updatingAll = useHarnesses((state) => state.updatingAll);
  const updatable = rows.filter(canUpdate).map((row) => row.harness);
  const loaded = useHarnesses((state) => state.loaded);
  const loading = useHarnesses((state) => state.loading);
  const error = useHarnesses((state) => state.error);
  const agents = useHarnesses((state) => state.agents);
  const agentsLoaded = useHarnesses((state) => state.agentsLoaded);
  const agentsError = useHarnesses((state) => state.agentsError);
  const [editing, setEditing] = useState<AcpAgent | "new" | null>(null);
  const connection = useApp((state) => state.connection.status);

  return (
    <div className="q-form">
      <h1>{t("harnesses.title")}</h1>
      <p className="lead">{t("harnesses.lead")}</p>
      <div className="q-group">
        <div className="q-group-head">
          <h2>{t("harnesses.cliVersions")}</h2>
          <div className="q-harness-head">
            {updatable.length > 0 || updatingAll ? (
              <button
                type="button"
                className="q-btn ghost"
                disabled={updatingAll || connection !== "online"}
                aria-label={updatingAll ? t("harnesses.updating") : t("harnesses.updateAll")}
                title={formatList(
                  updatable.map((kind) => HARNESS_LABELS[kind]),
                  "conjunction",
                  "narrow",
                )}
                onClick={() => void updateAllHarnesses(updatable)}
              >
                <span className="q-swap">
                  <span className="q-swap-i" data-on={!updatingAll || undefined}>
                    {t("harnesses.updateAll")}
                  </span>
                  <span className="q-swap-i" data-on={updatingAll || undefined}>
                    {t("harnesses.updating")}
                  </span>
                </span>
              </button>
            ) : null}
            <RefreshButton
              variant="ghost"
              label={t("harnesses.checkAgain")}
              disabled={loading || connection !== "online"}
              onRefresh={loadHarnessVersions}
            />
          </div>
        </div>
        {!loaded ? (
          <LoadingState label={t("common:loading")}>
            <SkeletonFields rows={4} />
          </LoadingState>
        ) : error ? (
          <p className="q-muted">{error.message}</p>
        ) : (
          rows.map((row) => <HarnessRow key={row.harness} row={row} />)
        )}
      </div>

      <div className="q-group">
        <div className="q-group-head">
          <h2>{t("harnesses.acp.title")}</h2>
          {editing === null ? (
            <button
              type="button"
              className="q-btn secondary"
              onClick={() => setEditing("new")}
              disabled={connection !== "online"}
            >
              <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("harnesses.acp.addButton")}
            </button>
          ) : null}
        </div>
        <p className="desc">{t("harnesses.acp.hint")}</p>
        {!agentsLoaded ? (
          <LoadingState label={t("common:loading")}>
            <SkeletonFields rows={1} />
          </LoadingState>
        ) : agentsError ? (
          <p className="q-muted">{agentsError.message}</p>
        ) : agents.length === 0 ? (
          <p className="q-muted flex items-center gap-2">
            <UnplugIcon className="q-icon s14 shrink-0" strokeWidth={1.5} aria-hidden />
            {t("harnesses.acp.empty")}
          </p>
        ) : (
          agents.map((agent) => (
            <AgentRow key={agent.id} agent={agent} onEdit={() => setEditing(agent)} />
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
    </div>
  );
}
