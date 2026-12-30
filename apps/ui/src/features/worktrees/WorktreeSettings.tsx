import { useEffect, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { RefreshButton } from "@/components/common/RefreshButton";
import { SwapLabel, TextRoom } from "@/components/common/SwapLabel";
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import { ManagedFolderSettings } from "@/features/projects/ManagedFolderSettings";
import {
  type FieldSpec,
  type ScopedSettings,
  useComputerSetting,
  useScopedSettings,
} from "@/features/settingsScope/resource";
import { MixedLabel, OutdatedNote } from "@/features/settingsScope/ScopedControls";
import {
  EachComputer,
  type SettingsComputer,
  storeForComputer,
} from "@/features/settingsScope/ScopedPage";
import type { ScopeComputer } from "@/features/settingsScope/scope";
import type { TrackedWorktree, WorktreeSettings as WorktreeSettingsValue } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { tildePath } from "@/lib/format";
import { sliceFor, useApp } from "@/lib/store/appStore";

import { BranchNamingSettings } from "./BranchNamingSettings";
import { UNSEEN_REASON } from "./unseenReason";
import { WorktreeCleanup } from "./WorktreeCleanup";
import { MiddlePath } from "./WorktreePath";
import {
  type ClearConfirmation,
  clearAllDescription,
  clearableWorktrees,
  createWorktreeStore,
  forceCanFix,
  forceRemoveDescription,
  inUseWorktrees,
  removeDescription,
  settledWorktrees,
  worktreePage,
  worktreeSettingsResource,
  worktreeSubline,
} from "./worktreeStore";

/** The branch, or the folder name when the checkout is detached. */
function worktreeTitle(row: TrackedWorktree): string {
  if (row.branch) return row.branch;
  const parts = row.path.split(/[\\/]/).filter(Boolean);
  return parts.at(-1) ?? row.path;
}

function WorktreeRow({
  row,
  action,
}: {
  row: TrackedWorktree;
  action?: { disabled: boolean; onClick: () => void };
}) {
  const { t } = useTranslation(["settings", "common"]);
  const title = worktreeTitle(row);
  return (
    <div className="q-field q-field-auto">
      <div className="lab">
        <div className="t q-mono" style={{ overflow: "hidden", textOverflow: "ellipsis" }}>
          {title}
        </div>
        <div className="s">{worktreeSubline(row)}</div>
      </div>
      <div className="ctl q-wt-ctl">
        <MiddlePath path={row.path} />
        {action ? (
          <button
            type="button"
            className="q-btn ghost danger"
            disabled={action.disabled}
            aria-label={t("worktrees.removeLabel", { name: title })}
            onClick={action.onClick}
          >
            {t("common:remove")}
          </button>
        ) : null}
      </div>
    </div>
  );
}

/** Settings → Worktrees: what rein tracks, what is in use, and a way to clear the rest. */
/**
 * Settings → Worktrees (ADR-159). The branch prefix is a setting every
 * computer has, edited together under All computers. Where new worktrees go
 * (a path), the folder clones go, and the worktrees themselves are each
 * computer's own: one section per computer.
 */
export function WorktreeSettings() {
  const { t } = useTranslation(["settings", "common"]);
  return (
    <div className="q-form">
      <h1>{t("worktrees.title")}</h1>
      <p className="lead">{t("worktrees.lead")}</p>
      <BranchPrefixSetting />
      <BranchNamingSettings />
      <EachComputer>{(part) => <ComputerWorktrees part={part} />}</EachComputer>
    </div>
  );
}

const PREFIX_FIELD: FieldSpec<WorktreeSettingsValue> = { policyKey: "worktrees.branchPrefix" };

/** The branch prefix on every computer in scope, Mixed while they differ. */
function BranchPrefixSetting() {
  const scoped = useScopedSettings(worktreeSettingsResource, PREFIX_FIELD);
  // A draft belongs to the computers it was typed for: another scope starts afresh.
  return (
    <BranchPrefixForm
      key={scoped.writable.map((computer) => computer.key).join("\u0000")}
      scoped={scoped}
    />
  );
}

function BranchPrefixForm({ scoped }: { scoped: ScopedSettings<WorktreeSettingsValue> }) {
  const { t } = useTranslation(["settings", "common"]);
  const saved = scoped.value?.branch_prefix ?? null;
  const mixed = scoped.mixed((value) => value.branch_prefix);
  // `null` until typed in: an empty prefix is a real choice, not "untouched".
  const [typed, setTyped] = useState<string | null>(null);
  // Locked on every computer in scope: what they use shows, never a draft.
  const draft = scoped.canEdit ? typed : null;
  const disabled = saved === null || scoped.saving || !scoped.canEdit;
  if (scoped.writable.length === 0) return null;
  const shown = draft ?? (mixed ? "" : (saved ?? ""));
  const dirty = saved !== null && draft !== null && (mixed || draft !== saved);
  return (
    <div className="q-group">
      <div className="q-group-head">
        <h2>{t("worktrees.newWorktrees")}</h2>
      </div>
      <p className="desc">{t("worktrees.newWorktreesHint")}</p>
      <OutdatedNote computers={scoped.outdated} unreadable={scoped.unreadable} />
      <div className="q-field">
        <div className="lab">
          <label className="t" htmlFor="worktree-branch-prefix">
            {t("worktrees.branchPrefix")}
          </label>
          <div className="s">
            {t("worktrees.branchPrefixHint")}{" "}
            <span className="q-faint" role="status">
              {/* Saved on every computer in scope, so no "this machine". */}
              {dirty ? t("common:unsavedChanges") : ""}
            </span>
          </div>
          {scoped.error ? (
            <div className="s q-danger" role="alert">
              {scoped.error.message}
            </div>
          ) : null}
        </div>
        <div className="ctl">
          {mixed && draft === null ? <MixedLabel /> : null}
          <input
            id="worktree-branch-prefix"
            className="q-input q-mono"
            value={shown}
            disabled={disabled}
            placeholder={mixed ? "" : "rein/"}
            spellCheck={false}
            autoCapitalize="none"
            autoCorrect="off"
            onChange={(event) => setTyped(event.target.value)}
          />
          <button
            type="button"
            className="q-btn primary"
            disabled={disabled || !dirty}
            onClick={() => {
              if (draft === null) return;
              const sent = draft;
              // A refused save keeps the prefix to try again; a stored one is
              // cleared unless it was typed over meanwhile.
              void scoped.save({ branch_prefix: sent }).then((stored) => {
                if (stored) setTyped((now) => (now === sent ? null : now));
              });
            }}
          >
            <SwapLabel labels={[t("common:save"), t("common:saving")]} on={scoped.saving} />
          </button>
        </div>
      </div>
      <OutdatedNote computers={[]} readOnly={scoped.readOnly} />
    </div>
  );
}

/** Where new worktrees go on one computer: a path there, saved there alone. */
function WorktreeLocation({ computer }: { computer: ScopeComputer }) {
  const { t } = useTranslation(["settings", "common"]);
  const { value, error, saving, save } = useComputerSetting(worktreeSettingsResource, computer, {
    policyKey: "worktrees.location",
  });
  // Who locks the location on this computer, or `null` when it can be changed.
  const managedBy = useApp((state) => {
    const policy = sliceFor(computer.key, state)?.managedPolicy;
    return policy?.locked_settings.includes("worktrees.location") ? policy.organization : null;
  });
  const saved = value?.location ?? "";
  // `null` until typed in: a refused save keeps what was typed to try again.
  const [typed, setTyped] = useState<string | null>(null);
  const location = managedBy === null ? (typed ?? saved) : saved;
  const dirty = managedBy === null && value !== null && typed !== null && typed.trim() !== saved;
  const disabled = value === null || saving || managedBy !== null;
  const saveLocation = () => {
    const sent = typed;
    void save({ location: location.trim() === "" ? null : location.trim() }).then((stored) => {
      if (stored) setTyped((now) => (now === sent ? null : now));
    });
  };
  const id = `worktree-location-${computer.key}`;
  return (
    <div className="q-group">
      <div className="q-field">
        <div className="lab">
          <label className="t" htmlFor={id}>
            {t("worktrees.location")}
          </label>
          <div className="s">
            <Trans
              t={t}
              i18nKey="worktrees.locationHint"
              components={{ code: <span className="q-mono" /> }}
            />{" "}
            <span className="q-faint" role="status">
              {managedBy !== null
                ? t("managed.by", { organization: managedBy })
                : dirty
                  ? t("common:unsavedChanges")
                  : value !== null
                    ? t("worktrees.saved", { computer: computer.name })
                    : ""}
            </span>
            {value === null && managedBy === null && !error ? (
              <TextRoom text={t("worktrees.saved", { computer: computer.name })} />
            ) : null}
          </div>
          {error ? (
            <div className="s q-danger" role="alert">
              {error.message}
              {error.hint ? ` ${error.hint}` : ""}
            </div>
          ) : null}
        </div>
        <div className="ctl">
          <input
            id={id}
            className="q-input q-mono"
            value={location}
            disabled={disabled}
            placeholder="~/worktrees"
            spellCheck={false}
            autoCapitalize="none"
            autoCorrect="off"
            onChange={(event) => setTyped(event.target.value)}
          />
          <button
            type="button"
            className="q-btn primary"
            disabled={disabled || !dirty}
            onClick={saveLocation}
          >
            <SwapLabel labels={[t("common:save"), t("common:saving")]} on={saving} />
          </button>
        </div>
      </div>
    </div>
  );
}

/** One computer's worktree location, clone folder and worktrees. */
function ComputerWorktrees({ part }: { part: SettingsComputer }) {
  const { t } = useTranslation(["settings", "common"]);
  const store = storeForComputer("worktrees", part.computer.key, (client) =>
    createWorktreeStore(client as () => ReinClient),
  );
  const online = part.computer.online;
  store.useWorktreeList(online);
  // Intentionally discard the last clear's result when the page is left.
  useEffect(() => store.dismissWorktreeOutcome, [store]);

  const source = store.useWorktrees((state) => state.source);
  const current = store.worktreeClientCurrent(source);
  const storedRows = store.useWorktrees((state) => state.rows);
  const rows = current ? storedRows : [];
  const loaded = store.useWorktrees((state) => state.loaded) && current;
  const loading = store.useWorktrees((state) => state.loading);
  const clearing = store.useWorktrees((state) => state.clearing);
  const error = store.useWorktrees((state) => state.error);
  const outcome = store.useWorktrees(store.worktreeOutcomeForClient);
  const clearError = store.useWorktrees((state) => state.clearError);

  // Each confirmation keeps the machine and paths it was opened for, so a
  // refresh behind the dialog cannot change its targets.
  const [confirmAll, setConfirmAll] = useState<ClearConfirmation | null>(null);
  const [removing, setRemoving] = useState<{
    row: TrackedWorktree;
    confirmation: ClearConfirmation;
  } | null>(null);
  const [forcing, setForcing] = useState<ClearConfirmation | null>(null);

  // A rebuilt client means the open dialogs and their outcome describe
  // another machine: close them rather than let a confirm act there.
  useEffect(() => {
    if (current) return;
    setConfirmAll(null);
    setRemoving(null);
    setForcing(null);
    store.dismissWorktreeOutcome();
  }, [current, store]);

  const settings = useComputerSetting(worktreeSettingsResource, part.computer);
  const inUse = inUseWorktrees(rows);
  const settled = settledWorktrees(rows);
  const clearable = clearableWorktrees(rows);
  const page = worktreePage(loaded, rows, current ? error : null);
  const keptThreads = settled.length - clearable.length;
  const clearAllCount = confirmAll?.paths.length ?? 0;
  const forceCount = forcing?.paths.length ?? 0;
  const busy = clearing || !online || !current;
  const skipped = outcome?.skipped ?? [];
  // Only the skips a forced removal can actually fix are offered again: an
  // in-use, untracked or vanished entry is skipped either way.
  const forceable = skipped.filter(
    (item) =>
      forceCanFix(item.reason, item.identity) && settled.some((row) => row.path === item.path),
  );
  // A thread workspace belongs to whoever made it, so a forced removal says so.
  const forceableThreads = forceable.filter((item) =>
    settled.some(
      (row) => row.path === item.path && row.origin === "thread" && row.accessed_by.length > 0,
    ),
  );
  const threadNote =
    forceableThreads.length === 0
      ? ""
      : t("worktrees.force.threadNote", { count: forceableThreads.length });

  return (
    <>
      <WorktreeLocation computer={part.computer} />
      {/* The computer's settings say whether it cleans up by itself: what stands
          under that group waits for them, so it never gives way to it. */}
      {settings.waiting ? null : (
        <>
          <WorktreeCleanup computer={part.computer} />

          {/* The other folder rein manages on this machine: where clones go. */}
          <ManagedFolderSettings computer={part.computer} />

          <div className="q-group">
            <div className="q-group-head">
              <h2>{t("worktrees.settled")}</h2>
              <div className="flex gap-2">
                <RefreshButton
                  disabled={loading || !online || !current}
                  onRefresh={store.loadWorktrees}
                />
                <button
                  type="button"
                  className="q-btn danger"
                  disabled={busy || clearable.length === 0}
                  onClick={() => setConfirmAll(store.captureClear(clearable, true))}
                >
                  {t("worktrees.clearAll.button")}
                </button>
              </div>
            </div>

            {page.kind === "loading" ? (
              online ? (
                <LoadingState label={t("common:loading")}>
                  <SkeletonFields rows={3} />
                </LoadingState>
              ) : (
                <p className="q-muted">{t("worktrees.offline")}</p>
              )
            ) : (
              <>
                {page.notice ? <p className="q-muted">{page.notice}</p> : null}

                {outcome || clearError ? (
                  <div className="q-harness-out" role="status" aria-live="polite">
                    {outcome ? (
                      <p className="res">{t("worktrees.removed", { count: outcome.removed })}</p>
                    ) : null}
                    {clearError ? <p className="res bad">{clearError}</p> : null}
                    {skipped.map((item) => (
                      <p className="res" key={item.path}>
                        <span className="q-mono" title={item.path}>
                          {tildePath(item.path)}
                        </span>{" "}
                        · {item.reason}
                      </p>
                    ))}
                    {forceable.length > 0 ? (
                      <button
                        type="button"
                        className="q-btn secondary mt-2"
                        disabled={busy}
                        onClick={() =>
                          setForcing(store.captureClear(forceable, outcome?.bulk ?? false))
                        }
                      >
                        {t("worktrees.force.button")}
                      </button>
                    ) : null}
                  </div>
                ) : null}

                {settled.length === 0 ? (
                  page.empty ? (
                    <p className="q-muted">{t("worktrees.empty")}</p>
                  ) : rows.length > 0 ? (
                    <p className="q-muted">{t("worktrees.nothingSettled")}</p>
                  ) : null
                ) : (
                  settled.map((row) => (
                    <WorktreeRow
                      key={row.path}
                      row={row}
                      action={{
                        disabled: busy,
                        onClick: () =>
                          setRemoving({ row, confirmation: store.captureClear([row]) }),
                      }}
                    />
                  ))
                )}
              </>
            )}
          </div>

          {/* After the settled ones: the two lists arrive together, and these
              would push their heading. */}
          {page.kind === "groups" && inUse.length > 0 ? (
            <div className="q-group">
              <div className="q-group-head">
                <h2>{t("worktrees.inUse")}</h2>
              </div>
              {inUse.map((row) => (
                <WorktreeRow key={row.path} row={row} />
              ))}
            </div>
          ) : null}
        </>
      )}

      <ConfirmDialog
        open={confirmAll !== null}
        title={t("worktrees.clearAll.title", { count: clearAllCount })}
        description={clearAllDescription(keptThreads)}
        confirmLabel={t("worktrees.clearAll.button")}
        onOpenChange={(open) => {
          if (!open) setConfirmAll(null);
        }}
        onConfirm={() => {
          if (confirmAll) {
            void store.clearWorktrees(
              confirmAll.paths,
              false,
              confirmAll.client,
              confirmAll.bulk,
              confirmAll.seen,
            );
          }
          setConfirmAll(null);
        }}
      />

      <ConfirmDialog
        open={removing !== null}
        title={t("worktrees.remove.title")}
        description={removing ? removeDescription(removing.row) : ""}
        confirmLabel={t("common:remove")}
        onOpenChange={(open) => {
          if (!open) setRemoving(null);
        }}
        onConfirm={() => {
          if (removing) {
            void store.clearWorktrees(
              removing.confirmation.paths,
              false,
              removing.confirmation.client,
              removing.confirmation.bulk,
              removing.confirmation.seen,
            );
          }
          setRemoving(null);
        }}
      />

      <ConfirmDialog
        open={forcing !== null}
        title={t("worktrees.force.title", { count: forceCount })}
        description={forceRemoveDescription(
          threadNote,
          forceable.some((item) => item.reason === UNSEEN_REASON),
        )}
        confirmLabel={t("worktrees.force.button")}
        onOpenChange={(open) => {
          if (!open) setForcing(null);
        }}
        onConfirm={() => {
          if (forcing) {
            void store.clearWorktrees(
              forcing.paths,
              true,
              forcing.client,
              forcing.bulk,
              forcing.seen,
            );
          }
          setForcing(null);
        }}
      />
    </>
  );
}
