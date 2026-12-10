/**
 * Reading what someone pastes into the skills.sh field of the Add dialog
 * (ADR-130): `owner/repo`, `owner/repo@skill`, a GitHub link, or a whole
 * `npx skills add …` command copied from skills.sh (also `bunx`,
 * `pnpm dlx`, `yarn dlx`). The daemon validates again before it runs
 * anything; this only shows the person what will be installed.
 */

/** A package and the skills to install from it (empty: its only skill). */
export type SkillsShRequest = { package: string; skills: string[] };

const OWNER_REPO = /^[A-Za-z0-9][A-Za-z0-9._-]*\/[A-Za-z0-9._-]+$/;
const SKILL_NAME = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;
const RUNNERS = new Set(["npx", "bunx", "pnpx"]);

/** Splits a command line on spaces, keeping quoted words together. */
function words(input: string): string[] {
  const out: string[] = [];
  const pattern = /"([^"]*)"|'([^']*)'|(\S+)/g;
  for (const match of input.matchAll(pattern)) {
    out.push(match[1] ?? match[2] ?? match[3] ?? "");
  }
  return out;
}

/** `owner/repo`, an https GitHub link, or `owner/repo@skill`. */
function parsePackage(token: string): SkillsShRequest | null {
  const trimmed = token.trim().replace(/\/+$/, "");
  if (trimmed.startsWith("https://github.com/")) {
    const parts = trimmed.slice("https://github.com/".length).split("/").filter(Boolean);
    const [owner, repo] = parts;
    if (!owner || !repo) return null;
    const name = `${owner}/${repo.replace(/\.git$/, "")}`;
    if (!OWNER_REPO.test(name)) return null;
    // `…/tree/<ref>/skills/<name>` names one skill.
    const skillsAt = parts.indexOf("skills");
    const skill = skillsAt >= 2 ? parts[skillsAt + 1] : undefined;
    return {
      package: `https://github.com/${name}`,
      skills: skill && SKILL_NAME.test(skill) ? [skill] : [],
    };
  }
  if (trimmed.startsWith("https://")) {
    return /^https:\/\/[A-Za-z0-9._~/:@-]+$/.test(trimmed) && !trimmed.includes("..")
      ? { package: trimmed, skills: [] }
      : null;
  }
  const at = trimmed.indexOf("@");
  const name = at > 0 ? trimmed.slice(0, at) : trimmed;
  const skill = at > 0 ? trimmed.slice(at + 1) : "";
  if (!OWNER_REPO.test(name)) return null;
  if (skill && !SKILL_NAME.test(skill)) return null;
  return { package: name, skills: skill ? [skill] : [] };
}

/**
 * Reads the field. Returns `null` when it is not something rein can
 * install from.
 */
export function parseSkillsShInput(raw: string): SkillsShRequest | null {
  const input = raw.trim().replace(/^\$\s*/, "");
  if (!input) return null;
  const tokens = words(input);
  if (tokens.length === 1) return parsePackage(tokens[0] ?? "");

  // A command: find `skills add` (the package may be `skills@1`).
  const addAt = tokens.findIndex(
    (token, index) => token === "add" && /^skills(@[\w.-]+)?$/.test(tokens[index - 1] ?? ""),
  );
  if (addAt < 0) return null;
  const runner = tokens[0] ?? "";
  const runsSkills =
    RUNNERS.has(runner) ||
    runner === "skills" ||
    ((runner === "pnpm" || runner === "yarn") && tokens[1] === "dlx");
  if (!runsSkills) return null;

  let request: SkillsShRequest | null = null;
  const skills: string[] = [];
  for (let index = addAt + 1; index < tokens.length; index += 1) {
    const token = tokens[index] ?? "";
    if (token === "--skill" || token === "-s") {
      // A list: every following word until the next option.
      while (index + 1 < tokens.length && !(tokens[index + 1] ?? "").startsWith("-")) {
        index += 1;
        const name = tokens[index] ?? "";
        if (!SKILL_NAME.test(name)) return null;
        skills.push(name);
      }
      continue;
    }
    if (token.startsWith("--skill=")) {
      const name = token.slice("--skill=".length);
      if (!SKILL_NAME.test(name)) return null;
      skills.push(name);
      continue;
    }
    if (token === "--agent" || token === "-a") {
      // rein picks the agents itself (the harnesses it detects).
      while (index + 1 < tokens.length && !(tokens[index + 1] ?? "").startsWith("-")) index += 1;
      continue;
    }
    if (token.startsWith("-")) continue;
    if (!request) {
      request = parsePackage(token);
      if (!request) return null;
    }
  }
  if (!request) return null;
  const all = [...request.skills, ...skills];
  return { package: request.package, skills: Array.from(new Set(all)) };
}
