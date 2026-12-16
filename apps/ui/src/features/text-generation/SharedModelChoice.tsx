import { useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { LoadingState, Skeleton, SkeletonFields } from "@/components/ui/skeleton";
import { frontHarnessStore } from "@/features/harnesses/harnessStore";
import {
  type ScopedResource,
  type ScopedSettings,
  useScopedSettings,
} from "@/features/settingsScope/resource";
import { MixedLabel, OutdatedNote } from "@/features/settingsScope/ScopedControls";
import { SourceModePicker } from "@/features/source-control/SourceControlSettings";
import type { HarnessKind, TextGenerationSettings, TitleModelMode } from "@/gen";
import { HARNESS_LABELS } from "@/lib/entities";
import { getState } from "@/lib/store/appStore";
import { ModePicker } from "./TextGenerationSettings";
import { frontTextGenerationStore, installedTitleAgents } from "./textGenerationStore";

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

const FOLLOW_THREAD = "thread";

/**
 * Who writes titles or commit messages, and with which instructions, on every
 * computer in scope, Mixed where they differ. Saving sends only the fields
 * changed here, each merged into that computer's own setting.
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
      key={scoped.writable.map((computer) => computer.key).join("\u0000")}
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
  const harnessRows = frontHarnessStore.useHarnesses((state) => state.rows);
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
  const agents = installedTitleAgents(harnessRows);
  const edited = Object.keys(draft).length > 0;
  const save = () =>
    void scoped
      .save(
        (current) =>
          ({ [field]: { ...current[field], ...draft } }) as Partial<TextGenerationSettings>,
      )
      .then(() => setDraft({}));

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
          {field === "source_control" ? (
            <SourceModePicker
              value={shown.mode}
              onChange={(mode) => setDraft({ ...draft, mode })}
            />
          ) : (
            <ModePicker value={shown.mode} onChange={(mode) => setDraft({ ...draft, mode })} />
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
                ...agents.map((agent) => ({
                  value: agent.harness,
                  label: HARNESS_LABELS[agent.harness],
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
          onClick={() => setDraft({})}
        >
          {t("common:reset")}
        </button>
        <button
          type="button"
          className="q-btn primary"
          disabled={!edited || scoped.saving}
          onClick={save}
        >
          {scoped.saving ? t("common:saving") : t("common:save")}
        </button>
      </div>
    </div>
  );
}
