import {
  ArrowUpDownIcon,
  ChevronDownIcon,
  CopyIcon,
  EllipsisIcon,
  FolderPlusIcon,
  MessageSquareDashedIcon,
  PencilIcon,
  PinIcon,
  SquarePenIcon,
  XIcon,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { MachineMark } from "@/components/common/MachineMark";
import { ThreadRows } from "@/components/inbox/ThreadSections";
import {
  Menu,
  MenuContent,
  MenuGroupLabel,
  MenuItem,
  MenuRadioGroup,
  MenuRadioItem,
  MenuSeparator,
  MenuTrigger,
} from "@/components/ui/menu";
import { Tip } from "@/components/ui/tooltip";
import type { HostSummary, MachineColor } from "@/gen";
import { machineName } from "@/hooks/use-inbox-input";
import { monogram } from "@/lib/grouping";
import { formatList, formatNumber } from "@/lib/i18n";
import { needsAttention, shelfRows } from "@/lib/inbox";
import { isImeKey } from "@/lib/softwareKeyboard";
import { openAddProject, pushToast, sliceFor, toggleProject, useApp } from "@/lib/store/appStore";
import { focusedComputerName } from "@/lib/store/machines";
import { cn } from "@/lib/utils";
import {
  addProject,
  folderOf,
  moveProject,
  PROJECT_SORTS,
  type ProjectSort,
  removeGroup,
  renameGroup,
  restoreMembers,
  type SidebarProject,
  setProjectSort,
  setThreadSort,
  startNewThreadIn,
  THREAD_SORTS,
  type ThreadSort,
  useProjects,
} from "./store";

/** Project actions share the sidebar search row when grouping is on. */
export function ProjectActions() {
  const { t } = useTranslation("sidebar");
  const projectSort = useProjects((state) => state.prefs.projectSort);
  const threadSort = useProjects((state) => state.prefs.threadSort);
  return (
    <>
      <Menu>
        <Tip label={t("projects.sortTitle")}>
          <MenuTrigger
            className="q-ibtn"
            aria-label={t("projects.sortLabel", {
              sort: t(`projects.projectSort.${projectSort}`),
            })}
          >
            <ArrowUpDownIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </MenuTrigger>
        </Tip>
        <MenuContent align="end" className="w-56">
          <MenuRadioGroup
            value={projectSort}
            onValueChange={(value: ProjectSort) => setProjectSort(value)}
          >
            <MenuGroupLabel>{t("projects.sortProjects")}</MenuGroupLabel>
            {PROJECT_SORTS.map((value) => (
              <MenuRadioItem key={value} value={value} closeOnSelect>
                {t(`projects.projectSort.${value}`)}
              </MenuRadioItem>
            ))}
          </MenuRadioGroup>
          <MenuSeparator />
          <MenuRadioGroup
            value={threadSort}
            onValueChange={(value: ThreadSort) => setThreadSort(value)}
          >
            <MenuGroupLabel>{t("projects.sortThreads")}</MenuGroupLabel>
            {THREAD_SORTS.map((value) => (
              <MenuRadioItem key={value} value={value} closeOnSelect>
                {t(`projects.threadSort.${value}`)}
              </MenuRadioItem>
            ))}
          </MenuRadioGroup>
        </MenuContent>
      </Menu>
      <Tip label={t("projects.add")}>
        <button
          type="button"
          className="q-ibtn"
          aria-label={t("projects.add")}
          onClick={openAddProject}
        >
          <FolderPlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </button>
      </Tip>
    </>
  );
}

/** One project in the sidebar: header, menu, drag target and its threads. */
export function ProjectGroupSection({
  group,
  order,
  dragging,
  onDragging,
  hosts,
  selectedId,
  revealId,
  closed,
  now,
}: {
  group: SidebarProject;
  /** Every group key in display order, for reordering. */
  order: string[];
  dragging: string | null;
  onDragging: (key: string | null) => void;
  hosts: Record<string, HostSummary>;
  selectedId: string | null;
  /** The thread on screen (`routeThreadId`), which a closed folder still shows. */
  revealId: string | null;
  closed: boolean;
  now: number;
}) {
  const { t } = useTranslation("sidebar");
  const [renaming, setRenaming] = useState(false);
  const shown = shelfRows(group.threads, !closed, revealId);
  const [dropBefore, setDropBefore] = useState(false);
  const you = group.threads.some((thread) => needsAttention(thread, now));
  const active = group.threads.some((thread) => thread.thread_id === selectedId);
  const hostName = useGroupPlace(group, hosts);
  const groupColors = useGroupColors(group);
  const folder = folderOf(group);
  const newThreadHere = () => startNewThreadIn(group);
  // A folder is registered with its own computer's daemon, so only a folder
  // on that daemon's own host can be kept.
  const lead = group.members[0];
  const localHost = useApp((state) =>
    lead ? sliceFor(lead.machine, state)?.localHostId === lead.ownHost : false,
  );

  return (
    <section
      className={cn("q-pg", dropBefore && dragging && dragging !== group.key && "q-pg-drop")}
      aria-label={t("projects.groupLabel", { name: group.name, host: hostName })}
      onDragOver={(event) => {
        if (!dragging || dragging === group.key) return;
        event.preventDefault();
        event.dataTransfer.dropEffect = "move";
        setDropBefore(true);
      }}
      onDragLeave={(event) => {
        if (event.currentTarget.contains(event.relatedTarget as Node | null)) return;
        setDropBefore(false);
      }}
      onDrop={(event) => {
        event.preventDefault();
        setDropBefore(false);
        if (dragging && dragging !== group.key) moveProject(order, dragging, group.key);
        onDragging(null);
      }}
    >
      {/* biome-ignore lint/a11y/noStaticElementInteractions: drag-to-reorder is a pointer shortcut; Sort projects in the header menu is the keyboard path */}
      <div
        className={cn("q-pg-h", active && "act", dragging === group.key && "dragging")}
        draggable={!renaming}
        onDragStart={(event) => {
          event.dataTransfer.effectAllowed = "move";
          event.dataTransfer.setData("text/plain", group.name);
          onDragging(group.key);
        }}
        onDragEnd={() => onDragging(null)}
      >
        {renaming && group.project ? (
          <RenameField
            initial={group.name}
            onDone={async (name) => {
              setRenaming(false);
              if (group.project && name && name !== group.name) {
                await renameGroup(group, name);
              }
            }}
          />
        ) : (
          <Tip lazy label={folder} disabled={group.chat}>
            <button
              type="button"
              className="q-pg-tog"
              aria-expanded={!closed}
              onClick={() => toggleProject(group.key)}
            >
              {group.chat ? (
                <span className="q-pmono" aria-hidden="true">
                  <MessageSquareDashedIcon className="q-icon s12" strokeWidth={1.5} />
                </span>
              ) : (
                <span className="q-pmono" aria-hidden="true">
                  {monogram(group.name)}
                </span>
              )}
              <span className="nm">{group.name}</span>
              {groupColors.length > 0 ? (
                <span className="q-pg-mcs">
                  {groupColors.map((color) => (
                    <MachineMark key={color} color={color} />
                  ))}
                </span>
              ) : null}
              <span className="hn">{hostName}</span>
              <span className="grow" />
              {closed ? (
                <>
                  {you ? (
                    <span className="q-dot you" role="img" aria-label={t("projects.needsYou")} />
                  ) : null}
                  <span className="ct q-num">{formatNumber(group.threads.length)}</span>
                </>
              ) : null}
              <ChevronDownIcon className="q-icon s14 chev" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
        )}
        {renaming ? null : (
          <>
            <Menu>
              <Tip label={t("projects.actionsTitle")}>
                <MenuTrigger
                  className="q-ibtn q-pg-more"
                  aria-label={t("projects.actionsLabel", { name: group.name })}
                >
                  <EllipsisIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                </MenuTrigger>
              </Tip>
              <MenuContent align="end" className="w-56">
                <MenuItem icon={<SquarePenIcon />} onSelect={newThreadHere}>
                  {group.chat ? t("chats.new") : t("projects.newThreadHere")}
                </MenuItem>
                {group.chat ? null : group.project ? (
                  <MenuItem icon={<PencilIcon />} onSelect={() => setRenaming(true)}>
                    {t("projects.rename")}
                  </MenuItem>
                ) : !localHost ? null : (
                  <MenuItem
                    icon={<PinIcon />}
                    onSelect={() =>
                      void addProject(
                        { type: "existing", path: folder },
                        undefined,
                        lead?.machine,
                      ).then((result) => {
                        if ("error" in result) {
                          pushToast({
                            title: t("projects.toasts.keepFailed"),
                            description: result.error,
                            variant: "error",
                          });
                        }
                      })
                    }
                  >
                    {t("projects.keep")}
                  </MenuItem>
                )}
                {group.chat ? null : (
                  <MenuItem
                    icon={<CopyIcon />}
                    onSelect={() => {
                      void navigator.clipboard?.writeText(folder);
                      pushToast({
                        title: t("projects.toasts.pathCopied"),
                        description: folder,
                        variant: "info",
                      });
                    }}
                  >
                    {t("projects.copyPath")}
                  </MenuItem>
                )}
                {group.project ? (
                  <>
                    <MenuSeparator />
                    <MenuItem
                      icon={<XIcon />}
                      onSelect={() => {
                        const project = group.project;
                        if (!project) return;
                        void removeGroup(group).then((removed) => {
                          if (removed.length > 0) {
                            pushToast({
                              title: t("projects.toasts.removed", { name: project.name }),
                              description:
                                group.threads.length > 0
                                  ? t("projects.toasts.removedWithThreads")
                                  : t("projects.toasts.removedEmpty"),
                              variant: "info",
                              action: {
                                label: t("extras.undo"),
                                onClick: () => restoreMembers(removed),
                              },
                            });
                          }
                        });
                      }}
                    >
                      {t("projects.remove")}
                    </MenuItem>
                  </>
                ) : null}
              </MenuContent>
            </Menu>
            <Tip
              label={
                group.chat ? t("chats.new") : t("projects.newThreadInTitle", { name: group.name })
              }
            >
              <button
                type="button"
                className="q-ibtn q-pg-add"
                aria-label={
                  group.chat
                    ? t("chats.newLabel")
                    : t("projects.newThreadInLabel", { name: group.name, host: hostName })
                }
                onClick={newThreadHere}
              >
                <SquarePenIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              </button>
            </Tip>
          </>
        )}
      </div>
      {closed ? (
        // A closed folder still shows the open thread, as T3 keeps it.
        shown.length > 0 ? (
          <ThreadRows
            threads={shown}
            hosts={hosts}
            selectedId={selectedId}
            now={now}
            withProject={false}
            showHost={false}
            folderName={group.chat ? null : group.name}
          />
        ) : null
      ) : group.threads.length === 0 ? (
        <div className="q-rows">
          <button type="button" className="q-pg-empty" onClick={newThreadHere}>
            {t(group.hasThreads ? "projects.noActive" : "projects.empty")}
          </button>
        </div>
      ) : (
        <ThreadRows
          threads={group.threads}
          hosts={hosts}
          selectedId={selectedId}
          now={now}
          withProject={false}
          showHost={false}
          folderName={group.chat ? null : group.name}
        />
      )}
    </section>
  );
}

/** Drop zone after the last project, so a project can move to the end. */
export function ProjectsTail({
  order,
  dragging,
  onDragging,
}: {
  order: string[];
  dragging: string | null;
  onDragging: (key: string | null) => void;
}) {
  const [over, setOver] = useState(false);
  if (!dragging) return null;
  return (
    <div
      className={cn("q-pg-tail", over && "on")}
      aria-hidden
      onDragOver={(event) => {
        event.preventDefault();
        setOver(true);
      }}
      onDragLeave={() => setOver(false)}
      onDrop={(event) => {
        event.preventDefault();
        setOver(false);
        moveProject(order, dragging, null);
        onDragging(null);
      }}
    />
  );
}

/** A project's name being changed in its header; exported for its tests. */
export function RenameField({
  initial,
  onDone,
}: {
  initial: string;
  onDone: (name: string | null) => void | Promise<void>;
}) {
  const { t } = useTranslation("sidebar");
  const [value, setValue] = useState(initial);
  const ref = useRef<HTMLInputElement | null>(null);
  const committedRef = useRef(false);
  const commit = (next: string | null) => {
    if (committedRef.current) return;
    committedRef.current = true;
    void onDone(next);
  };
  useEffect(() => {
    ref.current?.focus();
    ref.current?.select();
  }, []);
  return (
    <input
      ref={ref}
      className="q-input q-pg-rename"
      aria-label={t("projects.nameLabel")}
      value={value}
      onChange={(event) => setValue(event.target.value)}
      onBlur={() => commit(value.trim() || null)}
      onKeyDown={(event) => {
        // An IME's Enter confirms its conversion and its Esc drops it; neither
        // is about the name.
        if (isImeKey(event)) return;
        if (event.key === "Enter") {
          event.preventDefault();
          commit(value.trim() || null);
        }
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          commit(null);
        }
      }}
    />
  );
}

export function useProjectDrag(): [string | null, (key: string | null) => void] {
  return useState<string | null>(null);
}

/**
 * Where a folder is, as its header says it: with one computer connected, the
 * host as before, and the computer's own host by the computer's name once
 * it has one (ADR-141), so a rename reaches the headers while a WSL host
 * keeps its own name; with more, the computers the project is on (ADR-134),
 * so the same repository on two computers reads "Mac and Studio".
 */
/**
 * The colours of the computers a folder is on (ADR-150), each once, in the
 * order the header names them. Shown only where the header names computers.
 */
export function useGroupColors(group: Pick<SidebarProject, "members">): MachineColor[] {
  const machines = useApp((state) => state.machines);
  const many = useApp((state) => Object.keys(state.elsewhere).length > 0);
  if (!many) return [];
  const colors: MachineColor[] = [];
  for (const member of group.members) {
    const color = machines[member.machine]?.color;
    if (color && !colors.includes(color)) colors.push(color);
  }
  return colors;
}

export function useGroupPlace(
  group: Pick<SidebarProject, "host" | "members">,
  hosts: Record<string, HostSummary>,
): string {
  const machines = useApp((state) => state.machines);
  const many = useApp((state) => Object.keys(state.elsewhere).length > 0);
  const localHostId = useApp((state) => state.localHostId);
  const computerName = useApp(focusedComputerName);
  if (!many) {
    if (computerName !== null && group.host === localHostId) return computerName;
    return hosts[group.host]?.name ?? group.host;
  }
  const names: string[] = [];
  for (const member of group.members) {
    const name = machineName(member.machine, machines[member.machine]?.name);
    if (!names.includes(name)) names.push(name);
  }
  return names.length > 0 ? formatList(names) : (hosts[group.host]?.name ?? group.host);
}
