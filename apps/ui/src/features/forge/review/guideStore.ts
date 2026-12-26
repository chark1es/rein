import { useSyncExternalStore } from "react";

import type { ForgeFileDiff, ForgeRepoRef, HarnessKind } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { activeLocale, i18n } from "@/lib/i18n";
import type { MachineKey } from "@/lib/store/machines";
import { storedSetting } from "@/lib/storedSetting";
import { ForgeApi, mergeDiffPages } from "../store";
import { prKey } from "./fingerprint";
import { type Guide, type GuideStep, guideDraft, guideInstructions, newGuide } from "./guide";

/** Account ids are local to the computer that reads the pull request. */
export type GuideSource = { machine: MachineKey; accountId: string };

export function guideKey(repo: ForgeRepoRef, number: number, source: GuideSource): string {
  return JSON.stringify([source.machine, source.accountId, prKey(repo, number)]);
}

export const GUIDES_KEY = "rein.pr-guides.v1";
export const MAX_GUIDES = 20;
/** Diff pages read for one guide. The model cannot take in more anyway. */
const MAX_PAGES = 10;
/** The daemon gives the model 120 seconds. */
const WRITE_TIMEOUT_MS = 130_000;

type Guides = Record<string, Guide>;

function isStep(value: unknown): value is GuideStep {
  const step = value as Partial<GuideStep> | null;
  return (
    typeof step?.title === "string" &&
    typeof step.about === "string" &&
    Array.isArray(step.files) &&
    step.files.every((path) => typeof path === "string")
  );
}

function isGuide(value: unknown): value is Guide {
  const guide = value as Partial<Guide> | null;
  return (
    typeof guide?.at === "number" &&
    (guide.head === null || typeof guide.head === "string") &&
    typeof guide.writer === "string" &&
    typeof guide.summary === "string" &&
    typeof guide.step === "number" &&
    typeof guide.partial === "boolean" &&
    Boolean(guide.files) &&
    typeof guide.files === "object" &&
    Array.isArray(guide.steps) &&
    guide.steps.length > 0 &&
    guide.steps.every(isStep)
  );
}

export function parseGuides(raw: string | null): Guides {
  try {
    const value: unknown = JSON.parse(raw ?? "null");
    if (!value || typeof value !== "object" || Array.isArray(value)) return {};
    return Object.fromEntries(
      Object.entries(value).filter((entry): entry is [string, Guide] => isGuide(entry[1])),
    );
  } catch {
    return {};
  }
}

/** A guide being written, or why the last try failed. */
export type GuideWork = { state: "writing" } | { state: "failed"; message: string };

const listeners = new Set<() => void>();
let work: Record<string, GuideWork> = {};
const notify = () => {
  for (const listener of listeners) listener();
};

const setting = storedSetting<Guides>({
  key: GUIDES_KEY,
  read: () => {
    try {
      return parseGuides(window.localStorage.getItem(GUIDES_KEY));
    } catch {
      return {};
    }
  },
  write: (value) => window.localStorage.setItem(GUIDES_KEY, JSON.stringify(value)),
  onChange: notify,
});

/** Test hook: reads storage again, as a new page would. */
export function reloadGuides(): void {
  work = {};
  setting.reload();
}

function setWork(key: string, next: GuideWork | null): void {
  const { [key]: _before, ...rest } = work;
  work = next ? { ...rest, [key]: next } : rest;
  notify();
}

export function saveGuide(key: string, guide: Guide): void {
  setting.update((latest) =>
    Object.fromEntries(
      Object.entries({ ...latest, [key]: guide })
        .sort(([, a], [, b]) => b.at - a.at)
        .slice(0, MAX_GUIDES),
    ),
  );
}

export function deleteGuide(key: string): void {
  setting.update(({ [key]: _gone, ...rest }) => rest);
}

export function setGuideStep(key: string, step: number): void {
  setting.update((latest) => {
    const guide = latest[key];
    return guide ? { ...latest, [key]: { ...guide, step } } : latest;
  });
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useGuide(key: string): { guide: Guide | null; work: GuideWork | null } {
  const guides = useSyncExternalStore(subscribe, setting.get, setting.get);
  const now = useSyncExternalStore(
    subscribe,
    () => work,
    () => work,
  );
  return { guide: guides[key] ?? null, work: now[key] ?? null };
}

/** The model a guide is written with, and the name shown for it. */
export type GuideWriter = {
  harness: HarnessKind;
  model: string;
  generatorId: string | null;
  label: string;
};

/**
 * Writes and saves a guide. It belongs to the pull request, not to the page:
 * leaving the page does not lose it, and a failure keeps the guide before it.
 */
export async function writeGuide(
  client: Pick<ReinClient, "request">,
  repo: ForgeRepoRef,
  number: number,
  source: GuideSource,
  writer: GuideWriter,
  /** Reads the pull request; `client` always writes the guide. */
  api: ForgeApi = new ForgeApi((request, options) => client.request(request, options)),
): Promise<void> {
  const { accountId } = source;
  const key = guideKey(repo, number, source);
  if (work[key]?.state === "writing") return;
  setWork(key, { state: "writing" });
  try {
    const pr = await api.getPr(repo, number, accountId);
    let files: ForgeFileDiff[] = [];
    let more = true;
    for (let page = 1; more && page <= MAX_PAGES; page += 1) {
      const diff = await api.getDiff(repo, number, page, null, accountId);
      files = mergeDiffPages(files, diff);
      more = diff.has_more;
    }
    if (files.length === 0) throw new Error(i18n.t("pullRequests:guide.noFiles"));
    // The diff names no commit, so a push between the reads would date the
    // guide wrong and make it look current.
    const after = await api.getPr(repo, number, accountId);
    if (after.summary.head_sha !== pr.summary.head_sha) {
      throw new Error(i18n.t("pullRequests:guide.moved"));
    }
    const draft = guideDraft(pr, files, more);
    const reply = await client.request(
      {
        type: "enhance_prompt",
        review_guide: true,
        prompt: draft.text,
        instructions: guideInstructions(activeLocale()),
        harness: writer.harness,
        model: writer.model,
        generator_id: writer.generatorId,
      },
      { timeoutMs: WRITE_TIMEOUT_MS },
    );
    if (reply.type !== "prompt_enhanced") {
      throw new Error(i18n.t("pullRequests:guide.unreadable"));
    }
    saveGuide(key, newGuide(pr, files, draft, reply.text, writer.label));
    setWork(key, null);
  } catch (cause) {
    setWork(key, {
      state: "failed",
      message: cause instanceof Error ? cause.message : String(cause),
    });
  }
}
