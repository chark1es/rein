import { useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";

import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { ChipSelect } from "@/components/common/ChipSelect";
import { LoadingState, Skeleton, SkeletonFields } from "@/components/ui/skeleton";
import {
  createHarnessStore,
  frontHarnessStore,
  type HarnessStore,
} from "@/features/harnesses/harnessStore";
import {
  type ScopedResource,
  type ScopedSettings,
  scopedValue,
  useScopedSettings,
} from "@/features/settingsScope/resource";
import { MixedLabel, OutdatedNote } from "@/features/settingsScope/ScopedControls";
import { storeForComputer } from "@/features/settingsScope/ScopedPage";
import type { ScopeComputer } from "@/features/settingsScope/scope";
import { SourceModePicker } from "@/features/source-control/SourceControlSettings";
import type {
  HarnessKind,
  TextGenerationSettings,
  TextGenerator,
  TextGeneratorId,
  TitleModelMode,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { HARNESS_LABELS, machineSeed } from "@/lib/entities";
import { formatList } from "@/lib/i18n";
import { getState } from "@/lib/store/appStore";
import { ModePicker } from "./TextGenerationSettings";
import {
  createTextGenerationStore,
  frontTextGenerationStore,
  installedTitleAgents,
  type TextGenerationStore,
} from "./textGenerationStore";

/**
 * A computer's title and commit-message models as Settings edits them
 * (ADR-159): who writes them and any instructions are the same choice on
 * every computer, so they are edited together; a generator is a computer's
 * own, so it is chosen in that computer's section.
 */
export const textGenerationSettingsResource: ScopedResource<TextGenerationSettings> = {
  id: "text-generation-settings",
  supported: () => true,
  read: async (client) => {
    const response = await client.request({ type: "get_text_generation_settings" });
    // i18n-ignore-next-line: a reply of the wrong type is a daemon bug, not a state to word
    if (response.type !== "text_generation_settings") throw new Error(response.type);
    return response.settings;
  },
  write: async (client, next) => {
    const response = await client.request({ type: "set_text_generation_settings", settings: next });
    // i18n-ignore-next-line: a reply of the wrong type is a daemon bug, not a state to word
    if (response.type !== "text_generation_settings") throw new Error(response.type);
    return response.settings;
  },
  saved: (key) => {
    // The app's own copy (the composer's Generate) is the computer in front's.
    if (key === getState().focus) void frontTextGenerationStore.loadTitleModel();
  },
};

type Field = "title" | "source_control";
type Shared = { mode: TitleModelMode; harness: HarnessKind | null; instructions: string | null };
/** One computer's generator and model, as picked here. */
type Pick = { generator_id: TextGeneratorId | null; model: string | null };

const FOLLOW_THREAD = "thread";

/** A computer's own harness list: the app's for the computer in front. */
function harnessStoreOf(computer: ScopeComputer): HarnessStore {
  return computer.front
    ? frontHarnessStore
    : storeForComputer("harnesses", computer.key, (client) =>
        createHarnessStore(client as () => ReinClient, false),
      );
}

/** A computer's own text generators (the store its Providers section uses). */
function textGenerationStoreOf(computer: ScopeComputer): TextGenerationStore {
  return storeForComputer("text-generation", computer.key, (client) =>
    createTextGenerationStore(client as () => ReinClient),
  );
}

/** What one target has: the agents that can write, and its generators. */
type Facts = {
  /** `null` until its harness list is read. */
  agents: HarnessKind[] | null;
  /** `null` until its generators are read. */
  generators: TextGenerator[] | null;
};

/**
 * Each target's installed agents and generators, read through that
 * computer's own stores, so a choice never offers one computer's agent or
 * generator to another (ADR-159).
 */
function useTargetFacts(targets: readonly ScopeComputer[]): Record<string, Facts> {
  const stores = useMemo(
    () =>
      targets.map((computer) => ({
        computer,
        harness: harnessStoreOf(computer),
        textGen: textGenerationStoreOf(computer),
      })),
    [targets],
  );
  useEffect(() => {
    for (const { harness, textGen } of stores) {
      if (!harness.getHarnessState().loaded) void harness.loadHarnessVersions();
      if (!textGen.getTextGenerationState().loaded) void textGen.loadTextGenerators();
    }
  }, [stores]);
  const snapshot = useSyncExternalStore(
    (listener) => {
      const stops = stores.flatMap(({ harness, textGen }) => [
        harness.subscribeHarnesses(listener),
        textGen.subscribeTextGeneration(listener),
      ]);
      return () => {
        for (const stop of stops) stop();
      };
    },
    () =>
      JSON.stringify(
        stores.map(({ computer, harness, textGen }) => {
          const harnesses = harness.getHarnessState();
          const generators = textGen.getTextGenerationState();
          return [
            computer.key,
            harnesses.loaded
              ? installedTitleAgents(harnesses.rows).map((agent) => agent.harness)
              : null,
            generators.loaded
              ? generators.generators.map(({ id, name, model }) => ({ id, name, model }))
              : null,
          ];
        }),
      ),
  );
  return useMemo(() => {
    const facts: Record<string, Facts> = {};
    for (const [key, agents, generators] of JSON.parse(snapshot) as [
      string,
      HarnessKind[] | null,
      TextGenerator[] | null,
    ][]) {
      facts[key] = { agents, generators };
    }
    return facts;
  }, [snapshot]);
}

/**
 * Who writes titles or commit messages, and with which instructions, on every
 * computer in scope, Mixed where they differ. Saving sends only the fields
 * changed here, each merged into that computer's own setting. A generator is
 * a computer's own, so with Text generator chosen each computer picks its
 * own here, and the mode is saved together with it (the daemon refuses the
 * mode without one).
 */
export function SharedModelChoice({
  field,
  heading,
  hint,
}: {
  field: Field;
  heading: string;
  hint: string;
}) {
  const scoped = useScopedSettings(textGenerationSettingsResource);
  // A draft belongs to the computers it was made for.
  return (
    <SharedModelForm
      key={scoped.targets.map((computer) => computer.key).join("\u0000")}
      scoped={scoped}
      field={field}
      heading={heading}
      hint={hint}
    />
  );
}

function SharedModelForm({
  scoped,
  field,
  heading,
  hint,
}: {
  scoped: ScopedSettings<TextGenerationSettings>;
  field: Field;
  heading: string;
  hint: string;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const [draft, setDraft] = useState<Partial<Shared>>({});
  const [picks, setPicks] = useState<Record<string, Partial<Pick>>>({});
  const targets = scoped.targets;
  const facts = useTargetFacts(targets);
  if (scoped.writable.length === 0) return null;
  const saved = scoped.value?.[field] ?? null;
  if (!saved) {
    if (!scoped.loading) return null;
    // The group's own shape while the computers answer: heading, summary, fields.
    return (
      <LoadingState label={t("sourceControl.readingSetting")} className="q-group">
        <Skeleton width={96} height={12} className="mb-2.5" />
        <Skeleton width="54%" height={10} className="mb-3" />
        <SkeletonFields rows={2} />
      </LoadingState>
    );
  }
  const withInstructions = field === "source_control";
  const shown = {
    mode: draft.mode ?? saved.mode,
    harness: draft.harness !== undefined ? draft.harness : saved.harness,
    instructions:
      draft.instructions !== undefined
        ? draft.instructions
        : ((saved as { instructions?: string | null }).instructions ?? null),
  };
  const differs = (key: keyof Shared) =>
    draft[key] === undefined &&
    scoped.mixed((value) => (value[field] as Record<string, unknown>)[key] ?? null);
  const pickerMode = differs("mode") ? ("" as TitleModelMode) : shown.mode;

  /** A target's own setting for this field, as it stores it now. */
  const own = (computer: ScopeComputer) =>
    scopedValue(textGenerationSettingsResource, computer.key)?.[field] ?? null;
  /** The mode a target ends up with: the draft's, else its own. */
  const modeOf = (computer: ScopeComputer) => draft.mode ?? own(computer)?.mode ?? saved.mode;
  /** A target's generator and model: what was picked here, else what it stores. */
  const pickOf = (computer: ScopeComputer): Pick => {
    const picked = picks[computer.key] ?? {};
    const stored = own(computer);
    const generators = facts[computer.key]?.generators ?? [];
    const storedId =
      stored?.generator_id && generators.some((entry) => entry.id === stored.generator_id)
        ? stored.generator_id
        : null;
    return {
      generator_id: picked.generator_id !== undefined ? picked.generator_id : storedId,
      model: picked.model !== undefined ? picked.model : (stored?.model ?? null),
    };
  };

  // Every agent any target has, and which targets have each one.
  const agentHomes = new Map<HarnessKind, ScopeComputer[]>();
  for (const computer of targets) {
    for (const agent of facts[computer.key]?.agents ?? []) {
      agentHomes.set(agent, [...(agentHomes.get(agent) ?? []), computer]);
    }
  }
  const agentChosen = draft.harness ?? null;
  // A specific agent goes only where it is installed; the rest keep their
  // own agent and take the rest of the change.
  const lacksAgent = (computer: ScopeComputer) =>
    agentChosen !== null &&
    facts[computer.key]?.agents != null &&
    !facts[computer.key]?.agents?.includes(agentChosen);
  const withoutAgent = draft.harness !== undefined ? targets.filter(lacksAgent) : [];

  const generatorMode = shown.mode === "text_generator";
  // A target with no generator cannot take Text generator: it keeps its own.
  const withoutGenerator = targets.filter(
    (computer) =>
      modeOf(computer) === "text_generator" && facts[computer.key]?.generators?.length === 0,
  );
  // One with generators needs one picked, and a model when that generator
  // names none (the daemon refuses either gap).
  const unpicked = targets.filter((computer) => {
    const generators = facts[computer.key]?.generators ?? [];
    if (modeOf(computer) !== "text_generator" || generators.length === 0) return false;
    const pick = pickOf(computer);
    const generator = generators.find((entry) => entry.id === pick.generator_id);
    return !generator || (!generator.model.trim() && !pick.model?.trim());
  });
  const generatorsLoading =
    generatorMode && targets.some((computer) => facts[computer.key]?.generators == null);

  const edited = Object.keys(draft).length > 0 || Object.keys(picks).length > 0;
  const save = () =>
    void scoped
      .save((current, computer) => {
        const mine = current[field];
        const next = { ...mine, ...draft } as TextGenerationSettings[Field];
        if (draft.harness !== undefined && lacksAgent(computer)) next.harness = mine.harness;
        if (next.mode === "text_generator") {
          const pick = pickOf(computer);
          // No generator on it: it keeps its own choice (named above).
          if (!pick.generator_id) return null;
          next.generator_id = pick.generator_id;
          next.model = pick.model?.trim() ? pick.model.trim() : null;
        }
        // Nothing of this computer's would change: nothing is sent.
        if (JSON.stringify(next) === JSON.stringify(mine)) return null;
        return { [field]: next } as Partial<TextGenerationSettings>;
      })
      .then(() => {
        setDraft({});
        setPicks({});
      });

  return (
    <div className="q-group">
      <h2>{heading}</h2>
      <p className="desc">{hint}</p>
      <OutdatedNote computers={scoped.outdated} unreadable={scoped.unreadable} />
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("sourceControl.whoWrites")}</div>
        </div>
        <div className="ctl">
          {differs("mode") ? <MixedLabel /> : null}
          {/* Under Mixed no mode is chosen, so any choice is one to make. */}
          {field === "source_control" ? (
            <SourceModePicker
              value={pickerMode}
              onChange={(mode) => setDraft({ ...draft, mode })}
            />
          ) : (
            <ModePicker value={pickerMode} onChange={(mode) => setDraft({ ...draft, mode })} />
          )}
        </div>
      </div>
      {shown.mode === "coding_agent" ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("sourceControl.modes.coding_agent")}</div>
            <div className="s">
              {field === "title"
                ? t("textGeneration.codingAgentHint")
                : t("sourceControl.codingAgentHint")}
            </div>
          </div>
          <div className="ctl">
            {differs("harness") ? <MixedLabel /> : null}
            <ChipSelect<string>
              label={
                field === "title"
                  ? t("textGeneration.codingAgentLabel")
                  : t("sourceControl.codingAgentLabel")
              }
              value={shown.harness ?? FOLLOW_THREAD}
              options={[
                {
                  value: FOLLOW_THREAD,
                  label: t("sourceControl.followThread"),
                  hint: t("sourceControl.followThreadHint"),
                },
                ...[...agentHomes].map(([agent, homes]) => ({
                  value: agent,
                  label: HARNESS_LABELS[agent],
                  ...(homes.length < targets.length
                    ? {
                        hint: t("sourceControl.agentOnlyOn", {
                          computers: formatList(homes.map((computer) => computer.name)),
                        }),
                      }
                    : {}),
                })),
              ]}
              onChange={(choice) =>
                setDraft({
                  ...draft,
                  harness: choice === FOLLOW_THREAD ? null : (choice as HarnessKind),
                })
              }
            />
          </div>
        </div>
      ) : null}
      {withoutAgent.length > 0 && agentChosen ? (
        <p className="q-field-note" role="status">
          {t("sourceControl.agentMissing", {
            computers: formatList(withoutAgent.map((computer) => computer.name)),
            agent: HARNESS_LABELS[agentChosen],
            count: withoutAgent.length,
          })}
        </p>
      ) : null}
      {generatorMode ? (
        <>
          {targets.length > 1 ? (
            <p className="q-field-note">{t("sourceControl.pickGenerator")}</p>
          ) : null}
          {targets.map((computer) => (
            <GeneratorPick
              key={computer.key}
              computer={computer}
              generators={facts[computer.key]?.generators ?? null}
              pick={pickOf(computer)}
              onPick={(next) =>
                setPicks({ ...picks, [computer.key]: { ...picks[computer.key], ...next } })
              }
            />
          ))}
        </>
      ) : null}
      {withInstructions && shown.mode !== "off" ? (
        <label className="q-field q-field-block">
          <span className="t">{t("sourceControl.instructions")}</span>
          <span className="s">{t("sourceControl.instructionsHint")}</span>
          {differs("instructions") ? <MixedLabel /> : null}
          <textarea
            className="q-input"
            rows={3}
            maxLength={2000}
            value={shown.instructions ?? ""}
            aria-label={t("sourceControl.instructionsLabel")}
            placeholder={t("sourceControl.instructionsPlaceholder")}
            onChange={(event) => setDraft({ ...draft, instructions: event.target.value || null })}
          />
        </label>
      ) : null}
      <div className="q-savebar">
        <span className="note" role="status">
          {edited ? t("common:unsavedChanges") : ""}
        </span>
        <button
          type="button"
          className="q-btn ghost"
          disabled={!edited}
          onClick={() => {
            setDraft({});
            setPicks({});
          }}
        >
          {t("common:reset")}
        </button>
        <button
          type="button"
          className="q-btn primary"
          disabled={
            !edited ||
            scoped.saving ||
            generatorsLoading ||
            unpicked.length > 0 ||
            (generatorMode && withoutGenerator.length === targets.length)
          }
          onClick={save}
        >
          {scoped.saving ? t("common:saving") : t("common:save")}
        </button>
      </div>
    </div>
  );
}

/** One computer's generator and model, under Text generator. */
function GeneratorPick({
  computer,
  generators,
  pick,
  onPick,
}: {
  computer: ScopeComputer;
  generators: TextGenerator[] | null;
  pick: Pick;
  onPick: (next: Partial<Pick>) => void;
}) {
  const { t } = useTranslation("settings");
  const generator = generators?.find((entry) => entry.id === pick.generator_id);
  const face = (
    <EntityAvatar
      seed={machineSeed(computer.seed)}
      kind="machine"
      label={computer.name}
      size={14}
    />
  );
  if (generators === null) {
    return (
      <LoadingState label={t("sourceControl.readingSetting")}>
        <SkeletonFields rows={1} />
      </LoadingState>
    );
  }
  if (generators.length === 0) {
    return (
      <p className="q-field-note q-scope-pick-note">
        {face}
        <span>{t("sourceControl.noGeneratorOn", { computer: computer.name })}</span>
      </p>
    );
  }
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t q-scope-pick-note">
          {face}
          <span>{t("sourceControl.generatorOn", { computer: computer.name })}</span>
        </div>
        <div className="s">{t("textGeneration.manageUnderProviders")}</div>
      </div>
      <div className="ctl">
        <ChipSelect<TextGeneratorId>
          label={t("sourceControl.generatorOn", { computer: computer.name })}
          value={pick.generator_id ?? ""}
          options={generators.map((entry) => ({
            value: entry.id,
            label: entry.name,
            hint: entry.model,
          }))}
          onChange={(id) => onPick({ generator_id: id, model: null })}
        />
        <input
          className="q-input q-mono"
          aria-label={t("sourceControl.modelOn", { computer: computer.name })}
          placeholder={generator?.model ?? t("sourceControl.modelPlaceholder")}
          value={pick.model ?? ""}
          onChange={(event) => onPick({ model: event.target.value || null })}
        />
      </div>
    </div>
  );
}
