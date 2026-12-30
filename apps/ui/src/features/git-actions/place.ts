import type { TFunction } from "i18next";

import type { GitThreadStatus } from "@/gen";

/**
 * Where a pull fetches from, when that is not the address a push goes to, which
 * {@link placeText} names. The daemon says so only then.
 */
export function fetchText(t: TFunction<"dialogs">, status: GitThreadStatus): string | null {
  const url = status.push_target?.fetch_url;
  return url ? t("git.fetchesFrom", { url }) : null;
}

/**
 * The branch, its commit and where a push of it goes, for whoever is about to
 * press: `feature · a1b2c3d → origin (https://…)`. The address is whole, since
 * two of them can differ in any part. Null from a daemon that names neither.
 */
export function placeText(t: TFunction<"dialogs">, status: GitThreadStatus): string | null {
  const { head_commit: head, push_target: target } = status;
  if (head === undefined && !target) return null;
  const from = [
    status.branch ?? t("git.noBranch"),
    head === undefined ? null : head.slice(0, 7) || t("git.noCommitYet"),
  ].filter((part) => part !== null);
  const to = target ? ` → ${target.remote}${target.url ? ` (${target.url})` : ""}` : "";
  return from.join(" · ") + to;
}
