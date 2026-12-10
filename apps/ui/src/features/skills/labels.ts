/**
 * Words and paths the Skills page and its dialogs share (ADR-130).
 */
import type { TFunction } from "i18next";
import type { SkillInventory, SkillPlace, SkillSummary } from "@/gen";
import { HARNESS_LABELS } from "@/lib/entities";

type LibraryT = TFunction<["library", "common"]>;

export function shortVersion(version: string | null): string {
  return version ? version.slice(0, 6) : "—";
}

/**
 * A path as the person knows it: under their home folder it starts with `~`.
 * The home folder is the one the shared `~/.agents/skills` folder sits in.
 */
export function homePath(path: string, inventory: SkillInventory | null): string {
  const shared = inventory?.shared_root;
  if (!shared) return path;
  const home = shared.replace(/[\\/]\.agents[\\/]skills[\\/]?$/, "");
  if (home === shared || !path.startsWith(home)) return path;
  const rest = path.slice(home.length);
  return rest.startsWith("/") || rest.startsWith("\\") ? `~${rest.replace(/\\/g, "/")}` : path;
}

/** Where a skill came from, in a few words for the row. */
export function rowSource(skill: SkillSummary, t: LibraryT): string {
  const pkg = skill.skills_sh ?? (skill.source.type === "skills_sh" ? skill.source.package : null);
  if (pkg) return t("skills.row.source.skillsSh", { package: pkg });
  switch (skill.source.type) {
    case "local_folder":
      return t("skills.row.source.folder");
    case "git":
      return t("skills.row.source.git");
    case "harness_dir":
      return t("skills.row.source.found", { harness: HARNESS_LABELS[skill.source.harness] });
    case "connect":
      return t("skills.row.source.connect");
    case "skills_sh":
      return t("skills.row.source.skillsSh", { package: skill.source.package });
  }
}

/** Who put a folder there and what kind it is, in a few words. */
export function placeLabel(place: SkillPlace, t: LibraryT): string {
  const owner = t(`skills.place.owner.${place.owner}`);
  const kind = t(`skills.place.kind.${place.kind}`);
  return t("skills.place.label", { owner, kind });
}
