import { createCommandController } from "@ui-sdk/react/command";
import { FolderGit2Icon, FolderIcon, FolderPlusIcon, MessageSquareDashedIcon } from "lucide-react";
import { type KeyboardEvent, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  Command,
  CommandDialog,
  CommandEmpty,
  CommandFooter,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command";
import { ESC, Kbd, KbdGroup } from "@/components/ui/kbd";
import { placesOf, shortPath, useProjectGroups, useProjects } from "@/features/projects/store";
import { moveDraftAfterAdd, moveDraftTo, moveDraftToChat } from "@/features/threads/groups";
import { machineName, useInboxInput } from "@/hooks/use-inbox-input";
import { hostEnabled } from "@/lib/host-switch";
import {
  type AppState,
  closeNewThreadChooser,
  connectedMachines,
  getState,
  openAddProject,
  sliceFor,
  useApp,
} from "@/lib/store/appStore";
import { LOCAL_MACHINE, scopedHostId, splitThreadId } from "@/lib/store/machines";
import { type ChooserRow, chooserProjects, chooserRows } from "./chooser";
import { reportChooser, whilePicking } from "./chooserOutcome";
import { beginAddThenThread } from "./continueAfterAdd";

/**
 * "New thread in…": the first step of a new thread, like T3 Code's command
 * palette project picker. A searchable, keyboard-driven list of projects,
 * most recently used first (the current thread's project leads, so Enter
 * starts beside it), with "No project" for a chat and "Add project…", which
 * opens the Add project dialog and continues into the new thread once the
 * project is added.
 */
export function ProjectChooser() {
  const { t } = useTranslation(["dialogs", "commands"]);
  const open = useApp((state) => state.ui.newThreadChooserOpen);
  const { rows, choose, query, setQuery, controller, onKeyDown, canChat, manyHosts, where, home } =
    useProjectChooser(open, closeNewThreadChooser);

  return (
    <CommandDialog
      open={open}
      onOpenChange={(value) => (value ? undefined : closeNewThreadChooser())}
      title={t("newThread.chooser.title")}
      description={t("newThread.chooser.description")}
    >
      <Command
        filter={false}
        autoHighlight
        loop={false}
        controller={controller}
        query={query}
        onQueryChange={setQuery}
      >
        <CommandInput
          aria-label={t("newThread.chooser.title")}
          onKeyDown={onKeyDown}
          placeholder={t("newThread.chooser.placeholder")}
        />
        <CommandEmpty>{t("newThread.chooser.empty")}</CommandEmpty>
        <CommandList aria-label={t("newThread.chooser.title")}>
          {rows.map((row) =>
            row.kind === "project" ? (
              <CommandItem
                key={row.value}
                value={row.value}
                icon={row.project.git ? <FolderGit2Icon aria-hidden /> : <FolderIcon aria-hidden />}
                trailing={
                  <span className="inline-flex min-w-0 items-center gap-2">
                    {row.project.current ? (
                      <span className="text-fg-2">{t("newThread.chooser.current")}</span>
                    ) : null}
                    <span className="truncate font-mono">
                      {manyHosts
                        ? t("newThread.chooser.onHost", {
                            path: shortPath(row.project.path, home(row.project.host)),
                            host: where(row.project.host),
                          })
                        : shortPath(row.project.path, home(row.project.host))}
                    </span>
                  </span>
                }
                onSelect={() => choose(row)}
              >
                {row.project.name}
              </CommandItem>
            ) : row.kind === "chat" ? (
              <CommandItem
                key={row.value}
                value={row.value}
                icon={<MessageSquareDashedIcon aria-hidden />}
                trailing={t("newThread.chooser.noProjectHint")}
                disabled={!canChat}
                onSelect={() => choose(row)}
              >
                {t("newThread.chooser.noProject")}
              </CommandItem>
            ) : (
              <CommandItem
                key={row.value}
                value={row.value}
                icon={<FolderPlusIcon aria-hidden />}
                trailing={t("newThread.chooser.addProjectHint")}
                onSelect={() => choose(row)}
              >
                {t("newThread.chooser.addProject")}
              </CommandItem>
            ),
          )}
        </CommandList>
      </Command>
      <CommandFooter className="phone:hidden">
        <span className="hidden items-center gap-1.5 sm:inline-flex">
          <KbdGroup>
            <Kbd>↑</Kbd>
            <Kbd>↓</Kbd>
          </KbdGroup>
          {t("commands:palette.footer.move")}
        </span>
        <span className="hidden items-center gap-1.5 sm:inline-flex">
          <Kbd>↵</Kbd> {t("newThread.chooser.choose")}
        </span>
        <span className="hidden items-center gap-1.5 sm:inline-flex">
          <Kbd>{ESC}</Kbd> {t("commands:palette.footer.close")}
        </span>
      </CommandFooter>
    </CommandDialog>
  );
}

/** A draft's project, as the draft names it: its computer, that computer's host, the folder. */
export type ChooserTarget = {
  machine?: string | undefined;
  host: string;
  workspace?: string | undefined;
};

/**
 * The chooser's rows and actions, shared by the "New thread in…" dialog and
 * the draft heading's inline project picker. `onClose` runs on Escape and
 * after a choice. `chat: false` leaves out the "No project" row (the draft
 * heading offers it as its own line), so the keys walk only the rows shown.
 */
export function useProjectChooser(
  open: boolean,
  onClose: () => void,
  options: { chat?: boolean } = {},
) {
  const { t } = useTranslation(["dialogs", "commands"]);
  const route = useApp((state) => state.ui.route);
  const focus = useApp((state) => state.focus);
  const machines = useApp((state) => state.machines);
  const many = useApp((state) => Object.keys(state.elsewhere).length > 0);
  // Every connected computer's projects and threads (ADR-134): the computer
  // is chosen with the project, never before.
  const { threads, hosts } = useInboxInput();
  const lists = useProjects((state) => state.byMachine);
  const startHosts = useApp((state) => startableHosts(state).join("\u0000"));
  const all = useMemo(() => Object.values(threads), [threads]);
  const folders = useMemo(
    () => all.filter((thread) => !thread.chat && !thread.parent_thread_id),
    [all],
  );
  const groups = useProjectGroups(folders, all, open);
  const projects = useMemo(
    () =>
      groups.flatMap((group) =>
        group.members.flatMap((member) =>
          member.project ? [{ ...member.project, host: member.host }] : [],
        ),
      ),
    [groups],
  );
  const [query, setQuery] = useState("");
  const [controller] = useState(createCommandController);

  useEffect(() => {
    if (open) setQuery("");
  }, [open]);

  const current = route.kind === "thread" ? (threads[route.threadId] ?? null) : null;
  const entries = useMemo(
    () =>
      chooserProjects({
        projects,
        threads: all,
        hosts: new Set(startHosts === "" ? [] : startHosts.split("\u0000")),
        current,
      }),
    [projects, all, startHosts, current],
  );
  const canChat = startHosts !== "";
  const machineOf = (host: string) => splitThreadId(host).machine ?? focus ?? LOCAL_MACHINE;
  const where = (host: string) =>
    many
      ? machineName(machineOf(host), machines[machineOf(host)]?.name)
      : (hosts[host]?.name ?? host);
  const manyHosts = many || new Set(entries.map((entry) => entry.host)).size > 1;
  const listed = chooserRows(entries, query, {
    chat: t("newThread.chooser.noProject"),
    chatKeywords: [t("newThread.chooser.noProjectHint"), "chat"],
    add: t("newThread.chooser.addProject"),
    addKeywords: [t("newThread.chooser.addProjectHint"), "clone", "folder"],
  });
  const rows = options.chat === false ? listed.filter((row) => row.kind !== "chat") : listed;
  /**
   * The row of a draft's project. Two computers can have the same host id and
   * folder, so the computer is part of the match, as it is of a row's key.
   */
  const rowOf = (target: ChooserTarget | null): ChooserRow | undefined => {
    if (!target || target.workspace === undefined) return undefined;
    const machine = target.machine ?? focus ?? LOCAL_MACHINE;
    return rows.find(
      (row) =>
        row.kind === "project" &&
        machineOf(row.project.host) === machine &&
        splitThreadId(row.project.host).threadId === target.host &&
        row.project.path === target.workspace,
    );
  };

  // "Add project…" (here or on the inbox start screen) continues into a new
  // thread when the Add project dialog closes, in the project that add named
  // (`markAdded`) and on the computer it was added on: `closeAddProject`
  // makes the move decided here (`moveDraftAfterAdd`), which binds the draft
  // to that computer (ADR-134) and keeps its group (ADR-145). A background
  // clone's toast offers "Start a thread" instead of opening a draft
  // minutes later.

  // Says what was picked, for a capture waiting on the chooser (ADR-154):
  // the draft's own preset object, or a dismissal when none opened.
  const reportPick = (opened: boolean) => {
    const selection = getState().ui.newThreadPreset;
    reportChooser(opened && selection ? { kind: "picked", selection } : { kind: "dismissed" });
  };

  const choose = (row: ChooserRow) => {
    switch (row.kind) {
      case "project": {
        const machine = machineOf(row.project.host);
        // The draft offers the project's other computers (ADR-134).
        const group = groups.find((candidate) => candidate.legacyKeys.includes(row.project.key));
        // A draft moving to another project keeps its group (ADR-145).
        const opened = whilePicking(() =>
          moveDraftTo(
            {
              machine,
              host: splitThreadId(row.project.host).threadId,
              workspace: row.project.path,
            },
            group ? { places: placesOf(group), project: group.key } : {},
          ),
        );
        reportPick(opened);
        onClose();
        return;
      }
      case "chat":
        reportPick(whilePicking(moveDraftToChat));
        onClose();
        return;
      case "add":
        // The draft's group goes along to the project the add names (ADR-145).
        beginAddThenThread(moveDraftAfterAdd());
        reportChooser({ kind: "adding" });
        closeNewThreadChooser();
        onClose();
        openAddProject();
        return;
    }
  };

  // Escape closes even with text typed; Home and End jump to the ends.
  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    const at = rows.findIndex((row) => row.value === controller.getValue());
    const jump = (index: number) => {
      event.preventDefault();
      const row = rows[Math.max(0, Math.min(rows.length - 1, index))];
      if (row) controller.setValue(row.value);
    };
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
    } else if (event.key === "Home") jump(0);
    else if (event.key === "End") jump(rows.length - 1);
    else if (event.key === "ArrowDown") jump(at + 1);
    else if (event.key === "ArrowUp") jump(at - 1);
  };
  return {
    rows,
    rowOf,
    choose,
    query,
    setQuery,
    controller,
    onKeyDown,
    canChat,
    manyHosts,
    where,
    /** The home folder of the computer `host` is on, to shorten paths. */
    home: (host: string) => lists[machineOf(host)]?.home,
  };
}

/**
 * The hosts a new thread can start on now, as the merged list names them:
 * each connected computer's own daemon host while it is online and not
 * switched off (`CreateThread` runs on the daemon's own host only).
 */
function startableHosts(state: AppState): string[] {
  // Before any computer is in front, the store's own fields are the only one.
  const keys = state.focus === null ? [null] : connectedMachines(state);
  return keys.flatMap((machine) => {
    const slice = sliceFor(machine, state);
    const own = slice?.localHostId;
    const host = own ? slice.hosts[own] : undefined;
    if (!own || !host?.online || !hostEnabled(host)) return [];
    return [machine === null || machine === state.focus ? own : scopedHostId(machine, own)];
  });
}
