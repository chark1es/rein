import { LoaderIcon } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { SuggestInput } from "@/components/ui/autocomplete";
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
import { Input } from "@/components/ui/input";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Textarea } from "@/components/ui/textarea";
import { acpEffortChoices, acpModeChoices, acpModelChoices } from "@/features/harnesses/acpChoices";
import {
  probeAcpAgent,
  useAcpAgents,
  useHarnesses,
  useHarnessVersions,
} from "@/features/harnesses/harnessStore";
import { modelSuggestions } from "@/features/models/ModelField";
import { isNativeList, modelToSend, useModelChoice } from "@/features/models/modelChoice";
import {
  catalogKey,
  detectedModel,
  useHarnessModels,
  useModels,
} from "@/features/models/modelStore";
import { useProjects } from "@/features/projects/store";
import type {
  AcpAgent,
  HarnessKind,
  HarnessModel,
  HostId,
  SubagentIsolation,
  ThreadSummary,
} from "@/gen";
import { HARNESS_LABELS, HARNESS_SLUGS } from "@/lib/entities";
import { detectedHarnesses, HARNESS_DEFAULT_MODEL, isModelPlaceholder } from "@/lib/models";
import { clientFor, useApp } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import {
  effortLabel,
  isDefaultModelChoice,
  modelEffortsOf,
  newThreadFastSupported,
  threadEffortChoices,
} from "@/lib/threadControls";

import {
  type DelegatePermission,
  LABEL_MAX,
  launchChoices,
  offeredModes,
  permissionChoices,
  permissionInForce,
} from "./delegateLaunch";
import {
  type ComputerModels,
  computerAgents,
  computerModels,
  computerOptions,
  delegateComputers,
  FOLDER_AUTO,
  folderOptions,
  NEW_FOLDER_WORKSPACE,
} from "./remoteSubagents";
import { spawnSubagent } from "./subagentActions";
import { closeDelegate, useSubagentStore } from "./subagentStore";

const HARNESSES: HarnessKind[] = ["claude_code", "codex", "opencode", "antigravity"];

/**
 * The spawn request's model. Here, none for a blank field or the placeholder:
 * the daemon resolves it. On another computer the placeholder is sent as the
 * explicit `default`, so that computer's harness runs its own default and the
 * request says so; it never falls back to the parent's model.
 */
export function sentModel(model: string, remote: boolean): string | null {
  if (!isModelPlaceholder(model)) return model;
  return remote ? HARNESS_DEFAULT_MODEL : null;
}

/**
 * The model a delegated child inherits, if any.
 *
 * A child inherits its parent's model only while it keeps the parent's
 * harness: an ACP thread's model (an id only that configured agent knows)
 * means nothing to Claude Code, so a child on another harness gets `null` and
 * starts on the model that harness reports as its default (else its first),
 * following the list until the person picks; never a model rein names.
 *
 * On another computer (`offered` is its list for the harness, `null` until it
 * arrives) the parent's model carries over only if that computer offers it:
 * the same harness there may run other models, and the child would be
 * refused. Otherwise the child starts on that computer's own default.
 *
 * Configured ACP agents share a harness, not a model list: the model carries
 * over only to the same agent, and an agent id means nothing on another
 * computer.
 */
export function inheritedModel(
  parent: { harness: HarnessKind; model: string; agent_id?: string | null },
  harness: HarnessKind,
  offered?: readonly HarnessModel[] | null,
  agentId: string | null = null,
): string | null {
  if (parent.harness !== harness) return null;
  if (harness === "acp" && (offered !== undefined || (parent.agent_id ?? null) !== agentId)) {
    return null;
  }
  if (offered === undefined) return parent.model;
  return offered?.some((entry) => entry.id === parent.model) ? parent.model : null;
}

/** What the dialog starts on: the parent's own, when this daemon can delegate to it. */
function parentTarget(
  harness: HarnessKind,
  agentId: string | null,
  launchable: boolean,
): { harness: HarnessKind; agentId: string | null } {
  if (harness !== "acp") return { harness, agentId: null };
  return launchable && agentId ? { harness, agentId } : { harness: "claude_code", agentId: null };
}

function parseCount(value: string): number | null {
  const trimmed = value.trim();
  if (!trimmed) return null;
  const parsed = Number(trimmed);
  return Number.isFinite(parsed) && parsed > 0 ? Math.floor(parsed) : null;
}

/**
 * Delegate form.
 *
 * Defaults follow the parent thread: same host and harness, the parent's model,
 * and an isolated worktree so the child cannot edit the parent's tree. You
 * pick the computer first (ADR-157): every other connected computer is
 * offered, enabled while it is online, switched on, on the account and has
 * at least one harness; otherwise it shows why not, so the form never offers
 * a spawn the daemons will refuse. The harness and model lists then come
 * from the chosen computer, and the parent's model carries over only if that
 * computer offers it. Blank limits mean the running computer's defaults,
 * which are not "unlimited".
 *
 * The child runs in the parent's permission mode unless the person picks a
 * stricter one or plan mode; a wider one is never offered. Title, role,
 * limits and configured ACP agents need a daemon that reads them: an older
 * one would ignore them, so the dialog says to update it instead.
 */
export function DelegateDialog({ thread }: { thread: ThreadSummary }) {
  const { t } = useTranslation(["dialogs", "common"]);
  const open = useSubagentStore((state) => state.delegateOpen);
  const spawning = useSubagentStore((state) => state.spawning);
  // Why the last Delegate was refused, while this dialog is still open.
  const error = useSubagentStore((state) => state.error);
  const [failed, setFailed] = useState(false);
  const hosts = useApp((state) => state.hosts);
  const focus = useApp((state) => state.focus);
  const elsewhere = useApp((state) => state.elsewhere);
  const machines = useApp((state) => state.machines);
  const daemonMachineId = useApp((state) => state.daemonMachineId);
  const launchable = clientFor(focus)?.subagentLaunch === true;
  const parentAgent = thread.agent_id ?? null;
  const [task, setTask] = useState("");
  const [title, setTitle] = useState("");
  const [role, setRole] = useState("");
  const [pickedPermission, setPermission] = useState<DelegatePermission>("inherit");
  const [folder, setFolder] = useState<string>(FOLDER_AUTO);
  // What runs the child: a built-in harness, or `acp` with a configured agent.
  const [runner, setRunner] = useState(() => parentTarget(thread.harness, parentAgent, launchable));
  const { harness, agentId } = runner;
  const [host, setHost] = useState<HostId>(thread.host);
  const detected = useHarnessModels(harness, agentId);
  const catalog = useModels((state) => state.catalogs[catalogKey(harness, agentId)]);
  const [pickedIsolation, setIsolation] = useState<SubagentIsolation>("worktree");
  const [maxTurns, setMaxTurns] = useState("");
  const [maxMinutes, setMaxMinutes] = useState("");
  const [maxTokens, setMaxTokens] = useState("");
  const [summary, setSummary] = useState("");
  useHarnessVersions();
  useAcpAgents();
  const localAgents = useHarnesses((value) => value.agents);
  const localAgentsLoaded = useHarnesses((value) => value.agentsLoaded);
  const probes = useHarnesses((value) => value.probes);
  const probeErrors = useHarnesses((value) => value.probeErrors);
  const probing = useHarnesses((value) => value.probing);
  const harnessRows = useHarnesses((value) => (value.loaded ? value.rows : null));
  const installed = useMemo(
    () => harnessRows?.filter((row) => row.installed !== null).map((row) => row.harness) ?? null,
    [harnessRows],
  );

  const computers = useMemo(
    () => delegateComputers(thread.host, { hosts, focus, elsewhere, machines, daemonMachineId }),
    [thread.host, hosts, focus, elsewhere, machines, daemonMachineId],
  );
  const target = computers.find((computer) => computer.hostId === host);
  const remote = target !== undefined && !target.local;
  // That computer's projects, as the all-machines sidebar already keeps them
  // (ADR-134): one list per connected computer.
  const targetProjects = useProjects((value) =>
    target?.machine ? value.byMachine[target.machine] : undefined,
  );
  const folders = remote ? folderOptions(targetProjects?.projects ?? [], target.hostId) : [];
  // On another computer, its own model list for the harness, not this one's.
  const targetMachine = remote ? target.machine : null;
  const [remoteCatalog, setRemoteCatalog] = useState<ComputerModels | null>(null);
  const remoteModels = remoteCatalog?.models ?? null;
  useEffect(() => {
    setRemoteCatalog(null);
    if (!targetMachine) return;
    let current = true;
    void computerModels(targetMachine, harness, agentId).then((models) => {
      if (current) setRemoteCatalog(models);
    });
    return () => {
      current = false;
    };
  }, [targetMachine, harness, agentId]);
  // An agent id is its computer's own, so its agents come from there too.
  const [remoteAgents, setRemoteAgents] = useState<{
    machine: MachineKey;
    agents: AcpAgent[];
  } | null>(null);
  useEffect(() => {
    if (!open || !launchable || !targetMachine) return;
    let current = true;
    void computerAgents(targetMachine).then((agents) => {
      if (current) setRemoteAgents({ machine: targetMachine, agents });
    });
    return () => {
      current = false;
    };
  }, [open, launchable, targetMachine]);
  const agentsLoaded = remote
    ? targetMachine === null || remoteAgents?.machine === targetMachine
    : localAgentsLoaded;
  const knownAgents = remote ? (remoteAgents?.agents ?? []) : localAgents;
  const agents = launchable && agentsLoaded ? knownAgents : [];
  const agent = harness === "acp" ? agents.find((entry) => entry.id === agentId) : undefined;
  // As in New thread: asking an agent here starts it once, for its models and
  // modes. Another computer's agent is known by its last check there.
  const checkAgent = open && !remote && agent?.installed === true ? agent.id : null;
  useEffect(() => {
    if (checkAgent === null || probes[checkAgent] || probeErrors[checkAgent]) return;
    if (probing[checkAgent] === true) return;
    void probeAcpAgent(checkAgent);
  }, [checkAgent, probes, probeErrors, probing]);
  const probe = agent && !remote ? probes[agent.id] : undefined;
  const probeFailed = Boolean(agent && !remote && probeErrors[agent.id]) || Boolean(probe?.error);

  const listedModels = remote ? (remoteModels ?? []) : detected;
  const modelIds = [
    ...new Set([
      ...listedModels.map((candidate) => candidate.id),
      ...(agent ? acpModelChoices(probe, probeFailed, agent.models) : []),
    ]),
  ];
  const newFolder = remote && folder === NEW_FOLDER_WORKSPACE;
  // A worktree needs a project there, which a new folder is not, and an agent
  // that runs in its own folder cannot be put in one.
  const noWorktree = newFolder
    ? t("delegate.worktreeNeedsProject")
    : agent?.working_dir.kind === "fixed_path"
      ? t("delegate.worktreeFixedFolder")
      : null;
  const isolation: SubagentIsolation = noWorktree ? "shared" : pickedIsolation;

  const permissions = permissionChoices(
    thread.runtime_mode,
    offeredModes(
      harness,
      agent
        ? {
            modeIds: acpModeChoices(probe, probeFailed, agent.modes),
            checked: probe !== undefined && !probeFailed,
          }
        : null,
    ),
  );
  const permission = permissionInForce(pickedPermission, thread.runtime_mode, permissions);

  /**
   * Stable facts about the parent, for the seed.
   *
   * A parent summary is refreshed on every event (title, agent state, usage,
   * last activity), so the raw `thread` object changes constantly while the
   * dialog is open. Seeding from these scalars means only a new open, or a
   * different parent identity, resets the draft: an erased task, summary or
   * budget would otherwise vanish mid-typing because the daemon sent a tick.
   */
  const parentThreadId = thread.thread_id;
  const parentHarness = thread.harness;
  const parentHost = thread.host;
  const parentModel = thread.model;
  const seeded = useRef<string | null>(null);
  // A new open, parent or harness starts over: on the parent's model while
  // the child keeps its harness, else on the harness's detected default.
  const {
    model,
    picked: modelPicked,
    pick: setModel,
  } = useModelChoice(
    harness,
    agentId,
    [open ? "open" : "closed", parentThreadId, parentModel, harness, agentId ?? "", host].join(
      "\u0000",
    ),
    inheritedModel(
      { harness: parentHarness, model: parentModel, agent_id: parentAgent },
      harness,
      remote ? remoteModels : undefined,
      agentId,
    ),
    remote ? (remoteModels ?? []) : null,
  );

  const threads = useApp((state) => state.threads);
  const effortOptions = threadEffortChoices(
    harness,
    undefined,
    modelEffortsOf(detectedModel(listedModels, model.trim())),
    harness === "acp" && isDefaultModelChoice(model, listedModels)
      ? acpEffortChoices(probe, probeFailed, agent?.efforts)
      : undefined,
  );
  const canChooseFast = newThreadFastSupported(harness, host, model, Object.values(threads));
  const [effort, chooseEffort] = useState("");
  const [tier, chooseTier] = useState<"default" | "on" | "off">("default");
  // A choice belongs to a single configured runner, computer and model.
  const runnerKey = JSON.stringify([open, parentThreadId, host, harness, agentId, model]);
  const lastRunner = useRef(runnerKey);
  useEffect(() => {
    if (lastRunner.current === runnerKey) return;
    lastRunner.current = runnerKey;
    chooseEffort("");
    chooseTier("default");
  }, [runnerKey]);
  const chosenEffort = effortOptions.includes(effort) ? effort : "";

  // Only an installed harness, or a configured agent whose command was found,
  // can run the child. On another computer, what that computer has decides.
  const hostDetecting = !remote && hosts[host]?.harnesses_detecting === true;
  const detecting = !remote && (installed === null || hostDetecting);
  const harnessChoices = remote
    ? HARNESSES.filter((option) => target.harnesses?.includes(option) ?? true)
    : detectedHarnesses(HARNESSES, hostDetecting ? null : installed, hosts[host]?.harnesses);
  const harnessReady =
    harness === "acp" ? agent?.installed === true : harnessChoices.includes(harness);
  const firstChoice = harnessChoices[0];
  const firstAgent = agents.find((entry) => entry.installed)?.id;
  // The parent's harness may not be installed any more: move to one that is.
  // An agent is not missing while the list that would name it is on its way.
  useEffect(() => {
    if (!open || harnessReady || detecting) return;
    if (harness === "acp" && agentId !== null && launchable && !agentsLoaded) return;
    if (firstChoice) setRunner({ harness: firstChoice, agentId: null });
    else if (firstAgent) setRunner({ harness: "acp", agentId: firstAgent });
  }, [
    open,
    harnessReady,
    detecting,
    harness,
    agentId,
    launchable,
    agentsLoaded,
    firstChoice,
    firstAgent,
  ]);

  // After the move above, so a new open's own target is the one that stands.
  useEffect(() => {
    if (!open) {
      seeded.current = null;
      return;
    }
    const seed = [parentThreadId, parentHarness, parentAgent, parentHost, parentModel].join(
      "\u0000",
    );
    if (seeded.current === seed) return;
    seeded.current = seed;
    setTask("");
    setTitle("");
    setRole("");
    setPermission("inherit");
    setFolder(FOLDER_AUTO);
    setRunner(parentTarget(parentHarness, parentAgent, launchable));
    setHost(parentHost);
    setIsolation("worktree");
    setMaxTurns("");
    setMaxMinutes("");
    setMaxTokens("");
    setSummary("");
    setFailed(false);
  }, [open, parentThreadId, parentHarness, parentAgent, parentHost, parentModel, launchable]);

  const canSubmit =
    task.trim() !== "" &&
    !spawning &&
    host !== "" &&
    harnessReady &&
    (!launchable || permission !== null);

  const submit = async () => {
    if (!canSubmit) return;
    setFailed(false);
    const minutes = parseCount(maxMinutes);
    const ok = await spawnSubagent({
      parentThread: thread.thread_id,
      task,
      harness,
      host: host || null,
      workspace: remote && folder !== FOLDER_AUTO ? folder : null,
      // Untouched, the child gets no model and the daemon resolves it (the
      // parent's on its harness, else the harness's own configuration). On
      // another computer it is sent as that computer's own default, unless
      // that computer's list is a proxy catalogue, which has no default.
      model: sentModel(
        modelToSend(
          model,
          modelPicked,
          // That computer's own list decides: a proxy catalogue there sends
          // the model shown, as one here does.
          remote ? remoteCatalog?.source.kind !== "proxy" : isNativeList(catalog),
        ),
        remote,
      ),
      isolation,
      ...(launchable && chosenEffort ? { reasoningEffort: chosenEffort } : {}),
      ...(launchable && canChooseFast && tier !== "default" ? { fast: tier === "on" } : {}),
      maxTurns: parseCount(maxTurns),
      maxWallTimeSecs: minutes === null ? null : minutes * 60,
      maxTokens: parseCount(maxTokens),
      contextSummary: summary.trim() || null,
      launch:
        launchable && permission !== null
          ? launchChoices({ title, role, permission, agentId })
          : {},
    });
    if (ok) closeDelegate();
    else setFailed(true);
  };

  const runnerName = agent ? agent.name || agent.id : HARNESS_LABELS[harness];

  return (
    <Dialog open={open} onOpenChange={(value) => (value ? undefined : closeDelegate())}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("delegate.title")}</DialogTitle>
          <DialogDescription>{t("delegate.description")}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <div className="flex flex-col gap-1">
            <label htmlFor="delegate-task" className="text-xs text-muted-foreground">
              {t("fields.task")}
            </label>
            <Textarea
              id="delegate-task"
              value={task}
              data-autofocus
              placeholder={t("delegate.taskPlaceholder")}
              className="min-h-[84px] resize-none"
              onChange={(event) => setTask(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
                  event.preventDefault();
                  void submit();
                }
              }}
            />
          </div>

          {launchable ? (
            <div className="grid gap-3 sm:grid-cols-2">
              <div className="flex flex-col gap-1">
                <label htmlFor="delegate-title" className="text-xs text-muted-foreground">
                  {t("delegate.childTitle")}
                </label>
                <Input
                  id="delegate-title"
                  maxLength={LABEL_MAX}
                  placeholder={t("delegate.childTitlePlaceholder")}
                  value={title}
                  onChange={(event) => setTitle(event.target.value)}
                />
              </div>
              <div className="flex flex-col gap-1">
                <label htmlFor="delegate-role" className="text-xs text-muted-foreground">
                  {t("delegate.role")}
                </label>
                <Input
                  id="delegate-role"
                  maxLength={LABEL_MAX}
                  placeholder={t("delegate.rolePlaceholder")}
                  value={role}
                  onChange={(event) => setRole(event.target.value)}
                />
              </div>
            </div>
          ) : null}

          <div className="grid gap-3 sm:grid-cols-3">
            <div className="flex flex-col gap-1">
              <label htmlFor="delegate-host" className="text-xs text-muted-foreground">
                {t("fields.host")}
              </label>
              <ChipSelect
                id="delegate-host"
                label={t("fields.host")}
                value={host}
                placeholder={t("fields.noOnlineHosts")}
                block
                options={computerOptions(computers)}
                onChange={(next) => {
                  setHost(next);
                  setFolder(FOLDER_AUTO);
                  // The harness list follows the computer: keep the harness
                  // when it has it, else take its first. An agent is one
                  // computer's own and is never kept for another.
                  const chosen = computers.find((computer) => computer.hostId === next);
                  const options =
                    next === thread.host || !chosen
                      ? detectedHarnesses(HARNESSES, installed, hosts[next]?.harnesses)
                      : HARNESSES.filter((option) => chosen.harnesses?.includes(option) ?? true);
                  const fallback = options[0];
                  if (harness === "acp" ? next !== host : !options.includes(harness)) {
                    if (fallback) setRunner({ harness: fallback, agentId: null });
                    else if (harness === "acp") setRunner({ harness, agentId: null });
                  }
                }}
              />
            </div>
            <div className="flex flex-col gap-1">
              <label htmlFor="delegate-harness" className="text-xs text-muted-foreground">
                {t("fields.harness")}
              </label>
              {installed === null || hostDetecting ? (
                <LoadingState label={t("newThread.detectingHarnesses")}>
                  <Skeleton shape="block" className="w-full" height={30} />
                </LoadingState>
              ) : (
                <ChipSelect
                  id="delegate-harness"
                  label={t("fields.harness")}
                  value={harnessReady ? (agentId ? `acp:${agentId}` : harness) : ""}
                  placeholder={t("newThread.noHarness")}
                  block
                  options={[
                    ...harnessChoices.map((option) => ({
                      value: option as string,
                      label: HARNESS_LABELS[option],
                    })),
                    ...agents.map((entry) => ({
                      value: `acp:${entry.id}`,
                      label: entry.name || entry.id,
                      ...(entry.installed
                        ? {}
                        : { disabled: true, hint: t("delegate.agentNotInstalled") }),
                    })),
                  ]}
                  // A model belongs to one harness; switching starts from the new
                  // harness's own default rather than sending its CLI an id it
                  // never issued.
                  onChange={(next) =>
                    setRunner(
                      next.startsWith("acp:")
                        ? { harness: "acp", agentId: next.slice("acp:".length) }
                        : { harness: next as HarnessKind, agentId: null },
                    )
                  }
                />
              )}
            </div>
            <div className="flex flex-col gap-1">
              <label htmlFor="delegate-model" className="text-xs text-muted-foreground">
                {t("fields.model")}
              </label>
              <SuggestInput
                id="delegate-model"
                value={model}
                onValueChange={setModel}
                suggestions={modelSuggestions(modelIds, listedModels)}
                showLabel={t("common:showSuggestions")}
                mono
              />
            </div>
          </div>

          {launchable && (effortOptions.length > 0 || canChooseFast) ? (
            <div className="grid gap-3 sm:grid-cols-2">
              {effortOptions.length > 0 ? (
                <div className="flex flex-col gap-1">
                  <label htmlFor="delegate-effort" className="text-xs text-muted-foreground">
                    {t("newThread.thinking.reasoningEffort")}
                  </label>
                  <ChipSelect<string>
                    id="delegate-effort"
                    label={t("newThread.thinking.reasoningEffort")}
                    block
                    value={chosenEffort || "__inherit__"}
                    options={[
                      { value: "__inherit__", label: t("common:default") },
                      ...effortOptions.map((value) => ({ value, label: effortLabel(value) })),
                    ]}
                    onChange={(value) => chooseEffort(value === "__inherit__" ? "" : value)}
                  />
                </div>
              ) : null}
              {canChooseFast ? (
                <div className="flex flex-col gap-1">
                  <label htmlFor="delegate-fast" className="text-xs text-muted-foreground">
                    {t("common:fast")}
                  </label>
                  <ChipSelect<"default" | "on" | "off">
                    id="delegate-fast"
                    label={t("common:fast")}
                    block
                    value={tier}
                    options={[
                      { value: "default", label: t("common:default") },
                      { value: "on", label: t("common:on"), hint: t("newThread.fastHint") },
                      { value: "off", label: t("common:off") },
                    ]}
                    onChange={chooseTier}
                  />
                </div>
              ) : null}
            </div>
          ) : null}

          <div className="grid gap-3 sm:grid-cols-3">
            <div className="flex flex-col gap-1">
              <label htmlFor="delegate-isolation" className="text-xs text-muted-foreground">
                {t("fields.workspace")}
              </label>
              <ChipSelect<SubagentIsolation>
                id="delegate-isolation"
                label={t("fields.workspace")}
                value={isolation}
                block
                options={[
                  noWorktree
                    ? {
                        value: "worktree",
                        label: t("delegate.isolated"),
                        disabled: true,
                        hint: noWorktree,
                      }
                    : { value: "worktree", label: t("delegate.isolated") },
                  { value: "shared", label: t("delegate.shared") },
                ]}
                onChange={setIsolation}
              />
            </div>
            <div className="flex flex-col gap-1">
              <label htmlFor="delegate-turns" className="text-xs text-muted-foreground">
                {t("delegate.maxTurns")}
              </label>
              <Input
                id="delegate-turns"
                inputMode="numeric"
                placeholder="20"
                value={maxTurns}
                onChange={(event) => setMaxTurns(event.target.value)}
              />
            </div>
            <div className="flex flex-col gap-1">
              <label htmlFor="delegate-minutes" className="text-xs text-muted-foreground">
                {t("delegate.maxMinutes")}
              </label>
              <Input
                id="delegate-minutes"
                inputMode="numeric"
                placeholder="15"
                value={maxMinutes}
                onChange={(event) => setMaxMinutes(event.target.value)}
              />
            </div>
          </div>

          <div className="grid gap-3 sm:grid-cols-2">
            <div className="flex flex-col gap-1">
              <label htmlFor="delegate-tokens" className="text-xs text-muted-foreground">
                {t("delegate.maxTokens")}
              </label>
              <Input
                id="delegate-tokens"
                inputMode="numeric"
                placeholder="50000"
                value={maxTokens}
                onChange={(event) => setMaxTokens(event.target.value)}
              />
            </div>
            <div className="flex flex-col gap-1">
              <label htmlFor="delegate-summary" className="text-xs text-muted-foreground">
                {t("delegate.summary")}
              </label>
              <Input
                id="delegate-summary"
                placeholder={t("delegate.summaryPlaceholder")}
                value={summary}
                onChange={(event) => setSummary(event.target.value)}
              />
            </div>
          </div>

          {remote ? (
            <div className="flex flex-col gap-1">
              <label htmlFor="delegate-folder" className="text-xs text-muted-foreground">
                {t("delegate.folder", { computer: target.name })}
              </label>
              {target.machine !== null && !targetProjects?.loaded ? (
                <LoadingState label={t("delegate.folderLoading", { computer: target.name })}>
                  <Skeleton shape="block" className="w-full" height={30} />
                </LoadingState>
              ) : (
                <ChipSelect
                  id="delegate-folder"
                  label={t("delegate.folder", { computer: target.name })}
                  value={folder}
                  block
                  options={folders}
                  onChange={setFolder}
                />
              )}
            </div>
          ) : null}

          <div className="flex flex-col gap-1" data-delegate-permissions>
            {launchable ? (
              <>
                <label htmlFor="delegate-permissions" className="text-xs text-muted-foreground">
                  {t("delegate.permissions")}
                </label>
                <ChipSelect<DelegatePermission>
                  id="delegate-permissions"
                  label={t("delegate.permissions")}
                  value={permission ?? ""}
                  placeholder={t("delegate.permissionsChoose")}
                  block
                  options={permissions.map((choice) => {
                    const mode = t(`common:permissionModes.${choice.mode}`);
                    const hint = !choice.available
                      ? t("delegate.modeUnavailable", { name: runnerName })
                      : choice.value === "plan"
                        ? t("delegate.planHint")
                        : null;
                    return {
                      value: choice.value,
                      label:
                        choice.value === "inherit"
                          ? t("delegate.permissionsInherited", { mode })
                          : mode,
                      ...(choice.available ? {} : { disabled: true }),
                      ...(hint ? { hint } : {}),
                    };
                  })}
                  onChange={setPermission}
                />
                {permission !== null && permission !== "inherit" ? (
                  <span className="text-xs text-muted-foreground">
                    {t("delegate.permissionsKept")}
                  </span>
                ) : null}
              </>
            ) : (
              <>
                <span className="text-xs text-muted-foreground">{t("delegate.permissions")}</span>
                <span className="text-sm">
                  {t("delegate.permissionsInherited", {
                    mode: t(`common:permissionModes.${thread.runtime_mode}`),
                  })}
                </span>
                <span className="text-xs text-muted-foreground">
                  {t("delegate.launchOlder", {
                    computer: computers.find((computer) => computer.local)?.name ?? thread.host,
                  })}
                </span>
              </>
            )}
          </div>

          <p className="text-xs leading-[16px] text-muted-foreground">{t("delegate.note")}</p>
          {failed && error ? (
            <p className="q-danger m-0 text-xs" role="alert">
              {error}
            </p>
          ) : null}
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={closeDelegate}>
            {t("common:cancel")}
          </Button>
          <Button disabled={!canSubmit} onClick={() => void submit()}>
            {spawning ? (
              <LoaderIcon className="q-icon s14 q-spin" strokeWidth={1.5} aria-hidden />
            ) : null}
            {t("delegate.submit")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

export { HARNESS_SLUGS };
