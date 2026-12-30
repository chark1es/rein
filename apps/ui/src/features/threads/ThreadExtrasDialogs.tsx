import "@/styles/viewParts.css";

import { useState } from "react";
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
import { useProjects } from "@/features/projects/store";
import { showSideChat } from "@/features/sideChats/navigation";
import { closeSideChatAsk, useSideChatAsk } from "@/features/sideChats/sideChatStore";
import { sideChatStart, sideQuestion } from "@/features/sideChats/sideChats";
import { RunSetupDialog } from "@/features/worktrees/RunSetup";
import { useSetupAsked } from "@/features/worktrees/worktreeSetup";
import type { Project, ThreadSummary } from "@/gen";
import { useFormDraft } from "@/hooks/use-form-draft";
import { sameFolder } from "@/lib/paths";
import { isImeKey } from "@/lib/softwareKeyboard";
import {
  openWhereStarted,
  screenMark,
  sliceFor,
  summaryOf,
  threadTarget,
  useApp,
} from "@/lib/store/appStore";
import { LOCAL_MACHINE, stableThreadId } from "@/lib/store/machines";
import { ComputerMoveDialog } from "./ComputerMoveDialog";
import { useComputerMove } from "./computerMove";
import { closeMoveThread, moveThreadToProject, startSideChat, useMovingThread } from "./extras";
import { ThreadGroupDialogs } from "./ThreadGroupDialogs";

// The rein.json review, the project actions menu's rows and what rein says
// about a run (ADR-147) are thread extras too: they load in this chunk, the
// first time one is needed.
export { noticeProjectActionRun } from "@/features/projectConfig/notices";
export { ProjectActionsItems } from "@/features/projectConfig/ProjectActionsItems";
export { ProjectConfigReviewDialog } from "@/features/projectConfig/ReviewDialog";
export { openRunPreview } from "@/features/projectConfig/runPreview";

/**
 * Mounted once by the shell: Move to project and Ask a side question (ADR-112),
 * and Run setup (ADR-266). The first two are opened with a merged-list id, which may name a thread on a
 * computer that is not in front (ADR-115); each form keeps that id for its
 * request and reads the thread on its own computer.
 */
export function ThreadExtrasDialogs() {
  const moving = useMovingThread();
  const computer = useComputerMove();
  const asking = useSideChatAsk();
  const setup = useSetupAsked();
  const movingThread = useApp((state) => (moving ? summaryOf(moving, state) : undefined));
  const askingThread = useApp((state) => (asking ? summaryOf(asking, state) : undefined));
  return (
    <>
      {moving && movingThread ? (
        <MoveThreadForm key={moving} id={moving} thread={movingThread} />
      ) : null}
      {asking && askingThread ? (
        <AskSideForm key={asking} id={asking} thread={askingThread} />
      ) : null}
      {computer ? <ComputerMoveDialog key={computer} id={computer} /> : null}
      {setup ? <RunSetupDialog key={setup.threadId} asked={setup} /> : null}
      <ThreadGroupDialogs />
    </>
  );
}

const NO_PROJECTS: Project[] = [];

/**
 * The projects on the computer `id` is on, from that computer's own list,
 * which stays loaded while it is connected (ADR-134).
 */
function useThreadProjects(id: string): Project[] {
  const key = useApp((state) => threadTarget(id, state).key ?? LOCAL_MACHINE);
  return useProjects((state) => state.byMachine[key]?.projects ?? NO_PROJECTS);
}

/**
 * **Move to project…**: the conversation moves to another project on the same
 * computer and its next turn runs there. Files stay where they are.
 */
function MoveThreadForm({ id, thread }: { id: string; thread: ThreadSummary }) {
  const { t } = useTranslation(["sidebar", "dialogs", "common"]);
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
            <DialogDescription>{t("dialogs:extras.moveDescription")}</DialogDescription>
          </DialogHeader>
          <DialogBody className="gap-3">
            {choices.length === 0 ? (
              <p className="q-field-note m-0">{t("dialogs:extras.noOtherProjects")}</p>
            ) : (
              <ChipSelect<string>
                block
                label={t("dialogs:extras.moveTo")}
                placeholder={t("dialogs:extras.pickProject")}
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
              {thread.chat ? t("dialogs:extras.moveChatNote") : t("dialogs:extras.moveNote")}
            </p>
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={closeMoveThread}>
              {t("common:cancel")}
            </Button>
            <Button type="submit" disabled={!target || busy}>
              {t("dialogs:extras.move")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

/** **Ask a side question**: starts a side chat on the thread's latest finished turn. */
function AskSideForm({ id, thread }: { id: string; thread: ThreadSummary }) {
  const { t } = useTranslation(["thread", "threadShell", "common"]);
  const turns = useApp((state) => {
    const { key, threadId } = threadTarget(id, state);
    return sliceFor(key, state)?.logs[threadId]?.turns;
  });
  // Before the transcript loads, the daemon picks the latest finished turn.
  const start = sideChatStart(turns);
  const nothingFinished = start === "none";
  const written = useFormDraft(sideQuestion(thread));
  const question = written.typed.text ?? "";
  const [busy, setBusy] = useState(false);

  const submit = async () => {
    if (nothingFinished || busy || !question.trim()) return;
    const sent = written.read();
    setBusy(true);
    // The dialog can be closed while the side chat starts: a person who then
    // opened something else stays there.
    const mark = screenMark();
    // Named before the wait, so Open brings the thread's own computer back
    // to the front if another one came forward meanwhile (ADR-115).
    const { key } = threadTarget(id);
    const sideChat = await startSideChat(id, start, question);
    setBusy(false);
    if (sideChat) {
      written.clear(sent);
      closeSideChatAsk();
      openWhereStarted(
        mark,
        sideChat,
        { title: t("thread:sideChat.ready"), openLabel: t("thread:sideChat.open") },
        () => showSideChat(stableThreadId(id, key), stableThreadId(sideChat, key)),
      );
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
            <DialogTitle>{t("threadShell:sideChat.askTitle")}</DialogTitle>
            <DialogDescription>{t("sideChat.lead")}</DialogDescription>
          </DialogHeader>
          <DialogBody className="gap-3">
            <Textarea
              aria-label={t("sideChat.ask")}
              placeholder={t("sideChat.placeholder")}
              value={question}
              disabled={nothingFinished || busy}
              autoFocus
              onChange={(event) => written.type({ text: event.currentTarget.value })}
              onKeyDown={(event) => {
                // An IME's confirming Enter (Safari: keyCode 229) never submits.
                if (event.nativeEvent.isComposing || event.keyCode === 229) return;
                if (event.key === "Enter" && !isImeKey(event) && (event.metaKey || event.ctrlKey)) {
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
            <Button type="button" variant="ghost" onClick={closeSideChatAsk}>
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
