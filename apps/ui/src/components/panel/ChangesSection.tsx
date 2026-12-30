import type { TFunction } from "i18next";
import { ChevronDownIcon, Code2Icon, FileIcon, RotateCcwIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { ShortcutCaps } from "@/components/ui/kbd";
import {
  Menu,
  MenuContent,
  MenuGroupLabel,
  MenuRadioGroup,
  MenuRadioItem,
  MenuTrigger,
} from "@/components/ui/menu";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import {
  canRevert,
  type RevertBlock,
  type RevertPlan,
  revertBlock,
  revertDeletes,
  shownAsNew,
} from "@/features/changes/store";
import type { FsDiff, ThreadSummary } from "@/gen";
import { keptPart, useKeptScroll } from "@/hooks/use-kept-scroll";
import { harnessLabel, harnessSeed } from "@/lib/entities";
import { absoluteTime } from "@/lib/format";
import { joinSentences } from "@/lib/i18n/sentences";
import { frontMachine, openInIde, setView, useApp } from "@/lib/store/appStore";
import { ownedKey, pageOwner } from "@/lib/store/pageOwner";
import { FileDiff } from "./FileDiff";
import type { PanelChanges } from "./usePanelChanges";

function splitPath(path: string): { directory: string; name: string } {
  const index = path.lastIndexOf("/");
  return index < 0
    ? { directory: "", name: path }
    : { directory: path.slice(0, index + 1), name: path.slice(index + 1) };
}

/** The Changes tab, shared by the right panel and the phone sheet's body. */
export function ChangesSection({
  thread,
  changes,
  ide,
  onFooterAction,
}: {
  thread: ThreadSummary;
  changes: PanelChanges;
  ide: boolean;
  onFooterAction?: () => void;
}) {
  const { t } = useTranslation(["thread", "common"]);
  const hostName = useApp((state) => state.hosts[thread.host]?.name ?? thread.host);
  const { mode, setMode, turns, turnId, changes: turnChanges, diffs, loading, error } = changes;
  const files = turnChanges?.files ?? [];
  // A turn can touch hundreds of files: each diff is read when it is within one
  // panel height of the view.
  const body = useRef<HTMLDivElement>(null);
  const owner = useApp((state) => pageOwner(frontMachine(state)));
  const comparison = ownedKey(owner, thread.thread_id, turnId, mode);
  const place = ownedKey(owner, "changes", thread.thread_id, turnId, mode, ide);
  useKeptScroll(body, place);
  const { showNear } = changes;
  useEffect(() => {
    const root = body.current;
    if (!root || ide || !turnChanges) return;
    if (typeof IntersectionObserver === "undefined") {
      showNear(turnChanges.files.map((file) => file.path));
      return;
    }
    const kept = keptPart(place);
    if (turnChanges.files.some(({ path }) => path === kept)) showNear([kept as string]);
    const observer = new IntersectionObserver(
      (entries) => {
        const seen = entries.flatMap((entry) => {
          const path = (entry.target as HTMLElement).dataset.diffPath;
          return entry.isIntersecting && path !== undefined ? [path] : [];
        });
        if (seen.length > 0) showNear(seen);
      },
      { root, rootMargin: "100% 0px" },
    );
    for (const element of root.children) {
      if (element instanceof HTMLElement && element.dataset.diffPath !== undefined) {
        observer.observe(element);
      }
    }
    return () => observer.disconnect();
  }, [turnChanges, ide, showNear, place]);
  const revertable = files.filter(canRevert).length;
  const blocked = files.length - revertable;
  // A daemon from before Revert baselines marks every file "update": the
  // note then says to update rein, not to turn on Labs, which can't help.
  const needUpdate = files.filter((file) => revertBlock(file) === "update").length;
  const noCopy = blocked - needUpdate;
  const { moved } = changes;
  const ready = files.some((file) => canRevert(file) && !moved.has(file.path));
  const turnLabel = pickedLabel(turns, turnId, t("changes.noTurns"));
  // The confirmation holds a frozen plan, so it reverts exactly what it
  // describes even if the list reloads or another turn is picked meanwhile.
  const [confirm, setConfirm] = useState<RevertPlan | null>(null);
  const askToRevert = (path?: string) => {
    const plan = changes.planRevert(path);
    if (plan) setConfirm(plan);
  };

  return (
    <>
      <div className="q-rp-bar">
        <SegmentedControl
          size="sm"
          aria-label={t("changes.compare")}
          value={mode}
          onValueChange={(value) => {
            if (value === "agent" || value === "head") setMode(value);
          }}
        >
          <SegmentedControlItem value="agent">{t("changes.vsAgent")}</SegmentedControlItem>
          <SegmentedControlItem value="head">{t("changes.vsHead")}</SegmentedControlItem>
        </SegmentedControl>
        <Menu>
          <MenuTrigger className="q-btn ghost" style={{ height: 26 }}>
            {turnLabel} <ChevronDownIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </MenuTrigger>
          <MenuContent align="start" className="w-44">
            <MenuRadioGroup
              value={turnId ?? null}
              onValueChange={(id: string) => changes.selectTurn(id)}
            >
              <MenuGroupLabel>{t("changes.turn")}</MenuGroupLabel>
              {turns.map((turn) => (
                <MenuRadioItem key={turn.id} value={turn.id} closeOnSelect>
                  {turn.label}
                </MenuRadioItem>
              ))}
            </MenuRadioGroup>
          </MenuContent>
        </Menu>
        <span className="grow" />
        <span className="q-num q-pm">
          <span className="q-add">+{changes.added}</span>{" "}
          <span className="q-del">−{changes.removed}</span>
        </span>
      </div>

      <div ref={body} className="q-rp-body q-scroll">
        {error ? (
          <div className="q-sub-empty">
            <p style={{ margin: 0, fontWeight: 500, color: "var(--fg)" }}>
              {t("changes.loadFailed")}
            </p>
            <p style={{ margin: "4px 0 10px" }}>{error}</p>
            <button
              type="button"
              className="q-btn secondary"
              style={{ height: 26 }}
              onClick={changes.reload}
            >
              {t("common:retry")}
            </button>
          </div>
        ) : loading && !turnChanges ? (
          <LoadingState label={t("changes.loading")} style={{ padding: "10px 12px" }}>
            <Skeleton width="52%" height={14} style={{ marginBottom: 12 }} />
            {["62%", "48%", "70%", "54%"].map((width) => (
              <div
                key={width}
                className="q-skel-row"
                style={{ height: 28, padding: 0, marginBottom: 6 }}
              >
                <Skeleton shape="block" width={14} height={14} style={{ borderRadius: 3 }} />
                <Skeleton width={width} height={10} />
              </div>
            ))}
          </LoadingState>
        ) : files.length === 0 ? (
          <div className="q-empty q-rp-empty">
            <h3>{t("changes.emptyTitle")}</h3>
            <p>{t("changes.emptyBody", { harness: harnessLabel(thread.harness) })}</p>
          </div>
        ) : (
          <>
            <div className="q-rp-by">
              <EntityAvatar
                seed={harnessSeed(thread.host, thread.harness)}
                kind="harness"
                label={harnessLabel(thread.harness)}
                size={14}
              />
              <span>
                {t("changes.by", {
                  harness: harnessLabel(thread.harness),
                  host: hostName,
                  count: files.length,
                  time: absoluteTime(thread.last_activity),
                })}
              </span>
            </div>
            <div className="q-flist">
              {files.map((file) => {
                const { directory, name } = splitPath(file.path);
                const block = revertBlock(file);
                const why = block
                  ? blockLabel(block, t)
                  : moved.has(file.path)
                    ? heldLabel(diffs[file.path], t)
                    : null;
                return (
                  <div key={file.path} style={{ display: "flex", alignItems: "center", gap: 2 }}>
                    <Tip lazy silent label={file.path}>
                      <button type="button" className="q-fr" onClick={() => openInIde(file.path)}>
                        <FileIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                        <span className="p q-mono">
                          <span>{directory}</span>
                          {name}
                        </span>
                        {shownAsNew(file) ? (
                          <span className="q-badge ok" style={{ height: 18 }}>
                            {t("changes.new")}
                          </span>
                        ) : null}
                        <span className="q-num q-pm">
                          <span className="q-add">+{file.added}</span>
                          {file.removed > 0 ? (
                            <span className="q-del"> −{file.removed}</span>
                          ) : null}
                        </span>
                      </button>
                    </Tip>
                    <Tip label={why ?? t("changes.revertFile", { name: file.path })}>
                      <button
                        type="button"
                        className="q-ibtn"
                        aria-label={t("changes.revertFile", { name })}
                        disabled={!changes.actionable}
                        // aria-disabled, not disabled: the reason stays
                        // reachable as a tooltip.
                        aria-disabled={why ? true : undefined}
                        aria-description={why ?? undefined}
                        onClick={() => {
                          if (!why) askToRevert(file.path);
                        }}
                      >
                        <RotateCcwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                      </button>
                    </Tip>
                  </div>
                );
              })}
            </div>
            {noCopy > 0 ? (
              <p className="q-rp-note">
                {revertable === 0 && needUpdate === 0
                  ? t("changes.cannotRevert.none")
                  : t("changes.cannotRevert.some", { count: noCopy })}
              </p>
            ) : null}
            {needUpdate > 0 ? (
              <p className="q-rp-note">
                {needUpdate === blocked
                  ? t("changes.cannotRevert.updateAll")
                  : t("changes.cannotRevert.updateSome", { count: needUpdate })}
              </p>
            ) : null}
            {ide ? (
              <p className="q-rp-note">{t("changes.ideNote")}</p>
            ) : (
              files.map((file) => (
                <FileDiff
                  key={file.path}
                  path={file.path}
                  diff={diffs[file.path] ?? null}
                  added={file.added}
                  removed={file.removed}
                  created={shownAsNew(file)}
                  loading={
                    file.path in diffs ? false : changes.near.has(file.path) ? true : "later"
                  }
                  onOpen={openInIde}
                  comparison={comparison}
                />
              ))
            )}
          </>
        )}
      </div>

      <div className="q-rp-foot">
        <button
          type="button"
          className="q-btn ghost q-inline-start"
          disabled={!ready || !changes.actionable}
          onClick={() => askToRevert()}
        >
          {t("changes.revertAll")}
        </button>
        <span className="grow" />
        {ide ? (
          <button type="button" className="q-btn secondary" onClick={() => setView("thread")}>
            {t("changes.backToThread")} <ShortcutCaps command="view.toggle" />
          </button>
        ) : (
          <button
            type="button"
            className="q-btn secondary"
            onClick={onFooterAction ?? (() => setView("ide"))}
          >
            <Code2Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("changes.openInIde")} <ShortcutCaps command="view.toggle" />
          </button>
        )}
      </div>
      <ConfirmDialog
        open={confirm !== null}
        title={
          confirm?.scope === "file"
            ? t("changes.confirm.fileTitle", { name: splitPath(confirm.files[0]?.path ?? "").name })
            : t("changes.confirm.allTitle", { count: confirm?.files.length ?? 0 })
        }
        description={confirm ? confirmBody(confirm, mode, t) : ""}
        confirmLabel={t("changes.confirm.confirm")}
        onOpenChange={(open) => {
          if (!open) setConfirm(null);
        }}
        onConfirm={() => {
          if (confirm) void changes.runRevert(confirm);
        }}
      />
    </>
  );
}

/**
 * What a revert will do, in the words the person confirms: a file the turn
 * created is deleted, later edits already in the list are discarded, and
 * "vs HEAD" changes only the view, never the revert.
 */
function confirmBody(
  plan: RevertPlan,
  mode: "agent" | "head",
  t: TFunction<["thread", "common"]>,
): string {
  const deletes = plan.files.filter(revertDeletes).length;
  return joinSentences([
    plan.scope === "file"
      ? deletes > 0
        ? t("changes.confirm.fileDeletes")
        : t("changes.confirm.fileBody")
      : t("changes.confirm.allBody", { count: plan.files.length }),
    plan.scope !== "file" && deletes > 0
      ? t("changes.confirm.allDeletes", { count: deletes })
      : null,
    plan.unseen > 0
      ? plan.scope === "file"
        ? t("changes.confirm.fileUnseen")
        : t("changes.confirm.allUnseen", { count: plan.unseen })
      : null,
    plan.moved > 0 ? t("changes.confirm.leavesMoved", { count: plan.moved }) : null,
    t("changes.confirm.discardsLater"),
    t("changes.confirm.keepsLater"),
    mode === "head" ? t("changes.confirm.headNote") : null,
  ]);
}

/** Why Revert waits for a file whose diff is not one of the listed version. */
function heldLabel(diff: FsDiff | null | undefined, t: TFunction<["thread", "common"]>): string {
  if (!diff) return t("changes.cannotRevert.unread");
  return t(diff.too_large ? "changes.cannotRevert.tooLarge" : "changes.cannotRevert.moved");
}

function blockLabel(block: RevertBlock, t: TFunction<["thread", "common"]>): string {
  switch (block) {
    case "update":
      return t("changes.cannotRevert.update");
    case "gone":
      return t("changes.errors.alreadyGone");
    case "noCopy":
      return t("changes.cannotRevert.noCopy");
  }
}

function pickedLabel(
  turns: Array<{ id: string; label: string }>,
  turnId: string | null,
  none: string,
): string {
  if (turns.length === 0) return none;
  const picked = turns.find((turn) => turn.id === turnId);
  return picked?.label ?? none;
}
