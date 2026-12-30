import { KeyRoundIcon } from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";

import { type ChipOption, ChipSelect } from "@/components/common/ChipSelect";
import { RefreshButton } from "@/components/common/RefreshButton";
import { SwapLabel, SwapText } from "@/components/common/SwapLabel";
import { noteAccountRemoved, noteAccountsAdded } from "@/features/forge/removedAccounts";
import { useProjects } from "@/features/projects/store";
import type { JiraAccount, JiraProject, JiraProjectBinding, Project } from "@/gen";
import { formatRelativeTime } from "@/lib/i18n/durations";
import { getClient, pushToast } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";

import { forgetIssueEdits } from "./issueEdits";
import { JiraApi, jiraSiteName } from "./jira";
import { type IssueRequest, issueError } from "./store";

const NO_PROJECTS: Project[] = [];

const defaultRequest: IssueRequest = (body) => getClient().request(body);

/** What one connection's project list came to. */
type Listed = { projects: JiraProject[]; hasMore: boolean; error: string | null };

/**
 * Settings → Source control: Jira Cloud accounts and each project's Jira
 * project. The token is validated by the daemon before it is stored and is
 * never shown again.
 */
export function JiraSettings({
  request = defaultRequest,
  machine = null,
  computer,
}: {
  request?: IssueRequest;
  /** The computer whose projects are listed (Settings, ADR-159); the one in front otherwise. */
  machine?: MachineKey | null;
  /** That computer's name: the token is kept there. */
  computer?: string;
} = {}) {
  const { t } = useTranslation(["settings", "common"]);
  const projects = useProjects((state) =>
    machine === null ? state.projects : (state.byMachine[machine]?.projects ?? NO_PROJECTS),
  );
  const [accounts, setAccounts] = useState<JiraAccount[]>([]);
  const [bindings, setBindings] = useState<JiraProjectBinding[]>([]);
  const [listed, setListed] = useState<Record<string, Listed>>({});
  const [site, setSite] = useState("");
  const [email, setEmail] = useState("");
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);
  // Always the computer this section is for: the token must not go elsewhere.
  const api = useMemo(() => new JiraApi(request), [request]);

  const load = useCallback(() => setReload((value) => value + 1), []);

  useEffect(() => {
    void reload;
    let cancelled = false;
    setLoading(true);
    void (async () => {
      try {
        const overview = await api.overview();
        if (cancelled) return;
        setAccounts(overview.accounts);
        setBindings(overview.bindings);
        setError(null);
        const lists = await Promise.all(
          overview.accounts.map(async (account): Promise<[string, Listed]> => {
            try {
              const found = await api.projects(account.account_id);
              return [account.account_id, { ...found, error: null }];
            } catch (cause) {
              return [
                account.account_id,
                { projects: [], hasMore: false, error: issueError(cause) },
              ];
            }
          }),
        );
        if (!cancelled) setListed(Object.fromEntries(lists));
      } catch (cause) {
        // Kept on the page, so a failed load never looks like "not connected".
        if (!cancelled) setError(issueError(cause));
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [reload, api]);

  const run = async (failed: string, action: () => Promise<void>) => {
    setBusy(true);
    try {
      await action();
    } catch (cause) {
      pushToast({ title: failed, description: issueError(cause), variant: "error" });
    } finally {
      setBusy(false);
    }
  };

  const ready = site.trim() !== "" && email.trim() !== "" && token.trim() !== "" && !busy;

  const connect = () =>
    run(t("jira.toast.rejected"), async () => {
      noteAccountsAdded(await api.connect(site.trim(), email.trim(), token.trim()));
      setToken("");
      setSite("");
      setEmail("");
      pushToast({ title: t("jira.toast.connected"), variant: "success" });
      load();
    });

  const choose = (projectId: string, value: string) =>
    run(t("jira.toast.projectFailed"), async () => {
      const [accountId, jiraProjectId] = value.split("::");
      setBindings(
        await api.setBinding(
          projectId,
          accountId && jiraProjectId
            ? { account_id: accountId, jira_project_id: jiraProjectId }
            : null,
        ),
      );
    });

  const optionLabel = (account: JiraAccount | undefined, project: JiraProject) => {
    const name = `${project.key} · ${project.name}`;
    return account && accounts.length > 1 ? `${jiraSiteName(account)} · ${name}` : name;
  };

  /** Every project a connection lists, and the chosen one when it is not among them. */
  const options = (binding: JiraProjectBinding | undefined) => {
    const all: ChipOption<string>[] = accounts.flatMap((account) =>
      (listed[account.account_id]?.projects ?? []).map((project) => ({
        value: `${account.account_id}::${project.id}`,
        label: optionLabel(account, project),
        ...(project.service_desk ? { hint: t("jira.serviceDesk") } : {}),
      })),
    );
    if (binding) {
      const value = `${binding.account_id}::${binding.project.id}`;
      if (!all.some((option) => option.value === value)) {
        const account = accounts.find((known) => known.account_id === binding.account_id);
        all.unshift({ value, label: optionLabel(account, binding.project) });
      }
    }
    return [{ value: "", label: t("jira.noProject") }, ...all];
  };

  return (
    <div className="q-group">
      <div className="q-group-head">
        <h2>Jira</h2>
        <RefreshButton
          onRefresh={load}
          disabled={loading}
          busy={loading}
          failed={error !== null || Object.values(listed).some((list) => list.error !== null)}
        />
      </div>
      <p className="desc">{t("jira.hint", { computer: computer ?? t("linear.thisComputer") })}</p>
      {error ? (
        <p className="q-warn" role="alert">
          {error}
        </p>
      ) : null}
      {accounts.length > 0 ? (
        <table className="q-tbl">
          <thead>
            <tr>
              <th>{t("jira.site")}</th>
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
                    <span style={{ fontWeight: 500 }}>{jiraSiteName(account)}</span>
                  </span>
                </td>
                <td data-label={t("linear.table.account")} className="q-muted">
                  {account.email}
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
                    onClick={() =>
                      void run(t("jira.toast.removeFailed"), async () => {
                        await api.remove(account.account_id);
                        noteAccountRemoved(account.account_id);
                        forgetIssueEdits(account.account_id);
                        load();
                      })
                    }
                  >
                    {t("common:remove")}
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : null}
      {accounts.map((account) => {
        const list = listed[account.account_id];
        if (!list?.error && !list?.hasMore) return null;
        return (
          <p key={account.account_id} className="q-warn" role={list.error ? "alert" : "note"}>
            {jiraSiteName(account)}: {list.error ?? t("jira.moreProjects")}
          </p>
        );
      })}
      <form
        className="q-field"
        aria-label={t("jira.connectForm")}
        onSubmit={(event) => {
          event.preventDefault();
          if (ready) void connect();
        }}
      >
        <div className="lab">
          <div className="t">{t("jira.connectForm")}</div>
          <div className="s">
            <SwapText
              texts={[t("jira.tokenHint"), t("jira.empty")]}
              on={accounts.length === 0 && !error && !loading}
            />
          </div>
        </div>
        <div className="ctl" style={{ flexWrap: "wrap" }}>
          <input
            className="q-input"
            aria-label={t("jira.site")}
            placeholder={t("jira.sitePlaceholder")}
            autoCapitalize="none"
            spellCheck={false}
            value={site}
            onChange={(event) => setSite(event.target.value)}
          />
          <input
            className="q-input"
            type="email"
            autoCapitalize="none"
            autoCorrect="off"
            aria-label={t("jira.email")}
            placeholder={t("jira.email")}
            value={email}
            onChange={(event) => setEmail(event.target.value)}
          />
          <input
            className="q-input"
            type="password"
            autoComplete="off"
            aria-label={t("jira.token")}
            placeholder={t("jira.token")}
            value={token}
            onChange={(event) => setToken(event.target.value)}
          />
          <button type="submit" className="q-btn primary" disabled={!ready}>
            <SwapLabel labels={[t("linear.connect"), t("common:checking")]} on={busy} />
          </button>
        </div>
      </form>
      {accounts.length > 0 && projects.length > 0 ? (
        <div className="q-group">
          <h2>{t("jira.projects")}</h2>
          <p className="desc">{t("jira.projectsHint")}</p>
          {projects.map((project) => {
            const binding = bindings.find((known) => known.project_id === project.id);
            return (
              <div key={project.id} className="q-field">
                <div className="lab">
                  <div className="t">{project.name}</div>
                </div>
                <div className="ctl">
                  <ChipSelect
                    label={t("jira.projectFor", { project: project.name })}
                    value={binding ? `${binding.account_id}::${binding.project.id}` : ""}
                    placeholder={t("jira.noProject")}
                    disabled={busy}
                    options={options(binding)}
                    onChange={(next) => void choose(project.id, next)}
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
