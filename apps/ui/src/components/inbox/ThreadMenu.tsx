import {
  AlarmClockIcon,
  AlarmClockOffIcon,
  ArchiveIcon,
  ArchiveRestoreIcon,
  ArrowDownIcon,
  ArrowDownUpIcon,
  ArrowUpIcon,
  CircleCheckBigIcon,
  CircleCheckIcon,
  FolderInputIcon,
  FolderPlusIcon,
  Layers2Icon,
  MessageCircleQuestionIcon,
  MonitorIcon,
  PinIcon,
  PinOffIcon,
  RefreshCwIcon,
  RotateCcwIcon,
  Share2Icon,
  TimerIcon,
  UngroupIcon,
} from "lucide-react";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";

import {
  MenuCheckboxItem,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuNote,
  MenuRadioGroup,
  MenuRadioItem,
  MenuSeparator,
  MenuSub,
  MenuSubContent,
  MenuSubTrigger,
} from "@/components/ui/menu";
import { openGuestShare } from "@/features/guest/guestStore";
import { openSideChatAsk } from "@/features/sideChats/sideChatStore";
import { openArrange } from "@/features/threads/arrange";
import {
  moveAvailability,
  moveBlockReason,
  showComputerMove,
} from "@/features/threads/computerMove";
import { openCustomSnooze } from "@/features/threads/customSnooze";
import {
  canTurnIntoProject,
  openMoveThread,
  regenerateTitle,
  turnChatIntoProject,
  useThreadExtras,
} from "@/features/threads/extras";
import { archiveAndAdvance, settleAndAdvance } from "@/features/threads/flow";
import { openGroupAssign } from "@/features/threads/groupDialogs";
import { setThreadsGroup, useGroupsFor } from "@/features/threads/groups";
import { useSnoozePresets } from "@/features/threads/lifecycleSettings";
import { useThreadSettings } from "@/features/threads/settings";
import { RunSetupItem } from "@/features/worktrees/RunSetupItem";
import type { ThreadSummary } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { useNow } from "@/hooks/use-now";
import type { CommandId } from "@/lib/keybindings";
import { pickSnoozePreset, resolveSnoozePresets } from "@/lib/snooze";
import {
  moveContext,
  moveThread,
  pinThread,
  requestUnpin,
  restartContinueSupported,
  setThreadAutoSettle,
  setThreadContinueAfterRestart,
  snoozeThread,
  threadArchiveFor,
  threadArrangeSupported,
  threadDaemonNow,
  threadLifecycleFor,
  unarchiveThread,
  unsettleThread,
  useApp,
  wakeThread,
} from "@/lib/store/appStore";
import { planMove } from "@/lib/threadDrop";
import { moveClosed, settleRefused, threadMenuModel } from "@/lib/threadMenu";
import { snoozeWhen, useSnoozeLabel } from "./snoozeText";

/**
 * The lifecycle part of a thread's menu, shared by the row menu, its
 * right-click menu and the thread header: Pin or Unpin, Settle or Un-settle,
 * Snooze (T3's presets) or Wake, Auto-settle behavior, and guest sharing.
 */
export function ThreadMenuItems({
  thread,
  label,
  shortcuts,
  onSelectMode,
}: {
  thread: ThreadSummary;
  /** The group heading, like "Claude Code on atlas". */
  label?: string;
  /** Show the shortcut beside each item (the selected or open thread). */
  shortcuts: boolean;
  /**
   * The phone's **Select** (ADR-146), on a list row's menu: picks this row
   * and starts Select mode. The desktop picks rows with Cmd/Ctrl-click.
   */
  onSelectMode?: () => void;
}) {
  const { t } = useTranslation("sidebar");
  const now = useNow();
  // The thread's own computer decides, as on its row: another computer's
  // daemon may be older or newer than the one in front.
  const lifecycle = useApp((state) => threadLifecycleFor(thread.thread_id, state));
  const arrange = useApp((state) => threadArrangeSupported(state));
  const archives = useApp((state) => threadArchiveFor(thread.thread_id, state));
  // A subagent's child is never continued on its own: its parent decides.
  const restarts = useApp((state) => restartContinueSupported(state)) && !thread.parent_thread_id;
  const daemonNow = useApp((state) => threadDaemonNow(thread.thread_id, now, state));
  const model = threadMenuModel(thread, { now, lifecycle, daemonNow });
  const configured = useSnoozePresets();
  const presets = useMemo(() => resolveSnoozePresets(new Date(now), configured), [now, configured]);
  const snoozeLabel = useSnoozeLabel();
  const shortcut = (command: CommandId) => (shortcuts ? command : undefined);
  const id = thread.thread_id;
  const inline = useIsPhone();
  const extras = useThreadExtras(id);
  const closed = moveClosed(thread);
  const move = useApp((state) => moveAvailability(thread, state));
  // Thread groups (ADR-145), while the thread's computer lists them; a
  // subagent or side chat lists under its thread and never joins one.
  const groups = useGroupsFor(id) && thread.side_chat_of == null && thread.parent_thread_id == null;
  const { workingSection, groupByProject } = useThreadSettings();
  const layout = { workingSection, groupByProject };
  // Move up and Move down, where the thread's section keeps an order (T3).
  // A string, so the selector's answer compares equal between renders.
  const moves = useApp((state) => {
    if (closed) return "none";
    const context = moveContext(state, id, now, { workingSection, groupByProject });
    if (!context) return "none";
    const can = (destination: "up" | "down") =>
      planMove({ ...context, movedId: id, destination }) !== null;
    return `${can("up") ? "up" : ""}${can("down") ? "down" : ""}` || "ends";
  });
  // The configured options, soonest first; the shortcut takes the first one.
  const snoozeItems = [
    ...presets.map((preset, index) => (
      <MenuItem
        key={preset.id}
        trailing={snoozeWhen(preset)}
        disabled={model.snoozeDisabled}
        command={index === 0 ? shortcut("thread.snooze") : undefined}
        onSelect={() => {
          const picked = pickSnoozePreset(presets, preset.id, new Date(), configured);
          if (picked) void snoozeThread(id, picked.wake.toISOString());
        }}
      >
        {snoozeLabel(preset)}
      </MenuItem>
    )),
    <MenuItem
      key="custom"
      disabled={model.snoozeDisabled}
      command={presets.length === 0 ? shortcut("thread.snooze") : undefined}
      onSelect={() => openCustomSnooze([id])}
    >
      {t("menu.snoozeCustom")}
    </MenuItem>,
  ];
  const autoSettleItems = (
    <MenuRadioGroup
      value={model.autoSettle ?? "follow"}
      onValueChange={(value: "follow" | "never") => {
        if (value !== model.autoSettle) void setThreadAutoSettle(id, value === "follow");
      }}
    >
      <MenuRadioItem value="follow" closeOnSelect>
        {t("menu.autoSettleFollow")}
      </MenuRadioItem>
      <MenuRadioItem value="never" closeOnSelect>
        {t("menu.autoSettleNever")}
      </MenuRadioItem>
    </MenuRadioGroup>
  );

  return (
    <>
      <MenuGroup>
        {label ? <MenuGroupLabel>{label}</MenuGroupLabel> : null}
        {inline && onSelectMode ? (
          <MenuItem icon={<CircleCheckBigIcon />} onSelect={onSelectMode}>
            {t("select.select")}
          </MenuItem>
        ) : null}
        {model.pin === "pin" ? (
          <MenuItem
            icon={<PinIcon />}
            disabled={closed}
            command={shortcut("thread.pin")}
            onSelect={() => void pinThread(id)}
          >
            {t("menu.pin")}
          </MenuItem>
        ) : (
          <MenuItem
            icon={<PinOffIcon />}
            disabled={closed}
            command={shortcut("thread.pin")}
            onSelect={() => requestUnpin(id)}
          >
            {t("menu.unpin")}
          </MenuItem>
        )}
        {moves !== "none" ? (
          <>
            <MenuItem
              icon={<ArrowUpIcon />}
              disabled={!moves.includes("up")}
              onSelect={() => void moveThread(id, "up", layout)}
            >
              {t("menu.moveUp")}
            </MenuItem>
            <MenuItem
              icon={<ArrowDownIcon />}
              disabled={!moves.includes("down")}
              onSelect={() => void moveThread(id, "down", layout)}
            >
              {t("menu.moveDown")}
            </MenuItem>
          </>
        ) : null}
        {inline && arrange && !groupByProject ? (
          <MenuItem icon={<ArrowDownUpIcon />} onSelect={openArrange}>
            {t("menu.arrange")}
          </MenuItem>
        ) : null}
        {model.archive === "unarchive" ? (
          <MenuItem
            icon={<ArchiveRestoreIcon />}
            command={shortcut("thread.settle")}
            onSelect={() => void unarchiveThread(id)}
          >
            {t("menu.unarchive")}
          </MenuItem>
        ) : model.settle === "settle" ? (
          <MenuItem
            icon={<CircleCheckIcon />}
            command={shortcut("thread.settle")}
            onSelect={() => void settleAndAdvance(id)}
          >
            {t("menu.settle")}
          </MenuItem>
        ) : (
          <MenuItem
            icon={<RotateCcwIcon />}
            command={shortcut("thread.settle")}
            onSelect={() => void unsettleThread(id)}
          >
            {t("menu.unsettle")}
          </MenuItem>
        )}
        {archives && model.archive === "archive" ? (
          <MenuItem
            icon={<ArchiveIcon />}
            disabled={settleRefused(thread)}
            onSelect={() => void archiveAndAdvance(id)}
          >
            {t("menu.archive")}
          </MenuItem>
        ) : null}
        {model.snooze === "wake" ? (
          <MenuItem
            icon={<AlarmClockOffIcon />}
            command={shortcut("thread.snooze")}
            onSelect={() => void wakeThread(id)}
          >
            {t("menu.wake")}
          </MenuItem>
        ) : inline ? (
          // A phone lists the choices below; while snoozing would be refused
          // there are none, so one disabled row says Snooze is unavailable.
          model.snoozeDisabled ? (
            <MenuItem icon={<AlarmClockIcon />} disabled>
              {t("menu.snooze")}
            </MenuItem>
          ) : null
        ) : (
          <MenuSub>
            <MenuSubTrigger icon={<AlarmClockIcon />} disabled={model.snoozeDisabled}>
              {t("menu.snooze")}
            </MenuSubTrigger>
            <MenuSubContent className="min-w-52">{snoozeItems}</MenuSubContent>
          </MenuSub>
        )}
        {model.autoSettle && !inline ? (
          <MenuSub>
            <MenuSubTrigger icon={<TimerIcon />}>{t("menu.autoSettle")}</MenuSubTrigger>
            <MenuSubContent className="min-w-48">{autoSettleItems}</MenuSubContent>
          </MenuSub>
        ) : null}
        {restarts ? (
          <MenuCheckboxItem
            value="continue-after-restart"
            checked={thread.continue_after_restart !== false}
            onCheckedChange={(checked) => void setThreadContinueAfterRestart(id, checked)}
          >
            {t("menu.continueAfterRestart")}
          </MenuCheckboxItem>
        ) : null}
      </MenuGroup>
      {/* A phone has no room beside the menu for a submenu, so the choices
          sit in the menu itself under their own headings. */}
      {inline && model.snooze === "snooze" && !model.snoozeDisabled ? (
        <>
          <MenuSeparator />
          <MenuGroup>
            <MenuGroupLabel>{t("menu.snooze")}</MenuGroupLabel>
            {snoozeItems}
          </MenuGroup>
        </>
      ) : null}
      {inline && model.autoSettle ? (
        <>
          <MenuSeparator />
          <MenuGroup>
            <MenuGroupLabel>{t("menu.autoSettle")}</MenuGroupLabel>
            {autoSettleItems}
          </MenuGroup>
        </>
      ) : null}
      {groups ? (
        <>
          <MenuSeparator />
          <MenuGroup>
            <MenuItem
              disabled={closed}
              icon={<Layers2Icon />}
              onSelect={() => openGroupAssign([id])}
            >
              {thread.group ? t("groups.moveToGroup") : t("groups.addToGroup")}
            </MenuItem>
            {thread.group ? (
              <MenuItem
                disabled={closed}
                icon={<UngroupIcon />}
                onSelect={() => void setThreadsGroup([id], null)}
              >
                {t("groups.removeFromGroup")}
              </MenuItem>
            ) : null}
          </MenuGroup>
        </>
      ) : null}
      {extras ? (
        <>
          <MenuSeparator />
          <MenuGroup>
            <MenuItem
              icon={<RefreshCwIcon />}
              disabled={thread.title_generating === true}
              onSelect={() => void regenerateTitle(id)}
            >
              {t("menu.regenerateTitle")}
            </MenuItem>
            {thread.side_chat_of == null ? (
              <MenuItem icon={<MessageCircleQuestionIcon />} onSelect={() => openSideChatAsk(id)}>
                {t("menu.sideChat")}
              </MenuItem>
            ) : null}
            {thread.side_chat_of == null && thread.parent_thread_id == null ? (
              <MenuItem
                icon={<FolderInputIcon />}
                disabled={settleRefused(thread) || !!moveBlockReason(thread.computer_move)}
                onSelect={() => openMoveThread(id)}
              >
                {t("menu.moveToProject")}
              </MenuItem>
            ) : null}
            {closed ? null : <RunSetupItem threadId={id} />}
            {canTurnIntoProject(thread) ? (
              <MenuItem icon={<FolderPlusIcon />} onSelect={() => void turnChatIntoProject(id)}>
                {t("menu.turnIntoProject")}
              </MenuItem>
            ) : null}
          </MenuGroup>
        </>
      ) : null}
      {move !== "hidden" ? (
        <MenuItem
          icon={<MonitorIcon />}
          disabled={move !== "ready"}
          description={move === "offline" ? t("computerMove.needBoth") : undefined}
          onSelect={() => showComputerMove(id)}
        >
          {t("computerMove.menu")}
        </MenuItem>
      ) : null}
      {model.share ? (
        <>
          <MenuSeparator />
          <MenuItem
            icon={<Share2Icon />}
            command={shortcut("guest.share")}
            onSelect={() => openGuestShare(id)}
          >
            {t("row.share")}
          </MenuItem>
        </>
      ) : null}
      {arrange ? null : (
        <>
          <MenuSeparator />
          <MenuNote>{t(lifecycle ? "menu.updateDaemonArrange" : "menu.updateDaemon")}</MenuNote>
        </>
      )}
    </>
  );
}
