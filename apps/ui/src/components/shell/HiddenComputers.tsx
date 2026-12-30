import { KeyRoundIcon } from "lucide-react";
import { useEffect, useMemo, useReducer, useState } from "react";
import { useTranslation } from "react-i18next";

import { LazyModalOverlay, unsentDialog } from "@/components/shell/lazyDialogs";
import { machineName } from "@/hooks/use-inbox-input";
import { drafts, subscribeDraftChanges } from "@/lib/drafts";
import {
  connectedMachines,
  discardUndeliveredReply,
  sliceFor,
  undeliveredReplies,
  useApp,
} from "@/lib/store/appStore";
import { useUnsentWork } from "@/lib/store/cache/keptWork";
import { LOCAL_MACHINE } from "@/lib/store/machines";
import { keptDataAccess, type Refusal, useRefusals } from "@/lib/store/refusals";
import type { Unsent } from "./UnsentDialog";

function useUnsent(target: string, refusal: Refusal): { unsent: Unsent[]; changed: () => void } {
  const { computer, host } = refusal;
  const [changes, changed] = useReducer((count: number) => count + 1, 0);
  const [words, setWords] = useState<typeof import("@/lib/unsentWords") | null>(null);
  useEffect(() => {
    const stops = [subscribeDraftChanges(changed)];
    let isShown = true;
    // Only for a computer that is out of reach: the first screen has no other use for it.
    void import("@/lib/unsentWords").then(
      (module) => {
        if (!isShown) return;
        stops.push(module.onUnsentWords(changed));
        setWords(module);
      },
      () => undefined,
    );
    return () => {
      isShown = false;
      for (const stop of stops) stop();
    };
  }, []);
  // One string, so the answer is stable between store updates.
  const replies = useApp(() => JSON.stringify(undeliveredReplies(computer, target)));
  // Drafts are kept by host id, which another computer can share: they are
  // then still within reach there.
  const shared = useApp((state) =>
    connectedMachines(state).some(
      (key) => keptDataAccess(key) === "use" && sliceFor(key, state)?.localHostId === host,
    ),
  );
  const { unsent: work, discard } = useUnsentWork(target);
  // biome-ignore lint/correctness/useExhaustiveDependencies: `changes` says the words are others now.
  const unsent = useMemo(() => {
    const kept = JSON.parse(replies) as ReturnType<typeof undeliveredReplies>;
    const written = host === null || shared ? [] : drafts.slots.all(new Set([host]));
    return [
      ...kept.map(
        ({ id, text }): Unsent => ({
          id,
          kind: "reply",
          text,
          discard: () => discardUndeliveredReply(computer, id, target),
        }),
      ),
      ...written
        .filter(({ text }) => text.trim() !== "")
        .map(
          (draft): Unsent => ({
            id: `${draft.scope} ${draft.target}`,
            kind: "draft",
            text: draft.text,
            discard: () => void drafts.slots.clearIfRevision(draft, draft.revision),
          }),
        ),
      ...(host === null || shared ? [] : (words?.unsentWordsOf(host) ?? [])),
      ...work.map(
        (kept): Unsent => ({
          id: kept.id,
          kind: kept.kind === "ide-edit" ? "edit" : "comment",
          about: kept.about,
          text: kept.text,
          discard: () => discard(kept),
        }),
      ),
    ];
  }, [replies, shared, host, computer, target, changes, words, work, discard]);
  return { unsent, changed };
}

/**
 * The computers that refuse this device (ADR-297): that their threads are
 * hidden and why, and the way to what was written for them and never sent. One
 * that left the account, or whose pairing another one replaced, stands here only
 * for such words (ADR-309, ADR-321).
 * The one in front is named by the connection notice already, so here it
 * stands only for such words. It sits after the thread list, with the other
 * late notices (ADR-299).
 */
export function HiddenComputers() {
  const refusals = useRefusals();
  return (
    <>
      {Object.entries(refusals).map(([target, refusal]) => (
        <HiddenComputer key={target} target={target} refusal={refusal} />
      ))}
    </>
  );
}

function HiddenComputer({ target, refusal }: { target: string; refusal: Refusal }) {
  const { t } = useTranslation("shell");
  const { unsent, changed } = useUnsent(target, refusal);
  const [open, setOpen] = useState(false);
  const front = useApp((state) => state.focus === refusal.computer);
  const kept = useApp((state) => connectedMachines(state).includes(refusal.computer));
  const left = refusal.left === true;
  if (unsent.length === 0 && (left || front || !kept) && !open) return null;
  // A replaced pairing goes by its key, which says nothing to a person.
  const name = machineName(
    refusal.replaced ? LOCAL_MACHINE : refusal.computer,
    refusal.name || undefined,
  );
  const gone = keptDataAccess(refusal.computer) === "delete";
  return (
    <div className="q-banner wrap q-side-banner">
      <span className="ic">
        <KeyRoundIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      </span>
      <span className="grow">
        <b>
          {t(
            refusal.replaced
              ? "hiddenComputer.replaced"
              : left
                ? "hiddenComputer.left"
                : "connection.headline.authExpired",
            { name },
          )}
        </b>{" "}
        {t(`hiddenComputer.${left ? "leftKept" : gone ? "deleted" : "hidden"}`)}
      </span>
      {unsent.length > 0 ? (
        <button
          type="button"
          className="q-btn ghost q-inline-end"
          style={{ height: 24 }}
          onClick={() => setOpen(true)}
        >
          {t("hiddenComputer.unsent", { count: unsent.length })}
        </button>
      ) : null}
      <LazyModalOverlay
        pane={unsentDialog}
        open={open}
        title={t("hiddenComputer.title", { name })}
        onClose={() => setOpen(false)}
        props={{
          open,
          onOpenChange: setOpen,
          name,
          why: refusal.replaced ? "replaced" : left ? "left" : "refuses",
          unsent,
          onDiscarded: changed,
        }}
      />
    </div>
  );
}
