import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Textarea } from "@/components/ui/textarea";
import { loadProjects, useProjects } from "@/features/projects/store";
import { latestFinishedTurn } from "@/features/sideChats/sideChats";
import { closeSideChatAsk, showSideChat, useSideChatAsk } from "@/features/sideChats/sideChatStore";
import type { ThreadSummary } from "@/gen";
import type { StreamTurn } from "@/lib/store/projection";
import { useApp } from "@/lib/store/appStore";
import {
  closeMoveThread,
  moveThreadToProject,
  startSideChat,
  useMovingThread,
} from "./extras";

const NO_TURNS: StreamTurn[] = [];

function sameFolder(left: string, right: string): boolean {
  const trim = (path: string) => path.replace(/[\\/]+$/, "");
  return trim(left) === trim(right);
}

/** Mounted once by the shell: Move to project and Ask a side question (ADR-112). */
export function ThreadExtrasDialogs() {
  const moving = useMovingThread();
  const asking = useSideChatAsk();
  const movingThread = useApp((state) => (moving ? state.threads[moving] : undefined));
  const askingThread = useApp((state) => (asking ? state.threads[asking] : undefined));
  return (
    <>
      {movingThread ? <MoveThreadForm key={movingThread.thread_id} thread={movingThread} /> : null}
      {askingThread ? <AskSideForm key={askingThread.thread_id} thread={askingThread} /> : null}
    </>
  );
}

/**
 * **Move to project…**: the conversation moves to another project on the same
 * computer and its next turn runs there. Files stay where they are.
 */
function MoveThreadForm({ thread }: { thread: ThreadSummary }) {
  const { t } = useTranslation(["sidebar", "common"]);
  const projects = useProjects((state) => state.projects);
  const [target, setTarget] = useState<string>("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    void loadProjects();
  }, []);

  const choices = projects.filter(
    (project) => project.host === thread.host && !sameFolder(project.path, thread.workspace_path),
  );
  // Undo can only move back to a project folder; a worktree or chat folder
  // the thread leaves is no longer its own.
  const undoTo = projects.some((project) => sameFolder(project.path, thread.workspace_path))
    ? thread.workspace_path
    : null;

  const submit = async () => {
    if (!target || busy) return;
    setBusy(true);
    const moved = await moveThreadToProject(thread.thread_id, target, { undoTo });
    setBusy(false);
    if (moved) closeMoveThread();
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) closeMoveThread();
      }}
    >
      <DialogContent size="sm">
        <form
          className="contents"
          onSubmit={(event) => {
            event.preventDefault();
            void submit();
          }}
        >
          <DialogHeader>
            <DialogTitle>{t("extras.moveTitle")}</DialogTitle>
            <DialogDescription>{t("extras.moveDescription")}</DialogDescription>
          </DialogHeader>
          <DialogBody className="gap-3">
            {choices.length === 0 ? (
              <p className="q-field-note m-0">{t("extras.noOtherProjects")}</p>
            ) : (
              <ChipSelect<string>
                block
                label={t("extras.moveTo")}
                placeholder={t("extras.pickProject")}
                value={target}
                options={choices.map((project) => ({
                  value: project.path,
                  label: project.name,
                  hint: project.path,
                }))}
                onChange={setTarget}
              />
            )}
            <p className="q-field-note m-0">
              {thread.chat ? t("extras.moveChatNote") : t("extras.moveNote")}
            </p>
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="secondary" onClick={closeMoveThread}>
              {t("common:cancel")}
            </Button>
            <Button type="submit" disabled={!target || busy}>
              {t("extras.move")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

/** **Ask a side question**: starts a side chat on the thread's latest finished turn. */
function AskSideForm({ thread }: { thread: ThreadSummary }) {
  const { t } = useTranslation(["thread", "common"]);
  const turns = useApp((state) => state.logs[thread.thread_id]?.turns ?? NO_TURNS);
  const turnId = latestFinishedTurn(turns);
  const [question, setQuestion] = useState("");
  const [busy, setBusy] = useState(false);

  const submit = async () => {
    if (!turnId || busy || !question.trim()) return;
    setBusy(true);
    const id = await startSideChat(thread.thread_id, turnId, question);
    setBusy(false);
    if (id) {
      closeSideChatAsk();
      showSideChat(thread.thread_id, id);
    }
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) closeSideChatAsk();
      }}
    >
      <DialogContent size="sm">
        <form
          className="contents"
          onSubmit={(event) => {
            event.preventDefault();
            void submit();
          }}
        >
          <DialogHeader>
            <DialogTitle>{t("sideChat.askTitle")}</DialogTitle>
            <DialogDescription>{t("sideChat.lead")}</DialogDescription>
          </DialogHeader>
          <DialogBody className="gap-3">
            <Textarea
              aria-label={t("sideChat.ask")}
              placeholder={t("sideChat.placeholder")}
              value={question}
              disabled={!turnId || busy}
              autoFocus
              onChange={(event) => setQuestion(event.currentTarget.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
                  event.preventDefault();
                  void submit();
                }
              }}
            />
            {turnId ? null : <p className="q-field-note m-0">{t("sideChat.noFinishedTurn")}</p>}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="secondary" onClick={closeSideChatAsk}>
              {t("common:cancel")}
            </Button>
            <Button type="submit" disabled={!turnId || busy || !question.trim()}>
              {t("sideChat.ask")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
