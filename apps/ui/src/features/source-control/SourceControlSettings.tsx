import { useTranslation } from "react-i18next";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { JiraSettings } from "@/features/issues/JiraSettings";
import { LinearSettings } from "@/features/issues/LinearSettings";
import { EachComputer, type SettingsComputer } from "@/features/settingsScope/ScopedPage";
import { ComputerModelChoice } from "@/features/text-generation/ComputerModelChoice";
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
      className="q-seg-stack"
      aria-label={t("sourceControl.modeLabel")}
      value={value}
      onValueChange={(next) => {
        if (next) onChange(next as SourceControlModelMode);
      }}
    >
      {MODES.map((mode) => (
        <SegmentedControlItem key={mode} value={mode}>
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
      {/* Who writes messages and the tracker links are each computer's own:
          one section per computer (ADR-159). */}
      <EachComputer>{(part) => <ComputerSourceControl part={part} />}</EachComputer>
    </div>
  );
}

/** One computer's message model, and its Linear and Jira links. */
function ComputerSourceControl({ part }: { part: SettingsComputer }) {
  const { t } = useTranslation(["settings", "common"]);
  return (
    <>
      <ComputerModelChoice
        computer={part.computer}
        field="source_control"
        heading={t("sourceControl.messages")}
        hint={t("sourceControl.whoWritesHint")}
      />
      <LinearSettings
        request={(body) => part.client.request(body)}
        machine={part.computer.front ? null : part.computer.key}
        computer={part.computer.name}
      />
      <JiraSettings
        request={(body) => part.client.request(body)}
        machine={part.computer.front ? null : part.computer.key}
        computer={part.computer.name}
      />
    </>
  );
}
