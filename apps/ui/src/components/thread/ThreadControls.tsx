import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { useAcpAgents, useHarnesses, useHarnessVersions } from "@/features/harnesses/harnessStore";
import { keptEffort } from "@/features/models/effortChoice";
import { ModelStatus } from "@/features/models/ModelField";
import { type ModelPickerGroup, modelOptions } from "@/features/models/ModelPicker";
import { type ModelProvider, ModelSelector } from "@/features/models/ModelSelector";
import { agentNamesNoModels, shownModel } from "@/features/models/modelChoice";
import { catalogKey, detectedModel, listDetecting, useModels } from "@/features/models/modelStore";
import { proxyModelsFor, useProxyCatalog } from "@/features/proxy/proxyStore";
import { useThreadSettings } from "@/features/threads/settings";
import type { HarnessKind, HarnessModel, ThreadSummary } from "@/gen";
import { harnessLabel, threadHarnessLabel } from "@/lib/entities";
import { formatList } from "@/lib/i18n";
import { HARNESS_DEFAULT_MODEL, isModelPlaceholder } from "@/lib/models";
import {
  pushToast,
  setThreadFast,
  setThreadModel,
  setThreadReasoningEffort,
  setThreadRuntimeMode,
  switchThreadHarness,
  useApp,
} from "@/lib/store/appStore";
import {
  isDefaultModelChoice,
  modelEffortsOf,
  reportedEfforts,
  threadEffortChoices,
  threadFastSupported,
  threadModeChoices,
  threadModelChoices,
} from "@/lib/threadControls";

import { droppedLabel, reportedModels } from "./HarnessSwitch";
import { PermissionPicker } from "./PermissionPicker";

/** The built-in harnesses, in the order the picker's rail shows them. */
const BUILT_IN: HarnessKind[] = ["claude_code", "codex", "opencode", "antigravity"];

const NO_MODELS: HarnessModel[] = [];

/** A provider the thread could move to, and the model picked for it. */
type PendingSwitch = {
  /** The thread whose picker asked; a confirmation only ever moves it. */
  threadId: string;
  harness: HarnessKind;
  agentId: string | null;
  label: string;
  model: string;
  modelLabel: string;
};

/**
 * A provider's model groups: its own list (or its live session's), then the
 * models a proxy profile routes it to.
 */
function providerGroups(
  native: readonly string[],
  proxy: readonly string[],
  detected: readonly HarnessModel[],
  nativeLabel: string,
  proxyLabel: string,
): ModelPickerGroup[] {
  const groups: ModelPickerGroup[] = [
    { key: "harness", label: nativeLabel, options: modelOptions(native, detected) },
  ];
  const routed = proxy.filter((id) => !native.includes(id));
  if (routed.length > 0) {
    groups.push({ key: "proxy", label: proxyLabel, options: modelOptions(routed, []) });
  }
  return groups;
}

/**
 * The thread's controls in the composer footer: the model picker (T3 Code's
 * panel, with the providers down the side, the model, its reasoning level and
 * the speed tier) and the permission mode. Each offers only what the harness
 * really does; a change applies to the next turn.
 *
 * The rail lists every harness and configured agent, as T3 Code's does.
 * Picking a model under another one moves the thread there (after a
 * confirmation, since the next turn starts a new session from a handoff), by
 * the same switch the header offers (see docs/provider-switch.md). One that
 * is not installed, or any other while a turn runs or messages wait, is shown
 * but cannot be picked, with the reason beside it.
 *
 * A harness without a real effort control or fast tier shows no control for
 * it, an ACP agent shows only the modes it advertised, and Fast follows the
 * thread's current model: a model with no tier, or one nothing has described,
 * hides the row unless Fast is already on, so it can be turned off.
 */
export function ThreadControls({
  summary,
  modelTrigger = "full",
  permission = "full",
}: {
  summary: ThreadSummary;
  /**
   * The model trigger: everything (`full`), its name without the level
   * (`name`, the phone's toolbar row) or its harness's logo (`icon`, the
   * phone's one row, ADR-165).
   */
  modelTrigger?: "full" | "name" | "icon";
  /**
   * The permission picker beside the model: with its mode's name when it
   * differs from the default (`full`), as its glyph alone (`icon`, the
   * phone's toolbar row), or out of sight (`hidden`, the phone's one row),
   * where the permission shortcut still opens its menu at once.
   */
  permission?: "full" | "icon" | "hidden";
}) {
  const { t } = useTranslation(["composer", "common", "thread", "dialogs"]);
  useProxyCatalog();
  useHarnessVersions();
  useAcpAgents();
  const rows = useHarnesses((value) => value.rows);
  const rowsLoaded = useHarnesses((value) => value.loaded);
  const agents = useHarnesses((value) => value.agents);
  const catalogs = useModels((value) => value.catalogs);
  const modelsLoaded = useModels((value) => value.loaded);
  const modelsError = useModels((value) => value.error);
  const threads = useApp((state) => state.threads);
  const threadValues = useMemo(() => Object.values(threads), [threads]);
  const threadSettings = useThreadSettings();
  const [permissionsOpen, setPermissionsOpen] = useState(false);
  const newThreadOpen = useApp((state) => state.ui.newThreadOpen);
  const [pending, setPending] = useState<PendingSwitch | null>(null);
  // The composer is reused when another thread comes into view: a
  // confirmation the previous thread opened is dismissed, never carried over.
  const shownPending = pending?.threadId === summary.thread_id ? pending : null;
  // biome-ignore lint/correctness/useExhaustiveDependencies: runs when the thread in view changes.
  useEffect(() => {
    setPending(null);
  }, [summary.thread_id]);

  // The permission shortcut opens the permission menu on the thread in view.
  useEffect(() => {
    const handler = () => setPermissionsOpen(true);
    window.addEventListener("rein:permissions", handler);
    return () => window.removeEventListener("rein:permissions", handler);
  }, []);

  const agent = summary.agent_id
    ? agents.find((candidate) => candidate.id === summary.agent_id)
    : undefined;
  // What the harness itself listed: names for the list, and each model's own
  // effort levels before a session reports them.
  const detected =
    catalogs[catalogKey(summary.harness, summary.agent_id ?? null)]?.models ?? NO_MODELS;
  const providerKey = summary.harness === "acp" ? `acp:${summary.agent_id ?? ""}` : summary.harness;
  // Preview just the last in-flight choice. A refusal restores the daemon's
  // selection, and an earlier reply cannot clear a more recent pick.
  const [picking, setPicking] = useState<{
    threadId: string;
    provider: string;
    model: string;
  } | null>(null);
  const preview =
    picking?.threadId === summary.thread_id &&
    picking.provider === providerKey &&
    picking.model !== summary.model
      ? picking.model
      : null;
  const changeModel = async (model: string) => {
    const request = { threadId: summary.thread_id, provider: providerKey, model };
    setPicking(request);
    try {
      return await setThreadModel(summary.thread_id, model);
    } finally {
      setPicking((latest) => (latest === request ? null : latest));
    }
  };
  // A label only: what the session reported running (an agent's own model
  // on a thread left on its default), else the selection, else for a thread
  // on the placeholder the harness's reported default. A pick is compared
  // with the selection, `summary.model`, which is all that is ever sent.
  const model = preview ?? shownModel(summary.model, detected, summary.reported_model);
  const modes = threadModeChoices(
    summary.harness,
    agent?.modes.map((mode) => mode.id),
  );
  // A configured agent's probed levels describe the model its session opened
  // on only, so they stand in only while the thread is on it and no session
  // has reported its own catalogue.
  const chosen = detectedModel(detected, model);
  const efforts = threadEffortChoices(
    summary.harness,
    summary.harness === "acp"
      ? reportedEfforts(summary)
      : preview
        ? undefined
        : summary.reasoning_efforts,
    modelEffortsOf(chosen),
    isDefaultModelChoice(model, detected) ? agent?.efforts : undefined,
  );
  // No level chosen runs the model's own default: show that one as chosen.
  const effort =
    (preview ? keptEffort(summary.reasoning_effort ?? null, efforts) : summary.reasoning_effort) ??
    keptEffort(chosen?.default_effort ?? null, efforts);
  const fastAvailable = preview ? summary.fast_models?.[preview] : summary.fast_available;
  const fastOffered = preview ? fastAvailable === true : threadFastSupported(summary);
  const harnessName = threadHarnessLabel(summary.harness, agent?.name || summary.agent_id);
  const viaProxy = t("controls.viaProxy");
  // A switch happens between turns; the daemon refuses one before that.
  const busy = summary.active_turn_id != null || summary.queued_count > 0;
  const busyHint = t("thread:switchProvider.betweenTurns");
  const detecting = (harness: HarnessKind, agentId: string | null) =>
    listDetecting(catalogs[catalogKey(harness, agentId)], {
      loaded: modelsLoaded,
      error: modelsError,
    });

  // A routed model already has a row. Adding it to the native list as a
  // custom id would unmount the chosen option as soon as the reply arrives.
  const routed =
    summary.harness === "acp" ? [] : proxyModelsFor(summary.harness).map((entry) => entry.id);
  const own: ModelProvider = {
    key: providerKey,
    harness: summary.harness,
    label: harnessName,
    groups: providerGroups(
      threadModelChoices(
        summary.harness,
        routed.includes(summary.model) ? "" : summary.model,
        agent?.models.map((entry) => entry.id) ?? [],
        [],
        summary.models ?? [],
        detected.map((entry) => entry.id),
      ),
      routed,
      detected,
      harnessName,
      viaProxy,
    ),
    loading: detecting(summary.harness, summary.agent_id ?? null),
    status: (
      <ModelStatus
        harness={summary.harness}
        agentId={summary.agent_id ?? null}
        name={harnessName}
        quietWhileDetecting
      />
    ),
  };

  // Every built-in harness this host knows of, the thread's own in its
  // place, then every configured agent. What each other one lists comes from
  // its own detection, then what this host's threads on it reported, then
  // proxy models; rein adds none.
  const providers: ModelProvider[] = [];
  if (rowsLoaded) {
    for (const harness of BUILT_IN) {
      if (harness === summary.harness) {
        providers.push(own);
        continue;
      }
      const row = rows.find((entry) => entry.harness === harness);
      const list = catalogs[catalogKey(harness)]?.models ?? NO_MODELS;
      const label = harnessLabel(harness);
      const installed = row?.installed != null;
      const disabledHint = !installed
        ? t("thread:switchProvider.notInstalled", { harness: label })
        : busy
          ? busyHint
          : undefined;
      providers.push({
        key: harness,
        harness,
        label,
        groups: providerGroups(
          threadModelChoices(
            harness,
            "",
            [],
            [],
            reportedModels(harness, summary.host, threadValues),
            list.map((entry) => entry.id),
          ),
          proxyModelsFor(harness).map((entry) => entry.id),
          list,
          label,
          viaProxy,
        ),
        ...(disabledHint ? { disabled: true, disabledHint } : {}),
        loading: installed && detecting(harness, null),
        status: <ModelStatus harness={harness} name={label} quietWhileDetecting />,
      });
    }
  }
  if (!providers.includes(own)) providers.unshift(own);
  for (const entry of agents) {
    const key = `acp:${entry.id}`;
    if (key === providerKey) continue;
    const list = catalogs[catalogKey("acp", entry.id)]?.models ?? NO_MODELS;
    const label = threadHarnessLabel("acp", entry.name || entry.id);
    const disabledHint = !entry.installed
      ? t("composer:picker.notInstalled", { name: entry.name || entry.id })
      : busy
        ? busyHint
        : undefined;
    providers.push({
      key,
      harness: "acp",
      label,
      groups: providerGroups(
        threadModelChoices(
          "acp",
          "",
          entry.models.map((candidate) => candidate.id),
          [],
          [],
          list.map((candidate) => candidate.id),
        ),
        [],
        list,
        label,
        viaProxy,
      ),
      ...(disabledHint ? { disabled: true, disabledHint } : {}),
      loading: entry.installed && detecting("acp", entry.id),
      // An agent that names no models picks its own: it is chosen as it is.
      // Only a successful read proves it; a failed one keeps the search, the
      // error and Refresh.
      ...(entry.installed &&
      !detecting("acp", entry.id) &&
      entry.models.length === 0 &&
      agentNamesNoModels(catalogs[catalogKey("acp", entry.id)])
        ? { picksOwnModel: t("dialogs:newThread.agent.picksOwnModel", { name: label }) }
        : {
            status: (
              <ModelStatus harness="acp" agentId={entry.id} name={label} quietWhileDetecting />
            ),
          }),
    });
  }
  const mode = summary.runtime_mode ?? "approval_required";

  const confirmSwitch = async (target: PendingSwitch) => {
    const result = await switchThreadHarness(
      target.threadId,
      target.harness,
      target.model,
      target.agentId,
    );
    // A refusal is already a toast with the daemon's reason; a switch shows
    // its divider in the transcript, so only what it dropped needs saying.
    if (!result.ok || result.dropped.length === 0) return;
    pushToast({
      variant: "success",
      title: t("thread:harnessSwitch.switched", { harness: target.label }),
      description: t("thread:harnessSwitch.dropped", {
        settings: formatList(result.dropped.map(droppedLabel)),
      }),
    });
  };

  return (
    <div className="q-tctrls">
      <ModelSelector
        // The thread's picker answers the chords unless a new-thread draft
        // is open over it.
        chordActive={!newThreadOpen}
        trigger={modelTrigger}
        label={t("controls.model")}
        providers={providers}
        provider={providerKey}
        // A thread still on the placeholder with nothing to show it as: an
        // agent that names no models runs on its own pick; a harness whose
        // list is still read shows a skeleton; else (a routed list, which
        // marks no default) it asks for a model, as its next start will.
        value={isModelPlaceholder(model) ? "" : model}
        placeholder={
          summary.harness === "acp"
            ? t("dialogs:newThread.agent.agentPicks")
            : t("common:models.choose")
        }
        loading={isModelPlaceholder(model) && own.loading === true}
        onPick={(key, picked) => {
          const next = picked.trim();
          if (key === providerKey) {
            if (next && next !== (preview ?? summary.model)) return changeModel(next);
            return;
          }
          const target = providers.find((entry) => entry.key === key);
          if (!target || target.disabled) return false;
          // Only an agent that picks its own model is chosen without one.
          if (!next && !target.picksOwnModel) return false;
          const option = target.groups
            .flatMap((group) => group.options)
            .find((candidate) => candidate.id === next);
          setPending({
            threadId: summary.thread_id,
            harness: target.harness,
            agentId: key.startsWith("acp:") ? key.slice(4) : null,
            label: target.label,
            model: next || HARNESS_DEFAULT_MODEL,
            modelLabel: next ? (option?.label ?? next) : t("thread:switchProvider.ownModel"),
          });
        }}
        efforts={efforts}
        effort={effort}
        onEffort={(level) => void setThreadReasoningEffort(summary.thread_id, level)}
        fast={{
          offered: fastOffered,
          value: summary.fast ?? false,
          onChange: (fast) => void setThreadFast(summary.thread_id, fast),
          note: fastOffered
            ? t("controls.fastHint")
            : fastAvailable === false
              ? t("controls.noFastTier")
              : t("controls.unknownFastTier"),
        }}
      />
      <PermissionPicker
        modes={modes}
        value={mode}
        // Quiet unless it differs from the mode new threads start in.
        showLabel={permission === "full" && mode !== threadSettings.defaultPermissionMode}
        hiddenTrigger={permission === "hidden"}
        open={permissionsOpen}
        onOpenChange={setPermissionsOpen}
        onChange={(next) => void setThreadRuntimeMode(summary.thread_id, next)}
      />
      <ConfirmDialog
        open={shownPending !== null}
        tone="default"
        title={t("thread:switchProvider.title", { harness: shownPending?.label ?? "" })}
        description={t("thread:switchProvider.body", {
          harness: shownPending?.label ?? "",
          model: shownPending?.modelLabel ?? "",
        })}
        confirmLabel={t("thread:switchProvider.confirm")}
        onOpenChange={(open) => {
          if (!open) setPending(null);
        }}
        onConfirm={() => {
          if (shownPending) void confirmSwitch(shownPending);
        }}
      />
    </div>
  );
}
