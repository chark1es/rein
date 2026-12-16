import { useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";

import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { ChipSelect } from "@/components/common/ChipSelect";
import { LoadingState, Skeleton, SkeletonFields } from "@/components/ui/skeleton";
import { type HarnessStore, harnessStoreOf } from "@/features/harnesses/harnessStore";
import { useComputerClients } from "@/features/settingsScope/perComputer";
import {
  type ScopedResource,
  type ScopedSettings,
  scopedValue,
  useScopedSettings,
} from "@/features/settingsScope/resource";
import { MixedLabel, OutdatedNote } from "@/features/settingsScope/ScopedControls";
import type { ScopeComputer } from "@/features/settingsScope/scope";
import { SourceModePicker } from "@/features/source-control/SourceControlSettings";
import type {
  HarnessKind,
  TextGenerationSettings,
  TextGenerator,
  TextGeneratorId,
  TitleModelMode,
} from "@/gen";
import { errorWords } from "@/lib/client/errors";
import { HARNESS_LABELS, machineSeed } from "@/lib/entities";
import { formatList } from "@/lib/i18n";
import { clientFor } from "@/lib/store/appStore";
import {
  ModePicker,
  TestResult,
  TextGenerationStoreProvider,
  textGenerationStoreFor,
} from "./TextGenerationSettings";
import {
  installedTitleAgents,
  type TextGenerationStore,
  textGenerationStoreOf,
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
    // That computer's own copy: the composer's Generate reads the front's.
    void textGenerationStoreOf(key).loadTitleModel();
  },
};

type Field = "title" | "source_control";
type Shared = { mode: TitleModelMode; harness: HarnessKind | null; instructions: string | null };
/** One computer's generator and model. */
type Pick = { generator_id: TextGeneratorId | null; model: string | null };
type Setting = TextGenerationSettings[Field];

const FOLLOW_THREAD = "thread";

/** A computer's own harness list: its one store, in front or not. */
function harnessStoreFor(computer: ScopeComputer): HarnessStore {
  return harnessStoreOf(computer.key);
}

/** How a target's list stands: still on its way, failed, or read. */
type ListState<T> = { state: "pending" } | { state: "failed" } | { state: "read"; items: T };

/** What one target has: the agents that can write, and its generators. */
type Facts = {
  agents: ListState<HarnessKind[]>;
  generators: ListState<TextGenerator[]>;
};

const PENDING: Facts = { agents: { state: "pending" }, generators: { state: "pending" } };

/**
 * Each target's installed agents and generators, read through that
 * computer's own stores, so a choice never offers one computer's agent or
 * generator to another (ADR-159). A list still on its way or one that failed
 * says so: neither is ever read as "installed" or "none".
 */
function useTargetFacts(targets: readonly ScopeComputer[]): Record<string, Facts> {
  // Each target with its current client: a new client is a new store, read
  // afresh, and a new array of the same computers is the same set.
  const keys = useComputerClients(targets.map((computer) => computer.key));
  // biome-ignore lint/correctness/useExhaustiveDependencies: the keys name the targets and their clients.
  const stores = useMemo(
    () =>
      targets.map((computer) => ({
        computer,
        harness: harnessStoreFor(computer),
        textGen: textGenerationStoreFor(computer) as TextGenerationStore,
      })),
    [keys],
  );
  useEffect(() => {
    for (const { computer, harness, textGen } of stores) {
      // Once per list: a read on its way is not asked again. A list read
      // through another client (the app's own store, before this computer
      // came to the front) is another computer's: it is read again.
      const client = clientFor(computer.key);
      const harnesses = harness.getHarnessState();
      if (!harnesses.loading && (!harnesses.loaded || harnesses.source !== client)) {
        void harness.loadHarnessVersions();
      }
      const generators = textGen.getTextGenerationState();
      if (!generators.loading && (!generators.loaded || generators.source !== client)) {
        void textGen.loadTextGenerators();
      }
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
          // A list counts for this computer only when its latest read, through
          // this computer's own client, succeeded: a read through another
          // client is pending a new one, and a failed refresh is failed,
          // never the rows an earlier read left.
          const client = clientFor(computer.key);
          const harnesses = harness.getHarnessState();
          const generators = textGen.getTextGenerationState();
          const agents: ListState<HarnessKind[]> =
            !harnesses.loaded || harnesses.loading || harnesses.source !== client
              ? { state: "pending" }
              : harnesses.error
                ? { state: "failed" }
                : {
                    state: "read",
                    items: installedTitleAgents(harnesses.rows).map((agent) => agent.harness),
                  };
          const listed: ListState<TextGenerator[]> =
            !generators.loaded || generators.loading || generators.source !== client
              ? { state: "pending" }
              : generators.error
                ? { state: "failed" }
                : {
                    state: "read",
                    items: generators.generators.map(({ id, name, model }) => ({
                      id,
                      name,
                      model,
                    })) as TextGenerator[],
                  };
          return [computer.key, { agents, generators: listed }];
        }),
      ),
  );
  return useMemo(() => Object.fromEntries(JSON.parse(snapshot) as [string, Facts][]), [snapshot]);
}

/**
 * Who writes titles or commit messages, and with which instructions, on every
 * computer in scope, Mixed where they differ (ADR-159). Each computer's own
 * mode, or the one chosen here, decides whether it shows a generator picker:
 * a generator is that computer's own. Saving merges only what was changed
 * here into each computer's setting as it stores it now.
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
    if (scoped.error) {
      // No computer answered: the section stays, with why and a way to ask again.
      return (
        <div className="q-group">
          <h2>{heading}</h2>
          <p className="desc">{hint}</p>
          <OutdatedNote computers={scoped.outdated} unreadable={scoped.unreadable} />
          <div className="q-empty">
            <p className="m-0">{errorWords(scoped.error).message}</p>
            <button
              type="button"
              className="q-btn secondary"
              style={{ marginTop: 12 }}
              onClick={scoped.reload}
            >
              {t("common:tryAgain")}
            </button>
          </div>
        </div>
      );
    }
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
  // Who writes is every target's: its value and Mixed come from all of them.
  const modeMixed = draft.mode === undefined && scoped.mixed((value) => value[field].mode ?? null);
  const shownMode = draft.mode ?? saved.mode;
  const pickerMode = modeMixed ? ("" as TitleModelMode) : shownMode;

  /** A target's own setting for this field, as it stores it now. */
  const own = (computer: ScopeComputer): Setting | null =>
    scopedValue(textGenerationSettingsResource, computer.key)?.[field] ?? null;
  /** The mode a target ends up with: the one chosen here, else its own. */
  const modeOf = (computer: ScopeComputer) => draft.mode ?? own(computer)?.mode ?? saved.mode;
  const generatorsOf = (computer: ScopeComputer): TextGenerator[] | null => {
    const listed = facts[computer.key]?.generators ?? PENDING.generators;
    return listed.state === "read" ? listed.items : null;
  };
  /** Its generator and model: what was picked here, else what it stores (if still listed). */
  const pickOf = (computer: ScopeComputer): Pick => {
    const picked = picks[computer.key] ?? {};
    const stored = own(computer);
    const storedId =
      stored?.generator_id &&
      (generatorsOf(computer) ?? []).some((entry) => entry.id === stored.generator_id)
        ? stored.generator_id
        : null;
    return {
      generator_id: picked.generator_id !== undefined ? picked.generator_id : storedId,
      model: picked.model !== undefined ? picked.model : (stored?.model ?? null),
    };
  };

  // A dependent field shows while any target uses it, by its own mode or the
  // one chosen here, whatever the computer in front uses; it is written only
  // to those, and the rest are named.
  const usingAgent = targets.filter((computer) => modeOf(computer) === "coding_agent");
  const usingInstructions = targets.filter((computer) => modeOf(computer) !== "off");
  const notUsing = (using: readonly ScopeComputer[]) =>
    targets.filter((computer) => !using.includes(computer));

  // A dependent field's value, Mixed and choices come from its own group
  // alone: a computer that does not use it decides nothing about it.
  const storedIn = (computer: ScopeComputer, key: "harness" | "instructions") =>
    ((own(computer) as Record<string, unknown> | null)?.[key] ?? null) as string | null;
  /** The group's value: the computer in front's when it is in the group, else the first's. */
  const valueIn = (group: readonly ScopeComputer[], key: "harness" | "instructions") => {
    const lead = group.find((computer) => computer.front) ?? group[0];
    return lead ? storedIn(lead, key) : null;
  };
  const mixedIn = (group: readonly ScopeComputer[], key: "harness" | "instructions") =>
    new Set(group.map((computer) => JSON.stringify(storedIn(computer, key)))).size > 1;
  const shown = {
    mode: shownMode,
    harness:
      draft.harness !== undefined
        ? draft.harness
        : (valueIn(usingAgent, "harness") as HarnessKind | null),
    instructions:
      draft.instructions !== undefined
        ? draft.instructions
        : valueIn(usingInstructions, "instructions"),
  };
  const differs = (key: "harness" | "instructions") =>
    draft[key] === undefined && mixedIn(key === "harness" ? usingAgent : usingInstructions, key);

  // Every computer that writes with a generator, by its own mode or the one
  // chosen here, picks its generator: whatever the computer in front uses.
  const onGenerator = targets.filter((computer) => modeOf(computer) === "text_generator");
  const generatorsPending = onGenerator.some(
    (computer) => (facts[computer.key] ?? PENDING).generators.state === "pending",
  );
  // A computer with generators needs one picked, and a model when that
  // generator names none (the daemon refuses either gap).
  const unpicked = onGenerator.filter((computer) => {
    const generators = generatorsOf(computer);
    if (!generators || generators.length === 0) return false;
    const pick = pickOf(computer);
    const generator = generators.find((entry) => entry.id === pick.generator_id);
    return !generator || (!generator.model.trim() && !pick.model?.trim());
  });
  /** Whether a target can take Text generator now: its list read, with one picked. */
  const generatorReady = (computer: ScopeComputer) =>
    (generatorsOf(computer)?.length ?? 0) > 0 && !unpicked.includes(computer);

  // Every agent a computer using the field has confirmed, and which have it:
  // an agent no such computer has installed is not offered.
  const agentHomes = new Map<HarnessKind, ScopeComputer[]>();
  for (const computer of usingAgent) {
    const agents = (facts[computer.key] ?? PENDING).agents;
    if (agents.state !== "read") continue;
    for (const agent of agents.items) {
      agentHomes.set(agent, [...(agentHomes.get(agent) ?? []), computer]);
    }
  }
  const agentChosen = draft.harness ?? null;
  const agentState = (computer: ScopeComputer) => (facts[computer.key] ?? PENDING).agents.state;
  // A specific agent goes only where a read list confirms it. A list still
  // on its way holds Save; one that failed is named and keeps its own.
  const agentPending =
    agentChosen !== null && usingAgent.some((computer) => agentState(computer) === "pending");
  const agentUnread =
    agentChosen !== null ? usingAgent.filter((computer) => agentState(computer) === "failed") : [];
  const withoutAgent =
    agentChosen !== null
      ? usingAgent.filter(
          (computer) =>
            agentState(computer) === "read" &&
            !(agentHomes.get(agentChosen) ?? []).includes(computer),
        )
      : [];
  const takesAgent = (computer: ScopeComputer) =>
    agentChosen === null || (agentHomes.get(agentChosen) ?? []).includes(computer);

  const edited = Object.keys(draft).length > 0 || Object.keys(picks).length > 0;

  /**
   * What one computer stores after this save: only what was changed here, on
   * top of `mine` (what it stores now), and only the fields it uses; `null`
   * when nothing of its would change.
   */
  const nextFor = (computer: ScopeComputer, mine: Setting): Setting | null => {
    const touched = Object.keys(draft).length > 0 || picks[computer.key] !== undefined;
    if (!touched) return null;
    const next: Setting = { ...mine };
    if (draft.mode !== undefined) next.mode = draft.mode;
    // A field goes only to a computer that uses it, by the mode it ends
    // up with: no instructions while Off, no agent unless Coding agent.
    if (draft.instructions !== undefined && "instructions" in next && next.mode !== "off") {
      (next as { instructions: string | null }).instructions = draft.instructions;
    }
    if (draft.harness !== undefined && next.mode === "coding_agent" && takesAgent(computer)) {
      next.harness = draft.harness;
    }
    if (next.mode === "text_generator") {
      const picked = picks[computer.key] ?? {};
      if (picked.generator_id !== undefined) next.generator_id = picked.generator_id;
      if (picked.model !== undefined)
        next.model = picked.model?.trim() ? picked.model.trim() : null;
      // Turned to Text generator here with no pick: the one shown for it.
      if (mine.mode !== "text_generator" && picked.generator_id === undefined) {
        next.generator_id = pickOf(computer).generator_id;
      }
      // No generator it can use: it keeps its own choice (named above).
      if (!generatorReady(computer)) return null;
    } else {
      // A generator stays only while it writes: one kept under another
      // mode would turn this choice off when that generator is removed.
      next.generator_id = null;
      next.model = null;
    }
    if (JSON.stringify(next) === JSON.stringify(mine)) return null;
    return next;
  };
  // The computers this save would change, as they store their settings now:
  // a save that would change none is not offered, and says why.
  const reached = edited
    ? targets.filter((computer) => {
        const mine = own(computer);
        return mine !== null && nextFor(computer, mine) !== null;
      })
    : [];
  const reachesNone = edited && reached.length === 0 && !generatorsPending && !agentPending;

  const save = () => {
    // What this save sends: what is cleared afterwards is only what it stored
    // and nobody changed since.
    const sentDraft = { ...draft };
    const sentPicks = Object.fromEntries(
      Object.entries(picks).map(([key, pick]) => [key, { ...pick }]),
    );
    void scoped
      .save((current, computer) => {
        const next = nextFor(computer, current[field]);
        return next ? ({ [field]: next } as Partial<TextGenerationSettings>) : null;
      })
      .then((stored) => {
        // A computer refused (named in the notice): every edit stays, so
        // Save tries again and Reset drops them.
        if (!stored) return;
        setDraft((now) => {
          const rest = { ...now };
          for (const key of Object.keys(sentDraft) as (keyof Shared)[]) {
            if (rest[key] === sentDraft[key]) delete rest[key];
          }
          return rest;
        });
        setPicks((now) => {
          const rest: Record<string, Partial<Pick>> = {};
          for (const [key, pick] of Object.entries(now)) {
            const sent = sentPicks[key] ?? {};
            const left = { ...pick };
            for (const field of Object.keys(sent) as (keyof Pick)[]) {
              if (left[field] === sent[field]) delete left[field];
            }
            if (Object.keys(left).length > 0) rest[key] = left;
          }
          return rest;
        });
      });
  };

  return (
    <div className="q-group">
      <h2>{heading}</h2>
      <p className="desc">{hint}</p>
      <OutdatedNote computers={scoped.outdated} unreadable={scoped.unreadable} />
      <div className="q-field">
        <div className="lab">
          <div className="t">
            {field === "title" ? t("textGeneration.whoWrites") : t("sourceControl.whoWrites")}
          </div>
        </div>
        <div className="ctl">
          {modeMixed ? <MixedLabel /> : null}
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
      {usingAgent.length > 0 ? (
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
      {usingAgent.length > 0 ? <OutdatedNote computers={[]} unused={notUsing(usingAgent)} /> : null}
      {agentChosen && agentPending ? (
        <p className="q-field-note" role="status">
          {t("sourceControl.agentChecking", { agent: HARNESS_LABELS[agentChosen] })}
        </p>
      ) : null}
      {agentChosen && withoutAgent.length > 0 ? (
        <p className="q-field-note" role="status">
          {t("sourceControl.agentMissing", {
            computers: formatList(withoutAgent.map((computer) => computer.name)),
            agent: HARNESS_LABELS[agentChosen],
            count: withoutAgent.length,
          })}
        </p>
      ) : null}
      {agentChosen && agentUnread.length > 0 ? (
        <p className="q-field-note" role="status">
          {t("sourceControl.agentUnread", {
            computers: formatList(agentUnread.map((computer) => computer.name)),
            agent: HARNESS_LABELS[agentChosen],
            count: agentUnread.length,
          })}
        </p>
      ) : null}
      {onGenerator.length > 0 ? (
        <>
          {onGenerator.length > 1 ? (
            <p className="q-field-note">{t("sourceControl.pickGenerator")}</p>
          ) : null}
          {onGenerator.map((computer) => (
            <GeneratorPick
              key={computer.key}
              computer={computer}
              field={field}
              generators={(facts[computer.key] ?? PENDING).generators}
              pick={pickOf(computer)}
              onPick={(next) =>
                setPicks({ ...picks, [computer.key]: { ...picks[computer.key], ...next } })
              }
            />
          ))}
          {unpicked.length > 0 && edited ? (
            <p className="q-field-note" role="status">
              {t("sourceControl.pickBeforeSave", {
                computers: formatList(unpicked.map((computer) => computer.name)),
              })}
            </p>
          ) : null}
        </>
      ) : null}
      {withInstructions && usingInstructions.length > 0 ? (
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
      {withInstructions && usingInstructions.length > 0 ? (
        <OutdatedNote computers={[]} unused={notUsing(usingInstructions)} />
      ) : null}
      <div className="q-savebar">
        <span className="note" role="status">
          {reachesNone ? t("sourceControl.reachesNone") : edited ? t("common:unsavedChanges") : ""}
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
            generatorsPending ||
            agentPending ||
            unpicked.length > 0 ||
            reachesNone ||
            (draft.mode === "text_generator" && !targets.some(generatorReady))
          }
          onClick={save}
        >
          {scoped.saving ? t("common:saving") : t("common:save")}
        </button>
      </div>
    </div>
  );
}

/** One computer's generator and model, under Text generator, with a test for titles. */
function GeneratorPick({
  computer,
  field,
  generators,
  pick,
  onPick,
}: {
  computer: ScopeComputer;
  field: Field;
  generators: ListState<TextGenerator[]>;
  pick: Pick;
  onPick: (next: Partial<Pick>) => void;
}) {
  const { t } = useTranslation("settings");
  const store = textGenerationStoreFor(computer) as TextGenerationStore;
  const testing = store.useTextGeneration((state) =>
    pick.generator_id ? state.testing[pick.generator_id] === true : false,
  );
  const face = (
    <EntityAvatar
      seed={machineSeed(computer.seed)}
      kind="machine"
      label={computer.name}
      size={14}
    />
  );
  if (generators.state === "pending") {
    return (
      <LoadingState label={t("sourceControl.readingSetting")}>
        <SkeletonFields rows={1} />
      </LoadingState>
    );
  }
  if (generators.state === "failed") {
    return (
      <p className="q-field-note q-scope-pick-note">
        {face}
        <span>{t("sourceControl.generatorsUnread", { computer: computer.name })}</span>
      </p>
    );
  }
  if (generators.items.length === 0) {
    return (
      <p className="q-field-note q-scope-pick-note">
        {face}
        <span>{t("sourceControl.noGeneratorOn", { computer: computer.name })}</span>
      </p>
    );
  }
  const generator = generators.items.find((entry) => entry.id === pick.generator_id);
  const model = pick.model ?? generator?.model ?? "";
  return (
    <TextGenerationStoreProvider store={store}>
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
            options={generators.items.map((entry) => ({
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
          {field === "title" ? (
            // Tries the drafted model through this computer's own generator.
            <button
              type="button"
              className="q-btn secondary"
              disabled={!pick.generator_id || testing || !model.trim()}
              onClick={() => {
                if (pick.generator_id) void store.testTextGenerator(pick.generator_id, model);
              }}
            >
              {testing ? t("textGeneration.testing") : t("textGeneration.test")}
            </button>
          ) : null}
        </div>
      </div>
      {field === "title" && pick.generator_id ? (
        <div className="q-field" style={{ alignItems: "flex-start" }}>
          <div className="lab" />
          <div className="ctl" style={{ display: "block" }}>
            <TestResult generatorId={pick.generator_id} />
          </div>
        </div>
      ) : null}
    </TextGenerationStoreProvider>
  );
}
