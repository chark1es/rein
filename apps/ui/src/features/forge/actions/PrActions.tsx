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
import { SwapLabel } from "@/components/common/SwapLabel";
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
import { wasRefused } from "@/features/forge/writeOnce";
import type {
  ForgeLifecycleMergeMethod,
  ForgePrActionKind,
  ForgePrActionOutcome,
  ForgePrLifecycle,
  ForgePrLifecycleAction,
  ForgePrSummary,
} from "@/gen";
import { useLatest } from "@/hooks/use-latest";
import { usePress } from "@/hooks/use-press";
import { formatList } from "@/lib/i18n";
import { pushToast } from "@/lib/store/appStore";
import type { Press } from "../reads";
import { ActButton } from "../SwapLabel";
import {
  asksFirst,
  autoMerge,
  defaultMethod,
  NEEDS_REVIEWS,
  type PrPrimary,
  prActionPlan,
} from "./plan";
import { usePrLifecycle } from "./usePrLifecycle";

/** An action waiting for the person's answer, with the commit they decided from. */
type Asked = { action: ForgePrLifecycleAction; head: string };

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
  about = "",
  elsewhere,
  held = false,
  partialReviews = false,
  press,
  end,
  onChanged,
  onHeadMoved,
  onOpenPr,
}: {
  summary: ForgePrSummary;
  /** The account the page reads this repository with. */
  accountId: string | null;
  /** Changes when the page reloads or its checks do. */
  signal: string;
  /** The commit, base and round on screen: what is offered was read for these. */
  about?: string;
  /** Actions the page offers in another place, left out here. */
  elsewhere?: ReadonlySet<ForgePrActionKind>;
  /** Nothing may be done now: something else is on its way, or the state is not known. */
  held?: boolean;
  /** Not every review could be read: what merges waits, and says why. */
  partialReviews?: boolean;
  /**
   * Asked when an action is sent: what it goes through, having claimed the pull
   * request for it. Null while it may not be done, or another one is on its way.
   */
  press: (action: ForgePrActionKind) => Pick<Press, "api"> | null;
  /** The action ended, whether or not this page is still there; `cause` when it failed. */
  end?: (action: ForgePrActionKind, cause?: unknown) => void;
  /** The pull request changed; the page should read it again. */
  onChanged: (action: ForgePrActionKind) => void;
  /** The branch has other commits than the page shows; `ours` when an update from here did it. */
  onHeadMoved: (ours: boolean) => void;
  onOpenPr: (number: number) => void;
}) {
  const { t } = useTranslation("pullRequests");
  const { repo, number } = summary;
  const { lifecycle, current, error, reload } = usePrLifecycle(
    repo,
    number,
    accountId,
    signal,
    about,
  );
  const [picked, setPicked] = useState<ForgeLifecycleMergeMethod | null>(null);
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

  const locked = busy !== null || moved || held || !current;
  const waits = (action: ForgePrActionKind) => partialReviews && NEEDS_REVIEWS.has(action);
  // Whatever holds the buttons takes an open question back, too. It is asked
  // again from the buttons, about what is on screen by then.
  const lock = useLatest({ locked, shown, waits });
  const taken = locked || (asked !== null && waits(asked.action.type));
  useEffect(() => {
    if (taken) setAsking(false);
  }, [taken]);

  const hold = usePress();
  if (error !== null) {
    return (
      <Tip label={error} type="description">
        <button type="button" className="q-btn ghost" onClick={reload}>
          {t("lifecycle.retry")}
        </button>
      </Tip>
    );
  }
  if (!lifecycle) return null;

  const { primary, menu } = prActionPlan(lifecycle, elsewhere);
  const method =
    picked && lifecycle.merge_methods.includes(picked) ? picked : defaultMethod(lifecycle);

  const perform = async ({ action, head }: Asked) => {
    const now = lock.current;
    const waiting = now.waits(action.type);
    const held = now.locked || waiting || (now.shown !== null && now.shown !== head);
    const go = held ? null : press(action.type);
    if (!go) {
      pushToast({
        title: t("lifecycle.failed"),
        description: t(waiting ? "reviewsPartial.held" : "notReadYet"),
        variant: "error",
      });
      return;
    }
    setBusy(action.type);
    let failure: unknown;
    try {
      const outcome = await go.api.applyPrLifecycle(repo, number, accountId, head, action);
      if (action.type === "update_branch") updated.current = true;
      pushToast({ title: doneText(outcome), variant: "success" });
      onChanged(action.type);
      if (outcome.opened) onOpenPr(outcome.opened.number);
    } catch (cause) {
      failure = cause;
      pushToast({
        title: wasRefused(cause) ? t("lifecycle.failed") : t("toast.actUnknown", { number }),
        description: cause instanceof Error ? cause.message : String(cause),
        variant: "error",
      });
      // It was refused because something changed, so show what did.
      onChanged(action.type);
    } finally {
      end?.(action.type, failure);
      setBusy(null);
      reload();
    }
  };

  const start = (action: ForgePrLifecycleAction) => {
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
      return t("lifecycle.done.revert", { number: outcome.opened.number });
    }
    if (outcome.action === "update_branch" && outcome.in_progress) {
      return t("lifecycle.done.updating");
    }
    return t(`lifecycle.done.${outcome.action}`, { number: outcome.opened?.number ?? number });
  };

  const label = (action: ForgePrLifecycleAction): string => {
    switch (action.type) {
      case "merge":
        return t(`lifecycle.method.${action.method}`);
      case "update_branch":
        return t(`lifecycle.update.${action.method}`);
      case "delete_branch":
        return t("lifecycle.delete_branch", { branch: summary.head_branch });
      case "approve_workflows":
        return t("lifecycle.approve_workflows", { count: lifecycle.held_workflows.length });
      default:
        return t(`lifecycle.${action.type}`);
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
          waits={waits(primary.kind === "blocked" ? "merge" : primary.kind)}
          head={shown ?? lifecycle.head_sha}
          onPick={setPicked}
          onStart={start}
        />
      ) : null}
      {menu.length > 0 ? (
        <Menu>
          <MenuTrigger
            className="q-ibtn"
            aria-label={t("lifecycle.more")}
            aria-busy={busy !== null || undefined}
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
                    // The menu's button keeps the focus while an action runs.
                    disabled={locked || waits(item.action.type)}
                    description={waits(item.action.type) ? t("reviewsPartial.held") : null}
                    {...hold.item(JSON.stringify([shown ?? lifecycle.head_sha, item.action]), () =>
                      start(item.action),
                    )}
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
          open={asking && !taken}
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
          ? t("lifecycle.queued")
          : t("lifecycle.queuedAt", { position: queue.position })}
      </span>
    );
  }
  return lifecycle.auto_merge ? (
    <span className="q-muted q-pr-waiting">{t("lifecycle.waiting")}</span>
  ) : null;
}

function PrimaryControl({
  primary,
  method,
  busy,
  locked,
  waits,
  head,
  onPick,
  onStart,
}: {
  primary: PrPrimary;
  method: ForgeLifecycleMergeMethod | null;
  busy: ForgePrActionKind | null;
  locked: boolean;
  /** It merges, and not every review could be read. */
  waits: boolean;
  /** The commit on screen. */
  head: string;
  onPick: (method: ForgeLifecycleMergeMethod) => void;
  onStart: (action: ForgePrLifecycleAction) => void;
}) {
  const { t } = useTranslation("pullRequests");
  const hold = usePress();
  const about = JSON.stringify([head, primary, method]);
  const icon = (idle: ReactNode) =>
    busy === primary.kind ? (
      <LoaderCircleIcon className="q-icon s14 q-spin" strokeWidth={1.5} aria-hidden />
    ) : (
      idle
    );

  if (primary.kind === "blocked" || waits) {
    // Another reading can offer another of these in the same place.
    const words = [
      t(`lifecycle.method.${(primary.kind === "merge" && method) || "merge"}`),
      t("lifecycle.enable_auto_merge"),
      t("lifecycle.join_merge_queue"),
    ];
    const which = ["enable_auto_merge", "join_merge_queue"].indexOf(primary.kind) + 1;
    // Focusable, so the reason reaches a keyboard and a screen reader too.
    return (
      <Tip
        label={
          waits || primary.kind !== "blocked"
            ? t("reviewsPartial.held")
            : t(`lifecycle.blocked.${primary.reason}`)
        }
        type="description"
      >
        <button type="button" className="q-btn secondary q-pr-blocked" aria-disabled="true">
          <GitMergeIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          <SwapLabel labels={words} on={which} />
        </button>
      </Tip>
    );
  }
  if (primary.kind === "mark_ready") {
    return (
      <ActButton
        className="q-btn secondary"
        disabled={locked}
        {...hold.button(about, { onClick: () => onStart({ type: "mark_ready" }) })}
      >
        {icon(<CheckCheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />)}
        {t("lifecycle.mark_ready")}
      </ActButton>
    );
  }
  if (primary.kind === "join_merge_queue" || primary.kind === "disable_auto_merge") {
    const { kind } = primary;
    return (
      <ActButton
        className="q-btn secondary"
        disabled={locked}
        {...hold.button(about, { onClick: () => onStart({ type: kind }) })}
      >
        {icon(<GitMergeIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />)}
        {t(`lifecycle.${kind}`)}
      </ActButton>
    );
  }

  const now = primary.kind === "merge";
  const text = (
    <SwapLabel
      labels={[
        t("lifecycle.enable_auto_merge"),
        ...(method ? [t(`lifecycle.method.${method}`)] : []),
      ]}
      on={now && method !== null}
    />
  );
  const start = () => {
    if (!now) onStart(autoMerge(method));
    else if (method) onStart({ type: "merge", method });
  };
  if (primary.methods.length < 2) {
    return (
      <ActButton
        className="q-btn secondary"
        disabled={locked}
        {...hold.button(about, { onClick: start })}
      >
        {icon(<GitMergeIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />)}
        {text}
      </ActButton>
    );
  }
  return (
    <fieldset className="q-git-split" aria-label={t("lifecycle.group")}>
      <ActButton
        className="q-btn q-git-part main"
        disabled={locked}
        {...hold.button(about, { onClick: start })}
      >
        {icon(<GitMergeIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />)}
        <span className="q-clabel">{text}</span>
      </ActButton>
      <Menu>
        <MenuTrigger
          className="q-btn q-git-part menu"
          aria-label={t("lifecycle.chooseMethod")}
          disabled={locked}
        >
          <ChevronDownIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </MenuTrigger>
        <MenuContent align="end" className="min-w-56">
          <MenuRadioGroup
            value={method ?? ""}
            onValueChange={(value) => onPick(value as ForgeLifecycleMergeMethod)}
          >
            {primary.methods.map((item) => (
              <MenuRadioItem key={item} value={item} closeOnSelect>
                {t(`lifecycle.method.${item}`)}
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
  asked,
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
  const { action } = asked;
  const names = {
    number: summary.number,
    base: summary.base_branch,
    branch: summary.head_branch,
  };
  let title: string;
  let description: string;
  switch (action.type) {
    case "merge":
      title = t("lifecycle.ask.merge", names);
      description = t(`lifecycle.ask.how.${action.method}`, names);
      break;
    case "enable_auto_merge":
      title = t("lifecycle.ask.auto", names);
      description = action.method
        ? t(`lifecycle.ask.how.${action.method}`, names)
        : t("lifecycle.ask.queueBody", names);
      break;
    case "join_merge_queue":
      title = t("lifecycle.ask.queue", names);
      description = t("lifecycle.ask.queueBody", names);
      break;
    case "update_branch":
      title = t("lifecycle.ask.rebase", names);
      description = t("lifecycle.ask.rebaseBody", names);
      break;
    case "delete_branch":
      title = t("lifecycle.ask.delete", names);
      description = t("lifecycle.ask.deleteBody", names);
      break;
    case "approve_workflows":
      title = t("lifecycle.ask.workflows", { count: lifecycle.held_workflows.length });
      description = t("lifecycle.ask.workflowsBody", {
        names: formatList(lifecycle.held_workflows),
      });
      break;
    default:
      title = t("lifecycle.ask.revert", names);
      description = t("lifecycle.ask.revertBody", names);
  }
  return (
    <ConfirmDialog
      open={open}
      title={title}
      description={description}
      confirmLabel={confirmLabel}
      about={JSON.stringify([asked.head, action])}
      tone={action.type === "delete_branch" ? "destructive" : "default"}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
      onConfirm={onConfirm}
    />
  );
}
