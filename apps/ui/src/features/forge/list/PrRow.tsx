import { EllipsisIcon, GitPullRequestClosedIcon } from "lucide-react";
import { type ReactNode, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { buttonVariants } from "@/components/ui/button";
import { Menu, MenuContent, MenuItem, MenuTrigger } from "@/components/ui/menu";
import type { ForgePrSummary } from "@/gen";
import { usePress } from "@/hooks/use-press";
import { hasNoActions } from "../actions/plan";
import { ActButton } from "../SwapLabel";
import { canClose, ROW_ACTIONS, type RowAction } from "./listActions";
import type { RowActions } from "./useRowActions";
import "./list.css";

/** A list row with its actions beside it and its own result under it. */
export function PrRow({
  pr,
  index,
  actions,
  waiting = false,
  children,
}: {
  pr: ForgePrSummary;
  index: number;
  actions: RowActions;
  /** The actions come once the list was read again: only their room is there. */
  waiting?: boolean;
  /** The row's own button. */
  children: ReactNode;
}) {
  const { t } = useTranslation("pullRequests");
  const mark = actions.markOf(pr);
  return (
    <div
      className="q-pr-item"
      data-index={index}
      data-pr-number={pr.number}
      data-picked={actions.isPicked(pr) || undefined}
    >
      {children}
      {actions.enabled ? (
        <div className="q-pr-item-tools">
          {canClose(pr) ? <CloseHandle pr={pr} actions={actions} /> : null}
          <RowMenu pr={pr} actions={actions} />
        </div>
      ) : waiting ? (
        <div className="q-pr-item-tools" />
      ) : null}
      {mark?.state === "failed" ? (
        <div className="q-pr-item-note q-danger" role="alert">
          <span>
            {t(mark.unknown ? "rows.unknown" : "rows.failed", {
              number: pr.number,
              message: mark.message,
            })}
          </span>
          <button type="button" className="q-link" onClick={() => actions.clearMark(pr)}>
            {t("rows.dismiss")}
          </button>
        </div>
      ) : mark ? (
        <div className="q-pr-item-note q-muted" role="status">
          {t(`rows.${mark.state}`)}
        </div>
      ) : null}
    </div>
  );
}

/**
 * Closes this row, or every row a drag from it passes. The pointer is
 * captured, so touch works too and the drag may leave the button.
 */
function CloseHandle({ pr, actions }: { pr: ForgePrSummary; actions: RowActions }) {
  const { t } = useTranslation("pullRequests");
  const dragging = useRef(false);
  // The browser ends a captured drag with a click on this button.
  const dragged = useRef(false);
  const label = t("rows.close", { number: pr.number });
  return (
    <ActButton
      className="q-ibtn q-pr-close"
      aria-label={label}
      aria-keyshortcuts="Shift+ArrowUp Shift+ArrowDown"
      title={t("rows.closeHint")}
      disabled={actions.busy}
      onPointerDown={(event) => {
        dragged.current = false;
        if (event.button !== 0) return;
        dragging.current = true;
        event.currentTarget.setPointerCapture?.(event.pointerId);
        actions.begin(pr);
      }}
      onPointerMove={(event) => {
        if (!dragging.current) return;
        const row = document
          .elementFromPoint(event.clientX, event.clientY)
          ?.closest<HTMLElement>("[data-pr-number]");
        const over = Number(row?.dataset.prNumber);
        if (!over) return;
        if (over !== pr.number) dragged.current = true;
        actions.extendTo(over);
      }}
      onPointerUp={() => {
        if (!dragging.current) return;
        dragging.current = false;
        const run = actions.pickedFrom(pr);
        if (run.length > 1) actions.ask(run);
        else actions.cancel();
      }}
      onPointerCancel={() => {
        dragging.current = false;
        actions.cancel();
      }}
      onBlur={() => {
        if (!dragging.current) actions.cancel();
      }}
      onKeyDown={(event) => {
        if (!event.shiftKey || (event.key !== "ArrowDown" && event.key !== "ArrowUp")) return;
        event.preventDefault();
        actions.extendBy(pr, event.key === "ArrowDown" ? 1 : -1);
      }}
      onClick={(event) => {
        // A key press clicks too, with no pointer behind it (`detail` is 0).
        if (event.detail > 0 && dragged.current) return;
        actions.ask(actions.pickedFrom(pr));
      }}
    >
      <GitPullRequestClosedIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
    </ActButton>
  );
}

function RowMenu({ pr, actions }: { pr: ForgePrSummary; actions: RowActions }) {
  const { t } = useTranslation("pullRequests");
  return (
    <Menu>
      <MenuTrigger
        className="q-ibtn"
        aria-label={t("rows.more", { number: pr.number })}
        aria-busy={actions.busy || undefined}
      >
        <EllipsisIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      </MenuTrigger>
      <MenuContent align="end" className="min-w-52">
        <RowMenuItems pr={pr} actions={actions} />
      </MenuContent>
    </Menu>
  );
}

/** Mounted with the open menu, so what it offers is read when it is needed. */
function RowMenuItems({ pr, actions }: { pr: ForgePrSummary; actions: RowActions }) {
  const { t } = useTranslation("pullRequests");
  const [offered, setOffered] = useState<RowAction[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const { repo, number } = pr;
  const { accountId, openApi } = actions;

  useEffect(() => {
    let cancelled = false;
    openApi()
      .prLifecycle(repo, number, accountId)
      .then((lifecycle) => {
        if (cancelled) return;
        setOffered(ROW_ACTIONS.filter((action) => lifecycle.actions.includes(action)));
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        if (hasNoActions(cause)) setOffered([]);
        else setError(cause instanceof Error ? cause.message : String(cause));
      });
    return () => {
      cancelled = true;
    };
  }, [repo, number, accountId, openApi]);

  const press = usePress();
  if (error !== null) return <MenuItem disabled>{error}</MenuItem>;
  if (offered === null) return <MenuItem disabled>{t("rows.reading")}</MenuItem>;
  if (offered.length === 0) return <MenuItem disabled>{t("rows.none")}</MenuItem>;
  return offered.map((action) => (
    <MenuItem
      key={action}
      // The button keeps the focus while an action runs; what it offers waits.
      disabled={actions.busy}
      {...press.item(JSON.stringify([action, pr.number, pr.head_sha, pr.state]), () =>
        action === "close" ? actions.ask([pr]) : actions.act(pr, action),
      )}
    >
      {t(`lifecycle.${action}`)}
    </MenuItem>
  ));
}

/** Names every pull request about to close. Nothing closes without this. */
export function CloseQuestion({ actions }: { actions: RowActions }) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const { asked } = actions;
  const count = asked.length;
  return (
    <AlertDialog
      open={actions.asking}
      onOpenChange={(open, details) => {
        if (open) return;
        actions.dismiss();
        if (details.returnValue === "confirm") actions.confirm();
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t("rows.askTitle", { count })}</AlertDialogTitle>
          <AlertDialogDescription>{t("rows.askBody")}</AlertDialogDescription>
          <ul className="q-pr-ask">
            {asked.map((pr) => (
              <li key={pr.number}>
                <span className="q-num q-faint">#{pr.number}</span> {pr.title}
              </li>
            ))}
          </ul>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogClose className={buttonVariants({ variant: "ghost" })}>
            {t("common:cancel")}
          </AlertDialogClose>
          <AlertDialogClose value="confirm" className={buttonVariants({ variant: "destructive" })}>
            {t("rows.askConfirm", { count })}
          </AlertDialogClose>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
