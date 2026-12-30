import { useId, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { SwapLabel, TextRoom } from "@/components/common/SwapLabel";
import { type ScopedResource, useComputerSetting } from "@/features/settingsScope/resource";
import type { ScopeComputer } from "@/features/settingsScope/scope";
import type { ProjectSettings, ResponseBody } from "@/gen";
import { isImeKey } from "@/lib/softwareKeyboard";
import { sliceFor } from "@/lib/store/appStore";
import { cloneErrorText } from "./cloneStore";
import { shortPath, useProjects } from "./store";

/** The computer's own daemon host, which the project settings requests name. */
function hostOf(key: string): string {
  const host = sliceFor(key)?.localHostId;
  // i18n-ignore-next-line: a computer with no host yet has not said hello, a bug if reached
  if (!host) throw new Error("This computer has not said which host it is yet.");
  return host;
}

/**
 * Where a computer clones repositories (ADR-159): a path on that computer, so
 * Settings reads and saves it on each computer alone, never across them.
 */
export const managedFolderResource: ScopedResource<ProjectSettings> = {
  id: "project-settings",
  // Sends only the changed fields: no fresh read needed first.
  partial: true,
  supported: (slice) => slice.localHostId !== null,
  read: async (client, key) => {
    // Typed loosely on the client, as the clone store sends it.
    const response = (await client.request({
      type: "get_project_settings",
      host: hostOf(key),
    } as never)) as unknown as ResponseBody;
    if (response.type !== "project_settings") throw new Error(response.type);
    return response.settings;
  },
  write: async (client, next, _patch, key) => {
    const response = (await client.request({
      type: "set_project_settings",
      host: hostOf(key),
      managed_root: next.managed_root.trim() ? next.managed_root.trim() : null,
    } as never)) as unknown as ResponseBody;
    if (response.type !== "project_settings") throw new Error(response.type);
    return response.settings;
  },
};

/** Where repositories cloned by URL go on one computer (`~/rein` by default). */
export function ManagedFolderSettings({ computer }: { computer: ScopeComputer }) {
  const { t } = useTranslation(["settings", "common"]);
  const online = computer.online;
  const {
    value: settings,
    error,
    saving,
    save,
  } = useComputerSetting(managedFolderResource, computer);
  const loading = settings === null && error === null;
  // `~` is the computer in front's home; another computer's paths stay whole.
  const frontHome = useProjects((state) => state.home);
  const home = computer.front ? frontHome : null;
  // `null` until typed in: a refused save keeps what was typed to try again.
  const [typed, setTyped] = useState<string | null>(null);
  // One field per computer under All computers: each needs its own id.
  const inputId = useId();
  const saveManagedRoot = (root: string | null) => {
    const sent = typed;
    void save({ managed_root: root?.trim() ? root.trim() : "" }).then((stored) => {
      if (stored) setTyped((now) => (now === sent ? null : now));
    });
  };

  const isDefault = settings !== null && settings.managed_root === settings.default_managed_root;
  const saved = settings === null || isDefault ? "" : shortPath(settings.managed_root, home);
  const draft = typed ?? saved;

  const dirty = settings !== null && typed !== null && typed.trim() !== saved;
  const disabled = !online || settings === null || loading || saving;
  const fallback = settings ? shortPath(settings.default_managed_root, home) : "~/rein";

  return (
    <div className="q-group">
      <div className="q-group-head">
        <h2>{t("clonedRepos.heading")}</h2>
      </div>
      <p className="desc">{t("clonedRepos.hint")}</p>
      <div className="q-field">
        <div className="lab">
          <label className="t" htmlFor={inputId}>
            {t("clonedRepos.location")}
          </label>
          <div className="s">
            <Trans
              t={t}
              i18nKey="clonedRepos.locationHint"
              values={{ path: fallback }}
              components={{ code: <span className="q-mono" /> }}
            />{" "}
            <span className="q-faint" role="status">
              {dirty
                ? t("common:unsavedChanges")
                : settings !== null
                  ? t("clonedRepos.saved", { computer: computer.name })
                  : ""}
            </span>
            {loading ? (
              <TextRoom text={t("clonedRepos.saved", { computer: computer.name })} />
            ) : null}
          </div>
          {error ? (
            <div className="s q-danger" role="alert">
              {cloneErrorText(error)}
            </div>
          ) : null}
        </div>
        <div className="ctl">
          <input
            id={inputId}
            className="q-input q-mono"
            value={draft}
            disabled={disabled}
            placeholder={fallback}
            spellCheck={false}
            autoCapitalize="none"
            autoCorrect="off"
            autoComplete="off"
            onChange={(event) => setTyped(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !isImeKey(event) && dirty) saveManagedRoot(draft);
            }}
          />
          {!isDefault && settings !== null ? (
            <button
              type="button"
              className="q-btn ghost"
              disabled={disabled}
              onClick={() => saveManagedRoot(null)}
            >
              {t("clonedRepos.reset")}
            </button>
          ) : null}
          <button
            type="button"
            className="q-btn primary"
            disabled={disabled || !dirty}
            onClick={() => saveManagedRoot(draft)}
          >
            <SwapLabel labels={[t("common:save"), t("common:saving")]} on={saving} />
          </button>
        </div>
      </div>
    </div>
  );
}
