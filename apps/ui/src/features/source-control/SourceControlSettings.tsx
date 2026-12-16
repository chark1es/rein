import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { LinearSettings } from "@/features/issues/LinearSettings";
import { useComputerSetting } from "@/features/settingsScope/resource";
import { EachComputer, type SettingsComputer } from "@/features/settingsScope/ScopedPage";
import {
  SharedModelChoice,
  textGenerationSettingsResource,
} from "@/features/text-generation/SharedModelChoice";
import {
  TextGenerationScope,
  useTextGenerationStore,
} from "@/features/text-generation/TextGenerationSettings";
import type { SourceControlModelMode, SourceControlModelSetting } from "@/gen";
import { HARNESS_LABELS } from "@/lib/entities";
import { i18n } from "@/lib/i18n";

const MODES: SourceControlModelMode[] = ["off", "coding_agent", "text_generator"];

/** A radiogroup, matching the title-model picker. */
export function SourceModePicker({
  value,
  onChange,
}: {
  value: SourceControlModelMode;
  onChange: (next: SourceControlModelMode) => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  return (
    <SegmentedControl
      className="phone:w-full"
      aria-label={t("sourceControl.modeLabel")}
      value={value}
      onValueChange={(next) => {
        if (next) onChange(next as SourceControlModelMode);
      }}
    >
      {MODES.map((mode) => (
        <SegmentedControlItem key={mode} value={mode} className="phone:min-w-0 phone:flex-1">
          {t(`sourceControl.modes.${mode}`)}
        </SegmentedControlItem>
      ))}
    </SegmentedControl>
  );
}

/** The one-line description under the picker. */
export function sourceControlSummary(setting: SourceControlModelSetting): string {
  const t = i18n.getFixedT(null, "settings", "sourceControl.summary");
  if (setting.mode === "off") return t("off");
  if (setting.mode === "coding_agent") {
    if (setting.harness === "claude_code") return t("claudeCode");
    if (setting.harness === "codex") return t("codex");
    return setting.harness
      ? t("otherHarness", { harness: HARNESS_LABELS[setting.harness] })
      : t("followThread");
  }
  return setting.model ? t("generatorModel", { model: setting.model }) : t("generator");
}

/**
 * Settings → Source control: the model that writes commit messages and pull
 * request text, with optional custom instructions.
 *
 * Off starts nothing: Generate leaves the field empty and no model runs.
 */
export function SourceControlSettings() {
  const { t } = useTranslation(["settings", "common"]);
  return (
    <div className="q-form">
      <h1>{t("sourceControl.title")}</h1>
      <p className="lead">{t("sourceControl.lead")}</p>
      {/* Who writes and the instructions are the same choice everywhere;
          a generator and the Linear link are each computer's own (ADR-159). */}
      <SharedModelChoice
        field="source_control"
        heading={t("sourceControl.messages")}
        hint={t("sourceControl.whoWritesHint")}
      />
      <EachComputer>
        {(part) => (
          <TextGenerationScope part={part}>
            <ComputerSourceControl part={part} />
          </TextGenerationScope>
        )}
      </EachComputer>
    </div>
  );
}

/** One computer's generator for messages, when it uses one, and its Linear link. */
function ComputerSourceControl({ part }: { part: SettingsComputer }) {
  const { t } = useTranslation(["settings", "common"]);
  const textGen = useTextGenerationStore();
  // The section exists only while its computer is online.
  useEffect(() => {
    void textGen.loadTextGenerators();
  }, [textGen]);
  const generators = textGen.useTextGeneration((state) => state.generators);
  const { value, saving, save } = useComputerSetting(textGenerationSettingsResource, part.computer);
  const setting = value?.source_control ?? null;
  const [draft, setDraft] = useState<{ generator_id?: string | null; model?: string | null }>({});
  const generatorId = draft.generator_id !== undefined ? draft.generator_id : setting?.generator_id;
  const model = draft.model !== undefined ? draft.model : (setting?.model ?? null);
  const generator = generators.find((candidate) => candidate.id === generatorId);
  const edited = Object.keys(draft).length > 0;
  return (
    <>
      {setting?.mode === "text_generator" ? (
        <div className="q-group">
          <h2>{t("sourceControl.modes.text_generator")}</h2>
          <p className="desc">
            {sourceControlSummary({ ...setting, generator_id: generatorId ?? null, model })}
          </p>
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("sourceControl.modes.text_generator")}</div>
              <div className="s">{t("sourceControl.generatorHint")}</div>
            </div>
            <div className="ctl">
              <ChipSelect
                label={t("sourceControl.modes.text_generator")}
                value={generatorId ?? ""}
                options={generators.map((candidate) => ({
                  value: candidate.id,
                  label: candidate.name,
                  hint: candidate.model,
                }))}
                onChange={(id) => setDraft({ ...draft, generator_id: id })}
              />
            </div>
          </div>
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("sourceControl.model")}</div>
              <div className="s">{t("sourceControl.modelHint")}</div>
            </div>
            <div className="ctl">
              <input
                className="q-input q-mono"
                aria-label={t("sourceControl.modelLabel")}
                placeholder={generator?.model ?? t("sourceControl.modelPlaceholder")}
                value={model ?? ""}
                onChange={(event) => setDraft({ ...draft, model: event.target.value || null })}
              />
            </div>
          </div>
          {generators.length === 0 ? (
            <p className="q-faint">{t("sourceControl.noGenerator")}</p>
          ) : null}
          <div className="q-savebar">
            <span className="note" role="status">
              {edited ? t("common:unsavedChanges") : ""}
            </span>
            <button
              type="button"
              className="q-btn primary"
              disabled={!edited || saving || !generatorId}
              onClick={() =>
                void save((current) => ({
                  source_control: { ...current.source_control, ...draft },
                })).then(() => setDraft({}))
              }
            >
              {saving ? t("common:saving") : t("common:save")}
            </button>
          </div>
        </div>
      ) : null}
      <LinearSettings
        request={(body) => part.client.request(body)}
        machine={part.computer.front ? null : part.computer.key}
      />
    </>
  );
}
