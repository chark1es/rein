import { useSyncExternalStore } from "react";

import type { ForgeChecksState, ForgePrSummary, ForgeReviewState } from "@/gen";
import { storedSetting } from "@/lib/storedSetting";
import { reviewVerdict } from "../store";

/** Which list the forge is asked for. */
export const PR_LISTS = ["open", "mine", "review", "branch"] as const;
export type PrList = (typeof PR_LISTS)[number];

export const CHECKS = ["any", "passing", "failing", "pending"] as const satisfies readonly (
  | "any"
  | ForgeChecksState
)[];
export const REVIEWS = [
  "any",
  "pending",
  "approved",
  "changes_requested",
] as const satisfies readonly ("any" | ForgeReviewState)[];
export const DRAFTS = ["any", "ready", "draft"] as const;

/** What narrows the loaded rows. The forge is not asked for these. */
export type PrRefine = {
  query: string;
  checks: (typeof CHECKS)[number];
  review: (typeof REVIEWS)[number];
  drafts: (typeof DRAFTS)[number];
};

/** A named view. It names no repository, so it works in every one. */
export type SavedPrView = PrRefine & { name: string; list: PrList };

export const NO_REFINE: PrRefine = { query: "", checks: "any", review: "any", drafts: "any" };

export function sameRefine(a: PrRefine, b: PrRefine): boolean {
  return (
    a.query.trim() === b.query.trim() &&
    a.checks === b.checks &&
    a.review === b.review &&
    a.drafts === b.drafts
  );
}

/** Every word must appear in the title, number, author or a branch name. */
export function matchesRefine(pr: ForgePrSummary, refine: PrRefine): boolean {
  if (refine.checks !== "any" && pr.checks !== refine.checks) return false;
  if (refine.review !== "any") {
    const verdict = reviewVerdict(pr);
    // One that is not known is shown under "No review shown", never as approved.
    if ((verdict === "unknown" ? "pending" : verdict) !== refine.review) return false;
  }
  const draft = pr.draft || pr.state === "draft";
  if (refine.drafts !== "any" && draft !== (refine.drafts === "draft")) return false;
  const text =
    `${pr.title} #${pr.number} ${pr.author} ${pr.head_branch} ${pr.base_branch}`.toLowerCase();
  return refine.query
    .toLowerCase()
    .split(/\s+/)
    .every((word) => text.includes(word));
}

export const VIEWS_KEY = "rein.pr-views.v1";
export const MAX_VIEWS = 50;
export const MAX_VIEW_NAME = 60;

const oneOf = <T extends string>(values: readonly T[], value: unknown, fallback: T): T =>
  values.find((known) => known === value) ?? fallback;

export function parseViews(raw: string | null): SavedPrView[] {
  try {
    const value: unknown = JSON.parse(raw ?? "null");
    if (!Array.isArray(value)) return [];
    return value.slice(0, MAX_VIEWS).flatMap((entry: Partial<SavedPrView> | null) => {
      const name = typeof entry?.name === "string" ? entry.name.trim() : "";
      if (!entry || !name) return [];
      return [
        {
          name: name.slice(0, MAX_VIEW_NAME),
          list: oneOf(PR_LISTS, entry.list, "open"),
          query: typeof entry.query === "string" ? entry.query : "",
          checks: oneOf(CHECKS, entry.checks, "any"),
          review: oneOf(REVIEWS, entry.review, "any"),
          drafts: oneOf(DRAFTS, entry.drafts, "any"),
        },
      ];
    });
  } catch {
    return [];
  }
}

const listeners = new Set<() => void>();
const setting = storedSetting<SavedPrView[]>({
  key: VIEWS_KEY,
  read: () => {
    try {
      return parseViews(window.localStorage.getItem(VIEWS_KEY));
    } catch {
      return [];
    }
  },
  write: (value) => window.localStorage.setItem(VIEWS_KEY, JSON.stringify(value)),
  onChange: () => {
    for (const listener of listeners) listener();
  },
});

/** Test hook: reads storage again, as a new page would. */
export const reloadViews = () => setting.reload();

export const sameName = (a: string, b: string) => a.trim().toLowerCase() === b.trim().toLowerCase();

/** Saves a view, replacing one of the same name. False when the list is full. */
export function saveView(view: SavedPrView): boolean {
  let saved = true;
  setting.update((latest) => {
    const others = latest.filter((known) => !sameName(known.name, view.name));
    saved = others.length < MAX_VIEWS;
    if (!saved) return latest;
    return [...others, { ...view, name: view.name.trim(), query: view.query.trim() }].sort((a, b) =>
      a.name.localeCompare(b.name),
    );
  });
  return saved;
}

export function deleteView(name: string): void {
  setting.update((latest) => latest.filter((known) => !sameName(known.name, name)));
}

export function useSavedViews(): SavedPrView[] {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    setting.get,
    setting.get,
  );
}
