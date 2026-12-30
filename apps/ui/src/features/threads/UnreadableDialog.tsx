import { CircleAlertIcon, CircleCheckIcon } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { EmptyState } from "@/components/common/EmptyState";
import { SwapLabel, SwapText } from "@/components/common/SwapLabel";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { HeldButton } from "@/components/ui/tips";
import type { DamagedThread } from "@/gen";
import { machineName } from "@/hooks/use-inbox-input";
import { usePress } from "@/hooks/use-press";
import { focusPlace } from "@/lib/focus";
import { absoluteDateTime, tildePath } from "@/lib/format";
import { projectName } from "@/lib/grouping";
import { formatList, formatNumber } from "@/lib/i18n";
import { formatRelativeTime } from "@/lib/i18n/durations";
import {
  clientFor,
  connectedMachines,
  getState,
  openThread,
  retryThreadList,
  sliceFor,
  useApp,
} from "@/lib/store/appStore";
import { LOCAL_MACHINE, type MachineKey, scopedThreadId } from "@/lib/store/machines";
import { unreadableComputers } from "./unreadable";
import {
  exportLimit,
  handOver,
  listDamaged,
  readExport,
  type Stopped,
  TooLarge,
  type Tried,
  tryAgain,
  whyNot,
} from "./unreadableWork";

/** The conversations rein could not read, by computer: to export, or to try again (ADR-302). */
export function UnreadableDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { t } = useTranslation(["shell", "dialogs"]);
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent size="lg">
        <DialogHeader>
          <DialogTitle>{t("unreadable.title")}</DialogTitle>
          <DialogDescription>{t("dialogs:unreadable.body")}</DialogDescription>
        </DialogHeader>
        <DialogBody className="gap-6">
          <Computers open={open} onClose={onClose} />
        </DialogBody>
      </DialogContent>
    </Dialog>
  );
}

function Computers({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { t } = useTranslation("dialogs");
  // One string, so the answer is stable between store updates.
  const key = useApp((state) => JSON.stringify(unreadableComputers(state)));
  const { telling, having } = JSON.parse(key) as ReturnType<typeof unreadableComputers>;
  const isNamed = useApp((state) => connectedMachines(state).length > 1);
  // One whose last conversation was repaired stays where it is, and says so.
  const [seen, setSeen] = useState(having);
  const added = having.filter((machine) => !seen.includes(machine));
  if (added.length > 0) setSeen([...seen, ...added]);
  const shown = seen.filter((machine) => telling.includes(machine));
  if (shown.length === 0) {
    return seen.length > 0 ? (
      <Hidden />
    ) : (
      <EmptyState
        icon={CircleCheckIcon}
        title={t("unreadable.empty")}
        description={t("unreadable.emptyBody")}
      />
    );
  }
  return shown.map((machine) => (
    <Computer
      key={machine ?? ""}
      machine={machine}
      isNamed={isNamed}
      open={open}
      onClose={onClose}
    />
  ));
}

/** In place of what this device could see; a focus that was in there stays in the dialog. */
function Hidden() {
  const { t } = useTranslation("dialogs");
  const place = useRef<HTMLDivElement | null>(null);
  useLayoutEffect(() => {
    const active = document.activeElement;
    if (!active || active === document.body) focusPlace(place.current);
  }, []);
  return (
    <div ref={place}>
      <EmptyState title={t("unreadable.hidden")} description={t("unreadable.hiddenBody")} />
    </div>
  );
}

function Computer({
  machine,
  isNamed,
  open,
  onClose,
}: {
  machine: MachineKey | null;
  isNamed: boolean;
  open: boolean;
  onClose: () => void;
}) {
  const { t } = useTranslation(["dialogs", "common"]);
  const heading = useId();
  const press = usePress();
  const name = useApp((state) => {
    const key = machine ?? LOCAL_MACHINE;
    return machineName(key, state.machines[key]?.name);
  });
  const isOnline = useApp((state) => sliceFor(machine, state)?.connection.status === "online");
  const count = useApp((state) => sliceFor(machine, state)?.damagedThreads ?? 0);
  const [threads, setThreads] = useState<DamagedThread[] | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const [isReading, setReading] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const boot = useApp((state) => sliceFor(machine, state)?.daemonBootId ?? null);
  // Tried here, and readable or not answered yet: its row stays to say how it went, for as
  // long as that run of the daemon lasts. The next one read every conversation itself.
  const tried = useRef(new Map<string, string | null>());
  const section = useRef<HTMLElement | null>(null);
  /** The row to put the focus on, once the one that had it is gone; null for none left. */
  const moveTo = useRef<{ row: string | null } | null>(null);
  // biome-ignore lint/correctness/useExhaustiveDependencies: the rows that are left are drawn.
  useLayoutEffect(() => {
    const move = moveTo.current;
    moveTo.current = null;
    if (!move || !section.current) return;
    const rows = [...section.current.querySelectorAll<HTMLElement>("li[data-thread]")];
    // The row, never one of its buttons: Enter would act on another conversation.
    focusPlace(rows.find((row) => row.dataset.thread === move.row) ?? section.current);
  }, [threads]);

  // Read again when the computer is back and when it has another number of them.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `attempt` asks for another read.
  useEffect(() => {
    const app = open && isOnline ? clientFor(machine) : null;
    if (!app) return;
    let isCurrent = true;
    setReading(true);
    listDamaged(app)
      .then(
        (now) => {
          if (!isCurrent) return;
          setFailure(null);
          // Another device repaired one: its row and the new number are in the thread list.
          if (now.length !== count) void retryThreadList(machine);
          const stays = (id: string) =>
            now.some((thread) => thread.thread_id === id) ||
            (tried.current.has(id) && tried.current.get(id) === boot);
          moveTo.current = nextRow(section.current, stays);
          // In the order they stood in, so no row moves under the pointer.
          setThreads((before) => [
            ...(before ?? [])
              .filter((old) => stays(old.thread_id))
              .map((old) => now.find((thread) => thread.thread_id === old.thread_id) ?? old),
            ...now.filter((thread) => !before?.some((old) => old.thread_id === thread.thread_id)),
          ]);
        },
        (error) => {
          if (isCurrent) setFailure(whyNot(error));
        },
      )
      .finally(() => {
        if (isCurrent) setReading(false);
      });
    return () => {
      isCurrent = false;
    };
  }, [open, isOnline, count, boot, attempt, machine]);

  const isEmpty = threads?.length === 0;
  return (
    <section
      ref={section}
      className="flex flex-col gap-3"
      {...(isNamed ? { "aria-labelledby": heading } : { "aria-label": t("unreadable.list") })}
    >
      {isNamed ? (
        <h3 id={heading} className="m-0 text-sm font-semibold text-foreground" dir="auto">
          {name}
        </h3>
      ) : null}
      {threads === null && isOnline && failure === null ? <Waiting count={count} /> : null}
      {threads && !isEmpty ? (
        <ul className="m-0 flex list-none flex-col gap-3 p-0">
          {threads.map((thread) => (
            <Conversation
              key={thread.thread_id}
              thread={thread}
              machine={machine}
              computer={name}
              isNamed={isNamed}
              isOnline={isOnline}
              boot={boot}
              open={open}
              onClose={onClose}
              onTry={(isKept) => {
                if (isKept) tried.current.set(thread.thread_id, boot);
                else tried.current.delete(thread.thread_id);
              }}
            />
          ))}
        </ul>
      ) : null}
      {isEmpty && isOnline && failure === null ? (
        <EmptyState
          icon={CircleCheckIcon}
          title={t("unreadable.empty")}
          description={t("unreadable.emptyBody")}
        />
      ) : null}
      {/* Under the rows: what comes and goes here moves none of them. */}
      {isOnline && failure !== null ? (
        <EmptyState
          icon={CircleAlertIcon}
          tone="error"
          role="alert"
          title={t("unreadable.failed")}
          description={failure}
          action={
            <button
              type="button"
              className="q-btn secondary"
              aria-disabled={isReading}
              {...press.button("read", {
                onClick: () => {
                  if (!isReading) setAttempt((before) => before + 1);
                },
              })}
            >
              {t("common:retry")}
            </button>
          }
        />
      ) : null}
      <p role="status" className="m-0 text-xs text-muted-foreground">
        {isOnline ? null : t(`unreadable.${threads ? "offline" : "offlineEmpty"}`, { name })}
      </p>
    </section>
  );
}

/**
 * Where the focus goes when it is on a row that does not stay: to the next one that
 * does, or else the one before. Null when it is not on such a row.
 */
function nextRow(
  section: HTMLElement | null,
  stays: (id: string) => boolean,
): { row: string | null } | null {
  const rows = [...(section?.querySelectorAll<HTMLElement>("li[data-thread]") ?? [])];
  const at = rows.findIndex((row) => row.contains(document.activeElement));
  const has = (row: HTMLElement) => stays(row.dataset.thread ?? "");
  const own = rows[at];
  if (!own || has(own)) return null;
  const next = rows.slice(at + 1).find(has) ?? rows.slice(0, at).reverse().find(has);
  return { row: next?.dataset.thread ?? null };
}

function Waiting({ count }: { count: number }) {
  const { t } = useTranslation("dialogs");
  return (
    <LoadingState label={t("unreadable.loading")} bodyClassName="flex flex-col gap-3">
      {["58%", "44%", "66%"].slice(0, Math.max(1, count)).map((width) => (
        <div key={width} className="flex flex-col gap-3 rounded-lg border border-line p-3">
          <Skeleton width={width} height={14} />
          <Skeleton width="72%" height={10} />
          <Skeleton width="50%" height={10} />
          <div className="flex justify-end gap-2">
            <Skeleton shape="block" width={64} height={28} />
            <Skeleton shape="block" width={80} height={28} />
          </div>
        </div>
      ))}
    </LoadingState>
  );
}

const REASONS = ["lifecycle", "queue", "claims", "metadata", "supervisor"] as const;
type Reason = (typeof REASONS)[number];
const isKnown = (reason: string): reason is Reason => REASONS.includes(reason as Reason);

/** Whether it works in a folder outside its project's: a worktree of its own. */
function hasWorktree({ project_path: project, workspace_path: workspace }: DamagedThread): boolean {
  if (!project || !workspace || project === workspace) return false;
  return !workspace.startsWith(`${project}/`) && !workspace.startsWith(`${project}\\`);
}

function Conversation({
  thread,
  machine,
  computer,
  isNamed,
  isOnline,
  boot,
  open,
  onClose,
  onTry,
}: {
  thread: DamagedThread;
  machine: MachineKey | null;
  computer: string;
  isNamed: boolean;
  isOnline: boolean;
  /** The run of the daemon. What it answered is over with it. */
  boot: string | null;
  open: boolean;
  onClose: () => void;
  /** Tried again: keep the row (`true`), or let it go once it is not listed. */
  onTry: (isKept: boolean) => void;
}) {
  const { t } = useTranslation(["dialogs", "common"]);
  // The buttons are the same in every row: said with the conversation's title.
  const title = useId();
  const press = usePress();
  const [doing, setDoing] = useState<"export" | "retry" | null>(null);
  const [exported, setExported] = useState<string | null>(null);
  const [answer, setAnswer] = useState<{ boot: string | null; tried: Tried } | null>(null);
  const tried = answer?.boot === boot ? answer.tried : null;
  const isReadable = tried?.to === "readable";

  const exporting = useRef<AbortController | null>(null);
  // Closed, or gone with its list: the file is not made for nobody.
  useEffect(() => {
    if (!open) return;
    return () => exporting.current?.abort("closed" satisfies Stopped);
  }, [open]);

  // The record of its work is what is damaged, and the next start holds that again.
  const isOnHold = thread.reason === "supervisor";
  const readable = isOnHold
    ? t("unreadable.readableOnHold")
    : isNamed
      ? t("unreadable.readableOn", { name: computer })
      : t("unreadable.readable");

  const exportFile = async () => {
    const app = clientFor(machine);
    if (!app || doing !== null) return;
    const stopper = new AbortController();
    exporting.current = stopper;
    const unwatch = app.onSessionEnd(() => stopper.abort("connection" satisfies Stopped));
    setDoing("export");
    setExported(null);
    setAnswer(null);
    try {
      const { file, leftOut } = await readExport(app, thread, stopper.signal, exportLimit());
      // Still watched, though every row is here: a device whose access was taken away
      // first sees its connection end, and only later why.
      const end = await handOver(file, stopper.signal);
      if (end === "failed") setExported(t("unreadable.notSaved"));
      // Not closed by the person, so it says why there is no file.
      else if (end === "cancelled" && stopper.signal.reason === "connection") {
        setExported(t("unreadable.exportLost", { name: computer }));
      } else if (end === "saved") {
        setExported(
          leftOut > 0
            ? t("unreadable.exportedWithout", { count: leftOut })
            : t("unreadable.exported"),
        );
      }
    } catch (error) {
      const why = stopper.signal.reason as Stopped | undefined;
      if (why === "closed") return;
      setExported(
        why === "connection"
          ? t("unreadable.exportLost", { name: computer })
          : error instanceof TooLarge
            ? t("unreadable.tooLarge", {
                limit: `${formatNumber(exportLimit() / 1024 / 1024)} MiB`,
                name: computer,
              })
            : t("unreadable.exportFailed", { why: whyNot(error) }),
      );
    } finally {
      unwatch();
      setDoing(null);
    }
  };

  const retry = async () => {
    if (doing !== null) return;
    setDoing("retry");
    setExported(null);
    setAnswer(null);
    onTry(true);
    const result = await tryAgain(machine, thread.thread_id, isOnHold);
    if (result.to !== "readable") onTry(false);
    // For the run it was asked of: after a restart meanwhile, the list is right.
    setAnswer({ boot, tried: result });
    setDoing(null);
  };

  const openIt = () => {
    onClose();
    openThread(
      machine === null || getState().focus === machine
        ? thread.thread_id
        : scopedThreadId(machine, thread.thread_id),
    );
  };

  const holds = [
    ...(["queued", "schedules", "watches", "children"] as const).flatMap((what) => {
      const count = thread[what] ?? 0;
      return count > 0 ? [t(`unreadable.holds.${what}`, { count })] : [];
    }),
    ...(hasWorktree(thread) ? [t("unreadable.holds.worktree")] : []),
  ];
  const labels = {
    export: [t("unreadable.export"), t("unreadable.exporting")],
    retry: [t("common:tryAgain"), t("unreadable.trying")],
  };
  const held = isOnline
    ? doing && (labels[doing][1] ?? null)
    : t("unreadable.isOffline", { name: computer });
  // The room of what it can say is there from the start, so no row moves with an answer.
  const answers = [readable, t("unreadable.still"), t("unreadable.exportedWithout", { count: 1 })];
  const said =
    exported ??
    (tried === null
      ? null
      : tried.to === "readable"
        ? readable
        : tried.to === "still"
          ? t("unreadable.still")
          : tried.why);
  const folder = thread.workspace_path ?? thread.project_path;
  const button = (what: "export" | "retry", run: () => Promise<void>) => (
    <HeldButton
      className="q-btn secondary"
      reason={held}
      aria-describedby={title}
      {...press.button(`${what} ${machine} ${thread.thread_id}`, { onClick: () => void run() })}
    >
      <SwapLabel labels={labels[what]} on={doing === what} />
    </HeldButton>
  );
  return (
    <li
      data-thread={thread.thread_id}
      aria-labelledby={title}
      className="flex flex-col gap-2 rounded-lg border border-line p-3 text-sm"
    >
      <div className="flex flex-col gap-0.5">
        <span id={title} dir="auto" className="font-medium wrap-anywhere text-foreground">
          {thread.title?.trim() || t("unreadable.untitled")}
        </span>
        <span className="text-xs text-muted-foreground wrap-anywhere">
          {thread.project_path ? <bdi>{projectName(thread.project_path)}</bdi> : null}
          {thread.project_path && thread.last_activity ? " · " : null}
          {thread.last_activity ? (
            <time dateTime={thread.last_activity} title={absoluteDateTime(thread.last_activity)}>
              {t("unreadable.active", { when: formatRelativeTime(thread.last_activity) })}
            </time>
          ) : null}
        </span>
        {folder ? (
          <span className="q-mono text-muted-foreground wrap-anywhere">
            <bdi dir="ltr">{tildePath(folder)}</bdi>
          </span>
        ) : null}
      </div>
      <p className="m-0">
        {isKnown(thread.reason) ? t(`unreadable.reasons.${thread.reason}`) : thread.message}
      </p>
      {holds.length > 0 ? (
        <p className="m-0 text-muted-foreground">
          {t("unreadable.holding", { things: formatList(holds) })}
        </p>
      ) : null}
      <div className="flex items-end gap-3 phone:flex-col phone:items-stretch">
        <div role="status" className="min-w-0 flex-1 text-xs wrap-anywhere text-muted-foreground">
          <SwapText
            texts={said === null ? answers : [said, ...answers]}
            on={said === null ? null : 0}
          />
        </div>
        <div className="flex shrink-0 flex-wrap justify-end gap-2">
          {isReadable ? (
            // Also one that no thread list has, such as a subagent's: it is read by its id.
            <button
              type="button"
              className="q-btn secondary"
              aria-describedby={title}
              onClick={openIt}
            >
              {t("unreadable.open")}
            </button>
          ) : (
            <>
              {button("export", exportFile)}
              {button("retry", retry)}
            </>
          )}
        </div>
      </div>
    </li>
  );
}
