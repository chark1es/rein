import type { GitFileStatus } from "@/gen";

export function gitBadge(status: GitFileStatus | null): { letter: string; tone: string } | null {
  if (!status) return null;
  switch (status) {
    case "modified":
      return { letter: "M", tone: "text-warn" };
    case "added":
      return { letter: "A", tone: "text-ok" };
    case "untracked":
      return { letter: "U", tone: "text-fg-3" };
    case "deleted":
      return { letter: "D", tone: "text-danger" };
    case "renamed":
      return { letter: "R", tone: "text-warn" };
    case "conflicted":
      return { letter: "!", tone: "text-danger" };
    case "type_changed":
      return { letter: "T", tone: "text-warn" };
  }
}
