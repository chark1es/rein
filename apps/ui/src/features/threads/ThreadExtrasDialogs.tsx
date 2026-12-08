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
import { closeSideChatAsk, showSideChat, useSideChatAsk } from "@/features/sideChats/sideChatStore";
import { sideChatStart } from "@/features/sideChats/sideChats";
import type { Project, ResponseBody, ThreadSummary } from "@/gen";
import { sameFolder } from "@/lib/paths";
import { sliceFor, summaryOf, threadTarget, useApp } from "@/lib/store/appStore";
import { closeMoveThread, moveThreadToProject, startSideChat, useMovingThread } from "./extras";

/**
 * Mounted once by the shell: Move to project and Ask a side question (ADR-112).
 * Both are opened with a merged-list id, which may name a thread on a
 * computer that is not in front (ADR-115); each form keeps that id for its
 * request and reads the thread on its own computer.
 */
export function ThreadExtrasDialogs() {
  const moving = useMovingThread();
  const asking = useSideChatAsk();
  const movingThread = useApp((state) => (moving ? summaryOf(moving, state) : undefined));
  const askingThread = useApp((state) => (asking ? summaryOf(asking, state) : undefined));
  return (
    <>
      {moving && movingThread ? (
        <MoveThreadForm key={moving} id={moving} thread={movingThread} />
      ) : null}
      {asking && askingThread ? (
        <AskSideForm key={asking} id={asking} />
      ) : null}
    </>
  );
}

/**
 * The projects on the computer `id` is on: the shared list for the computer
 * in front, else that computer's own, read through its own connection.
 */
function useThreadProjects(id: string): Project[] {
  const front = useProjects((state) => state.projects);
  const onFront = useApp((state) => threadTarget(id, state).key === state.focus);
  const [other, setOther] = useState<Project[]>([]);
  useEffect(() => {
    if (onFront) {
      void loadProjects();
      return;
    }
    const { key, client } = threadTarget(id);
    const host = sliceFor(key)?.localHostId;
    if (!client || !host) return;
    let live = true;
    // The request map types this answer loosely, as the projects store does.
    client
      .request({ type: "list_projects", host } as never)
      .then((answer) => {
        const response = answer as unknown as ResponseBody;
        if (live && response.type === "projects") setOther(response.projects);
      })
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [id, onFront]);
  return onFront ? front : other;
}

/**
 * **Move to project…**: the conversation moves to another project on the same
 * computer and its next turn runs there. Files stay where they are.
 */
function MoveThreadForm({ id, thread }: { id: string; thread: ThreadSummary }) {
  const { t } = useTranslation(["sidebar", "common"]);
  const projects = useThreadProjects(id);
  const [target, setTarget] = useState<string>("");
  const [busy, setBusy] = useState(false);

  const choices = projects.filter(
    (project) => project.host === thread.host && !sameFolder(project.path, thread.workspace_path),
  );
  // Undo can only move back to a project folder on the thread's computer; a
  // worktree or chat folder the thread leaves is no longer its own, and the
  // same path on another computer is a different project.
  const undoTo = projects.some(
    (project) => project.host === thread.host && sameFolder(project.path, thread.workspace_path),
  )
    ? thread.workspace_path
    : null;

  const submit = async () => {
    if (!target || busy) return;
    setBusy(true);
    const moved = await moveThreadToProject(id, target, { undoTo });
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
function AskSideForm({ id }: { id: string }) {
  const { t } = useTranslation(["thread", "common"]);
  const turns = useApp((state) => {
    const { key, threadId } = threadTarget(id, state);
    return sliceFor(key, state)?.logs[threadId]?.turns;
  });
  // Before the transcript loads, the daemon picks the latest finished turn.
  const start = sideChatStart(turns);
  const nothingFinished = start === "none";
  const [question, setQuestion] = useState("");
  const [busy, setBusy] = useState(false);

  const submit = async () => {
    if (nothingFinished || busy || !question.trim()) return;
    setBusy(true);
    const sideChat = await startSideChat(id, start, question);
    setBusy(false);
    if (sideChat) {
      closeSideChatAsk();
      showSideChat(id, sideChat);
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
              disabled={nothingFinished || busy}
              autoFocus
              onChange={(event) => setQuestion(event.currentTarget.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
                  event.preventDefault();
                  void submit();
                }
              }}
            />
            {nothingFinished ? (
              <p className="q-field-note m-0">{t("sideChat.noFinishedTurn")}</p>
            ) : null}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="secondary" onClick={closeSideChatAsk}>
              {t("common:cancel")}
            </Button>
            <Button type="submit" disabled={nothingFinished || busy || !question.trim()}>
              {t("sideChat.ask")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
