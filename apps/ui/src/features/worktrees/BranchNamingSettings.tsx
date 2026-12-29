import { useState } from "react";
import { useTranslation } from "react-i18next";
import { type ChipOption, ChipSelect } from "@/components/common/ChipSelect";
import { SwapLabel } from "@/components/common/SwapLabel";
import {
  type FieldSpec,
  type ScopedSettings,
  useScopedSettings,
} from "@/features/settingsScope/resource";
import { MixedLabel, OutdatedNote } from "@/features/settingsScope/ScopedControls";
import type { BranchPrefixStyle, WorktreeSettings } from "@/gen";
import { worktreeSettingsResource } from "./worktreeStore";

/** The daemon's limit on the instructions, in characters. */
const MAX_INSTRUCTIONS = 1_000;

const NAMING_FIELD: FieldSpec<WorktreeSettings> = {
  // A daemon from before ADR-280 leaves it out, and is named beside the field.
  present: (value) => value.naming !== undefined,
};

// Semantic names replace the prefix, so only the style follows its lock.
// Naming instructions remain editable on those same computers.
const STYLE_FIELD: FieldSpec<WorktreeSettings> = {
  ...NAMING_FIELD,
  policyKey: "worktrees.branchPrefix",
};

/**
 * How generated branch names go beyond the fixed prefix (ADR-280): a prefix
 * for the kind of work, and the person's own rules, which ask a model.
 */
export function BranchNamingSettings() {
  const scoped = useScopedSettings(worktreeSettingsResource, NAMING_FIELD);
  if (scoped.targets.length === 0) return null;
  // A draft belongs to the computers it was typed for: another scope starts afresh.
  return (
    <BranchNamingForm
      key={scoped.targets.map((computer) => computer.key).join("\u0000")}
      scoped={scoped}
    />
  );
}

function BranchNamingForm({ scoped }: { scoped: ScopedSettings<WorktreeSettings> }) {
  const { t } = useTranslation(["settings", "common"]);
  const naming = scoped.value?.naming;
  const styles = useScopedSettings(worktreeSettingsResource, STYLE_FIELD);
  const styleMixed = styles.mixed((value) => value.naming?.style);
  const rulesMixed = scoped.mixed((value) => value.naming?.instructions ?? "");
  const saved = naming?.instructions ?? "";
  // `null` until typed in: a refused save keeps what was typed to try again.
  const [draft, setDraft] = useState<string | null>(null);
  const shown = draft ?? (rulesMixed ? "" : saved);
  const dirty = draft !== null && (rulesMixed || draft.trim() !== saved);
  const disabled = !naming || scoped.saving;
  const options: ChipOption<BranchPrefixStyle>[] = [
    { value: "fixed", label: t("worktrees.naming.fixed") },
    { value: "semantic", label: t("worktrees.naming.semantic") },
  ];

  const saveRules = () => {
    if (draft === null) return;
    const sent = draft;
    const instructions = sent.trim();
    void scoped
      .save((current) => ({
        naming: {
          style: current.naming?.style ?? "fixed",
          ...(instructions ? { instructions } : {}),
        },
      }))
      .then((stored) => {
        if (stored) setDraft((now) => (now === sent ? null : now));
      });
  };

  return (
    <div className="q-group">
      <OutdatedNote computers={scoped.skipped} readOnly={styles.readOnly} />
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("worktrees.naming.style")}</div>
          <div className="s">{t("worktrees.naming.styleHint")}</div>
        </div>
        <div className="ctl">
          {styleMixed ? <MixedLabel /> : null}
          <ChipSelect<BranchPrefixStyle>
            block
            label={t("worktrees.naming.style")}
            value={styleMixed ? "" : (styles.value?.naming?.style ?? "")}
            options={options}
            disabled={!styles.canEdit || !styles.value?.naming || styles.saving}
            onChange={(style) =>
              void styles.save((current) => ({ naming: { ...current.naming, style } }))
            }
          />
        </div>
      </div>
      <label className="q-field q-field-block">
        <span className="t">{t("worktrees.naming.instructions")}</span>
        <span className="s">
          {t("worktrees.naming.instructionsHint")}{" "}
          <span className="q-faint" role="status">
            {dirty ? t("common:unsavedChanges") : ""}
          </span>
        </span>
        {rulesMixed && draft === null ? <MixedLabel /> : null}
        <textarea
          className="q-input"
          rows={3}
          maxLength={MAX_INSTRUCTIONS}
          value={shown}
          disabled={disabled}
          placeholder={rulesMixed ? "" : t("worktrees.naming.instructionsPlaceholder")}
          onChange={(event) => setDraft(event.target.value)}
        />
      </label>
      {scoped.error ? (
        <div className="s q-danger" role="alert">
          {scoped.error.message}
        </div>
      ) : null}
      {/* Always there: the first letter typed must not push what is below. */}
      <div className="flex justify-end">
        <button
          type="button"
          className="q-btn primary"
          disabled={disabled || !dirty}
          aria-label={t("worktrees.naming.saveInstructions")}
          onClick={saveRules}
        >
          <SwapLabel labels={[t("common:save"), t("common:saving")]} on={scoped.saving} />
        </button>
      </div>
    </div>
  );
}
