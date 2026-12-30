import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Switch } from "@/components/ui/switch";
import { loadProjects, useProjects } from "@/features/projects/store";
import { useTextGeneration } from "@/features/text-generation/textGenerationStore";
import type { ProtoError, TextGeneratorId, TranscriptCleanup, VoiceWordsView } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { useApp } from "@/lib/store/appStore";

import { setFillersRemoved, useFillersRemoved } from "./fillerWords";
import { formatSpellings, parseSpellings } from "./spellings";
import { readVoiceWords, saveCleanup, saveSpellings, voiceWordsSupported } from "./voiceWords";

const NONE = "" as TextGeneratorId;

/** One of the host's word settings: read when shown, saved as a whole. */
function useWords(host: string, path: string | null) {
  const [view, setView] = useState<VoiceWordsView | null>(null);
  const [error, setError] = useState<ProtoError | null>(null);
  const [saving, setSaving] = useState(false);
  useEffect(() => {
    let live = true;
    setView(null);
    setError(null);
    readVoiceWords({ host, path })
      .then((next) => live && setView(next))
      .catch((failure) => live && setError(toProtoError(failure)));
    return () => {
      live = false;
    };
  }, [host, path]);
  const save = async (send: () => Promise<VoiceWordsView>) => {
    setSaving(true);
    setError(null);
    try {
      setView(await send());
    } catch (failure) {
      setError(toProtoError(failure));
    } finally {
      setSaving(false);
    }
  };
  return { view, error, saving, save };
}

function SaveBar({
  changed,
  saving,
  error,
  onReset,
  onSave,
}: {
  changed: boolean;
  saving: boolean;
  error: ProtoError | null;
  onReset: () => void;
  onSave: () => void;
}) {
  const { t } = useTranslation("common");
  const words = error ? errorWords(error) : null;
  return (
    <div className="q-savebar">
      {words ? (
        <span className="note err" role="alert">
          {words.message}
          {words.hint ? ` ${words.hint}` : ""}
        </span>
      ) : (
        <span className="note" role="status">
          {changed ? t("unsavedChanges") : ""}
        </span>
      )}
      <button type="button" className="q-btn ghost" disabled={saving || !changed} onClick={onReset}>
        {t("reset")}
      </button>
      <button
        type="button"
        className="q-btn primary"
        disabled={saving || !changed}
        onClick={onSave}
      >
        <SwapLabel labels={[t("save"), t("saving")]} on={saving} />
      </button>
    </div>
  );
}

/** One project's spellings, a line each. Remounted for another project. */
function SpellingsForm({ host, path }: { host: string; path: string }) {
  const { t } = useTranslation("settings");
  const { view, error, saving, save } = useWords(host, path);
  const saved = view ? formatSpellings(view.spellings) : "";
  const [draft, setDraft] = useState("");
  useEffect(() => setDraft(saved), [saved]);
  return (
    <>
      <div className="q-field q-field-block">
        <div className="lab">
          <div className="t" id="voice-spellings-label">
            {t("voice.words.spellings")}
          </div>
          <div className="s" id="voice-spellings-hint">
            {t("voice.words.spellingsHint")}
          </div>
        </div>
        <div className="ctl" style={{ flexDirection: "column", alignItems: "stretch" }}>
          <textarea
            className="q-input"
            aria-labelledby="voice-spellings-label"
            aria-describedby="voice-spellings-hint"
            rows={6}
            spellCheck={false}
            autoCapitalize="none"
            autoCorrect="off"
            placeholder={t("voice.words.spellingsExample")}
            value={draft}
            disabled={view === null}
            onChange={(event) => setDraft(event.target.value)}
          />
        </div>
      </div>
      <SaveBar
        changed={view !== null && draft.trim() !== saved}
        saving={saving}
        error={error}
        onReset={() => setDraft(saved)}
        onSave={() => void save(() => saveSpellings(host, path, parseSpellings(draft)))}
      />
    </>
  );
}

function SpellingsGroup({ host }: { host: string }) {
  const { t } = useTranslation("settings");
  const all = useProjects((state) => state.projects);
  const [picked, setPicked] = useState<string | null>(null);
  useEffect(() => {
    void loadProjects();
  }, []);
  const projects = all.filter((project) => project.host === host);
  const project = projects.find((item) => item.id === picked) ?? projects[0] ?? null;
  return (
    <div className="q-group">
      <h2>{t("voice.words.title")}</h2>
      <p className="desc">{t("voice.words.lead")}</p>
      {project ? (
        <>
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("voice.words.project")}</div>
            </div>
            <div className="ctl">
              <ChipSelect
                label={t("voice.words.project")}
                value={project.id}
                options={projects.map((item) => ({
                  value: item.id,
                  label: item.name,
                  hint: item.path,
                }))}
                onChange={setPicked}
              />
            </div>
          </div>
          <SpellingsForm key={`${host}\u0000${project.path}`} host={host} path={project.path} />
        </>
      ) : (
        <p className="desc">{t("voice.words.noProjects")}</p>
      )}
    </div>
  );
}

/** The cleanup model: its own choice, off until the person picks one. */
function CleanupGroup({ host }: { host: string }) {
  const { t } = useTranslation("settings");
  const generators = useTextGeneration((state) => state.generators);
  const { view, error, saving, save } = useWords(host, null);
  const saved = view?.cleanup ?? null;
  const [draft, setDraft] = useState<TranscriptCleanup>({ generator_id: null, model: null });
  useEffect(() => {
    if (saved) setDraft(saved);
  }, [saved]);
  const generator = generators.find((entry) => entry.id === draft.generator_id);
  const model = draft.model ?? "";
  return (
    <div className="q-group">
      <h2>{t("voice.cleanup.title")}</h2>
      <p className="desc">{t("voice.cleanup.lead")}</p>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("voice.cleanup.generator")}</div>
          <div className="s">
            {generators.length === 0
              ? t("voice.cleanup.noGenerators")
              : saved?.generator_id
                ? t("voice.cleanup.on")
                : t("voice.cleanup.off")}
          </div>
        </div>
        <div className="ctl">
          <ChipSelect<TextGeneratorId>
            label={t("voice.cleanup.generator")}
            value={draft.generator_id ?? NONE}
            placeholder={t("voice.cleanup.none")}
            disabled={saved === null}
            options={[
              { value: NONE, label: t("voice.cleanup.none") },
              ...generators.map((entry) => ({
                value: entry.id,
                label: entry.name,
                hint: entry.base_url,
              })),
            ]}
            onChange={(id) =>
              // Another generator has other models: start from its own.
              setDraft(
                id === draft.generator_id
                  ? draft
                  : { generator_id: id === NONE ? null : id, model: null },
              )
            }
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t" id="voice-cleanup-model-label">
            {t("voice.cleanup.model")}
          </div>
          <div className="s">{t("voice.cleanup.modelHint")}</div>
        </div>
        <div className="ctl">
          <input
            className="q-input q-mono"
            aria-labelledby="voice-cleanup-model-label"
            value={model}
            placeholder={generator?.model}
            spellCheck={false}
            autoCapitalize="none"
            autoCorrect="off"
            disabled={draft.generator_id === null}
            onChange={(event) => setDraft({ ...draft, model: event.target.value })}
          />
        </div>
      </div>
      <SaveBar
        changed={
          saved !== null &&
          (draft.generator_id !== saved.generator_id || model.trim() !== (saved.model ?? ""))
        }
        saving={saving}
        error={error}
        onReset={() => saved && setDraft(saved)}
        onSave={() =>
          void save(() =>
            saveCleanup(host, {
              generator_id: draft.generator_id,
              model: model.trim() || null,
            }),
          )
        }
      />
    </div>
  );
}

/** Settings → Voice: filler sounds on this device, spellings and cleanup on the host. */
export function WordsSettings() {
  const { t } = useTranslation("settings");
  const removed = useFillersRemoved();
  // A drop that rein is reconnecting keeps what was typed here (ADR-297).
  const gone = useApp(
    ({ connection }) =>
      connection.status === "offline" ||
      (connection.status !== "online" && connection.lastConnectedAt === null),
  );
  const host = useApp((state) => state.localHostId);
  return (
    <>
      <div className="q-group">
        <h2>{t("voice.fillers.title")}</h2>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("voice.fillers.label")}</div>
            <div className="s">{t("voice.fillers.hint")}</div>
          </div>
          <div className="ctl">
            <Switch
              checked={removed}
              aria-label={t("voice.fillers.label")}
              onCheckedChange={() => setFillersRemoved(!removed)}
            />
          </div>
        </div>
      </div>
      {gone || !host ? null : voiceWordsSupported() ? (
        <>
          <SpellingsGroup host={host} />
          <CleanupGroup host={host} />
        </>
      ) : (
        <div className="q-group">
          <h2>{t("voice.words.title")}</h2>
          <p className="desc">{t("voice.words.unsupported")}</p>
        </div>
      )}
    </>
  );
}
