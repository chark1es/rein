import { createCommandController } from "@ui-sdk/react/command";
import { FolderGit2Icon, FolderIcon, FolderPlusIcon, MessageSquareDashedIcon } from "lucide-react";
import { type KeyboardEvent, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { CompactPicker } from "@/components/thread/CompactPicker";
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
import { shortPath, useProjects } from "@/features/projects/store";
import { machineName } from "@/hooks/use-inbox-input";
import { hostEnabled } from "@/lib/host-switch";
import {
  chooseNewThreadMachine,
  closeNewThreadChooser,
  connectedMachines,
  openAddProject,
  openNewThread,
  useApp,
} from "@/lib/store/appStore";
import { defaultThreadHostId } from "@/lib/thread-hosts";
import { type ChooserRow, chooserProjects, chooserRows } from "./chooser";
import { beginAddThenThread, clearPendingAdd, pendingAdd } from "./continueAfterAdd";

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
  const addProjectOpen = useApp((state) => state.ui.addProjectOpen);
  const hosts = useApp((state) => state.hosts);
  const localHostId = useApp((state) => state.localHostId);
  const threads = useApp((state) => state.threads);
  const route = useApp((state) => state.ui.route);
  const projects = useProjects((state) => state.projects);
  const home = useProjects((state) => state.home);
  const [query, setQuery] = useState("");
  const [controller] = useState(createCommandController);

  useEffect(() => {
    if (open) setQuery("");
  }, [open]);

  // Threads start on this daemon's own host for now (as the draft enforces);
  // a host switched off in Connect offers nothing.
  const onlineHosts = useMemo(
    () =>
      Object.values(hosts)
        .filter((host) => host.online && hostEnabled(host))
        .filter((host) => localHostId === null || host.host_id === localHostId),
    [hosts, localHostId],
  );
  const startHost = defaultThreadHostId(onlineHosts, localHostId);
  const current = route.kind === "thread" ? (threads[route.threadId] ?? null) : null;
  const entries = useMemo(
    () =>
      chooserProjects({
        projects,
        threads: Object.values(threads),
        hosts: new Set(onlineHosts.map((host) => host.host_id)),
        current,
      }),
    [projects, threads, onlineHosts, current],
  );
  const manyHosts = new Set(entries.map((entry) => entry.host)).size > 1;
  const rows = chooserRows(entries, query, {
    chat: t("newThread.chooser.noProject"),
    chatKeywords: [t("newThread.chooser.noProjectHint"), "chat"],
    add: t("newThread.chooser.addProject"),
    addKeywords: [t("newThread.chooser.addProjectHint"), "clone", "folder"],
  });

  // "Add project…" (here or on the inbox start screen) continues into a new
  // thread when the Add project dialog closes, in the project that add named
  // (`markAdded`). Closed without one, or sent to the background, the wait
  // ends: a background clone's toast offers "Start a thread" instead of
  // opening a draft minutes later.
  useEffect(() => {
    if (addProjectOpen) return;
    const waiting = pendingAdd();
    if (!waiting) return;
    clearPendingAdd(waiting);
    if (waiting.added) {
      openNewThread({ host: waiting.added.host, workspace: waiting.added.path });
    }
  }, [addProjectOpen]);

  const choose = (row: ChooserRow) => {
    switch (row.kind) {
      case "project":
        openNewThread({ host: row.project.host, workspace: row.project.path });
        return;
      case "chat":
        if (!startHost) return;
        openNewThread({ host: startHost, chat: true });
        return;
      case "add":
        beginAddThenThread();
        closeNewThreadChooser();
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
      closeNewThreadChooser();
    } else if (event.key === "Home") jump(0);
    else if (event.key === "End") jump(rows.length - 1);
    else if (event.key === "ArrowDown") jump(at + 1);
    else if (event.key === "ArrowUp") jump(at - 1);
  };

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
                            path: shortPath(row.project.path, home),
                            host: hosts[row.project.host]?.name ?? row.project.host,
                          })
                        : shortPath(row.project.path, home)}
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
                disabled={!startHost}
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
      <CommandFooter className="phone:hidden phone:has-[button]:flex">
        <ComputerChoice />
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

/**
 * Which computer the new thread starts on, while more than one is connected
 * (ADR-115). Its projects are the ones listed above; choosing another lists
 * that computer's.
 */
function ComputerChoice() {
  const { t } = useTranslation("dialogs");
  const focus = useApp((state) => state.focus);
  const machines = useApp((state) => state.machines);
  const keys = useApp((state) => connectedMachines(state).join("\u0000"));
  const connected = keys === "" ? [] : keys.split("\u0000");
  if (connected.length < 2 || focus === null) return null;
  const options = connected
    .map((key) => ({ value: key, label: machineName(key, machines[key]?.name) }))
    .sort((left, right) => left.label.localeCompare(right.label));
  return (
    <span className="me-auto inline-flex items-center">
      <CompactPicker
        kind="computer"
        label={t("newThread.chooser.computer")}
        placeholder={t("newThread.chooser.computer")}
        value={focus}
        groups={[{ key: "computers", label: t("newThread.chooser.computer"), options }]}
        side="top"
        align="start"
        triggerClassName="q-model"
        onChange={(value) => {
          if (value !== "") chooseNewThreadMachine(value);
        }}
      />
    </span>
  );
}
