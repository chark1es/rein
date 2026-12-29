import { useEffect, useMemo } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { SwapLabel } from "@/components/common/SwapLabel";
import { activeLocale, formatNumber } from "@/lib/i18n";

import {
  READ_ALOUD_RATES,
  readAloudSupported,
  setReadAloudPrefs,
  startReadAloud,
  stopReadAloud,
  useReadAloudPrefs,
  useReadAloudVoices,
  useReadingAloud,
} from "./readAloud";

const AUTOMATIC = "automatic";
const SAMPLE_ID = "settings/sample";

/** A voice's language in the app's own words ("Spanish (Mexico)"). */
function languageName(names: Intl.DisplayNames, tag: string): string {
  try {
    return names.of(tag.replaceAll("_", "-")) ?? tag;
  } catch {
    return tag;
  }
}

/** Settings → Voice: which of this device's voices reads replies, and how fast. */
export function ReadAloudSettings() {
  const { t } = useTranslation("settings");
  const prefs = useReadAloudPrefs();
  const voices = useReadAloudVoices();
  const reading = useReadingAloud(SAMPLE_ID);
  const locale = activeLocale();
  useEffect(() => () => stopReadAloud(SAMPLE_ID), []);

  const options = useMemo(() => {
    const names = new Intl.DisplayNames([locale], { type: "language" });
    const primary = locale.split("-")[0];
    const own = (lang: string) => (lang.split(/[-_]/)[0]?.toLowerCase() === primary ? 0 : 1);
    return [...voices]
      .sort((a, b) => own(a.lang) - own(b.lang) || a.name.localeCompare(b.name, locale))
      .map((voice) => {
        const language = languageName(names, voice.lang);
        return {
          value: voice.voiceURI,
          label: voice.name,
          hint: voice.localService ? language : t("voice.readAloud.online", { language }),
        };
      });
  }, [voices, locale, t]);

  if (!readAloudSupported()) {
    return (
      <div className="q-group">
        <h2>{t("voice.readAloud.title")}</h2>
        <p className="desc">{t("voice.readAloud.unsupported")}</p>
      </div>
    );
  }
  // Another browser's voice, or one that was uninstalled: Automatic reads.
  const missing = prefs.voice !== null && !voices.some((v) => v.voiceURI === prefs.voice);
  return (
    <div className="q-group">
      <h2>{t("voice.readAloud.title")}</h2>
      <p className="desc">{t("voice.readAloud.lead")}</p>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("voice.readAloud.voice")}</div>
          <div className="s">
            {missing && voices.length > 0
              ? t("voice.readAloud.missing")
              : t("voice.readAloud.voiceHint")}
          </div>
        </div>
        <div className="ctl">
          <ChipSelect
            label={t("voice.readAloud.voice")}
            value={missing || prefs.voice === null ? AUTOMATIC : prefs.voice}
            options={[{ value: AUTOMATIC, label: t("voice.readAloud.automatic") }, ...options]}
            onChange={(value) => setReadAloudPrefs({ voice: value === AUTOMATIC ? null : value })}
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("voice.readAloud.speed")}</div>
        </div>
        <div className="ctl gap-2">
          <ChipSelect
            label={t("voice.readAloud.speed")}
            value={String(prefs.rate)}
            options={READ_ALOUD_RATES.map((rate) => ({
              value: String(rate),
              label: t("voice.readAloud.rate", { rate: formatNumber(rate) }),
            }))}
            onChange={(value) => setReadAloudPrefs({ rate: Number(value) })}
          />
          <button
            type="button"
            className="q-btn secondary"
            onClick={() =>
              reading
                ? stopReadAloud(SAMPLE_ID)
                : startReadAloud(SAMPLE_ID, t("voice.readAloud.sample"))
            }
          >
            <SwapLabel
              labels={[t("voice.readAloud.listen"), t("voice.readAloud.stop")]}
              on={reading}
            />
          </button>
        </div>
      </div>
    </div>
  );
}
