/**
 * Which of the person's own projects a prompt link's repository is.
 *
 * A link never adds, clones or checks out anything. It can only point at a
 * project that is already here, and the person confirms which.
 */
import type { SidebarProject } from "@/features/projects/store";

type Matchable = Pick<SidebarProject, "key" | "name" | "chat" | "members">;

function last(path: string): string {
  return path.replace(/\\/g, "/").replace(/\/+$/, "").split("/").at(-1) ?? "";
}

/**
 * How well a project fits: 2 when it is a checkout of the repository named
 * with its owner, 1 when only the name fits, 0 when it is another one. A
 * project known to belong to another owner never fits `owner/repo`.
 */
export function repoFit(project: Matchable, repo: string): 0 | 1 | 2 {
  if (project.chat) return 0;
  const wanted = repo.toLowerCase();
  const name = last(wanted);
  const owned = wanted.includes("/");
  let best: 0 | 1 | 2 = 0;
  for (const member of project.members) {
    const own = member.project?.repo?.toLowerCase();
    if (own && owned) {
      if (own === wanted || own.endsWith(`/${wanted}`)) return 2;
      continue;
    }
    if (own ? last(own) === name : last(member.path).toLowerCase() === name) best = 1;
    else if (!owned && project.name.toLowerCase() === name) best = 1;
  }
  return best;
}

/**
 * The project to offer first, or null when none fits or several fit equally:
 * then the person picks.
 */
export function projectFor<P extends Matchable>(projects: readonly P[], repo: string): P | null {
  for (const fit of [2, 1] as const) {
    const fitting = projects.filter((project) => repoFit(project, repo) === fit);
    if (fitting.length === 1) return fitting[0] ?? null;
    if (fitting.length > 1) return null;
  }
  return null;
}
