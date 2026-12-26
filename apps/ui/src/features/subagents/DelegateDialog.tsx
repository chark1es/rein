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
import { useHarnesses, useHarnessVersions } from "@/features/harnesses/harnessStore";
import { modelSuggestions } from "@/features/models/ModelField";
import { isNativeList, modelToSend, useModelChoice } from "@/features/models/modelChoice";
import { catalogKey, useHarnessModels, useModels } from "@/features/models/modelStore";
import { useProjects } from "@/features/projects/store";
import type { HarnessKind, HarnessModel, HostId, SubagentIsolation, ThreadSummary } from "@/gen";
import { HARNESS_LABELS, HARNESS_SLUGS } from "@/lib/entities";
import { detectedHarnesses, HARNESS_DEFAULT_MODEL, isModelPlaceholder } from "@/lib/models";
import { useApp } from "@/lib/store/appStore";

import {
  type ComputerModels,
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
 */
export function inheritedModel(
  parent: { harness: HarnessKind; model: string },
  harness: HarnessKind,
  offered?: readonly HarnessModel[] | null,
): string | null {
  if (parent.harness !== harness) return null;
  if (offered === undefined) return parent.model;
  return offered?.some((entry) => entry.id === parent.model) ? parent.model : null;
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
  const [task, setTask] = useState("");
  const [folder, setFolder] = useState<string>(FOLDER_AUTO);
  const [harness, setHarness] = useState<HarnessKind>(
    thread.harness === "acp" ? "claude_code" : thread.harness,
  );
  const [host, setHost] = useState<HostId>(thread.host);
  const detected = useHarnessModels(harness);
  const catalog = useModels((state) => state.catalogs[catalogKey(harness)]);
  const [isolation, setIsolation] = useState<SubagentIsolation>("worktree");
  const [maxTurns, setMaxTurns] = useState("");
  const [maxMinutes, setMaxMinutes] = useState("");
  const [maxTokens, setMaxTokens] = useState("");
  const [summary, setSummary] = useState("");
  useHarnessVersions();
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
    void computerModels(targetMachine, harness).then((models) => {
      if (current) setRemoteCatalog(models);
    });
    return () => {
      current = false;
    };
  }, [targetMachine, harness]);
  const listedModels = remote ? (remoteModels ?? []) : detected;
  const newFolder = remote && folder === NEW_FOLDER_WORKSPACE;
  // A worktree needs a project there; a new folder is not one.
  useEffect(() => {
    if (newFolder && isolation === "worktree") setIsolation("shared");
  }, [newFolder, isolation]);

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
    null,
    [open ? "open" : "closed", parentThreadId, parentModel, harness, host].join("\u0000"),
    inheritedModel(
      { harness: parentHarness, model: parentModel },
      harness,
      remote ? remoteModels : undefined,
    ),
    remote ? (remoteModels ?? []) : null,
  );

  useEffect(() => {
    if (!open) {
      seeded.current = null;
      return;
    }
    const seed = [parentThreadId, parentHarness, parentHost, parentModel].join("\u0000");
    if (seeded.current === seed) return;
    seeded.current = seed;
    const nextHarness: HarnessKind = parentHarness === "acp" ? "claude_code" : parentHarness;
    setTask("");
    setFolder(FOLDER_AUTO);
    setHarness(nextHarness);
    setHost(parentHost);
    setIsolation("worktree");
    setMaxTurns("");
    setMaxMinutes("");
    setMaxTokens("");
    setSummary("");
    setFailed(false);
  }, [open, parentThreadId, parentHarness, parentHost, parentModel]);

  const submit = async () => {
    if (!task.trim() || spawning) return;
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
      maxTurns: parseCount(maxTurns),
      maxWallTimeSecs: minutes === null ? null : minutes * 60,
      maxTokens: parseCount(maxTokens),
      contextSummary: summary.trim() || null,
    });
    if (ok) closeDelegate();
    else setFailed(true);
  };

  // Only an installed harness can run the child. A child has no configured
  // agent instance, so the bare ACP kind is not startable here (it is not in
  // HARNESSES).
  // On another computer, what that computer has installed decides.
  const hostDetecting = !remote && hosts[host]?.harnesses_detecting === true;
  const harnessChoices = remote
    ? HARNESSES.filter((option) => target.harnesses?.includes(option) ?? true)
    : detectedHarnesses(HARNESSES, hostDetecting ? null : installed, hosts[host]?.harnesses);
  const harnessReady = harnessChoices.includes(harness);
  const firstChoice = harnessChoices[0];
  // The parent's harness may not be installed any more: move to one that is.
  useEffect(() => {
    if (open && !harnessReady && firstChoice) setHarness(firstChoice);
  }, [open, harnessReady, firstChoice]);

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
                  // when it has it, else take its first.
                  const chosen = computers.find((computer) => computer.hostId === next);
                  const options =
                    next === thread.host || !chosen
                      ? detectedHarnesses(HARNESSES, installed, hosts[next]?.harnesses)
                      : HARNESSES.filter((option) => chosen.harnesses?.includes(option) ?? true);
                  const fallback = options[0];
                  if (fallback && !options.includes(harness)) setHarness(fallback);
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
                  value={harnessReady ? harness : ""}
                  placeholder={t("newThread.noHarness")}
                  block
                  options={harnessChoices.map((option) => ({
                    value: option,
                    label: HARNESS_LABELS[option],
                  }))}
                  // A model belongs to one harness; switching starts from the new
                  // harness's own default rather than sending its CLI an id it
                  // never issued.
                  onChange={setHarness}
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
                suggestions={modelSuggestions(
                  listedModels.map((candidate) => candidate.id),
                  listedModels,
                )}
                showLabel={t("common:showSuggestions")}
                mono
              />
            </div>
          </div>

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
                  newFolder
                    ? {
                        value: "worktree",
                        label: t("delegate.isolated"),
                        disabled: true,
                        hint: t("delegate.worktreeNeedsProject"),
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
            <span className="text-xs text-muted-foreground">{t("delegate.permissions")}</span>
            <span className="text-sm">
              {t("delegate.permissionsInherited", {
                mode: t(`common:permissionModes.${thread.runtime_mode}`),
              })}
            </span>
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
          <Button
            disabled={!task.trim() || spawning || !host || !harnessReady}
            onClick={() => void submit()}
          >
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
