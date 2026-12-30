import { KeyRoundIcon, PlusIcon, RefreshCwIcon } from "lucide-react";
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Trans, useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { RefreshButton } from "@/components/common/RefreshButton";
import { SwapLabel } from "@/components/common/SwapLabel";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { forgetAccountDrafts } from "@/features/forge/commentDrafts";
import { noteAccountRemoved, noteAccountsAdded } from "@/features/forge/removedAccounts";
import { baseUrlsMatch, type ForgeAccounts, ForgeApi, forgeLabel } from "@/features/forge/store";
import { forgetIssueEdits } from "@/features/issues/issueEdits";
import { EachComputer } from "@/features/settingsScope/ScopedPage";
import { SectionOnline } from "@/features/settingsScope/sectionLink";
import type {
  ForgeAccount,
  ForgeCredentialSource,
  ForgeDeviceFlow,
  ForgeKind,
  ForgeRemote,
  ForgeRepoRef,
  ThreadSummary,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { formatList, i18n } from "@/lib/i18n";
import { formatRelativeTime } from "@/lib/i18n/durations";
import { getClient, getState, pushToast, sliceFor, useApp } from "@/lib/store/appStore";

const NO_THREADS: Record<string, ThreadSummary> = {};

const api = (client: ReinClient) => new ForgeApi((request) => client.request(request));

/**
 * The computer whose forge accounts this part of the page shows (ADR-159):
 * credentials stay on the computer that uses them, so each computer has its
 * own section. Outside one it is the computer in front.
 */
const ForgeClientContext = createContext<ReinClient | null>(null);

function useForgeClient(): ReinClient {
  return useContext(ForgeClientContext) ?? getClient();
}

/** The forges a token connects. Cursor Origin takes none: see its import. */
const TOKEN_FORGES: ForgeKind[] = [
  "github",
  "gitlab",
  "gitea",
  "forgejo",
  "bitbucket",
  "bitbucket_data_center",
  "azure_devops",
  "gitcafe",
  "tanstack_source",
];

/**
 * Forges a computer offers only when its daemon lists them: an older daemon
 * does not know them, and TanStack Source is a beta its operator turns on.
 */
const LISTED_FORGES: ReadonlySet<ForgeKind> = new Set<ForgeKind>([
  "bitbucket_data_center",
  "gitcafe",
  "cursor_origin",
  "tanstack_source",
]);

function isOffered(data: ForgeAccounts, forge: ForgeKind): boolean {
  return !LISTED_FORGES.has(forge) || data.capabilities.some((entry) => entry.forge === forge);
}

/** The forges whose own CLI can connect an account, and its command. */
const IMPORT_CLIS: { forge: ForgeKind; cli: string }[] = [
  { forge: "github", cli: "gh" },
  { forge: "gitlab", cli: "glab" },
  { forge: "gitcafe", cli: "cafe" },
  { forge: "cursor_origin", cli: "origin" },
  { forge: "tanstack_source", cli: "src" },
];

const cliOf = (forge: ForgeKind) =>
  IMPORT_CLIS.find((entry) => entry.forge === forge)?.cli ?? forge;

/** Forges with one address, which the form shows but does not let anyone change. */
const FIXED_BASE: ReadonlySet<ForgeKind> = new Set<ForgeKind>(["tanstack_source"]);

const DEFAULT_BASE: Record<ForgeKind, string> = {
  github: "https://github.com",
  gitlab: "https://gitlab.com",
  gitea: "https://gitea.example.com",
  forgejo: "https://forgejo.example.com",
  bitbucket: "https://bitbucket.org",
  azure_devops: "https://dev.azure.com",
  bitbucket_data_center: "https://bitbucket.example.com",
  gitcafe: "https://git.cafe",
  cursor_origin: "https://cursor.com/codebase",
  tanstack_source: "https://source.tanstack.com",
};

/** OAuth device flow is a GitHub dotcom feature in this build. */
function supportsDeviceFlow(accounts: ForgeAccounts, base: string): boolean {
  const github = accounts.capabilities.find((entry) => entry.forge === "github");
  return (
    Boolean(github?.capabilities.device_flow) && base.replace(/\/$/, "") === "https://github.com"
  );
}

function sourceLabel(source: ForgeCredentialSource): string {
  return i18n.t(`settings:forges.source.${source}`);
}

/** "@name" after a forge, when the account reported one. */
function asUser(username: string | null | undefined): string {
  return username ? i18n.t("settings:forges.asUser", { username }) : "";
}

/** Scopes that reach beyond the pull requests this surface needs. */
function broadScopes(scopes: string[]): string[] {
  return scopes.filter((scope) =>
    ["repo", "admin:org", "write:org", "api", "sudo", "delete_repo"].includes(scope),
  );
}

function AccountsTableHead() {
  const { t } = useTranslation(["settings", "common"]);
  return (
    <thead>
      <tr>
        <th>{t("forges.table.account")}</th>
        <th>{t("forges.table.host")}</th>
        <th>{t("forges.table.scopes")}</th>
        <th>{t("forges.table.added")}</th>
        <th />
      </tr>
    </thead>
  );
}

/** The accounts table while it loads: the real header, rows of bars per column. */
function AccountsTableSkeleton({ label }: { label: string }) {
  return (
    <LoadingState label={label}>
      <table className="q-tbl">
        <AccountsTableHead />
        <tbody>
          {["44%", "58%"].map((width) => (
            <tr key={width}>
              <td>
                <span className="q-cell-id">
                  <Skeleton shape="block" width={14} height={14} style={{ borderRadius: 3 }} />
                  <Skeleton width={140} height={10} />
                </span>
              </td>
              <td>
                <Skeleton width={150} height={9} />
              </td>
              <td>
                <Skeleton width={width} height={9} />
              </td>
              <td>
                <Skeleton width={48} height={9} />
              </td>
              <td className="r pr-0">
                <Skeleton shape="block" width={64} height={28} style={{ marginLeft: "auto" }} />
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </LoadingState>
  );
}

function AccountsTable({
  accounts,
  onRemove,
}: {
  accounts: ForgeAccount[];
  onRemove: (account: ForgeAccount) => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  if (accounts.length === 0) {
    return <p className="q-muted text-sm mt-1 mx-0 mb-4">{t("forges.noAccounts")}</p>;
  }
  return (
    <table className="q-tbl">
      <AccountsTableHead />
      <tbody>
        {accounts.map((account) => {
          const broad = broadScopes(account.scopes);
          return (
            <tr key={account.account_id}>
              <td>
                <span className="q-cell-id">
                  <KeyRoundIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
                  <span>
                    <span className="font-medium">
                      {account.display_name ?? account.username ?? forgeLabel(account.forge)}
                    </span>
                    <span className="q-faint"> · {sourceLabel(account.source)}</span>
                    {account.username && account.display_name ? (
                      <span className="q-faint"> · @{account.username}</span>
                    ) : null}
                  </span>
                </span>
              </td>
              <td data-label={t("forges.table.host")}>
                <span className="q-mono q-muted" style={{ fontSize: 12 }}>
                  {account.base_url}
                </span>
                <span className="q-faint"> · {forgeLabel(account.forge)}</span>
              </td>
              <td data-label={t("forges.table.scopes")}>
                {account.scopes.length === 0 ? (
                  <span className="q-faint">{t("forges.notReported")}</span>
                ) : broad.length > 0 ? (
                  <span
                    className="q-warn"
                    title={t("forges.broadScopesTitle", { scopes: formatList(broad) })}
                  >
                    {formatList(broad, "conjunction", "narrow")} · {t("forges.broaderThanNeeded")}
                  </span>
                ) : (
                  <span className="q-muted">
                    {formatList(account.scopes, "conjunction", "narrow")}
                  </span>
                )}
              </td>
              <td data-label={t("forges.table.added")} className="q-muted">
                {formatRelativeTime(account.created_at, Date.now(), {
                  numeric: "auto",
                  style: "short",
                })}
              </td>
              <td className="r pr-0">
                <button
                  type="button"
                  className="q-btn ghost danger"
                  aria-label={t("forges.removeLabel", {
                    name: account.display_name ?? account.username ?? forgeLabel(account.forge),
                  })}
                  onClick={() => onRemove(account)}
                >
                  {t("common:remove")}
                </button>
              </td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}

const CAFE_HOSTS = [DEFAULT_BASE.gitcafe, "https://staging.git.cafe"].map((url) => ({
  value: url,
  label: url,
}));

function AddAccountForm({
  forge,
  setForge,
  cafeBase,
  setCafeBase,
  onAdded,
  repositories,
  forges,
}: {
  onAdded: () => void;
  repositories: ForgeRemote[];
  forges: ForgeKind[];
  forge: ForgeKind;
  setForge: (forge: ForgeKind) => void;
  cafeBase: string;
  setCafeBase: (url: string) => void;
}) {
  const forgeClient = useForgeClient();
  const { t } = useTranslation(["settings", "common"]);
  const [customBase, setBaseUrl] = useState(DEFAULT_BASE.github);
  const baseUrl = forge === "gitcafe" ? cafeBase : customBase;
  const [username, setUsername] = useState("");
  const [token, setToken] = useState("");
  const [repositoryKey, setRepositoryKey] = useState("");
  const [busy, setBusy] = useState(false);

  const changeForge = (next: ForgeKind) => {
    // Keep a deliberate self-hosted URL, replace a default one. A forge with
    // one address always gets its own.
    setBaseUrl((current) =>
      next === "gitcafe" ||
      FIXED_BASE.has(next) ||
      current === DEFAULT_BASE[forge] ||
      current.trim() === ""
        ? DEFAULT_BASE[next]
        : current,
    );
    // A credential typed for one service must not follow a change of host.
    if (next !== forge) setToken("");
    setForge(next);
  };

  const missingOrganization =
    forge === "azure_devops" && baseUrl.trim().replace(/\/$/, "") === "https://dev.azure.com";

  // The detected workspace remotes for this host. Bitbucket access tokens need
  // one because they cannot read `/user` or `/user/workspaces`; with several
  // checkouts the person picks which repository proves the token.
  const normalizedBase = baseUrl.trim().replace(/\/$/, "");
  const candidateRepos: ForgeRepoRef[] =
    forge === "bitbucket"
      ? repositories
          .filter(
            (remote) =>
              remote.repo.forge === "bitbucket" &&
              remote.repo.base_url.replace(/\/$/, "") === normalizedBase,
          )
          .map((remote) => remote.repo)
      : [];
  const repositoryName = (repo: ForgeRepoRef) => `${repo.owner}/${repo.repo}`;
  const detectedRepo: ForgeRepoRef | null =
    candidateRepos.find((repo) => repositoryName(repo) === repositoryKey) ??
    candidateRepos[0] ??
    null;
  const accessTokenWithoutRepository =
    forge === "bitbucket" && username.trim() === "" && detectedRepo === null;

  const submit = async () => {
    if (
      token.trim() === "" ||
      baseUrl.trim() === "" ||
      busy ||
      missingOrganization ||
      accessTokenWithoutRepository
    ) {
      return;
    }
    setBusy(true);
    try {
      const account = await api(forgeClient).addAccount(
        forge,
        normalizedBase,
        token.trim(),
        forge === "bitbucket" ? username.trim() || null : null,
        detectedRepo,
      );
      noteAccountsAdded([account]);
      // The token is written once and never read back, and the email is
      // cleared so the next account starts from an empty form.
      setToken("");
      setUsername("");
      pushToast({
        title: t("forges.toast.added", {
          forge: forgeLabel(forge),
          user: asUser(account.username),
        }),
        variant: "success",
      });
      onAdded();
    } catch (cause) {
      pushToast({
        title: t("forges.toast.addFailed"),
        description: cause instanceof Error ? cause.message : String(cause),
        variant: "error",
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="q-group">
      <h2>{t("forges.add.title")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("forges.add.forge")}</div>
          <div className="s">
            {t(`forges.scopes.${forge}`)}
            {forge === "bitbucket" ? ` ${t("forges.add.bitbucketNote")}` : null}
          </div>
        </div>
        <div className="ctl">
          <ChipSelect
            label={t("forges.add.forge")}
            value={forge}
            options={forges.map((kind) => ({ value: kind, label: forgeLabel(kind) }))}
            onChange={changeForge}
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("forges.add.baseUrl")}</div>
          <div className="s">
            {forge === "azure_devops"
              ? t("forges.add.baseUrlAzure")
              : forge === "bitbucket"
                ? t("forges.add.baseUrlBitbucket")
                : forge === "bitbucket_data_center"
                  ? t("forges.add.baseUrlDataCenter")
                  : forge === "gitcafe"
                    ? t("forges.add.baseUrlCafe")
                    : FIXED_BASE.has(forge)
                      ? t("forges.add.baseUrlFixed", { forge: forgeLabel(forge) })
                      : t("forges.add.baseUrlSelfHosted")}
          </div>
        </div>
        <div className="ctl">
          {forge === "gitcafe" ? (
            <ChipSelect
              label={t("forges.add.baseUrlLabel")}
              value={cafeBase}
              options={CAFE_HOSTS}
              disabled={busy}
              onChange={(url) => {
                if (url !== cafeBase) setToken("");
                setCafeBase(url);
              }}
            />
          ) : (
            <input
              className="q-input q-mono"
              aria-label={t("forges.add.baseUrlLabel")}
              spellCheck={false}
              autoCapitalize="none"
              autoCorrect="off"
              value={baseUrl}
              readOnly={FIXED_BASE.has(forge)}
              onChange={(event) => setBaseUrl(event.target.value)}
              placeholder={DEFAULT_BASE[forge]}
            />
          )}
        </div>
      </div>
      {forge === "bitbucket" ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("forges.add.email")}</div>
            <div className="s">{t("forges.add.emailHint")}</div>
          </div>
          <div className="ctl">
            <input
              className="q-input q-mono"
              autoComplete="username"
              aria-label={t("forges.add.email")}
              spellCheck={false}
              autoCapitalize="none"
              autoCorrect="off"
              value={username}
              onChange={(event) => setUsername(event.target.value)}
              placeholder="you@example.com"
            />
            {accessTokenWithoutRepository ? (
              <span className="q-warn text-xs block">{t("forges.add.needsRepository")}</span>
            ) : null}
          </div>
        </div>
      ) : null}
      {forge === "bitbucket" && candidateRepos.length > 1 ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("forges.add.validateAgainst")}</div>
            <div className="s">{t("forges.add.validateAgainstHint")}</div>
          </div>
          <div className="ctl">
            <ChipSelect
              label={t("forges.add.validateAgainstLabel")}
              value={detectedRepo ? repositoryName(detectedRepo) : ""}
              options={candidateRepos.map((repo) => ({
                value: repositoryName(repo),
                label: repositoryName(repo),
              }))}
              onChange={setRepositoryKey}
            />
          </div>
        </div>
      ) : null}
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("forges.add.token")}</div>
          <div className="s">{t("forges.add.tokenHint")}</div>
        </div>
        <div className="ctl">
          <input
            className="q-input q-mono"
            type="password"
            autoComplete="off"
            aria-label={t("forges.add.tokenLabel")}
            value={token}
            onChange={(event) => setToken(event.target.value)}
            placeholder={t("forges.add.tokenPlaceholder")}
          />
          <button
            type="button"
            className="q-btn primary"
            disabled={
              busy ||
              token.trim() === "" ||
              baseUrl.trim() === "" ||
              missingOrganization ||
              accessTokenWithoutRepository
            }
            onClick={() => void submit()}
          >
            <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            <SwapLabel labels={[t("forges.add.button"), t("common:checking")]} on={busy} />
          </button>
          {missingOrganization ? (
            <span className="q-warn text-xs">{t("forges.add.missingOrganization")}</span>
          ) : null}
        </div>
      </div>
    </div>
  );
}

function DeviceFlow({ baseUrl, onComplete }: { baseUrl: string; onComplete: () => void }) {
  const forgeClient = useForgeClient();
  const { t } = useTranslation(["settings", "common"]);
  const [flow, setFlow] = useState<ForgeDeviceFlow | null>(null);
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState<string | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const cancelled = useRef(false);

  useEffect(() => {
    cancelled.current = false;
    return () => {
      cancelled.current = true;
      if (timer.current) clearTimeout(timer.current);
    };
  }, []);

  const start = async () => {
    setBusy(true);
    setStatus(null);
    try {
      setFlow(await api(forgeClient).startDeviceFlow(baseUrl));
    } catch (cause) {
      pushToast({
        title: t("forges.device.startFailed"),
        description: cause instanceof Error ? cause.message : t("forges.device.needsClientId"),
        variant: "error",
      });
    } finally {
      setBusy(false);
    }
  };

  // Poll on the interval the provider asked for. The flow keeps going only
  // while this component is mounted, so closing Settings stops the polling.
  useEffect(() => {
    if (!flow) return;
    let delay = Math.max(1, flow.interval) * 1000;
    const poll = async () => {
      if (cancelled.current) return;
      try {
        const result = await api(forgeClient).pollDeviceFlow(flow.flow_id);
        if (cancelled.current) return;
        switch (result.state) {
          case "pending":
            delay = Math.max(1, result.interval) * 1000;
            timer.current = setTimeout(() => void poll(), delay);
            break;
          case "slow_down":
            delay = Math.max(1, result.interval) * 1000;
            setStatus(i18n.t("settings:forges.device.slowDown"));
            timer.current = setTimeout(() => void poll(), delay);
            break;
          case "complete":
            setFlow(null);
            noteAccountsAdded([result.account]);
            pushToast({
              title: i18n.t("settings:forges.toast.connected", {
                forge: forgeLabel(result.account.forge),
                user: asUser(result.account.username),
              }),
              variant: "success",
            });
            onComplete();
            break;
          case "expired":
            setFlow(null);
            setStatus(i18n.t("settings:forges.device.expired"));
            break;
          case "denied":
            setFlow(null);
            setStatus(result.message);
            break;
        }
      } catch (cause) {
        if (cancelled.current) return;
        setFlow(null);
        setStatus(cause instanceof Error ? cause.message : String(cause));
      }
    };
    timer.current = setTimeout(() => void poll(), delay);
    return () => {
      if (timer.current) clearTimeout(timer.current);
    };
  }, [flow, onComplete, forgeClient]);

  return (
    <div className="q-group">
      <h2>{t("forges.device.title")}</h2>
      {flow ? (
        <div className="q-field q-field-auto">
          <div className="lab">
            <div className="s">
              <Trans
                t={t}
                i18nKey="forges.device.enterCode"
                count={Math.ceil(flow.expires_in / 60)}
                values={{ uri: flow.verification_uri }}
                components={{
                  link: (
                    // biome-ignore lint/a11y/useAnchorContent: Trans fills the link with the URI
                    <a
                      className="q-accent"
                      href={flow.verification_uri}
                      target="_blank"
                      rel="noopener noreferrer"
                    />
                  ),
                }}
              />
            </div>
            <div className="s flex items-center gap-1.5">
              <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("forges.device.waiting")}
            </div>
          </div>
          <div className="ctl">
            <span className="q-code-big mr-2">{flow.user_code}</span>
            <button type="button" className="q-btn secondary" onClick={() => setFlow(null)}>
              {t("forges.device.stop")}
            </button>
          </div>
        </div>
      ) : (
        <div className="q-field q-field-auto">
          <div className="lab">
            <div className="s">{t("forges.device.hint")}</div>
            {status ? <div className="s q-warn">{status}</div> : null}
          </div>
          <div className="ctl">
            <button
              type="button"
              className="q-btn secondary"
              disabled={busy}
              onClick={() => void start()}
            >
              <SwapLabel
                labels={[t("forges.device.start"), t("forges.device.starting")]}
                on={busy}
              />
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

export function ForgeSettings() {
  const { t } = useTranslation(["settings", "common"]);
  return (
    <div className="q-form wide">
      <h1>{t("forges.title")}</h1>
      <p className="lead">{t("forges.lead")}</p>
      <EachComputer>
        {(part) => (
          <ForgeClientContext.Provider value={part.client}>
            <ComputerForges computer={part.computer.key} />
          </ForgeClientContext.Provider>
        )}
      </EachComputer>
    </div>
  );
}

/** One computer's forge accounts, read and changed through its own client. */
function ComputerForges({ computer }: { computer: string }) {
  const forgeClient = useForgeClient();
  const { t } = useTranslation(["settings", "common"]);
  // This computer's own threads say which repositories it works in.
  const threads = useApp((state) => sliceFor(computer, state)?.threads ?? NO_THREADS);
  const [repositories, setRepositories] = useState<ForgeRemote[]>([]);
  const [data, setData] = useState<ForgeAccounts>({
    accounts: [],
    capabilities: [],
    linear: null,
  });
  const [loading, setLoading] = useState(true);
  // Whether the first read ended, either way: until then nobody knows how long
  // the table is, so what stands under it waits (ADR-299).
  const [answered, setAnswered] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);
  const online = useContext(SectionOnline);
  const [removing, setRemoving] = useState<ForgeAccount | null>(null);
  const [tokenForge, setTokenForge] = useState<ForgeKind>("github");
  // One host per computer, shared by the token form and CLI import.
  const [cafeBase, setCafeBase] = useState(DEFAULT_BASE.gitcafe);
  const [importForge, setImportForge] = useState<ForgeKind | null>(null);
  const [importing, setImporting] = useState(false);

  const load = useCallback(() => setReload((value) => value + 1), []);

  const workspaceKey = useMemo(
    () =>
      [
        ...new Set(
          Object.values(threads)
            .map((thread) => thread.workspace_path)
            .filter(Boolean),
        ),
      ]
        .sort()
        .join("\n"),
    [threads],
  );

  // The detected workspace remotes let a Bitbucket access token be validated
  // against its repository even though it cannot read the account.
  useEffect(() => {
    if (!workspaceKey) {
      setRepositories([]);
      return;
    }
    let cancelled = false;
    void (async () => {
      const found: ForgeRemote[] = [];
      for (const workspace of workspaceKey.split("\n")) {
        try {
          found.push(...(await api(forgeClient).detectRepo(workspace)));
        } catch {
          // A workspace without a forge remote is not an error.
        }
      }
      if (cancelled) return;
      setRepositories([
        ...new Map(
          found.map((remote) => [
            `${remote.repo.forge}:${remote.repo.base_url}:${remote.repo.owner}/${remote.repo.repo}`,
            remote,
          ]),
        ).values(),
      ]);
    })();
    return () => {
      cancelled = true;
    };
  }, [workspaceKey, forgeClient]);

  useEffect(() => {
    void reload;
    if (!online) return;
    let cancelled = false;
    setLoading(true);
    api(forgeClient)
      .accounts()
      .then((result) => {
        if (cancelled) return;
        setData(result);
        setError(null);
        setLoading(false);
        setAnswered(true);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        setError(cause instanceof Error ? cause.message : String(cause));
        setLoading(false);
        setAnswered(true);
      });
    return () => {
      cancelled = true;
    };
  }, [reload, forgeClient, online]);

  const remove = async (account: ForgeAccount) => {
    try {
      await api(forgeClient).removeAccount(account.account_id);
      // Drafts from before they were kept by account are this one's where no
      // other account could have written them.
      const alone =
        Object.keys(getState().machines).length <= 1 &&
        !data?.accounts.some(
          (other) =>
            other.account_id !== account.account_id &&
            other.forge === account.forge &&
            baseUrlsMatch(account.forge, other.base_url, account.base_url),
        );
      noteAccountRemoved(account.account_id);
      forgetAccountDrafts(account.account_id, alone ? account : null);
      forgetIssueEdits(account.account_id);
      pushToast({
        title: t("forges.toast.removed", {
          name: account.display_name ?? account.username ?? forgeLabel(account.forge),
        }),
        variant: "success",
      });
      load();
    } catch (cause) {
      pushToast({
        title: t("forges.toast.removeFailed"),
        description: cause instanceof Error ? cause.message : String(cause),
        variant: "error",
      });
    }
  };

  const importCli = async (forge: ForgeKind) => {
    setImporting(true);
    try {
      const account = await api(forgeClient).importCli(
        forge,
        forge === "gitcafe" ? cafeBase : null,
      );
      pushToast({
        title: t("forges.toast.imported", {
          forge: forgeLabel(forge),
          user: asUser(account.username),
        }),
        variant: "success",
      });
      load();
    } catch (cause) {
      pushToast({
        title: t("forges.toast.importFailed", { cli: cliOf(forge) }),
        description: cause instanceof Error ? cause.message : String(cause),
        variant: "error",
      });
    } finally {
      setImporting(false);
    }
  };

  const deviceFlow = supportsDeviceFlow(data, DEFAULT_BASE.github);
  const tokenForges = TOKEN_FORGES.filter((forge) => isOffered(data, forge));
  // The Origin CLI's login serves the whole computer, so it connects once.
  const importClis = IMPORT_CLIS.filter(
    ({ forge }) =>
      isOffered(data, forge) &&
      !(
        forge === "cursor_origin" &&
        data.accounts.some((account) => account.forge === "cursor_origin")
      ),
  );

  return (
    <>
      <div className="q-group">
        <div className="q-group-head">
          <h2>{t("forges.accounts")}</h2>
          <RefreshButton
            onRefresh={load}
            disabled={loading}
            busy={loading}
            failed={error !== null}
          />
        </div>
        {error ? <p className="q-warn">{error}</p> : null}
        {/* A refresh keeps the table it had until the new one is there. */}
        {!answered ? (
          <AccountsTableSkeleton label={t("common:loading")} />
        ) : error && data.accounts.length === 0 ? null : (
          <AccountsTable accounts={data.accounts} onRemove={setRemoving} />
        )}
      </div>

      {answered ? (
        <>
          <AddAccountForm
            forge={tokenForge}
            setForge={setTokenForge}
            cafeBase={cafeBase}
            setCafeBase={setCafeBase}
            onAdded={load}
            repositories={repositories}
            forges={tokenForges}
          />

          <div className="q-group">
            <h2>{t("forges.import.title")}</h2>
            <div className="q-field q-field-auto">
              <div className="lab">
                <div className="s">{t("forges.import.hint")}</div>
                {importClis.some(({ forge }) => forge === "cursor_origin") ? (
                  <div className="s">{t("forges.import.originHint")}</div>
                ) : null}
              </div>
              <div className="ctl flex-wrap">
                {importClis.map(({ forge, cli }) => (
                  <span key={forge} className="inline-flex items-center gap-2">
                    {forge === "gitcafe" && tokenForge !== "gitcafe" ? (
                      <ChipSelect
                        label={t("forges.import.cafeHost")}
                        value={cafeBase}
                        options={CAFE_HOSTS}
                        onChange={setCafeBase}
                        disabled={importing}
                      />
                    ) : null}
                    <button
                      type="button"
                      className="q-btn secondary"
                      disabled={importing}
                      onClick={() => setImportForge(forge)}
                    >
                      {forge === "cursor_origin"
                        ? t("forges.import.connectOrigin")
                        : t("forges.import.from", { cli })}
                    </button>
                  </span>
                ))}
              </div>
            </div>
          </div>

          {deviceFlow ? <DeviceFlow baseUrl={DEFAULT_BASE.github} onComplete={load} /> : null}

          <div className="q-group">
            <h2>{t("forges.leastPrivilege")}</h2>
            <p className="desc">{t("forges.leastPrivilegeHint")}</p>
          </div>
        </>
      ) : null}

      <ConfirmDialog
        open={removing !== null}
        title={t("forges.remove.title", { forge: removing ? forgeLabel(removing.forge) : "" })}
        description={
          removing
            ? removing.source === "origin_cli"
              ? t("forges.remove.originDescription")
              : t("forges.remove.description", { url: removing.base_url })
            : ""
        }
        confirmLabel={t("forges.remove.button")}
        onOpenChange={(open) => {
          if (!open) setRemoving(null);
        }}
        onConfirm={() => {
          if (removing) void remove(removing);
          setRemoving(null);
        }}
      />

      <ConfirmDialog
        open={importForge !== null}
        title={
          importForge === "cursor_origin"
            ? t("forges.import.originTitle")
            : importForge === "gitcafe"
              ? t("forges.import.cafeTitle", { host: cafeBase })
              : t("forges.import.confirmTitle", { cli: importForge ? cliOf(importForge) : "" })
        }
        description={
          importForge === "cursor_origin"
            ? t("forges.import.originDescription")
            : importForge
              ? t("forges.import.confirmDescription", { cli: cliOf(importForge) })
              : ""
        }
        confirmLabel={
          importForge === "cursor_origin"
            ? t("forges.import.connectOrigin")
            : t("forges.import.confirmButton")
        }
        onOpenChange={(open) => {
          if (!open) setImportForge(null);
        }}
        onConfirm={() => {
          if (importForge) void importCli(importForge);
          setImportForge(null);
        }}
      />
    </>
  );
}
