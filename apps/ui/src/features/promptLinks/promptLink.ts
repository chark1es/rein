/**
 * Prompt links: a link that fills in a new thread's prompt, and can name the
 * repository and the model it was written for.
 *
 * - `rein://new-thread?prompt=…&repo=…&harness=…&model=…` opens the installed
 *   desktop or phone app;
 * - `<web app>#new-thread?…` does the same in a browser. The words sit after
 *   the `#`, so the browser never sends them to the server.
 *
 * Anyone can write one, so reading a link only ever makes an offer
 * (`offers.ts`): the person sees all of it before a draft is filled in, and
 * only their own Start sends anything. This module reads and writes the text
 * and touches nothing else.
 */
import type { HarnessKind } from "@/gen";
import { HARNESS_SLUGS, harnessFromKey } from "@/lib/entities";
import { isAppProtocol } from "@/lib/legacy";

/** What follows `rein://` or `#` (`prompt_links.rs` names the same one). */
const TARGET = "new-thread";

/** Longest prompt a link carries, in characters. Longer ones do not survive most apps. */
export const MAX_PROMPT = 8_000;
/** Longest link read at all: a full prompt, percent-encoded, and the rest. */
const MAX_LINK = 80 * 1024;
const MAX_REPO = 200;
const MAX_MODEL = 200;

export type PromptLink = {
  prompt: string;
  /** `repo`, `owner/repo` or `host/owner/repo`, never a folder on a computer. */
  repo: string | null;
  harness: HarnessKind | null;
  model: string | null;
  /** Characters that cannot be seen were taken out of the prompt. */
  cleaned: boolean;
};

export type PromptLinkProblem = "damaged" | "empty" | "tooLong";

export type PromptLinkReading =
  | { ok: true; link: PromptLink }
  | { ok: false; problem: PromptLinkProblem };

/**
 * Characters that hide or reorder what a prompt says: controls (a tab and a
 * line break stay), direction overrides, zero-width marks and the invisible
 * tag alphabet. The joiners inside emoji and some scripts stay.
 */
const HIDDEN =
  // biome-ignore lint/suspicious/noControlCharactersInRegex: control characters are what it removes
  /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f\u00ad\u061c\u200b\u200e\u200f\u2028-\u202e\u2060-\u206f\ufeff\ufff9-\ufffb]|[\u{e0000}-\u{e0fff}]/gu;

/** One part of a repository's name. Not `.` or `..`, which would be a path. */
const REPO_PART = /^(?!\.{1,2}$)[\p{L}\p{N}._~-]+$/u;

/** A repository as links name it, or null when `raw` is not one. */
export function repoName(raw: string): string | null {
  let value = raw.trim();
  // A web address of the repository is what people have at hand.
  value = value.replace(/^https?:\/\//i, "").replace(/\/+$/, "");
  value = value.replace(/\.git$/i, "");
  if (value === "" || value.length > MAX_REPO) return null;
  const parts = value.split("/");
  if (parts.length > 6 || !parts.every((part) => REPO_PART.test(part))) return null;
  return value;
}

/** A model id: one printable line with no spaces. */
function modelId(raw: string): string | null {
  const value = raw.trim();
  return value !== "" && value.length <= MAX_MODEL && /^[\x21-\x7e]+$/.test(value) ? value : null;
}

/** The link's parameters, or null when `raw` is no prompt link. */
function paramsOf(raw: string): URLSearchParams | null {
  if (raw.startsWith("#")) {
    const [target = "", ...rest] = raw.slice(1).split("?");
    return target === TARGET ? new URLSearchParams(rest.join("?")) : null;
  }
  try {
    const url = new URL(raw);
    if (!isAppProtocol(url.protocol)) return null;
    const target = (url.hostname || url.pathname.replace(/^\/+/, "")).toLowerCase();
    return target === TARGET ? url.searchParams : null;
  } catch {
    return null;
  }
}

/** Whether `raw` is a prompt link, good or not. */
export function isPromptLink(raw: string): boolean {
  return paramsOf(raw) !== null;
}

/**
 * Reads a prompt link: a `rein://` URL, or a page's `#…`. Null when it is
 * some other link. One that names a value twice, or a repository or model
 * that is not one, is refused whole rather than guessed at.
 */
export function readPromptLink(raw: string): PromptLinkReading | null {
  const params = paramsOf(raw);
  if (params === null) return null;
  if (raw.length > MAX_LINK) return { ok: false, problem: "tooLong" };
  const values = { prompt: "", repo: "", harness: "", model: "" };
  for (const name of Object.keys(values) as (keyof typeof values)[]) {
    const all = params.getAll(name);
    if (all.length > 1) return { ok: false, problem: "damaged" };
    values[name] = all[0] ?? "";
  }

  const lines = values.prompt.replace(/\r\n?/g, "\n");
  const prompt = lines.replace(HIDDEN, "");
  if (prompt.trim() === "") return { ok: false, problem: "empty" };
  if ([...prompt].length > MAX_PROMPT) return { ok: false, problem: "tooLong" };

  const repo = values.repo === "" ? null : repoName(values.repo);
  const model = values.model === "" ? null : modelId(values.model);
  if ((values.repo !== "" && repo === null) || (values.model !== "" && model === null)) {
    return { ok: false, problem: "damaged" };
  }
  // A configured agent is this device's own setup, so no link can name one.
  const named = harnessFromKey(values.harness);
  return {
    ok: true,
    link: {
      prompt: prompt.trim(),
      repo,
      harness: named === "acp" ? null : named,
      model,
      cleaned: prompt !== lines,
    },
  };
}

export type PromptLinkParts = {
  prompt: string;
  repo?: string | null;
  harness?: HarnessKind | null;
  model?: string | null;
};

/**
 * Writes a prompt link, or null when the prompt is empty or too long for
 * one. `webApp` is the address of a web app to open it in; without it the
 * link opens the installed app.
 */
export function writePromptLink(parts: PromptLinkParts, webApp?: string | null): string | null {
  const params = new URLSearchParams({ prompt: parts.prompt.trim() });
  const repo = parts.repo ? repoName(parts.repo) : null;
  if (repo) params.set("repo", repo);
  if (parts.harness && parts.harness !== "acp") {
    params.set("harness", HARNESS_SLUGS[parts.harness]);
    const model = parts.model ? modelId(parts.model) : null;
    if (model) params.set("model", model);
  }
  // `%20`, not `+`: some apps that carry links decode only the first.
  const query = params.toString().replace(/\+/g, "%20");
  const link = webApp ? `${webApp}#${TARGET}?${query}` : `rein://${TARGET}?${query}`;
  // What it writes must be what it reads.
  const back = readPromptLink(webApp ? link.slice(webApp.length) : link);
  return back?.ok ? link : null;
}
