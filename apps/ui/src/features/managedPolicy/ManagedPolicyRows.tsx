import { useTranslation } from "react-i18next";

import { harnessLabel } from "@/lib/entities";
import { formatList } from "@/lib/i18n";
import { useApp } from "@/lib/store/appStore";

/**
 * Who manages the connected computer and what they decided
 * (docs/managed-deployments.md): rows for Settings → General → About. Nothing
 * renders on a computer nobody manages.
 *
 * Locked settings go by their names in the policy, which are the ones an
 * administrator can look up.
 */
export function ManagedPolicyRows() {
  const { t } = useTranslation("settings");
  const policy = useApp((state) => state.managedPolicy);
  if (!policy) return null;

  return (
    <>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("managed.by", { organization: policy.organization })}</div>
          <div className="s">{t("managed.lead")}</div>
        </div>
        {policy.support_url ? (
          <div className="ctl">
            <a
              className="q-btn secondary"
              href={policy.support_url}
              target="_blank"
              rel="noopener noreferrer"
            >
              {t("managed.ask")}
            </a>
          </div>
        ) : null}
      </div>
      {policy.locked_settings.length > 0 ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("managed.locked")}</div>
            <div className="s q-mono">{formatList(policy.locked_settings)}</div>
          </div>
        </div>
      ) : null}
      {policy.allowed_harnesses || !policy.user_agents ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("managed.agents")}</div>
            {policy.allowed_harnesses ? (
              <div className="s">{formatList(policy.allowed_harnesses.map(harnessLabel))}</div>
            ) : null}
            {policy.user_agents ? null : <div className="s">{t("managed.noOwnAgents")}</div>}
          </div>
        </div>
      ) : null}
      {policy.managed_harnesses?.length || policy.managed_agents.length ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("managed.configured")}</div>
            <div className="s">
              {formatList([
                ...(policy.managed_harnesses ?? []).map(harnessLabel),
                ...policy.managed_agents,
              ])}
            </div>
          </div>
        </div>
      ) : null}
      {policy.updates || policy.managed_feed || policy.stable_only ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("managed.updatePolicy")}</div>
            {policy.updates ? (
              <div className="s">{t(`managed.mode.${policy.updates}` as const)}</div>
            ) : null}
            {policy.managed_feed ? <div className="s">{t("managed.feed")}</div> : null}
            {policy.stable_only ? <div className="s">{t("managed.stableOnly")}</div> : null}
          </div>
        </div>
      ) : null}
    </>
  );
}
