import { ChevronDownIcon } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTitle, PopoverTrigger } from "@/components/ui/popover";
import { useAcpAgents, useHarnesses, useHarnessVersions } from "@/features/harnesses/harnessStore";
import {
  type ModelPickerGroup,
  ModelPickerList,
  modelOptions,
} from "@/features/models/ModelPicker";
import { agentNamesNoModels } from "@/features/models/modelChoice";
import { catalogKey, useModels } from "@/features/models/modelStore";
import { proxyModelsFor, useProxyCatalog } from "@/features/proxy/proxyStore";
import type { DroppedSetting, HarnessKind, RuntimeMode, ThreadSummary } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { harnessLabel, threadHarnessLabel } from "@/lib/entities";
import { formatList, i18n } from "@/lib/i18n";
import { HARNESS_DEFAULT_MODEL } from "@/lib/models";
import { pushToast, setThreadModel, switchThreadHarness, useApp } from "@/lib/store/appStore";
import { activeThread } from "@/lib/thread-selection";
import { modeLabel, threadModelChoices } from "@/lib/threadControls";
import { cn } from "@/lib/utils";

type SwitchTarget = {
  key: string;
  harness: HarnessKind;
  agentId: string | null;
  label: string;
};

/** A dropped value in the words the thread control already uses. */
export function droppedLabel(dropped: DroppedSetting): string {
  switch (dropped.setting) {
    case "runtime_mode":
      // The same labels the permission picker shows, so "plan" reads as the
      // "Plan" the person chose rather than a slug with a suffix.
      return modeLabel(dropped.value as RuntimeMode);
    case "reasoning_effort":
      return i18n.t("thread:harnessSwitch.droppedEffort", { value: dropped.value });
    case "fast":
      return i18n.t("thread:harnessSwitch.droppedFast");
  }
}

/** Models the host's threads on `harness` already reported to this daemon. */
export function reportedModels(
  harness: HarnessKind,
  host: string,
  threads: readonly ThreadSummary[],
): string[] {
  const reported = threads
    .filter(
      (thread) => thread.harness === harness && thread.host === host && thread.models.length > 0,
    )
    .sort((left, right) => right.last_activity.localeCompare(left.last_activity))[0];
  return reported?.models ?? [];
}

/** Everything a switch panel needs from one thread. */
function targetsFor(
  excluded: string | null,
  rows: { harness: HarnessKind; installed: string | null }[],
  agents: { id: string; name: string; installed: boolean }[],
): SwitchTarget[] {
  const found: SwitchTarget[] = [];
  for (const row of rows) {
    if (!row.installed || row.harness === excluded) continue;
    found.push({
      key: row.harness,
      harness: row.harness,
      agentId: null,
      label: harnessLabel(row.harness),
    });
  }
  for (const agent of agents) {
    if (!agent.installed) continue;
    if (excluded === `acp:${agent.id}`) continue;
    found.push({
      key: `acp:${agent.id}`,
      harness: "acp",
      agentId: agent.id,
      label: threadHarnessLabel("acp", agent.name || agent.id),
    });
  }
  return found;
}

/**
 * The switch surface's body: every other installed harness (and configured
 * ACP agent) as a group of its models, under one search. Picking a model
 * moves the thread there with it.
 *
 * Shared by the header's popover and the command palette's sheet, so both
 * offer the same targets, the same live model catalogues and the same refusal
 * text. A refusal stays on screen and the list stays open.
 */
function SwitchPanel({ summary, onClose }: { summary: ThreadSummary; onClose: () => void }) {
  const { t } = useTranslation(["thread", "common", "dialogs", "composer"]);
  useProxyCatalog();
  useHarnessVersions();
  useAcpAgents();
  const rows = useHarnesses((state) => state.rows);
  const agents = useHarnesses((state) => state.agents);
  const threads = useApp((state) => state.threads);
  const catalogs = useModels((state) => state.catalogs);
  const threadValues = useMemo(() => Object.values(threads), [threads]);
  const [error, setError] = useState<string | null>(null);

  // Initially offer only other harnesses. Once the thread moves, keep its
  // new group mounted (including on a switch back) for the next choice.
  const current = summary.harness === "acp" ? `acp:${summary.agent_id}` : summary.harness;
  const [excluded, setExcluded] = useState<string | null>(current);
  if (excluded !== null && excluded !== current) setExcluded(null);
  const targets = useMemo(() => targetsFor(excluded, rows, agents), [rows, agents, excluded]);

  // Each target lists what its harness (or configured agent) detected, then
  // what this host's threads on it reported, then proxy models. rein never
  // adds a model of its own, and offers no "Default" placeholder.
  const groups: ModelPickerGroup[] = targets.map((target) => {
    const detected = catalogs[catalogKey(target.harness, target.agentId)]?.models ?? [];
    const agent = target.agentId
      ? agents.find((candidate) => candidate.id === target.agentId)
      : undefined;
    const ids = threadModelChoices(
      target.harness,
      target.key === current ? summary.model : "",
      agent?.models.map((model) => model.id) ?? [],
      target.agentId ? [] : proxyModelsFor(target.harness).map((model) => model.id),
      // A host's reported models belong to whichever agent ran there. An ACP
      // target lists its own agent's models, never a sibling agent's.
      target.agentId ? [] : reportedModels(target.harness, summary.host, threadValues),
      detected.map((model) => model.id),
    );
    return { key: target.key, label: target.label, options: modelOptions(ids, detected) };
  });
  // A configured agent known to name no models picks its own: it is chosen
  // as it is, with no model, like the composer's "Use {agent}".
  const picksOwn = new Set(
    targets
      .filter((target) => {
        if (!target.agentId) return false;
        const agent = agents.find((candidate) => candidate.id === target.agentId);
        return (
          agent?.models.length === 0 &&
          agentNamesNoModels(catalogs[catalogKey("acp", target.agentId)]) &&
          groups.find((group) => group.key === target.key)?.options.length === 0
        );
      })
      .map((target) => target.key),
  );
  const unlisted = groups.filter((group) => group.options.length === 0 && !picksOwn.has(group.key));

  const pick = async (model: string, key: string) => {
    const target = targets.find((candidate) => candidate.key === key);
    if (!target || !model.trim()) return false;
    setError(null);
    if (key === current) {
      // Another model on the same harness needs no new handoff.
      return model === summary.model || setThreadModel(summary.thread_id, model);
    }
    const result = await switchThreadHarness(
      summary.thread_id,
      target.harness,
      model.trim(),
      target.agentId,
    );
    if (!result.ok) {
      setError(result.hint ? `${result.message} ${result.hint}` : result.message);
      return false;
    }
    if (result.dropped.length > 0) {
      pushToast({
        variant: "success",
        title: t("harnessSwitch.switched", { harness: target.label }),
        description: t("harnessSwitch.dropped", {
          settings: formatList(result.dropped.map(droppedLabel)),
        }),
      });
    }
    return true;
  };

  if (targets.length === 0) {
    return (
      <p className="q-tctrl-note px-2.5 py-2 whitespace-normal">{t("harnessSwitch.noOther")}</p>
    );
  }

  return (
    // The header row keeps its text on one line; the panel's notes wrap.
    <div className="flex min-h-0 flex-col whitespace-normal">
      <ModelPickerList
        groups={groups}
        value={excluded === null ? summary.model : ""}
        selectedGroup={current}
        onPick={pick}
        onEscape={onClose}
        label={t("harnessSwitch.modelLabel")}
      />
      {targets
        .filter((target) => picksOwn.has(target.key))
        .map((target) => (
          <div
            key={target.key}
            className="flex shrink-0 items-center gap-2 border-t border-border px-2.5 py-1.5"
          >
            <span className="min-w-0 flex-1 text-xs text-muted-foreground">
              {t("dialogs:newThread.agent.picksOwnModel", { name: target.label })}
            </span>
            <Button
              type="button"
              size="sm"
              variant="secondary"
              aria-pressed={target.key === current}
              onClick={() => void pick(HARNESS_DEFAULT_MODEL, target.key)}
            >
              {t("composer:picker.useProvider", { provider: target.label })}
            </Button>
          </div>
        ))}
      {error ? (
        <p
          className="m-0 shrink-0 border-t border-border px-2.5 py-1.5 text-xs text-destructive"
          role="alert"
        >
          {error}
        </p>
      ) : null}
      <div className="shrink-0 space-y-1 border-t border-border px-2.5 py-1.5 text-xs leading-4 text-muted-foreground">
        {unlisted.length > 0 ? (
          <p className="m-0">
            {t("harnessSwitch.unlisted", {
              harnesses: formatList(unlisted.map((group) => group.label)),
            })}
          </p>
        ) : null}
        <p className="m-0">{t("harnessSwitch.note")}</p>
      </div>
    </div>
  );
}

/**
 * The header's harness control: where a thread moves to another provider
 * between turns.
 *
 * On a desktop it is a compact anchored list, grouped by harness, like the
 * composer's model control. A phone gets the same list in a viewport-bounded
 * sheet with full-size rows. Only installed harnesses and configured ACP
 * agents are offered, because the daemon refuses an adapter it cannot start.
 */
export function HarnessSwitch({ summary }: { summary: ThreadSummary }) {
  const { t } = useTranslation("thread");
  const isPhone = useIsPhone();
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const trigger = (
    <>
      <span className="sr-only">{t("harnessSwitch.trigger")}</span>
      <span
        className="min-w-0 truncate"
        title={threadHarnessLabel(summary.harness, summary.agent_id)}
      >
        {threadHarnessLabel(summary.harness, summary.agent_id)}
      </span>
      <ChevronDownIcon
        className={cn("q-icon s14", open && "q-rot180")}
        strokeWidth={1.5}
        aria-hidden
      />
    </>
  );

  if (isPhone) {
    return (
      <>
        <button
          type="button"
          ref={triggerRef}
          className="q-harness-switch"
          aria-haspopup="dialog"
          aria-expanded={open}
          onClick={() => setOpen(true)}
        >
          {trigger}
        </button>
        {open ? (
          <HarnessSwitchSheet
            summary={summary}
            onClose={() => {
              setOpen(false);
              triggerRef.current?.focus({ preventScroll: true });
            }}
          />
        ) : null}
      </>
    );
  }

  return (
    <Popover open={open} onOpenChange={setOpen} modal="trap-focus">
      <PopoverTrigger className="q-harness-switch">{trigger}</PopoverTrigger>
      <PopoverContent
        side="bottom"
        align="start"
        className="flex w-80 flex-col overflow-hidden p-0"
      >
        <PopoverTitle className="flex h-8 shrink-0 items-center border-b border-border px-2.5 text-xs font-medium text-muted-foreground">
          {t("harnessSwitch.title")}
        </PopoverTitle>
        <SwitchPanel key={summary.thread_id} summary={summary} onClose={() => setOpen(false)} />
      </PopoverContent>
    </Popover>
  );
}

/**
 * The switch panel as a modal sheet.
 *
 * The command palette opens this for the thread in view, so the action works
 * from the IDE and every other surface where the thread header is not mounted.
 * On a phone it is a bottom sheet bounded by the viewport; on a desktop it is a
 * centered dialog.
 */
export function HarnessSwitchSheet({
  summary,
  onClose,
}: {
  summary: ThreadSummary;
  onClose: () => void;
}) {
  const { t } = useTranslation(["thread", "common"]);
  const isPhone = useIsPhone();
  const sheet = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    // Modal: take focus so a `/` command that opened it does not edit the
    // composer behind it.
    sheet.current?.focus({ preventScroll: true });
  }, []);
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
      }
    };
    document.addEventListener("keydown", onKey, true);
    return () => document.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  return (
    <>
      <button
        type="button"
        className={isPhone ? "q-ph-scrim" : "q-switch-scrim"}
        aria-label={t("harnessSwitch.close")}
        onClick={onClose}
      />
      <div
        ref={sheet}
        className={isPhone ? "q-ph-sheet q-switch-sheet" : "q-switch-dialog"}
        role="dialog"
        aria-modal="true"
        aria-label={t("harnessSwitch.title")}
        tabIndex={-1}
      >
        {isPhone ? <div className="q-grab" /> : null}
        <div className="q-switch-head">
          <span className="q-tctrl-head">{t("harnessSwitch.title")}</span>
          <button type="button" className="q-btn ghost" onClick={onClose}>
            {t("common:done")}
          </button>
        </div>
        <SwitchPanel key={summary.thread_id} summary={summary} onClose={onClose} />
      </div>
    </>
  );
}

/**
 * The palette's switch surface, mounted once for the focused thread.
 *
 * The command is global, so it cannot rely on the thread header being on
 * screen: in IDE view there is no header to open. This listens for the palette
 * event and opens the sheet for whichever thread the shell is showing.
 */
export function HarnessSwitchCommand() {
  const threads = useApp((state) => state.threads);
  const selectedThreadId = useApp((state) => state.ui.selectedThreadId);
  const [open, setOpen] = useState(false);
  const thread = activeThread(threads, selectedThreadId);

  useEffect(() => {
    const handler = () => setOpen(true);
    window.addEventListener("rein:switch-harness", handler);
    return () => window.removeEventListener("rein:switch-harness", handler);
  }, []);

  if (!open || !thread) return null;
  return <HarnessSwitchSheet summary={thread} onClose={() => setOpen(false)} />;
}
