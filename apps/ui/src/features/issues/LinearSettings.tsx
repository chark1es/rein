import { KeyRoundIcon } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { RefreshButton } from "@/components/common/RefreshButton";
import { SwapLabel } from "@/components/common/SwapLabel";
import { forgetAccountDrafts } from "@/features/forge/commentDrafts";
import { noteAccountRemoved, noteAccountsAdded } from "@/features/forge/removedAccounts";
import { useProjects } from "@/features/projects/store";
import type { LinearAccount, LinearProjectTeam, LinearTeam, Project } from "@/gen";
import { formatRelativeTime } from "@/lib/i18n/durations";
import { getClient, pushToast } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";

import { IssueApi, type IssueRequest } from "./store";

const api = (request: IssueRequest = (value) => getClient().request(value)) =>
  new IssueApi(request);

/**
 * Settings → Source control: Linear connections and each project's
 * team. The key is validated by the daemon before it is stored and is never
 * shown again.
 */
const NO_PROJECTS: Project[] = [];

export function LinearSettings({
  request,
  machine = null,
  computer,
}: {
  request?: IssueRequest;
  /** The computer whose projects are listed (Settings, ADR-159); the one in front otherwise. */
  machine?: MachineKey | null;
  /** That computer's name: the key is kept there. */
  computer?: string;
} = {}) {
  const { t } = useTranslation(["settings", "common"]);
  const projects = useProjects((state) =>
    machine === null ? state.projects : (state.byMachine[machine]?.projects ?? NO_PROJECTS),
  );
  const [accounts, setAccounts] = useState<LinearAccount[]>([]);
  const [teams, setTeams] = useState<Record<string, LinearTeam[]>>({});
  const [mappings, setMappings] = useState<LinearProjectTeam[]>([]);
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [teamErrors, setTeamErrors] = useState<Record<string, string>>({});
  // The accounts the team lists were last loaded for. Until they match the
  // current accounts the team lists are still loading; this is worked out
  // during render, so Refresh cannot settle before the team requests start.
  const [teamsLoadedFor, setTeamsLoadedFor] = useState<LinearAccount[] | null>(null);
  const [reload, setReload] = useState(0);

  const load = useCallback(() => setReload((value) => value + 1), []);

  useEffect(() => {
    void reload;
    let cancelled = false;
    setLoading(true);
    Promise.all([api(request).linearAccounts(), api(request).projectTeams()])
      .then(([nextAccounts, nextMappings]) => {
        if (cancelled) return;
        setAccounts(nextAccounts);
        setMappings(nextMappings);
        setError(null);
        setLoading(false);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        // Keep the reason on the page, the way the forge settings do, so a
        // failed load never looks like "no workspace connected".
        setError(cause instanceof Error ? cause.message : String(cause));
        setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [reload, request]);

  useEffect(() => {
    if (accounts.length === 0) {
      setTeams({});
      setTeamErrors({});
      setTeamsLoadedFor(accounts);
      return;
    }
    let cancelled = false;
    const errors: Record<string, string> = {};
    void Promise.all(
      accounts.map(async (account) => {
        try {
          return [account.account_id, await api(request).linearTeams(account.account_id)] as const;
        } catch (cause) {
          errors[account.account_id] = cause instanceof Error ? cause.message : String(cause);
          return [account.account_id, [] as LinearTeam[]] as const;
        }
      }),
    ).then((entries) => {
      if (cancelled) return;
      setTeams(Object.fromEntries(entries));
      setTeamErrors(errors);
      setTeamsLoadedFor(accounts);
    });
    return () => {
      cancelled = true;
    };
  }, [accounts, request]);

  const connect = async () => {
    if (!key.trim()) return;
    setBusy(true);
    try {
      noteAccountsAdded(await api(request).connectLinear(key.trim()));
      setKey("");
      pushToast({ title: t("linear.toast.connected"), variant: "success" });
      load();
    } catch (cause) {
      pushToast({
        title: t("linear.toast.rejected"),
        description: cause instanceof Error ? cause.message : String(cause),
        variant: "error",
      });
    } finally {
      setBusy(false);
    }
  };

  const disconnect = async (account: LinearAccount) => {
    setBusy(true);
    try {
      await api(request).removeLinear(account.account_id);
      noteAccountRemoved(account.account_id);
      forgetAccountDrafts(account.account_id);
      load();
    } catch (cause) {
      pushToast({
        title: t("linear.toast.removeFailed"),
        description: cause instanceof Error ? cause.message : String(cause),
        variant: "error",
      });
    } finally {
      setBusy(false);
    }
  };

  const chooseTeam = async (projectId: string, value: string) => {
    setBusy(true);
    try {
      if (!value) {
        const next = await api(request).setProjectTeam(projectId, null);
        setMappings(next);
      } else {
        const [accountId, teamId] = value.split("::");
        const team = teams[accountId ?? ""]?.find((candidate) => candidate.id === teamId);
        if (!accountId || !team) return;
        const next = await api(request).setProjectTeam(projectId, {
          project_id: projectId,
          account_id: accountId,
          team_id: team.id,
          team_key: team.key,
          team_name: team.name,
        });
        setMappings(next);
      }
    } catch (cause) {
      pushToast({
        title: t("linear.toast.teamFailed"),
        description: cause instanceof Error ? cause.message : String(cause),
        variant: "error",
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="q-group">
      <div className="q-group-head">
        <h2>Linear</h2>
        <RefreshButton
          onRefresh={load}
          disabled={loading}
          busy={loading || (accounts.length > 0 && teamsLoadedFor !== accounts)}
          failed={error !== null || Object.keys(teamErrors).length > 0}
        />
      </div>
      <p className="desc">{t("linear.hint", { computer: computer ?? t("linear.thisComputer") })}</p>
      {error ? (
        <p className="q-warn" role="alert">
          {error}
        </p>
      ) : null}
      {accounts.length > 0 ? (
        <table className="q-tbl">
          <thead>
            <tr>
              <th>{t("linear.table.workspace")}</th>
              <th>{t("linear.table.account")}</th>
              <th>{t("linear.table.connected")}</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {accounts.map((account) => (
              <tr key={account.account_id}>
                <td>
                  <span className="q-cell-id">
                    <KeyRoundIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
                    <span style={{ fontWeight: 500 }}>{account.name}</span>
                  </span>
                </td>
                <td data-label={t("linear.table.account")} className="q-muted">
                  {account.email ?? t("forges.notReported")}
                </td>
                <td data-label={t("linear.table.connected")} className="q-muted">
                  {formatRelativeTime(account.created_at, Date.now(), {
                    numeric: "auto",
                    style: "short",
                  })}
                </td>
                <td className="r">
                  <button
                    type="button"
                    className="q-btn ghost danger"
                    disabled={busy}
                    onClick={() => void disconnect(account)}
                  >
                    {t("common:remove")}
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : null}
      {accounts
        .filter((account) => teamErrors[account.account_id])
        .map((account) => (
          <p key={account.account_id} className="q-warn" role="alert">
            {account.name}: {teamErrors[account.account_id]}
          </p>
        ))}
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("linear.keyLabel")}</div>
          {accounts.length === 0 && !error ? <div className="s">{t("linear.empty")}</div> : null}
        </div>
        <div className="ctl">
          <input
            className="q-input"
            type="password"
            aria-label={t("linear.keyLabel")}
            placeholder={t("linear.keyPlaceholder")}
            value={key}
            onChange={(event) => setKey(event.target.value)}
          />
          <button
            type="button"
            className="q-btn primary"
            disabled={busy || !key.trim()}
            onClick={() => void connect()}
          >
            <SwapLabel labels={[t("linear.connect"), t("common:checking")]} on={busy} />
          </button>
        </div>
      </div>
      {accounts.length > 0 && projects.length > 0 ? (
        <div className="q-group">
          <h2>{t("linear.teams")}</h2>
          <p className="desc">{t("linear.teamsHint")}</p>
          {projects.map((project) => {
            const mapping = mappings.find((candidate) => candidate.project_id === project.id);
            const value = mapping ? `${mapping.account_id}::${mapping.team_id}` : "";
            return (
              <div key={project.id} className="q-field">
                <div className="lab">
                  <div className="t">{project.name}</div>
                </div>
                <div className="ctl">
                  <ChipSelect
                    label={t("linear.teamFor", { project: project.name })}
                    value={value}
                    disabled={busy}
                    options={[
                      { value: "", label: t("linear.noTeam") },
                      ...accounts.flatMap((account) =>
                        (teams[account.account_id] ?? []).map((team) => ({
                          value: `${account.account_id}::${team.id}`,
                          label: `${accounts.length > 1 ? `${account.name} · ` : ""}${team.key} · ${team.name}`,
                        })),
                      ),
                    ]}
                    onChange={(next) => void chooseTeam(project.id, next)}
                  />
                </div>
              </div>
            );
          })}
        </div>
      ) : null}
    </div>
  );
}
