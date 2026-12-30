import { KeyRoundIcon } from "lucide-react";
import { useEffect, useMemo, useReducer, useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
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
import { keptDataAccess, type Refusal, useRefusals } from "@/lib/store/refusals";

/** Words the person wrote for a computer that never got them. */
type Unsent = {
  id: string;
  kind: "reply" | "draft" | "edit" | "comment";
  /** The file it is about. */
  about?: string;
  text: string;
  discard: () => void;
};

function useUnsent(target: string, refusal: Refusal): { unsent: Unsent[]; changed: () => void } {
  const { computer, host } = refusal;
  const [changes, changed] = useReducer((count: number) => count + 1, 0);
  useEffect(() => subscribeDraftChanges(changed), []);
  // One string, so the answer is stable between store updates.
  const replies = useApp(() => JSON.stringify(undeliveredReplies(computer)));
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
          discard: () => discardUndeliveredReply(computer, id),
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
      ...work.map(
        ({ id, kind, about, text }): Unsent => ({
          id,
          kind: kind === "ide-edit" ? "edit" : "comment",
          about,
          text,
          discard: () => discard(id),
        }),
      ),
    ];
  }, [replies, shared, host, computer, changes, work, discard]);
  return { unsent, changed };
}

/**
 * The computers that refuse this device (ADR-297): that their threads are
 * hidden and why, and the way to what was written for them and never sent.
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
  if (unsent.length === 0 && (front || !kept) && !open) return null;
  const name = machineName(refusal.computer, refusal.name || undefined);
  const gone = keptDataAccess(refusal.computer) === "delete";
  return (
    <div className="q-banner wrap q-side-banner">
      <span className="ic">
        <KeyRoundIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      </span>
      <span className="grow">
        <b>{t("connection.headline.authExpired", { name })}</b>{" "}
        {t(gone ? "hiddenComputer.deleted" : "hiddenComputer.hidden")}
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
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent size="md">
          <DialogHeader>
            <DialogTitle>{t("hiddenComputer.title", { name })}</DialogTitle>
            <DialogDescription>
              {t(unsent.length > 0 ? "hiddenComputer.body" : "hiddenComputer.empty", { name })}
            </DialogDescription>
          </DialogHeader>
          <DialogBody>
            <ul className="flex flex-col gap-3">
              {unsent.map((words) => (
                <UnsentRow
                  key={words.id}
                  words={words}
                  onDiscard={() => {
                    words.discard();
                    changed();
                  }}
                />
              ))}
            </ul>
          </DialogBody>
        </DialogContent>
      </Dialog>
    </div>
  );
}

function UnsentRow({ words, onDiscard }: { words: Unsent; onDiscard: () => void }) {
  const { t } = useTranslation(["shell", "common"]);
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 1_500);
    return () => clearTimeout(timer);
  }, [copied]);
  const copy = () => {
    void navigator.clipboard?.writeText(words.text).then(
      () => setCopied(true),
      () => undefined,
    );
  };
  return (
    <li className="flex flex-col gap-1.5 rounded-lg border border-line p-3">
      <span className="text-small break-words text-fg-2">
        {t(`hiddenComputer.${words.kind}`)}
        {words.about ? <bdi className="font-mono"> · {words.about}</bdi> : null}
      </span>
      <p className="max-h-48 overflow-y-auto text-sm break-words whitespace-pre-wrap" dir="auto">
        {words.text}
      </p>
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" size="sm" onClick={onDiscard}>
          {t("hiddenComputer.discard")}
        </Button>
        <Button type="button" variant="secondary" size="sm" onClick={copy}>
          {copied ? t("connection.copied") : t("common:copy")}
        </Button>
      </div>
    </li>
  );
}
