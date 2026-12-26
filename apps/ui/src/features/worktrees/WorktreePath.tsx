import { tildePath } from "@/lib/format";

import { splitMiddlePath } from "./worktreeStore";

/** A path that keeps its last two folders when the row is narrow. */
export function MiddlePath({ path }: { path: string }) {
  const [head, tail] = splitMiddlePath(tildePath(path));
  return (
    <span className="q-wt-path q-mono q-muted" title={path}>
      <span style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
        {head}
      </span>
      <span className="flex-none whitespace-nowrap">{tail}</span>
    </span>
  );
}
