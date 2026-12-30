import "@/styles/projectDialogs.css";

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { SwapLabel } from "@/components/common/SwapLabel";
import type { LocalSpeechModel, LocalSpeechView } from "@/gen";
import { errorWords } from "@/lib/client/errors";
import { activeLocale, formatNumber } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { useApp } from "@/lib/store/appStore";
import { frontOwner } from "@/lib/store/pageOwner";

import { formatBytes } from "../attachments/upload";
import {
  cancelSpeechDownload,
  downloadSpeechModel,
  pickedSpeechModel,
  pickSpeechModel,
  refreshLocalSpeech,
  removeSpeechModel,
  useLocalSpeech,
  useLocalSpeechData,
} from "./store";

/** How often a running download's progress is read. */
const POLL_MS = 1000;
/** The language choice that names none. */
const DETECT = "detect";

function languageName(code: string): string {
  try {
    return new Intl.DisplayNames([activeLocale()], { type: "language" }).of(code) ?? code;
  } catch {
    return code;
  }
}

function DownloadProgress({ view, name }: { view: LocalSpeechView; name: string }) {
  const { t } = useTranslation("settings");
  const download = view.download;
  if (!download) return null;
  const share = download.total_bytes > 0 ? download.received_bytes / download.total_bytes : 0;
  // All of it has arrived: it is being checked, unpacked and put in place.
  const text =
    share >= 1
      ? t("localSpeech.finishing")
      : t("localSpeech.progress", {
          received: formatBytes(download.received_bytes),
          total: formatBytes(download.total_bytes),
        });
  return (
    <div className="mt-2">
      <div
        className="q-clone-bar"
        role="progressbar"
        aria-label={t("localSpeech.downloading", { model: name })}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={Math.floor(share * 100)}
        aria-valuetext={text}
      >
        <span
          className="q-clone-fill"
          style={{ transform: `scaleX(${Math.min(1, Math.max(share, 0.02))})` }}
        />
      </div>
      <div className="s q-num mt-1">{text}</div>
    </div>
  );
}

function ModelRow({
  model,
  view,
  onRemove,
}: {
  model: LocalSpeechModel;
  view: LocalSpeechView;
  onRemove: () => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const busy = useLocalSpeech((state) => state.busy);
  const downloading = view.download?.model_id === model.id;
  const picked = view.selected === model.id;
  const saved = downloading ? 0 : (model.partial_bytes ?? 0);
  const failure = view.failure?.model_id === model.id ? view.failure.message : null;
  const about = t("localSpeech.about", {
    size: formatBytes(model.size_bytes),
    languages: formatNumber(model.languages.length),
    license: model.license,
  });
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t">{model.name}</div>
        <div className="s">{about}</div>
        {saved > 0 ? (
          <div className="s">{t("localSpeech.saved", { size: formatBytes(saved) })}</div>
        ) : null}
        {picked && model.state === "ready" ? (
          <div className="s">{t("localSpeech.inUse")}</div>
        ) : null}
        {downloading ? <DownloadProgress view={view} name={model.name} /> : null}
        {failure ? (
          <p className="q-danger mt-1 mx-0 mb-0 text-xs" role="alert">
            {t("localSpeech.failed", { reason: failure })}
          </p>
        ) : null}
      </div>
      <div className="ctl flex flex-wrap items-center gap-2">
        {downloading ? (
          <button
            type="button"
            className="q-btn"
            disabled={busy}
            aria-label={t("localSpeech.cancelLabel", { model: model.name })}
            onClick={() => void cancelSpeechDownload()}
          >
            {t("common:cancel")}
          </button>
        ) : model.state === "ready" ? (
          <button
            type="button"
            className="q-btn"
            disabled={busy}
            aria-label={t(picked ? "localSpeech.stopLabel" : "localSpeech.useLabel", {
              model: model.name,
            })}
            onClick={() => {
              if (picked) {
                void pickSpeechModel(null, null);
                return;
              }
              const language = view.language;
              const keeps = language !== null && model.languages.includes(language);
              void pickSpeechModel(model.id, model.picks_language && keeps ? language : null);
            }}
          >
            {t(picked ? "localSpeech.stop" : "localSpeech.use")}
          </button>
        ) : (
          <button
            type="button"
            className="q-btn"
            // One download runs at a time.
            disabled={busy || view.download !== null}
            aria-label={
              saved > 0
                ? t("localSpeech.resumeLabel", { model: model.name })
                : t("localSpeech.downloadLabel", {
                    model: model.name,
                    size: formatBytes(model.download_bytes),
                  })
            }
            onClick={() => void downloadSpeechModel(model.id)}
          >
            <SwapLabel
              labels={[
                t("localSpeech.download", { size: formatBytes(model.download_bytes) }),
                t("localSpeech.resume"),
              ]}
              on={saved > 0}
            />
          </button>
        )}
        {(model.state !== "absent" || saved > 0) && !downloading ? (
          <button
            type="button"
            className="q-btn ghost"
            disabled={busy}
            aria-label={t("localSpeech.removeLabel", { model: model.name })}
            onClick={onRemove}
          >
            {t("common:remove")}
          </button>
        ) : null}
      </div>
    </div>
  );
}

function LanguageField({ model, language }: { model: LocalSpeechModel; language: string | null }) {
  const { t } = useTranslation("settings");
  const busy = useLocalSpeech((state) => state.busy);
  const languages = model.languages
    .map((code) => ({ value: code, label: languageName(code) }))
    .sort((a, b) => a.label.localeCompare(b.label, activeLocale()));
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t">{t("voice.language")}</div>
        <div className="s">{t("localSpeech.languageHint")}</div>
      </div>
      <div className="ctl">
        <ChipSelect<string>
          label={t("voice.language")}
          value={language ?? DETECT}
          disabled={busy}
          options={[{ value: DETECT, label: t("localSpeech.detect") }, ...languages]}
          onChange={(code) => void pickSpeechModel(model.id, code === DETECT ? null : code)}
        />
      </div>
    </div>
  );
}

/**
 * Settings → Voice: the speech models the host can download and run itself.
 * Nothing downloads before Download is pressed, and a downloaded model is
 * used only once it is picked. Hidden for a daemon without local speech.
 */
export function LocalSpeechGroup() {
  const { t } = useTranslation(["settings", "common"]);
  useLocalSpeechData();
  const online = useApp((state) => state.connection.status === "online");
  const view = useLocalSpeech((state) => state.view);
  const error = useLocalSpeech((state) => state.error);
  const picked = useLocalSpeech(pickedSpeechModel);
  const busy = useLocalSpeech((state) => state.busy);
  const owner = useApp(() => frontOwner());
  const [removal, setRemoval] = useState<{ owner: string; model: LocalSpeechModel } | null>(null);
  const removing = removal?.owner === owner ? removal.model : null;
  useEffect(() => {
    if (removal && removal.owner !== owner) setRemoval(null);
  }, [owner, removal]);

  const running = Boolean(view?.download);
  useEffect(() => {
    if (!running || !online) return;
    const timer = window.setInterval(() => void refreshLocalSpeech(), POLL_MS);
    return () => window.clearInterval(timer);
  }, [running, online]);

  // What is open stays through a drop (ADR-297); its actions name a failure.
  const gone = useApp(
    ({ connection }) =>
      connection.status === "offline" ||
      (connection.status !== "online" && connection.lastConnectedAt === null),
  );
  if (gone) return null;
  if (!view) {
    if (!error || error.code === "unsupported") return null;
    return (
      <div className="q-group">
        <h2>{t("localSpeech.title")}</h2>
        <p className="desc" role="alert">
          {errorWords(error).message}
        </p>
      </div>
    );
  }
  return (
    <div className="q-group">
      <h2>{t("localSpeech.title")}</h2>
      <p className="desc">{view.supported ? t("localSpeech.lead") : t("localSpeech.noRuntime")}</p>
      {view.choice_required ||
      (view.selected !== null && (!view.supported || picked?.state !== "ready")) ? (
        <div className="q-field">
          <p className="lab" role="alert">
            {t("localSpeech.paused")}
          </p>
          <div className="ctl">
            <button
              type="button"
              className="q-btn"
              disabled={busy}
              onClick={() => void pickSpeechModel(null, null)}
            >
              {t("localSpeech.useGenerator")}
            </button>
          </div>
        </div>
      ) : null}
      {view.supported
        ? view.models.map((model) => (
            <ModelRow
              key={model.id}
              model={model}
              view={view}
              onRemove={() => setRemoval({ owner, model })}
            />
          ))
        : null}
      {picked?.picks_language && picked.state === "ready" ? (
        <LanguageField model={picked} language={view.language} />
      ) : null}
      {error ? (
        <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
          {joinSentences([errorWords(error).message, errorWords(error).hint])}
        </p>
      ) : null}
      <ConfirmDialog
        open={removing !== null}
        about={owner}
        title={t("localSpeech.removeTitle", { model: removing?.name ?? "" })}
        description={joinSentences([
          removing?.state === "absent"
            ? t("localSpeech.removeSaved", { size: formatBytes(removing.partial_bytes ?? 0) })
            : t("localSpeech.removeBody", {
                size: formatBytes((removing?.size_bytes ?? 0) + (removing?.partial_bytes ?? 0)),
              }),
          removing && removing.state !== "absent" && removing.id === view.selected
            ? t("localSpeech.removePicked")
            : null,
        ])}
        confirmLabel={t("common:remove")}
        onOpenChange={(open) => {
          if (!open) setRemoval(null);
        }}
        onConfirm={() => {
          if (removing && owner === frontOwner()) void removeSpeechModel(removing);
        }}
      />
    </div>
  );
}
