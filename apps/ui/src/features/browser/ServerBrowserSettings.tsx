/**
 * Settings → Labs → Browser on this computer (ADR-283): whether the computer
 * in front hosts a browser of its own, and the profiles the person keeps in it.
 *
 * A profile is made empty. The person signs in to sites by hand in a tab of
 * it; there is nothing here that imports cookies or passwords, from another
 * browser or from a file. What can be set are a name, the language, time zone
 * and color scheme pages see, and a home page. Of those, the language, time
 * zone and color scheme can be saved to a file and read back (`profileFile`).
 */

import { type FormEvent, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { useFrontClient } from "@/features/devices/devicesStore";
import type { BrowserAppearance, ServerBrowserPrefs, ServerBrowserProfile } from "@/gen";
import { errorWords } from "@/lib/client/errors";
import { ProfileFilePanel } from "./ProfileFilePanel";
import { APPEARANCES } from "./profileFile";
import { type ServerBrowser, useServerBrowser } from "./serverBrowser";

/** What the form holds, as the protocol wants it: empty fields left out. */
function prefsOf(fields: {
  language: string;
  zone: string;
  appearance: BrowserAppearance;
  home: string;
}): ServerBrowserPrefs {
  const language = fields.language.trim();
  const zone = fields.zone.trim();
  const home = fields.home.trim();
  return {
    appearance: fields.appearance,
    ...(language ? { language } : {}),
    ...(zone ? { time_zone: zone } : {}),
    ...(home ? { home_page: home } : {}),
  };
}

function ProfileForm({
  profile,
  onSave,
  onCancel,
}: {
  /** The profile to change; none to make one. */
  profile: ServerBrowserProfile | null;
  onSave: (name: string, prefs: ServerBrowserPrefs) => Promise<boolean>;
  onCancel: () => void;
}) {
  const { t } = useTranslation(["browser", "common"]);
  const [name, setName] = useState(profile?.name ?? "");
  const [language, setLanguage] = useState(profile?.prefs.language ?? "");
  const [zone, setZone] = useState(profile?.prefs.time_zone ?? "");
  const [home, setHome] = useState(profile?.prefs.home_page ?? "");
  const [appearance, setAppearance] = useState<BrowserAppearance>(
    profile?.prefs.appearance ?? "system",
  );
  const [saving, setSaving] = useState(false);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setSaving(true);
    const saved = await onSave(name.trim(), prefsOf({ language, zone, appearance, home }));
    setSaving(false);
    if (saved) onCancel();
  };
  const field = (label: string, value: string, set: (value: string) => void, example: string) => (
    <Input
      className="min-w-40 flex-1"
      aria-label={label}
      placeholder={`${label} (${example})`}
      value={value}
      autoCapitalize="off"
      autoComplete="off"
      spellCheck={false}
      onChange={(event) => set(event.currentTarget.value)}
    />
  );
  return (
    <form className="mt-2 flex flex-wrap items-center gap-2" onSubmit={(e) => void submit(e)}>
      <Input
        className="min-w-40 flex-1"
        aria-label={t("server.settings.name")}
        placeholder={t("server.settings.name")}
        value={name}
        maxLength={40}
        onChange={(event) => setName(event.currentTarget.value)}
      />
      {field(t("server.settings.language"), language, setLanguage, "en-GB")}
      {field(t("server.settings.timeZone"), zone, setZone, "Europe/Berlin")}
      {field(t("server.settings.homePage"), home, setHome, "https://example.com")}
      <ChipSelect<BrowserAppearance>
        label={t("server.settings.appearance")}
        value={appearance}
        options={APPEARANCES.map((scheme) => ({
          value: scheme,
          label: t(`server.settings.schemes.${scheme}`),
        }))}
        onChange={setAppearance}
      />
      <Button type="submit" variant="secondary" size="sm" disabled={saving || !name.trim()}>
        {t("common:save")}
      </Button>
      <Button type="button" variant="ghost" size="sm" onClick={onCancel}>
        {t("common:cancel")}
      </Button>
    </form>
  );
}

function ProfileRow({
  profile,
  editable,
  act,
}: {
  profile: ServerBrowserProfile;
  editable: boolean;
  act: ServerBrowser["act"];
}) {
  const { t } = useTranslation(["browser", "common"]);
  const [mode, setMode] = useState<"rest" | "edit" | "file" | "delete">("rest");
  const { id, name, prefs, agents } = profile;
  const update = (next: Partial<Pick<ServerBrowserProfile, "name" | "prefs" | "agents">>) =>
    act({ type: "update_profile", id, name, prefs, agents, ...next });
  return (
    <>
      <div className="q-field">
        <div className="lab">
          <div className="t">{name}</div>
          <div className="s">
            {agents ? t("server.settings.agentsOn") : t("server.settings.agentsOff")}
          </div>
        </div>
        <div className="ctl flex flex-wrap items-center gap-2">
          <Switch
            checked={agents}
            disabled={!editable}
            aria-label={t("server.settings.agents", { name })}
            onCheckedChange={(next) => void update({ agents: next })}
          />
          <Button
            variant="ghost"
            size="sm"
            disabled={!editable}
            aria-label={t("server.settings.edit", { name })}
            onClick={() => setMode(mode === "edit" ? "rest" : "edit")}
          >
            {t("common:edit")}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            aria-expanded={mode === "file"}
            aria-label={t("server.settings.file.open", { name })}
            onClick={() => setMode(mode === "file" ? "rest" : "file")}
          >
            {t("server.settings.file.button")}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            disabled={!editable}
            aria-label={t("server.settings.delete", { name })}
            onClick={() => setMode("delete")}
          >
            {t("common:delete")}
          </Button>
        </div>
      </div>
      {mode === "edit" ? (
        <ProfileForm
          profile={profile}
          onSave={(name, prefs) => update({ name, prefs })}
          onCancel={() => setMode("rest")}
        />
      ) : mode === "file" ? (
        <ProfileFilePanel
          profile={profile}
          editable={editable}
          onImport={(file) => act({ type: "import_profile_prefs", id, ...file })}
          onClose={() => setMode("rest")}
        />
      ) : mode === "delete" ? (
        <div className="mt-2 flex flex-wrap items-center gap-2" role="alert">
          <span className="grow text-xs">{t("server.settings.deleteAsk", { name })}</span>
          <Button
            variant="destructive"
            size="sm"
            onClick={() => void act({ type: "delete_profile", id })}
          >
            {t("common:delete")}
          </Button>
          <Button variant="ghost" size="sm" onClick={() => setMode("rest")}>
            {t("common:cancel")}
          </Button>
        </div>
      ) : null}
    </>
  );
}

export function ServerBrowserSettings() {
  const { t } = useTranslation(["browser", "common"]);
  const { view, act, error } = useServerBrowser();
  const [adding, setAdding] = useState(false);
  const client = useFrontClient();
  if (!view) {
    // Its hello says whether the computer has one: an older one shows nothing.
    if (!client.serverBrowser) return null;
    return (
      <div className="q-lab">
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("server.settings.title")}</div>
            <div className="s">{t("server.settings.hint")}</div>
          </div>
          <div className="ctl">
            <Switch checked={false} disabled aria-label={t("server.settings.title")} />
          </div>
        </div>
        <p className="q-field-note">{t("server.settings.note")}</p>
      </div>
    );
  }
  const on = view.state !== "off";
  return (
    <div className="q-lab">
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("server.settings.title")}</div>
          <div className="s">{t("server.settings.hint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={on}
            disabled={!view.editable}
            aria-label={t("server.settings.title")}
            onCheckedChange={(enabled) => void act({ type: "set_enabled", enabled })}
          />
        </div>
      </div>
      {view.state === "missing" ? (
        <p className="q-field-note">{t("server.settings.missing")}</p>
      ) : view.state === "unsupported" ? (
        <p className="q-field-note">{t("server.settings.unsupported")}</p>
      ) : null}
      {view.state === "ready" && !view.recorder ? (
        <p className="q-field-note">{t("server.settings.noRecorder")}</p>
      ) : null}
      {on ? (
        <>
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("server.settings.profiles")}</div>
              <div className="s">{t("server.settings.profilesHint")}</div>
            </div>
            <div className="ctl">
              <Button
                variant="secondary"
                size="sm"
                disabled={!view.editable || adding}
                onClick={() => setAdding(true)}
              >
                {t("server.settings.add")}
              </Button>
            </div>
          </div>
          {adding ? (
            <ProfileForm
              profile={null}
              onSave={(name, prefs) => act({ type: "create_profile", name, prefs })}
              onCancel={() => setAdding(false)}
            />
          ) : null}
          {view.profiles.map((profile) => (
            <ProfileRow key={profile.id} profile={profile} editable={view.editable} act={act} />
          ))}
        </>
      ) : null}
      {error ? (
        <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
          {errorWords(error).message}
        </p>
      ) : null}
      <p className="q-field-note">{t("server.settings.note")}</p>
    </div>
  );
}
