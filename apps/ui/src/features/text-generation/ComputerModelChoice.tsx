import { useEffect, useState, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { SwapLabel } from "@/components/common/SwapLabel";
import { HeldGroup, LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import { useHarnessStoreOf } from "@/features/harnesses/harnessStore";
import { type ScopedResource, useComputerSetting } from "@/features/settingsScope/resource";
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
import { HARNESS_LABELS } from "@/lib/entities";
import { clientFor } from "@/lib/store/appStore";
import { ModePicker, TestResult, TextGenerationStoreProvider } from "./TextGenerationSettings";
import {
  installedTitleAgents,
  textGenerationStoreOf,
  useTextGenerationStoreOf,
} from "./textGenerationStore";

/**
 * A computer's title and commit-message models (ADR-159), each computer's
 * own: Settings shows one section per computer, read and written through that
 * computer's own client, never edited together.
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
type Setting = TextGenerationSettings[Field];
/** What was changed here, field by field; a field left out is the computer's own. */
type Draft = Partial<{
  mode: TitleModelMode;
  harness: HarnessKind | null;
  instructions: string | null;
  generator_id: TextGeneratorId | null;
  model: string | null;
}>;

const FOLLOW_THREAD = "thread";

/** How one of the computer's lists stands: still on its way, failed, or read. */
type ListState<T> = { state: "pending" } | { state: "failed" } | { state: "read"; items: T };

/**
 * The computer's installed agents and its generators, read through its own
 * stores. A list counts only when its latest read, through this computer's
 * current client, succeeded: one on its way is pending, a failed one is
 * failed, never the rows an earlier read left.
 */
function useComputerLists(computer: ScopeComputer): {
  agents: ListState<HarnessKind[]>;
  generators: ListState<TextGenerator[]>;
} {
  const harness = useHarnessStoreOf(computer.key);
  const textGen = useTextGenerationStoreOf(computer.key);
  useEffect(() => {
    const client = clientFor(computer.key);
    const harnesses = harness.getHarnessState();
    // A list that failed is asked again when the section opens.
    if (
      !harnesses.loading &&
      (!harnesses.loaded || harnesses.error || harnesses.source !== client)
    ) {
      void harness.loadHarnessVersions();
    }
    const generators = textGen.getTextGenerationState();
    if (
      !generators.loading &&
      (!generators.loaded || generators.error || generators.source !== client)
    ) {
      void textGen.loadTextGenerators();
    }
  }, [computer.key, harness, textGen]);
  const snapshot = useSyncExternalStore(
    (listener) => {
      const stops = [
        harness.subscribeHarnesses(listener),
        textGen.subscribeTextGeneration(listener),
      ];
      return () => {
        for (const stop of stops) stop();
      };
    },
    () => {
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
      return JSON.stringify({ agents, generators: listed });
    },
  );
  return JSON.parse(snapshot) as {
    agents: ListState<HarnessKind[]>;
    generators: ListState<TextGenerator[]>;
  };
}

/**
 * Who writes one computer's titles or commit messages: off, a coding agent
 * (one of its own installed ones, or the thread's), or one of its own text
 * generators with a model, and for messages any instructions. Saving sends
 * only what was changed here, on top of what the computer stores at that
 * moment; Text generator is saved with its generator in one request, and
 * leaving it clears the generator and model on this computer.
 */
/** What a new computer does, drawn until this one has answered. */
const NEW_CHOICE: TextGenerationSettings = {
  title: { mode: "coding_agent", harness: null, generator_id: null, model: null },
  source_control: {
    mode: "coding_agent",
    harness: null,
    generator_id: null,
    model: null,
    instructions: null,
  },
};

export function ComputerModelChoice({
  computer,
  field,
  heading,
  hint,
}: {
  computer: ScopeComputer;
  field: Field;
  heading: string;
  hint: string;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const setting = useComputerSetting(textGenerationSettingsResource, computer);
  const lists = useComputerLists(computer);
  const [draft, setDraft] = useState<Draft>({});
  const value = setting.value ?? NEW_CHOICE;

  if (!setting.value && !setting.waiting) {
    if (!setting.error) return null;
    // Its read failed: the section stays, with why and a way to ask again.
    return (
      <div className="q-group">
        <h2>{heading}</h2>
        <p className="desc">{hint}</p>
        <div className="q-empty">
          <p className="m-0">{t("scope.unreadable", { computers: computer.name, count: 1 })}</p>
          <p className="m-0 q-faint">{errorWords(setting.error).message}</p>
          <button
            type="button"
            className="q-btn secondary"
            style={{ marginTop: 12 }}
            onClick={setting.reload}
          >
            {t("common:tryAgain")}
          </button>
        </div>
      </div>
    );
  }
  const held = setting.value === null;

  const saved = value[field];
  const generators = lists.generators.state === "read" ? lists.generators.items : null;
  // What the form shows: an edit, else what the computer stores (a stored
  // generator that is no longer listed shows as none picked).
  const storedGenerator =
    saved.generator_id && (generators ?? []).some((entry) => entry.id === saved.generator_id)
      ? saved.generator_id
      : null;
  const shown = {
    mode: draft.mode ?? saved.mode,
    harness: draft.harness !== undefined ? draft.harness : saved.harness,
    instructions:
      draft.instructions !== undefined
        ? draft.instructions
        : ((saved as { instructions?: string | null }).instructions ?? null),
    generator_id: draft.generator_id !== undefined ? draft.generator_id : storedGenerator,
    model: draft.model !== undefined ? draft.model : (saved.model ?? null),
  };

  /**
   * What this computer stores after a save: only the fields edited here,
   * merged into `mine` (what it stores now, freshly read); every other field
   * stays as it stores it. `null` when nothing would change.
   */
  const nextFor = (mine: Setting): Setting | null => {
    const next: Setting = { ...mine };
    if (draft.mode !== undefined) next.mode = draft.mode;
    if (draft.instructions !== undefined && "instructions" in next) {
      (next as { instructions: string | null }).instructions = draft.instructions;
    }
    // A mode's own fields are taken only when the save ends in that mode: a
    // generator picked and then left for Coding agent (or an agent picked and
    // then left for Text generator) is a draft the person abandoned.
    if (next.mode === "coding_agent" && draft.harness !== undefined) next.harness = draft.harness;
    if (next.mode === "text_generator") {
      if (draft.generator_id !== undefined) next.generator_id = draft.generator_id;
      if (draft.model !== undefined) next.model = draft.model?.trim() ? draft.model.trim() : null;
    }
    if (mine.mode === "text_generator" && next.mode !== "text_generator") {
      // Leaving Text generator: a generator kept under another mode would turn
      // this choice off when that generator is removed.
      next.generator_id = null;
      next.model = null;
    }
    if (field === "title" && mine.mode === "coding_agent" && next.mode !== "coding_agent") {
      // Leaving Coding agent: titles keep no agent (as the title form always did).
      next.harness = null;
    }
    return JSON.stringify(next) === JSON.stringify(mine) ? null : next;
  };
  const changes = nextFor(saved) !== null;
  // Entering Text generator, or changing its generator, needs one picked from
  // this computer's own list (with a model when that generator names none);
  // a computer already on its generator keeps it, whatever its list says.
  const picked = generators?.find((entry) => entry.id === draft.generator_id);
  const needsPick =
    shown.mode === "text_generator" &&
    (saved.mode !== "text_generator" || draft.generator_id !== undefined);
  const blocked =
    needsPick &&
    (picked === undefined ||
      (picked.model.trim() === "" &&
        !(draft.model !== undefined ? draft.model : saved.model)?.trim()));

  const save = () => {
    const sent = { ...draft };
    void setting
      .save((current) => {
        const next = nextFor(current[field]);
        return next ? ({ [field]: next } as Partial<TextGenerationSettings>) : null;
      })
      .then((stored) => {
        // Refused: every edit stays, so Save tries again and Reset drops them.
        if (!stored) return;
        setDraft((now) => {
          const rest = { ...now };
          for (const key of Object.keys(sent) as (keyof Draft)[]) {
            if (rest[key] === sent[key]) delete rest[key];
          }
          return rest;
        });
      });
  };

  // The agents this computer has confirmed, and the one it stores if it is
  // no longer among them (shown as it is, so the choice reads true).
  const agents = lists.agents.state === "read" ? lists.agents.items : [];
  const agentOptions = [
    {
      value: FOLLOW_THREAD,
      label: t("sourceControl.followThread"),
      hint: t("sourceControl.followThreadHint"),
    },
    ...agents.map((agent) => ({ value: agent, label: HARNESS_LABELS[agent] })),
    // The one it stores but no longer has: shown for what it is, not offered.
    ...(shown.harness && !agents.includes(shown.harness)
      ? [
          {
            value: shown.harness,
            label: HARNESS_LABELS[shown.harness],
            hint: t("sourceControl.agentNotInstalled", { computer: computer.name }),
            disabled: true,
          },
        ]
      : []),
  ];

  // Save sits with the last field: beside the choice while that is the card's
  // only row, in the card's last row once the mode has fields of its own.
  const alone = shown.mode === "off";
  const actions = (
    <>
      <button
        type="button"
        className="q-btn ghost"
        disabled={Object.keys(draft).length === 0}
        onClick={() => setDraft({})}
      >
        {t("common:reset")}
      </button>
      <button
        type="button"
        className="q-btn primary"
        disabled={!changes || blocked || setting.saving}
        onClick={save}
      >
        <SwapLabel labels={[t("common:save"), t("common:saving")]} on={setting.saving} />
      </button>
    </>
  );

  return (
    <HeldGroup waiting={held} label={t("sourceControl.readingSetting")}>
      <h2>{heading}</h2>
      <p className="desc">{hint}</p>
      {setting.error && !setting.loading ? (
        // The latest read failed: what shows is the last one read.
        <div className="q-banner err mb-3" role="alert">
          <p className="m-0">{t("scope.unreadable", { computers: computer.name, count: 1 })}</p>
          <p className="m-0 q-faint">{errorWords(setting.error).message}</p>
          <button type="button" className="q-btn secondary mt-2" onClick={setting.reload}>
            {t("common:tryAgain")}
          </button>
        </div>
      ) : null}
      <div className="q-field">
        <div className="lab">
          <div className="t">
            {field === "title" ? t("textGeneration.whoWrites") : t("sourceControl.whoWrites")}
          </div>
          {alone ? (
            <div className="s" role="status">
              {changes ? t("common:unsavedChanges") : ""}
            </div>
          ) : null}
        </div>
        <div className="ctl">
          {field === "source_control" ? (
            <SourceModePicker
              value={shown.mode}
              onChange={(mode) => setDraft({ ...draft, mode })}
            />
          ) : (
            <ModePicker value={shown.mode} onChange={(mode) => setDraft({ ...draft, mode })} />
          )}
          {alone ? <div className="q-ctl-acts">{actions}</div> : null}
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
            <ChipSelect<string>
              label={
                field === "title"
                  ? t("textGeneration.codingAgentLabel")
                  : t("sourceControl.codingAgentLabel")
              }
              value={shown.harness ?? FOLLOW_THREAD}
              options={agentOptions}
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
      {shown.mode === "coding_agent" && lists.agents.state === "failed" ? (
        <p className="q-field-note" role="status">
          {t("sourceControl.agentsUnread", { computer: computer.name })}
        </p>
      ) : null}
      {shown.mode === "text_generator" ? (
        <GeneratorPick
          computer={computer}
          field={field}
          generators={lists.generators}
          pick={{ generator_id: shown.generator_id, model: shown.model }}
          onPick={(next) => setDraft({ ...draft, ...next })}
        />
      ) : null}
      {field === "source_control" && shown.mode !== "off" ? (
        <label className="q-field q-field-block">
          <span className="t">{t("sourceControl.instructions")}</span>
          <span className="s">{t("sourceControl.instructionsHint")}</span>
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
      {alone ? null : (
        <div className="q-savebar">
          <span className="note" role="status">
            {changes ? t("common:unsavedChanges") : ""}
          </span>
          {actions}
        </div>
      )}
    </HeldGroup>
  );
}

/** The computer's generator and model under Text generator, with a test for titles. */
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
  pick: { generator_id: TextGeneratorId | null; model: string | null };
  onPick: (next: Draft) => void;
}) {
  const { t } = useTranslation("settings");
  const store = useTextGenerationStoreOf(computer.key);
  const testing = store.useTextGeneration((state) =>
    pick.generator_id ? state.testing[pick.generator_id] === true : false,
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
      <p className="q-field-note">
        {t("sourceControl.generatorsUnread", { computer: computer.name })}
      </p>
    );
  }
  if (generators.items.length === 0) {
    return (
      <p className="q-field-note">
        {t("sourceControl.noGeneratorOn", { computer: computer.name })}
      </p>
    );
  }
  const generator = generators.items.find((entry) => entry.id === pick.generator_id);
  const model = pick.model ?? generator?.model ?? "";
  return (
    <TextGenerationStoreProvider store={store}>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("sourceControl.generatorOn", { computer: computer.name })}</div>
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
              <SwapLabel
                labels={[t("textGeneration.test"), t("textGeneration.testing")]}
                on={testing}
              />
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
