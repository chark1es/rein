import { useEffect } from "react";
import { useTranslation } from "react-i18next";
import { Switch } from "@/components/ui/switch";
import { BrowserAgentSetting } from "@/features/browser/BrowserAgentSetting";
import { CompactionLabsSetting } from "@/features/compaction/CompactionLabsSetting";
import { DevicesLabsGroup } from "@/features/devices/DevicesLabsGroup";
import { MemoryLabsGroup } from "@/features/memory/MemorySettings";
import { SyncLabsGroup } from "@/features/sync/SyncLabsGroup";
import { GroupByProjectSetting, ThreadMovesSetting } from "@/features/threads/ThreadSettings";
import { WorkflowsLabsGroup } from "@/features/workflows/WorkflowsLabs";
import { errorWords } from "@/lib/client/errors";
import { useApp } from "@/lib/store/appStore";
import { loadOutsideAgentSettings, setOutsideAgentEnabled, useAccess } from "../access/store";
import { loadGitLabs, setForkPrsEnabled, useGitLabs } from "../git-actions/labs";
import { loadRewindSettings, setRewindFilesEnabled, useRewindSettings } from "../rewind/settings";
import { loadSkills, setManagedSkillsLabs, useSkills } from "../skills/store";
import { guestErrorText, loadGuestSettings, setGuestLinksEnabled, useGuest } from "./guestStore";

/**
 * Settings → Labs → Guest links.
 *
 * One setting for this machine, owned by the daemon. Off ends every live link
 * and deletes the messages waiting for the owner, so turning it back on does
 * not revive them: the owner shares again. The page says what changes.
 */
export function GuestSettingsForm() {
  const { t } = useTranslation(["settings", "common"]);
  const { settingsEnabled, settingsLoading, settingsSaving, error } = useGuest();
  const outsideEnabled = useAccess((state) => state.outsideEnabled);
  const outsideSaving = useAccess((state) => Boolean(state.pending["outside:switch"]));
  const outsideError = useAccess((state) => state.error);
  const {
    filesEnabled: rewindFilesEnabled,
    loading: rewindLoading,
    saving: rewindSaving,
    error: rewindError,
  } = useRewindSettings();

  const {
    forkPrs,
    loading: gitLabsLoading,
    saving: gitLabsSaving,
    error: gitLabsError,
  } = useGitLabs();

  const skillsLabs = useSkills((state) =>
    state.inventory ? state.inventory.managed_labs === true : null,
  );
  const skillsLabsSaving = useSkills((state) => Boolean(state.pending.labs));
  const skillsError = useSkills((state) => (state.inventory ? null : state.error));
  const localHost = useApp((state) => state.localHostId);

  useEffect(() => {
    void loadGuestSettings();
    void loadOutsideAgentSettings();
    void loadRewindSettings();
    void loadGitLabs();
  }, []);

  // The skills switch lives in the daemon's skill registry, which answers
  // only once the daemon has reported its host; a deep link can mount this
  // page before that.
  useEffect(() => {
    if (localHost) void loadSkills();
  }, [localHost]);

  return (
    <div className="q-form">
      <h1>{t("labs.title")}</h1>
      <p className="lead">{t("labs.lead")}</p>
      <GroupByProjectSetting />
      <ThreadMovesSetting />
      <div className="q-group">
        <h2>{t("labs.threads")}</h2>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("labs.rewindFiles")}</div>
            <div className="s">{t("labs.rewindFilesHint")}</div>
          </div>
          <div className="ctl">
            <Switch
              checked={rewindFilesEnabled === true}
              aria-label={t("labs.rewindFiles")}
              disabled={rewindLoading || rewindSaving || rewindFilesEnabled === null}
              onCheckedChange={() => void setRewindFilesEnabled(rewindFilesEnabled !== true)}
            />
          </div>
        </div>
        {rewindError ? (
          <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
            {errorWords(rewindError).message}
          </p>
        ) : null}
        <p className="q-field-note">{t("labs.rewindOffNote")}</p>
      </div>
      <MemoryLabsGroup />
      <SyncLabsGroup />
      <CompactionLabsSetting />
      <WorkflowsLabsGroup />
      <BrowserAgentSetting />
      <DevicesLabsGroup />
      <div className="q-group">
        <h2>{t("labs.git")}</h2>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("labs.forkPrs")}</div>
            <div className="s">{t("labs.forkPrsHint")}</div>
          </div>
          <div className="ctl">
            <Switch
              checked={forkPrs === true}
              aria-label={t("labs.forkPrs")}
              disabled={gitLabsLoading || gitLabsSaving || forkPrs === null}
              onCheckedChange={() => void setForkPrsEnabled(forkPrs !== true)}
            />
          </div>
        </div>
        {gitLabsError ? (
          <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
            {errorWords(gitLabsError).message}
          </p>
        ) : null}
        <p className="q-field-note">{t("labs.forkPrsOffNote")}</p>
      </div>
      <div className="q-group">
        <h2>{t("labs.skills")}</h2>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("labs.managedSkills")}</div>
            <div className="s">{t("labs.managedSkillsHint")}</div>
          </div>
          <div className="ctl">
            <Switch
              checked={skillsLabs === true}
              aria-label={t("labs.managedSkills")}
              disabled={skillsLabs === null || skillsLabsSaving}
              onCheckedChange={() => void setManagedSkillsLabs(skillsLabs !== true)}
            />
          </div>
        </div>
        {skillsError ? (
          <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
            {errorWords(skillsError).message}
          </p>
        ) : null}
        <p className="q-field-note">{t("labs.managedSkillsOffNote")}</p>
      </div>
      <div className="q-group">
        <h2>{t("labs.sharing")}</h2>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("labs.guestLinks")}</div>
            <div className="s">{t("labs.guestLinksHint")}</div>
          </div>
          <div className="ctl">
            <Switch
              checked={settingsEnabled === true}
              aria-label={t("labs.guestLinks")}
              disabled={settingsLoading || settingsSaving || settingsEnabled === null}
              onCheckedChange={() => void setGuestLinksEnabled(settingsEnabled !== true)}
            />
          </div>
        </div>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("labs.guestSees")}</div>
            <div className="s">{t("labs.guestSeesHint")}</div>
          </div>
        </div>
        {error ? (
          <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
            {guestErrorText(error)}
          </p>
        ) : null}
        <p className="q-field-note">{t("labs.guestOffNote")}</p>
      </div>
      <div className="q-group">
        <h2>{t("labs.outsideAgents")}</h2>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("labs.outsideAgentsOAuth")}</div>
            <div className="s">{t("labs.outsideAgentsHint")}</div>
          </div>
          <div className="ctl">
            <Switch
              checked={outsideEnabled === true}
              aria-label={t("labs.outsideAgentsOAuth")}
              disabled={outsideSaving || outsideEnabled === null}
              onCheckedChange={() => void setOutsideAgentEnabled(outsideEnabled !== true)}
            />
          </div>
        </div>
        {outsideError ? (
          <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
            {outsideError.message}
            {outsideError.hint ? ` ${outsideError.hint}` : ""}
          </p>
        ) : null}
        <p className="q-field-note">{t("labs.outsideOffNote")}</p>
      </div>
    </div>
  );
}
