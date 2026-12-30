import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { SwapLabel } from "@/components/common/SwapLabel";
import { ShortcutCaps } from "@/components/ui/kbd";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { HeldGroup } from "@/components/ui/skeleton";
import { LocalSpeechGroup } from "@/features/localSpeech/LocalSpeechGroup";
import { pickedSpeechModel, useLocalSpeech } from "@/features/localSpeech/store";
import {
  useTextGeneration,
  useTextGenerationData,
} from "@/features/text-generation/textGenerationStore";
import type { DictationSettings, TextGeneratorId } from "@/gen";
import { useApp } from "@/lib/store/appStore";

import { useDictationChoice } from "./DictationButton";
import { saveHostDictation, useHostDictation, useHostDictationData } from "./dictationStore";
import { type DictationPreference, setDictationPreference, useDictationPreference } from "./engine";
import { ReadAloudSettings } from "./ReadAloudSettings";
import { WordsSettings } from "./WordsSettings";

const PREFERENCES: DictationPreference[] = ["auto", "browser", "host", "off"];
const NONE = "" as TextGeneratorId;

function DeviceGroup() {
  const { t } = useTranslation(["settings", "common"]);
  const preference = useDictationPreference();
  const choice = useDictationChoice();
  const generators = useTextGeneration((state) => state.generators);
  const host = useHostDictation((state) => state.settings);
  const generator = generators.find((entry) => entry.id === host?.generator_id);
  const localModel = useLocalSpeech(pickedSpeechModel)?.name;
  const status = choice.engine
    ? choice.engine === "browser"
      ? t("voice.status.browser")
      : localModel
        ? t("localSpeech.status", { model: localModel })
        : t("voice.status.host", { generator: generator?.name ?? host?.model ?? "" })
    : localModel && choice.reason === "hostNotSetUp"
      ? t("localSpeech.statusMissing", { model: localModel })
      : t(`voice.status.${choice.reason}`);
  return (
    <div className="q-group">
      <h2>{t("voice.deviceGroup")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t" id="voice-engine-label">
            {t("voice.engine")}
          </div>
          <div className="s" role="status">
            {status}
          </div>
        </div>
        <div className="ctl">
          <SegmentedControl
            className="phone:w-full"
            aria-labelledby="voice-engine-label"
            value={preference}
            onValueChange={(value) => {
              const next = PREFERENCES.find((candidate) => candidate === value);
              if (next) setDictationPreference(next);
            }}
          >
            {PREFERENCES.map((value) => (
              <SegmentedControlItem
                key={value}
                value={value}
                className="phone:min-w-0 phone:flex-auto"
              >
                {t(`voice.engines.${value}`)}
              </SegmentedControlItem>
            ))}
          </SegmentedControl>
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("voice.shortcut")}</div>
          <div className="s">{t("voice.escHint")}</div>
        </div>
        <div className="ctl">
          <ShortcutCaps command="composer.dictate" />
        </div>
      </div>
    </div>
  );
}

/** What a new computer stores, drawn until this one has answered. */
const NOT_SET_UP: DictationSettings = { generator_id: null, model: null, language: null };

function HostForm({ saved, held }: { saved: DictationSettings; held: boolean }) {
  const { t } = useTranslation(["settings", "common"]);
  const [draft, setDraft] = useState(saved);
  // Select the stored array and filter here: a selector that filters returns
  // a new array on every read, and React then re-renders forever.
  const all = useTextGeneration((state) => state.generators);
  const generators = useMemo(
    () => all.filter((entry) => entry.kind === "open_ai_compatible"),
    [all],
  );
  const saving = useHostDictation((state) => state.saving);
  const saveError = useHostDictation((state) => state.saveError);
  useEffect(() => setDraft(saved), [saved]);

  const model = draft.model ?? "";
  const language = draft.language ?? "";
  const changed =
    draft.generator_id !== saved.generator_id ||
    (draft.model ?? "") !== (saved.model ?? "") ||
    (draft.language ?? "") !== (saved.language ?? "");
  const needsModel = draft.generator_id !== null && model.trim().length === 0;

  return (
    <HeldGroup waiting={held} label={t("common:loading")}>
      <h2>{t("voice.hostGroup")}</h2>
      <p className="desc">{t("voice.hostLead")}</p>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("voice.generator")}</div>
          {generators.length === 0 ? (
            <div className="s q-faint">{t("voice.noGenerators")}</div>
          ) : null}
        </div>
        <div className="ctl">
          <ChipSelect<TextGeneratorId>
            label={t("voice.generator")}
            value={draft.generator_id ?? NONE}
            options={[
              { value: NONE, label: t("voice.generatorNone") },
              ...generators.map((entry) => ({
                value: entry.id,
                label: entry.name,
                hint: entry.base_url,
              })),
            ]}
            onChange={(id) => setDraft({ ...draft, generator_id: id === NONE ? null : id })}
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t" id="voice-model-label">
            {t("voice.model")}
          </div>
          <div className="s">{needsModel ? t("voice.needsModel") : t("voice.modelHint")}</div>
        </div>
        <div className="ctl">
          <input
            className="q-input q-mono"
            aria-labelledby="voice-model-label"
            value={model}
            disabled={draft.generator_id === null}
            onChange={(event) => setDraft({ ...draft, model: event.target.value })}
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t" id="voice-language-label">
            {t("voice.language")}
          </div>
          <div className="s">{t("voice.languageHint")}</div>
        </div>
        <div className="ctl">
          <input
            className="q-input q-mono"
            aria-labelledby="voice-language-label"
            value={language}
            maxLength={8}
            disabled={draft.generator_id === null}
            onChange={(event) => setDraft({ ...draft, language: event.target.value })}
          />
        </div>
      </div>
      <div className="q-savebar">
        {saveError ? (
          <span className="note err" role="alert">
            {saveError.message}
            {saveError.hint ? ` ${saveError.hint}` : ""}
          </span>
        ) : (
          <span className="note" role="status">
            {changed ? t("common:unsavedChanges") : ""}
          </span>
        )}
        <button
          type="button"
          className="q-btn ghost"
          disabled={saving || !changed}
          onClick={() => setDraft(saved)}
        >
          {t("common:reset")}
        </button>
        <button
          type="button"
          className="q-btn primary"
          disabled={saving || !changed || needsModel}
          onClick={() => {
            void saveHostDictation({
              generator_id: draft.generator_id,
              model: model.trim() || null,
              language: language.trim() || null,
            });
          }}
        >
          <SwapLabel labels={[t("common:save"), t("common:saving")]} on={saving} />
        </button>
      </div>
    </HeldGroup>
  );
}

function HostGroup() {
  const { t } = useTranslation(["settings", "common"]);
  useTextGenerationData();
  useHostDictationData();
  const online = useApp((state) => state.connection.status === "online");
  const saved = useHostDictation((state) => state.settings);
  const loaded = useHostDictation((state) => state.loaded);
  const error = useHostDictation((state) => state.error);
  if (!online && !saved) {
    return (
      <div className="q-group">
        <h2>{t("voice.hostGroup")}</h2>
        <p className="desc">{t("voice.offline")}</p>
      </div>
    );
  }
  if (error && !saved) {
    return (
      <div className="q-group">
        <h2>{t("voice.hostGroup")}</h2>
        <p className="desc" role="alert">
          {t("voice.loadFailed")} {error.message}
        </p>
      </div>
    );
  }
  const held = !loaded || !saved;
  return <HostForm saved={held ? NOT_SET_UP : saved} held={held} />;
}

/** Settings → Voice: this device's engine, the host's transcription, the words, and reading aloud. */
export function VoiceSettings() {
  const { t } = useTranslation("settings");
  return (
    <div className="q-form">
      <h1>{t("voice.title")}</h1>
      <p className="lead">{t("voice.lead")}</p>
      <DeviceGroup />
      <HostGroup />
      <WordsSettings />
      <ReadAloudSettings />
      {/* Last: whether the computer has models, and how many, is known only when
          it answers. */}
      <LocalSpeechGroup />
    </div>
  );
}
