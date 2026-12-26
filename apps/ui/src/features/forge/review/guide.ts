import type { ForgeFileDiff, ForgePullRequest } from "@/gen";
import { i18n } from "@/lib/i18n";
import { fileFingerprint, prRevision } from "./fingerprint";

export type GuideStep = { title: string; about: string; files: string[] };

export type Guide = {
  /** The head commit it was written from, when the forge reports one. */
  head: string | null;
  at: number;
  /** The model that wrote it, as the person sees it named. */
  writer: string;
  summary: string;
  steps: GuideStep[];
  /** What each file's diff showed then. */
  files: Record<string, string>;
  /** The model did not see every changed line. */
  partial: boolean;
  /** The step the person is on. */
  step: number;
};

/** The daemon takes 16,000 characters of text and 4,000 of instructions. */
export const MAX_DRAFT = 15_500;
const MAX_BODY = 1_500;
const MAX_LIST = 5_000;
/** Less of a patch than this tells a reader nothing. */
const MIN_PATCH = 80;
const MAX_STEPS = 12;
const MAX_FILES = 600;
const CUT = "\n[cut]";

export type GuideDraft = {
  text: string;
  /** Paths by their reference: `F1` is the first. */
  paths: string[];
  partial: boolean;
};

const clip = (text: string, max: number) =>
  text.length <= max ? text : `${text.slice(0, Math.max(0, max - CUT.length))}${CUT}`;

/**
 * The pull request as one bounded text. Small patches go in whole and the
 * large ones share what is left, so one generated file cannot push out the
 * rest.
 */
export function guideDraft(
  pr: ForgePullRequest,
  files: ForgeFileDiff[],
  more: boolean,
): GuideDraft {
  const { title, head_branch, base_branch } = pr.summary;
  let text = `Title: ${clip(title, 300)}\nBranch: ${clip(`${head_branch} into ${base_branch}`, 300)}\n`;
  text += `Description:\n${clip(pr.body.trim() || "(none)", MAX_BODY)}\n\nChanged files:\n`;

  let list = "";
  const listed: ForgeFileDiff[] = [];
  for (const file of files) {
    const line = `F${listed.length + 1} ${file.status} +${file.additions} -${file.deletions} ${file.path}\n`;
    if (list.length + line.length > MAX_LIST) break;
    list += line;
    listed.push(file);
  }
  text += list;
  let partial = more || listed.length < files.length;

  const patches = listed
    .map((file, index) => ({ index, patch: file.patch ?? "", incomplete: file.truncated }))
    .filter(({ patch }) => patch !== "");
  if (patches.some(({ incomplete }) => incomplete)) partial = true;
  const shown = new Map<number, string>();
  let left = MAX_DRAFT - text.length;
  const smallestFirst = [...patches].sort((a, b) => a.patch.length - b.patch.length);
  for (const [done, { index, patch }] of smallestFirst.entries()) {
    const heading = `\n--- F${index + 1}\n`;
    const share = Math.floor(left / (smallestFirst.length - done)) - heading.length;
    if (patch.length > share) partial = true;
    if (share < MIN_PATCH && patch.length > share) continue;
    const block = `${heading}${clip(patch, share)}`;
    shown.set(index, block);
    left -= block.length;
  }
  for (const { index } of patches) text += shown.get(index) ?? "";
  return { text, paths: listed.map((file) => file.path), partial };
}

/** The trusted half of the request. The pull request itself never joins it. */
export function guideInstructions(locale: string): string {
  const language = new Intl.DisplayNames(["en"], { type: "language" }).of(locale) ?? locale;
  return [
    "Rewrite this pull request record as a guide for the person who reviews it.",
    "Put the changed files in the order that makes the change easiest to understand: what the rest depends on first, then what uses it, then tests, configuration and generated files. Group files that belong together into 2 to 8 steps. A small pull request needs fewer.",
    "For each step, say in two to four sentences what changes and why, then name the concrete risks to check in that code: edge cases, error handling, callers that may break, missing tests. Use only what the record shows. If a patch ends with [cut], say that the rest must be read. Do not praise and do not approve.",
    "Refer to files only by their F numbers in the files list. Put every listed file in exactly one step.",
    `Write in ${language}. Keep code names as they are. Use plain text without Markdown.`,
    'Return only this JSON, with no code fence: {"summary":"what the pull request does, in one or two sentences","steps":[{"title":"short heading","about":"what changes and what to check","files":["F1"]}]}',
  ].join("\n\n");
}

const words = (value: unknown, max: number): string =>
  typeof value === "string" ? value.trim().slice(0, max) : "";

/** Reads the model's reply. References it made up are dropped, not shown. */
export function parseGuide(reply: string, paths: string[]): Pick<Guide, "summary" | "steps"> {
  let value: { summary?: unknown; steps?: unknown } | null = null;
  try {
    value = JSON.parse(reply.slice(reply.indexOf("{"), reply.lastIndexOf("}") + 1));
  } catch {
    // Reported below, like a reply of the wrong shape.
  }
  const used = new Set<string>();
  const steps: GuideStep[] = [];
  for (const raw of Array.isArray(value?.steps) ? value.steps.slice(0, MAX_STEPS) : []) {
    const step = (raw ?? {}) as { title?: unknown; about?: unknown; files?: unknown };
    const files: string[] = [];
    for (const reference of Array.isArray(step.files) ? step.files : []) {
      const match = /^F(\d+)$/.exec(String(reference).trim());
      const path = match ? paths[Number(match[1]) - 1] : undefined;
      if (path === undefined || used.has(path)) continue;
      used.add(path);
      files.push(path);
    }
    const title = words(step.title, 160);
    const about = words(step.about, 2_000);
    if (title && about && files.length > 0) steps.push({ title, about, files });
  }
  if (steps.length === 0) throw new Error(i18n.t("pullRequests:guide.unreadable"));
  return { summary: words(value?.summary, 1_000), steps };
}

export function newGuide(
  pr: ForgePullRequest,
  files: ForgeFileDiff[],
  draft: GuideDraft,
  reply: string,
  writer: string,
  now = Date.now(),
): Guide {
  const revision = prRevision(pr.summary);
  return {
    ...parseGuide(reply, draft.paths),
    head: pr.summary.head_sha,
    at: now,
    writer,
    files: Object.fromEntries(
      files.slice(0, MAX_FILES).map((file) => [file.path, fileFingerprint(file, revision)]),
    ),
    partial: draft.partial,
    step: 0,
  };
}

export type GuideFreshness = {
  /** The pull request moved on since the guide was written. */
  outdated: boolean;
  /** Loaded files whose diff is not the one the guide describes. */
  changed: ReadonlySet<string>;
  /** Loaded files no step mentions, new ones included. */
  uncovered: string[];
};

export function guideFreshness(
  guide: Guide,
  head: string | null,
  revision: string,
  files: ForgeFileDiff[],
): GuideFreshness {
  const covered = new Set(guide.steps.flatMap((step) => step.files));
  const changed = new Set<string>();
  for (const file of files) {
    const then = Object.hasOwn(guide.files, file.path) ? guide.files[file.path] : undefined;
    if (then !== undefined && then !== fileFingerprint(file, revision)) changed.add(file.path);
  }
  const moved = guide.head !== null && head !== null && guide.head !== head;
  return {
    outdated: moved || changed.size > 0,
    changed,
    uncovered: files.map((file) => file.path).filter((path) => !covered.has(path)),
  };
}
