import {
  ArchiveRestoreIcon,
  CheckCheckIcon,
  ChevronDownIcon,
  CircleArrowUpIcon,
  EllipsisIcon,
  GitMergeIcon,
  GitPullRequestClosedIcon,
  GitPullRequestDraftIcon,
  GitPullRequestIcon,
  ListPlusIcon,
  ListXIcon,
  LoaderCircleIcon,
  PlayIcon,
  TimerIcon,
  TimerOffIcon,
  Trash2Icon,
  Undo2Icon,
} from "lucide-react";
import { type ReactNode, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import {
  Menu,
  MenuContent,
  MenuItem,
  MenuRadioGroup,
  MenuRadioItem,
  MenuSeparator,
  MenuTrigger,
} from "@/components/ui/menu";
import { Tip } from "@/components/ui/tooltip";
import type {
  ForgeMergeMethod,
  ForgePrAction,
  ForgePrActionKind,
  ForgePrActionOutcome,
  ForgePrLifecycle,
  ForgePrSummary,
} from "@/gen";
import { formatList } from "@/lib/i18n";
import { pushToast } from "@/lib/store/appStore";
import { usePrApi } from "../route/usePrRoute";
import { asksFirst, autoMerge, defaultMethod, type PrPrimary, prActionPlan } from "./plan";
import { usePrLifecycle } from "./usePrLifecycle";

/** An action waiting for the person's answer, with the commit they decided from. */
type Asked = { action: ForgePrAction; head: string };

/**
 * The pull request's lifecycle controls: one merge-side button and a menu.
 *
 * An action sends the head commit the page shows, not the newest one, so a
 * push that arrives while someone reads is refused by the daemon instead of
 * merged unread.
 */
export function PrActions({
  summary,
  accountId,
  signal,
  onChanged,
  onHeadMoved,
  onOpenPr,
}: {
  summary: ForgePrSummary;
  /** The account the page reads this repository with. */
  accountId: string | null;
  /** Changes when the page reloads or its checks do. */
  signal: string;
  /** The pull request changed; the page should read it again. */
  onChanged: (action: ForgePrActionKind) => void;
  /** The branch has other commits than the page shows; `ours` when an update from here did it. */
  onHeadMoved: (ours: boolean) => void;
  onOpenPr: (number: number) => void;
}) {
  const { t } = useTranslation("pullRequests");
  const { repo, number } = summary;
  const api = usePrApi();
  const { lifecycle, error, reload } = usePrLifecycle(repo, number, accountId, signal);
  const [picked, setPicked] = useState<ForgeMergeMethod | null>(null);
  const [busy, setBusy] = useState<ForgePrActionKind | null>(null);
  // The question stays set while its dialog closes, so the words do not blank.
  const [asked, setAsked] = useState<Asked | null>(null);
  const [asking, setAsking] = useState(false);

  const shown = summary.head_sha?.toLowerCase() ?? null;
  const moved = lifecycle !== null && shown !== null && lifecycle.head_sha !== shown;
  const movedTo = moved ? lifecycle.head_sha : null;
  // Told once per new head: the page then reads it, and the two agree again.
  const told = useRef<string | null>(null);
  const updated = useRef(false);
  useEffect(() => {
    if (movedTo === null || told.current === movedTo) return;
    told.current = movedTo;
    onHeadMoved(updated.current);
    updated.current = false;
  }, [movedTo, onHeadMoved]);

  if (error !== null) {
    return (
      <Tip label={error} type="description">
        <button type="button" className="q-btn ghost" onClick={reload}>
          {t("actions.retry")}
        </button>
      </Tip>
    );
  }
  if (!lifecycle) return null;

  const { primary, menu } = prActionPlan(lifecycle);
  const method =
    picked && lifecycle.merge_methods.includes(picked) ? picked : defaultMethod(lifecycle);
  const locked = busy !== null || moved;

  const perform = async ({ action, head }: Asked) => {
    setBusy(action.type);
    try {
      const outcome = await api().actOnPr(repo, number, accountId, head, action);
      if (action.type === "update_branch") updated.current = true;
      pushToast({ title: doneText(outcome), variant: "success" });
      onChanged(action.type);
      if (outcome.opened) onOpenPr(outcome.opened.number);
    } catch (cause) {
      pushToast({
        title: t("actions.failed"),
        description: cause instanceof Error ? cause.message : String(cause),
        variant: "error",
      });
      // It was refused because something changed, so show what did.
      onChanged(action.type);
    } finally {
      setBusy(null);
      reload();
    }
  };

  const start = (action: ForgePrAction) => {
    const next = { action, head: shown ?? lifecycle.head_sha };
    if (asksFirst(action)) {
      setAsked(next);
      setAsking(true);
    } else {
      void perform(next);
    }
  };

  const doneText = (outcome: ForgePrActionOutcome): string => {
    if (outcome.action === "revert" && outcome.opened) {
      return t("actions.done.revert", { number: outcome.opened.number });
    }
    if (outcome.action === "update_branch" && outcome.in_progress) {
      return t("actions.done.updating");
    }
    return t(`actions.done.${outcome.action}`, { number: outcome.opened?.number ?? number });
  };

  const label = (action: ForgePrAction): string => {
    switch (action.type) {
      case "merge":
        return t(`actions.method.${action.method}`);
      case "update_branch":
        return t(`actions.update.${action.method}`);
      case "delete_branch":
        return t("actions.delete_branch", { branch: summary.head_branch });
      case "approve_workflows":
        return t("actions.approve_workflows", { count: lifecycle.held_workflows.length });
      default:
        return t(`actions.${action.type}`);
    }
  };

  return (
    <div className="q-pr-actions">
      <LifecycleNote lifecycle={lifecycle} />
      {primary ? (
        <PrimaryControl
          primary={primary}
          method={method}
          busy={busy}
          locked={locked}
          onPick={setPicked}
          onStart={start}
        />
      ) : null}
      {menu.length > 0 ? (
        <Menu>
          <MenuTrigger
            className="q-ibtn"
            aria-label={t("actions.more")}
            aria-busy={busy !== null || undefined}
            disabled={locked}
          >
            <EllipsisIcon className="q-icon" strokeWidth={1.5} aria-hidden />
          </MenuTrigger>
          <MenuContent align="end" className="min-w-56">
            {menu.map((group, index) => (
              <div key={group[0]?.id} role="presentation">
                {index > 0 ? <MenuSeparator /> : null}
                {group.map((item) => (
                  <MenuItem
                    key={item.id}
                    icon={ICONS[item.action.type]}
                    destructive={item.action.type === "delete_branch"}
                    onSelect={() => start(item.action)}
                  >
                    {label(item.action)}
                  </MenuItem>
                ))}
              </div>
            ))}
          </MenuContent>
        </Menu>
      ) : null}
      {asked ? (
        <ActionQuestion
          open={asking}
          asked={asked}
          summary={summary}
          lifecycle={lifecycle}
          confirmLabel={label(asked.action)}
          onClose={() => setAsking(false)}
          onConfirm={() => void perform(asked)}
        />
      ) : null}
    </div>
  );
}

const ICONS: Record<ForgePrActionKind, ReactNode> = {
  merge: <GitMergeIcon />,
  enable_auto_merge: <TimerIcon />,
  disable_auto_merge: <TimerOffIcon />,
  join_merge_queue: <ListPlusIcon />,
  leave_merge_queue: <ListXIcon />,
  mark_ready: <GitPullRequestIcon />,
  convert_to_draft: <GitPullRequestDraftIcon />,
  close: <GitPullRequestClosedIcon />,
  reopen: <ArchiveRestoreIcon />,
  update_branch: <CircleArrowUpIcon />,
  delete_branch: <Trash2Icon />,
  revert: <Undo2Icon />,
  approve_workflows: <PlayIcon />,
};

/** What the pull request is waiting for, when a merge is already under way. */
function LifecycleNote({ lifecycle }: { lifecycle: ForgePrLifecycle }) {
  const { t } = useTranslation("pullRequests");
  const queue = lifecycle.merge_queue;
  if (queue?.queued) {
    return (
      <span className="q-muted q-pr-waiting">
        {queue.position === null
          ? t("actions.queued")
          : t("actions.queuedAt", { position: queue.position })}
      </span>
    );
  }
  return lifecycle.auto_merge ? (
    <span className="q-muted q-pr-waiting">{t("actions.waiting")}</span>
  ) : null;
}

function PrimaryControl({
  primary,
  method,
  busy,
  locked,
  onPick,
  onStart,
}: {
  primary: PrPrimary;
  method: ForgeMergeMethod | null;
  busy: ForgePrActionKind | null;
  locked: boolean;
  onPick: (method: ForgeMergeMethod) => void;
  onStart: (action: ForgePrAction) => void;
}) {
  const { t } = useTranslation("pullRequests");
  const icon = (idle: ReactNode) =>
    busy === primary.kind ? (
      <LoaderCircleIcon className="q-icon s14 q-spin" strokeWidth={1.5} aria-hidden />
    ) : (
      idle
    );

  if (primary.kind === "blocked") {
    // Focusable, so the reason reaches a keyboard and a screen reader too.
    return (
      <Tip label={t(`actions.blocked.${primary.reason}`)} type="description">
        <button type="button" className="q-btn secondary q-pr-blocked" aria-disabled="true">
          <GitMergeIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("actions.method.merge")}
        </button>
      </Tip>
    );
  }
  if (primary.kind === "mark_ready") {
    return (
      <button
        type="button"
        className="q-btn secondary"
        disabled={locked}
        onClick={() => onStart({ type: "mark_ready" })}
      >
        {icon(<CheckCheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />)}
        {t("actions.mark_ready")}
      </button>
    );
  }
  if (primary.kind === "join_merge_queue" || primary.kind === "disable_auto_merge") {
    const { kind } = primary;
    return (
      <button
        type="button"
        className="q-btn secondary"
        disabled={locked}
        onClick={() => onStart({ type: kind })}
      >
        {icon(<GitMergeIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />)}
        {t(`actions.${kind}`)}
      </button>
    );
  }

  const now = primary.kind === "merge";
  const text = now && method ? t(`actions.method.${method}`) : t("actions.enable_auto_merge");
  const start = () => {
    if (!now) onStart(autoMerge(method));
    else if (method) onStart({ type: "merge", method });
  };
  if (primary.methods.length < 2) {
    return (
      <button type="button" className="q-btn secondary" disabled={locked} onClick={start}>
        {icon(<GitMergeIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />)}
        {text}
      </button>
    );
  }
  return (
    <fieldset className="q-git-split" aria-label={t("actions.group")}>
      <button type="button" className="q-btn q-git-part main" disabled={locked} onClick={start}>
        {icon(<GitMergeIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />)}
        <span className="q-clabel">{text}</span>
      </button>
      <Menu>
        <MenuTrigger
          className="q-btn q-git-part menu"
          aria-label={t("actions.chooseMethod")}
          disabled={locked}
        >
          <ChevronDownIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </MenuTrigger>
        <MenuContent align="end" className="min-w-56">
          <MenuRadioGroup
            value={method ?? ""}
            onValueChange={(value) => onPick(value as ForgeMergeMethod)}
          >
            {primary.methods.map((item) => (
              <MenuRadioItem key={item} value={item} closeOnSelect>
                {t(`actions.method.${item}`)}
              </MenuRadioItem>
            ))}
          </MenuRadioGroup>
        </MenuContent>
      </Menu>
    </fieldset>
  );
}

function ActionQuestion({
  open,
  asked: { action },
  summary,
  lifecycle,
  confirmLabel,
  onClose,
  onConfirm,
}: {
  open: boolean;
  asked: Asked;
  summary: ForgePrSummary;
  lifecycle: ForgePrLifecycle;
  confirmLabel: string;
  onClose: () => void;
  onConfirm: () => void;
}) {
  const { t } = useTranslation("pullRequests");
  const names = {
    number: summary.number,
    base: summary.base_branch,
    branch: summary.head_branch,
  };
  let title: string;
  let description: string;
  switch (action.type) {
    case "merge":
      title = t("actions.ask.merge", names);
      description = t(`actions.ask.how.${action.method}`, names);
      break;
    case "enable_auto_merge":
      title = t("actions.ask.auto", names);
      description = action.method
        ? t(`actions.ask.how.${action.method}`, names)
        : t("actions.ask.queueBody", names);
      break;
    case "join_merge_queue":
      title = t("actions.ask.queue", names);
      description = t("actions.ask.queueBody", names);
      break;
    case "update_branch":
      title = t("actions.ask.rebase", names);
      description = t("actions.ask.rebaseBody", names);
      break;
    case "delete_branch":
      title = t("actions.ask.delete", names);
      description = t("actions.ask.deleteBody", names);
      break;
    case "approve_workflows":
      title = t("actions.ask.workflows", { count: lifecycle.held_workflows.length });
      description = t("actions.ask.workflowsBody", {
        names: formatList(lifecycle.held_workflows),
      });
      break;
    default:
      title = t("actions.ask.revert", names);
      description = t("actions.ask.revertBody", names);
  }
  return (
    <ConfirmDialog
      open={open}
      title={title}
      description={description}
      confirmLabel={confirmLabel}
      tone={action.type === "delete_branch" ? "destructive" : "default"}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
      onConfirm={onConfirm}
    />
  );
}
