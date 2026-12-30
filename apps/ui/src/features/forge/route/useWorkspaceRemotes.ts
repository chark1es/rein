import { useEffect, useRef, useState } from "react";

import type { ForgeRemote, ForgeRepoRef } from "@/gen";
import { useLatest } from "@/hooks/use-latest";
import type { ReinClient } from "@/lib/client/client";
import { getClient } from "@/lib/store/appStore";
import { eachLimited, REMOTE_READS } from "../eachLimited";
import { frontApi } from "./request";

/** Each thread workspace's git remotes, by path. */
export type WorkspaceRemotes = ReadonlyMap<string, ForgeRemote[]>;

/**
 * Reads which repositories the thread workspaces have a remote for.
 *
 * `onFirst` gets the first repository found in order, with the open thread's
 * workspace first. It is called as soon as that one is known: a workspace later
 * in the order holds nothing up, however long its git takes.
 */
export function useWorkspaceRemotes({
  ready,
  workspaces,
  open,
  round,
  known,
  interrupted,
  onFirst,
}: {
  /** An account can read something, so the repositories matter. */
  ready: boolean;
  /** The paths as one JSON list, which stays equal while they do. */
  workspaces: string;
  /** The open thread's workspace. */
  open: string | null;
  /** Changes when every workspace has to be read again. A new path alone is read by itself. */
  round: string;
  /** What was found last, for a workspace that did not answer yet or cannot be read now. */
  known: WorkspaceRemotes;
  /** Whether a failed read was cut off by the connection: everything is then read again. */
  interrupted: () => boolean;
  onFirst: (repo: ForgeRepoRef) => void;
}): {
  remotes: WorkspaceRemotes;
  /** Through which client each workspace answered on this visit; the others are remembered. */
  readBy: ReadonlyMap<string, ReinClient>;
  /** Every workspace was read once, so "none" is an answer and not a guess. */
  settled: boolean;
} {
  const [remotes, setRemotes] = useState(known);
  const [readBy, setReadBy] = useState<ReadonlyMap<string, ReinClient>>(() => new Map());
  const [settled, setSettled] = useState(false);
  const answeredBy = useRef(new Map<string, ReinClient>());
  const answered = useRef({ round: "", found: new Map<string, ForgeRemote[]>() });
  const latest = useLatest({ open, onFirst, remotes });

  useEffect(() => {
    if (!ready) return;
    if (answered.current.round !== round) answered.current = { round, found: new Map() };
    const { found } = answered.current;
    const paths = JSON.parse(workspaces) as string[];
    const first = latest.current.open;
    const order =
      first !== null && paths.includes(first)
        ? [first, ...paths.filter((path) => path !== first)]
        : paths;
    let stopped = false;
    let cut = false;
    let chosen = false;
    const show = () => {
      const before = latest.current.remotes;
      setReadBy(new Map(answeredBy.current));
      setRemotes(
        new Map(
          paths.flatMap((path) => {
            const now = found.get(path) ?? before.get(path);
            return now ? [[path, now] as const] : [];
          }),
        ),
      );
    };
    const choose = () => {
      if (chosen) return;
      for (const path of order) {
        const answer = found.get(path);
        // One before the rest has not answered: it decides.
        if (!answer) return;
        const [remote] = answer;
        if (!remote) continue;
        chosen = true;
        show();
        latest.current.onFirst(remote.repo);
        return;
      }
    };
    choose();
    void eachLimited(
      order.filter((path) => !found.has(path)),
      REMOTE_READS,
      async (path) => {
        let answer: ForgeRemote[];
        const client = getClient();
        try {
          answer = await frontApi().detectRepo(path);
          answeredBy.current.set(path, client);
        } catch {
          if (stopped) return;
          if (interrupted()) {
            cut = true;
            return;
          }
          // A workspace without a forge remote is not an error, and one that
          // cannot be read keeps the remotes it had.
          answer = latest.current.remotes.get(path) ?? [];
        }
        found.set(path, answer);
        if (!stopped) choose();
      },
      () => stopped || cut,
    ).then(() => {
      if (stopped || cut) return;
      show();
      setSettled(true);
    });
    return () => {
      stopped = true;
    };
  }, [ready, workspaces, round, interrupted]);

  return { remotes, readBy, settled };
}
