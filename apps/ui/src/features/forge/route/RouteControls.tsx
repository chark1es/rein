import { GitPullRequestIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import type { ForgeRepoRef } from "@/gen";
import { accountName, forgeLabel } from "../store";
import type { PrRoute, RouteComputer } from "./usePrRoute";

/** Picks the computer this repository's pull requests go through. */
export function RoutePicker({
  route,
  repo,
  onChosen,
}: {
  route: PrRoute;
  repo: ForgeRepoRef;
  /** The rows on screen came from the computer before. */
  onChosen: () => void;
}) {
  const { t } = useTranslation("pullRequests");
  if (!route.choosable) return null;
  const current = route.machine ?? route.front;
  const hint = (computer: RouteComputer): string => {
    if (!computer.online) return t("route.notConnected");
    if (computer.account) return `@${accountName(computer.account)}`;
    if (computer.access === "reading") return t("route.reading");
    if (computer.access === "failed") return t("route.unread");
    return t("route.noAccount", { forge: forgeLabel(repo.forge) });
  };
  return (
    <ChipSelect
      label={t("route.label")}
      value={current}
      options={route.computers.map((computer) => ({
        value: computer.key,
        label: computer.name,
        hint: hint(computer),
        // The one in front stays available: it is the way back.
        disabled:
          computer.key !== current &&
          computer.key !== route.front &&
          !(computer.online && computer.account),
      }))}
      onChange={(key) => {
        if (key === current) return;
        route.choose(key);
        onChosen();
      }}
    />
  );
}

/** Shown when the computer in front has no account and another one does. */
export function RouteOffer({
  route,
  repo,
  onChosen,
}: {
  route: PrRoute;
  repo: ForgeRepoRef;
  onChosen: () => void;
}) {
  const { t } = useTranslation("pullRequests");
  return (
    <div className="q-center-empty">
      <div className="q-empty w-105">
        <GitPullRequestIcon className="q-icon s22 q-faint" strokeWidth={1.5} aria-hidden />
        <h3>
          {t("route.offerTitle", {
            computer: route.frontName,
            repo: `${repo.owner}/${repo.repo}`,
          })}
        </h3>
        <p>{t("route.offerBody")}</p>
        <div className="flex flex-wrap justify-center gap-1.5">
          {route.offers.map((computer) => (
            <button
              key={computer.key}
              type="button"
              className="q-btn secondary"
              onClick={() => {
                route.choose(computer.key);
                onChosen();
              }}
            >
              {t("route.offerUse", {
                computer: computer.name,
                username: computer.account ? accountName(computer.account) : "",
              })}
            </button>
          ))}
        </div>
      </div>
    </div>
  );
}

/** Picks the account when several on the page's computer serve the repository. */
export function AccountPicker({ route, repo }: { route: PrRoute; repo: ForgeRepoRef }) {
  const { t } = useTranslation("pullRequests");
  const { account, candidates } = route.account;
  if (candidates.length < 2) return null;
  const names = candidates.map(accountName);
  return (
    <ChipSelect
      label={t("account.label", { repo: `${repo.owner}/${repo.repo}` })}
      value={account?.account_id ?? ""}
      options={candidates.map((candidate) => {
        const name = accountName(candidate);
        // Two credentials of one login differ only in their id.
        const shared = names.filter((other) => other === name).length > 1;
        const hint = shared ? candidate.account_id : candidate.display_name;
        return {
          value: candidate.account_id,
          label: name,
          ...(hint && hint !== name ? { hint } : {}),
        };
      })}
      onChange={route.chooseAccount}
    />
  );
}

/** Shown when the account chosen for the repository is no longer connected. */
export function AccountQuestion({ route, repo }: { route: PrRoute; repo: ForgeRepoRef }) {
  const { t } = useTranslation("pullRequests");
  return (
    <div className="q-center-empty">
      <div className="q-empty w-105">
        <GitPullRequestIcon className="q-icon s22 q-faint" strokeWidth={1.5} aria-hidden />
        <h3>{t("account.askTitle", { repo: `${repo.owner}/${repo.repo}` })}</h3>
        <p>{t("account.askBody", { computer: route.name })}</p>
        <div className="flex flex-wrap justify-center gap-1.5">
          {route.account.candidates.map((candidate) => (
            <button
              key={candidate.account_id}
              type="button"
              className="q-btn secondary"
              onClick={() => route.chooseAccount(candidate.account_id)}
            >
              {t("account.use", { username: accountName(candidate) })}
            </button>
          ))}
        </div>
      </div>
    </div>
  );
}

/** Says whose account a pull request is read and changed with, when that is not plain. */
export function RouteNote({ route }: { route: PrRoute }) {
  const { t } = useTranslation("pullRequests");
  const { account, candidates } = route.account;
  if (!route.away) {
    if (!account || candidates.length < 2) return null;
    return (
      <p className="q-faint text-xs" role="status">
        {t("account.actingAs", { username: accountName(account) })}
      </p>
    );
  }
  return (
    <p className={route.online ? "q-faint text-xs" : "q-warn text-xs"} role="status">
      {!route.online
        ? t("route.offline", { computer: route.name })
        : account
          ? t("route.throughAs", { computer: route.name, username: accountName(account) })
          : t("route.through", { computer: route.name })}
    </p>
  );
}
