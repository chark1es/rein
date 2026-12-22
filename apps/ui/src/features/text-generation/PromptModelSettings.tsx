import { useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { realModels } from "@/features/models/modelChoice";
import { useModels } from "@/features/models/modelStore";
import { HARNESS_LABELS } from "@/lib/entities";
import { navigate, useApp } from "@/lib/store/appStore";
import {
  type PromptModel,
  readPromptInstructions,
  readPromptModel,
  savePromptInstructions,
  savePromptModel,
} from "./promptModel";
import { loadTextGenerators, useTextGeneration } from "./textGenerationStore";

export function PromptModelSettings() {
  const { t } = useTranslation(["settings", "sidebar"]);
  const machine = useApp((state) => state.focus);
  const online = useApp((state) => state.connection.status === "online");
  const catalogs = useModels((state) => state.catalogs);
  const modelsReady = useModels((state) => state.loaded && !state.error);
  const generatorsReady = useTextGeneration(
    (state) => state.loaded && !state.loading && !state.error,
  );
  const generators = useTextGeneration((state) => state.generators);
  const [saved, setSaved] = useState(() => readPromptModel(machine));
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    setSaved(readPromptModel(machine));
    setFailed(false);
    if (online) void loadTextGenerators();
  }, [machine, online]);

  const choices: { label: string; hint?: string; model: PromptModel | null }[] = [
    { label: t("chat.currentModel"), model: null },
  ];
  for (const catalog of Object.values(catalogs)) {
    if (!catalog || (catalog.harness !== "claude_code" && catalog.source.kind !== "proxy")) {
      continue;
    }
    for (const model of realModels(catalog.models)) {
      choices.push({
        label: model.display_name || model.id,
        hint: HARNESS_LABELS[catalog.harness],
        model: { harness: catalog.harness, model: model.id },
      });
    }
  }
  for (const generator of generators) {
    choices.push({
      label: generator.model,
      hint: generator.name,
      model: { generator_id: generator.id, model: generator.model },
    });
  }

  const options = choices.map((choice) => ({ ...choice, value: JSON.stringify(choice.model) }));
  const selection = JSON.stringify(saved);
  const available = options.some((option) => option.value === selection);
  const missing =
    online && saved && !available && ("generator_id" in saved ? generatorsReady : modelsReady);

  return (
    <div className="q-group">
      <h2>{t("chat.enhance")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("chat.promptModel")}</div>
          <div className="s">{t("chat.enhanceHint")}</div>
          {missing && (
            <div className="s q-danger" role="status">
              {t("chat.modelMissing")}
            </div>
          )}
          {failed && (
            <div className="s q-danger" role="alert">
              {t("chat.modelSaveFailed")}
            </div>
          )}
        </div>
        <div className="ctl">
          <ChipSelect
            label={t("chat.promptModel")}
            value={available ? selection : ""}
            placeholder={saved?.model ?? t("chat.currentModel")}
            options={options}
            onChange={(value) => {
              const model = options.find((option) => option.value === value)?.model;
              if (model === undefined) return;
              try {
                savePromptModel(machine, model);
                setSaved(model);
                setFailed(false);
              } catch {
                setFailed(true);
              }
            }}
          />
          {choices.length === 1 && (
            <button
              type="button"
              className="q-btn secondary"
              onClick={() =>
                navigate({ kind: "placeholder", surface: "settings", path: "/settings/providers" })
              }
            >
              {t("sidebar:settingsNav.sections.providers")}
            </button>
          )}
        </div>
      </div>
      <PromptInstructions key={machine} machine={machine} />
    </div>
  );
}

function PromptInstructions({ machine }: { machine: string | null }) {
  const { t } = useTranslation(["settings", "sidebar"]);
  const defaultPrompt = t("chat.defaultPrompt");
  const [custom, setCustom] = useState(() => readPromptInstructions(machine));
  const [failed, setFailed] = useState(false);
  const inputId = useId();
  const hintId = useId();

  const duplicate = (custom?.split(`\${userinput}`).length ?? 0) > 2;

  function update(value: string) {
    const next = value === defaultPrompt ? null : value;
    setCustom(next);
    try {
      savePromptInstructions(machine, next ?? "");
      setFailed(false);
    } catch {
      setFailed(true);
    }
  }

  return (
    <div className="q-field q-field-block">
      <div className="q-block-head">
        <div className="lab">
          <label className="t" htmlFor={inputId}>
            {t("chat.promptInstructions")}
          </label>
          <div className="s" id={hintId}>
            {t("chat.promptInstructionsHint")}
          </div>
        </div>
        <button
          type="button"
          className="q-btn secondary"
          disabled={custom === null && !failed}
          onClick={() => update(defaultPrompt)}
        >
          {t("chat.restorePrompt")}
        </button>
      </div>
      <textarea
        id={inputId}
        className="q-input"
        aria-describedby={hintId}
        aria-invalid={duplicate}
        rows={5}
        maxLength={4000}
        value={custom ?? defaultPrompt}
        onChange={(event) => update(event.target.value)}
        onBlur={() => {
          if (!custom?.trim()) setCustom(null);
        }}
      />
      {duplicate && (
        <p className="q-field-error mt-2 mb-0" role="alert">
          {t("chat.duplicatePromptInput")}
        </p>
      )}
      {failed && (
        <p className="q-field-error mt-2 mb-0" role="alert">
          {t("chat.promptSaveFailed")}
        </p>
      )}
    </div>
  );
}
