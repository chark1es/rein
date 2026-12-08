import type { TFunction } from "i18next";
import {
  BlocksIcon,
  CheckCircle2Icon,
  ChevronDownIcon,
  ChevronRightIcon,
  DownloadIcon,
  LogInIcon,
  PlusIcon,
  RotateCwIcon,
  TriangleAlertIcon,
  WifiOffIcon,
} from "lucide-react";
import { useEffect, useState } from "react";
import { Trans, useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { LibraryErrorBanner } from "@/components/pages/LibraryErrorBanner";
import { PhoneLargeTitle, PhoneNavButton, PhoneSettingsBack } from "@/components/shell/PhoneNav";
import { Button } from "@/components/ui/button";
import { Menu, MenuCheckboxItem, MenuContent, MenuGroup, MenuTrigger } from "@/components/ui/menu";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { TruncatedText } from "@/components/ui/tooltip";
import type {
  HarnessKind,
  SkillConflict,
  SkillHarnessAvailability,
  SkillInstallState,
  SkillSummary,
} from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { useNow } from "@/hooks/use-now";
import { HARNESS_LABELS } from "@/lib/entities";
import { formatList, formatRelativeTime } from "@/lib/i18n";
import { useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { useRemote } from "../remote/remoteStore";
import { DisabledSkills, ManagedMode } from "./ManagedSkills";
import { SkillAddDialog, SkillDetailsDialog, SkillImportDialog } from "./SkillDialogs";
import {
  ensureSkillEvents,
  isUnmanagedCandidate,
  loadSkills,
  previewSkillImport,
  resolveSkillConflict,
  setSkillEnabled,
  syncSkillsNow,
  useSkills,
} from "./store";

const ALL_HARNESSES: HarnessKind[] = ["claude_code", "codex", "opencode", "antigravity"];

export function shortVersion(version: string | null): string {
  return version ? version.slice(0, 6) : "—";
}

function SyncBanner() {
  const reported = useSkills((state) => state.sync);
  const syncing = useSkills((state) => state.syncing);
  const connection = useApp((state) => state.connection.status);
  const now = useNow();
  const { t } = useTranslation(["library", "common"]);

  const offline = connection === "offline";
  // Offline comes first: with the app's connection down the daemon's
  // sign-in state is stale, and reconnecting is the thing to do.
  if (!syncing && !offline && reported?.state === "signed_out") return <SignedOutBanner />;
  const sync = offline && reported?.state === "signed_out" ? null : reported;
  const label = syncing
    ? t("skills.sync.syncing")
    : !sync
      ? offline
        ? t("skills.sync.offline")
        : t("skills.sync.notSynced")
      : sync.state === "synced"
        ? t("skills.sync.synced")
        : sync.state === "blocked"
          ? t("skills.sync.blocked")
          : sync.state === "offline"
            ? t("skills.sync.offline")
            : sync.state === "syncing"
              ? t("skills.sync.syncing")
              : t("skills.sync.idle");

  const detail = sync
    ? [
        sync.last_sync
          ? t("skills.sync.lastSync", { when: formatRelativeTime(sync.last_sync, now) })
          : t("skills.sync.noSync"),
        t("skills.sync.pushed", { pushed: sync.pushed }),
        t("skills.sync.pulled", { pulled: sync.pulled }),
      ].join(" · ")
    : offline
      ? t("skills.sync.offlineDetail")
      : t("skills.sync.idleDetail");
  const summary = sync?.message?.trim() || detail;

  return (
    <div className={cn("q-banner", "wrap")} style={{ margin: "0 0 18px" }}>
      {offline ? (
        <span className="ic">
          <WifiOffIcon className="q-icon s14" aria-hidden />
        </span>
      ) : sync?.state === "blocked" || (sync?.conflicts ?? 0) > 0 ? (
        <span className="ic q-warn">
          <TriangleAlertIcon className="q-icon s14" aria-hidden />
        </span>
      ) : (
        <span className={sync?.state === "synced" ? "ic q-ok" : "ic q-faint"}>
          <RotateCwIcon className="q-icon s14" aria-hidden />
        </span>
      )}
      <span className="grow">
        <b>{label}</b> · {summary}
        {sync && (sync.conflicts > 0 || sync.hint) ? (
          <span className="q-faint">
            {" "}
            · {sync.hint ?? t("skills.sync.conflicts", { count: sync.conflicts })}
          </span>
        ) : null}
      </span>
      <Button
        variant="ghost"
        size="sm"
        className="q-inline-end"
        onClick={() => void syncSkillsNow()}
        disabled={syncing}
      >
        {syncing ? t("skills.sync.syncing") : t("skills.sync.syncNow")}
      </Button>
    </div>
  );
}

/**
 * Skill sync runs on the computer, under the daemon's own rein-connect
 * session; the app's sign-in does not carry over. When the app is signed in
 * and the daemon is not, the banner says exactly that instead of repeating
 * "not signed in" to someone who is.
 */
function SignedOutBanner() {
  const { t } = useTranslation(["library", "common"]);
  const appSignedIn = useRemote((state) => state.user !== null);
  const connectUrl = useRemote((state) => state.connectUrl);
  return (
    <div className={cn("q-banner", "wrap")} style={{ margin: "0 0 18px" }} role="status">
      <span className="ic q-faint">
        <LogInIcon className="q-icon s14" aria-hidden />
      </span>
      <span className="grow">
        <b>{t("skills.sync.signedOut")}</b> ·{" "}
        {appSignedIn ? t("skills.sync.signedOutApp") : t("skills.sync.signedOutDaemon")}{" "}
        <span className="q-faint">
          <Trans
            t={t}
            i18nKey="skills.sync.signedOutHint"
            values={{ command: `reind login --connect ${connectUrl}` }}
            components={{ code: <span className="q-mono" /> }}
          />
        </span>
      </span>
    </div>
  );
}

function Conflicts({ conflicts }: { conflicts: SkillConflict[] }) {
  const isPhone = useIsPhone();
  const { t } = useTranslation(["library", "dialogs", "common"]);
  const [choices, setChoices] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState<Record<string, boolean>>({});
  if (conflicts.length === 0) return null;
  return (
    <div className="q-sec">
      <div className="q-sec-h">
        <h2>{t("skills.conflicts.title")}</h2>
        <span className="aside">{t("skills.conflicts.aside")}</span>
      </div>
      <div className="flex flex-col gap-2">
        {conflicts.map((conflict) => {
          const choice = choices[conflict.id] ?? "keep_local";
          return (
            <div className="q-conflict flex-wrap gap-y-2" key={conflict.id}>
              <TriangleAlertIcon className="q-icon q-warn" aria-hidden />
              <div className="grow" style={{ minWidth: isPhone ? "calc(100% - 28px)" : undefined }}>
                <div className="t">{conflict.name}</div>
                <div className="q-muted text-xs mt-0.5">
                  <Trans
                    t={t}
                    i18nKey="skills.conflicts.versions"
                    values={{
                      reason: conflict.reason,
                      local: conflict.local_version
                        ? shortVersion(conflict.local_version)
                        : t("skills.conflicts.none"),
                      remote: shortVersion(conflict.remote_version),
                    }}
                    components={{ v: <span className="q-mono" /> }}
                  />
                </div>
              </div>
              <ChipSelect
                label={t("library:skills.conflicts.resolutionFor", { name: conflict.name })}
                value={choice}
                options={[
                  { value: "keep_local", label: t("skills.conflicts.keepLocal") },
                  { value: "keep_remote", label: t("skills.conflicts.keepRemote") },
                  { value: "keep_both", label: t("skills.conflicts.keepBoth") },
                ]}
                onChange={(next) => setChoices((current) => ({ ...current, [conflict.id]: next }))}
              />
              <Button
                variant="secondary"
                disabled={Boolean(busy[conflict.id])}
                onClick={() => {
                  setBusy((current) => ({ ...current, [conflict.id]: true }));
                  void resolveSkillConflict(
                    conflict.id,
                    choice as "keep_local" | "keep_remote" | "keep_both",
                  ).finally(() => setBusy((current) => ({ ...current, [conflict.id]: false })));
                }}
              >
                {busy[conflict.id] ? t("skills.conflicts.settling") : t("skills.conflicts.resolve")}
              </Button>
            </div>
          );
        })}
      </div>
    </div>
  );
}

/** The harnesses a skill is selected for, as one short phrase. */
function harnessSummary(skill: SkillSummary, t: TFunction<["library", "common"]>): string {
  const available = skill.installs.filter((install) => ALL_HARNESSES.includes(install.harness));
  const enabled = available.filter((install) => install.enabled);
  if (enabled.length === 0) return t("skills.row.harnessesNone");
  if (enabled.length === available.length) return t("skills.row.harnessesAll");
  if (enabled.length <= 2) {
    return formatList(
      enabled.map((install) => HARNESS_LABELS[install.harness]),
      "unit",
      "short",
    );
  }
  return t("skills.row.harnessesCount", { count: enabled.length });
}

/** A copy that is behind the registry, or selected but missing. */
function drifted(skill: SkillSummary, install: SkillInstallState): boolean {
  if (!install.enabled) return false;
  return !install.installed || (install.version !== null && install.version !== skill.version);
}

/**
 * One menu replaces the four switches: a check per harness, with the copy's
 * version at the end of the row. A copy that differs from the registry is the
 * only thing that takes colour, and only inside the menu and as one small mark
 * on the trigger.
 */
/** Which harnesses read another harness's skill folder (OpenCode reads Claude Code's). */
const NO_AVAILABILITY: SkillHarnessAvailability[] = [];

function HarnessPicker({ skill }: { skill: SkillSummary }) {
  const pending = useSkills((state) => state.pending);
  const availability = useSkills((state) => state.inventory?.harnesses ?? NO_AVAILABILITY);
  const { t } = useTranslation(["library", "common"]);
  const installs = new Map<HarnessKind, SkillInstallState>(
    skill.installs.map((install) => [install.harness, install]),
  );
  const drift = skill.installs.some((install) => drifted(skill, install));
  return (
    <Menu>
      <MenuTrigger
        className="q-btn ghost q-skill-harnesses"
        aria-label={t("skills.row.harnessesFor", {
          skill: skill.name,
          harnesses: harnessSummary(skill, t),
        })}
      >
        {drift ? (
          <span
            className="q-skill-drift"
            title={t("skills.row.driftTitle")}
            role="img"
            aria-label={t("skills.row.driftTitle")}
          />
        ) : null}
        <span className="truncate">{harnessSummary(skill, t)}</span>
        <ChevronDownIcon className="q-icon s14 q-faint" aria-hidden />
      </MenuTrigger>
      <MenuContent align="end" className="w-64">
        <MenuGroup aria-label={t("skills.row.harnessesFor", { skill: skill.name, harnesses: "" })}>
          {ALL_HARNESSES.map((harness) => {
            const install = installs.get(harness);
            const enabled = install?.enabled ?? false;
            const off = !install;
            const late = install ? drifted(skill, install) : false;
            // Not selected here, but this harness also reads the folder of
            // one that is: the agent still sees the skill.
            const via = enabled
              ? undefined
              : availability
                  .find((entry) => entry.harness === harness)
                  ?.also_reads.find((other) => installs.get(other)?.enabled);
            const trailing = via
              ? t("skills.row.via", { harness: HARNESS_LABELS[via] })
              : off
                ? t("skills.row.noFolder")
                : install.enabled && !install.installed
                  ? t("skills.row.missing")
                  : install.version
                    ? shortVersion(install.version)
                    : null;
            return (
              <MenuCheckboxItem
                key={harness}
                value={harness}
                checked={enabled}
                disabled={off || Boolean(pending[`${skill.id}:${harness}`])}
                onCheckedChange={() => {
                  if (install) void setSkillEnabled(skill.id, harness, !enabled);
                }}
              >
                <span
                  className="flex min-w-0 items-center justify-between gap-3"
                  title={
                    via
                      ? t("skills.row.viaTitle", {
                          harness: HARNESS_LABELS[harness],
                          other: HARNESS_LABELS[via],
                        })
                      : off
                        ? t("skills.row.noDirectory", { harness: HARNESS_LABELS[harness] })
                        : late
                          ? t("skills.row.driftFor", {
                              harness: HARNESS_LABELS[harness],
                              version: install.installed
                                ? shortVersion(install.version)
                                : t("skills.row.notInstalled"),
                              current: shortVersion(skill.version),
                            })
                          : undefined
                  }
                >
                  <span className="truncate">{HARNESS_LABELS[harness]}</span>
                  {trailing ? (
                    <span className={cn("text-xs", !via && "q-mono", late ? "q-warn" : "q-faint")}>
                      {trailing}
                    </span>
                  ) : null}
                </span>
              </MenuCheckboxItem>
            );
          })}
        </MenuGroup>
      </MenuContent>
    </Menu>
  );
}

function SkillRow({
  skill,
  isPhone,
  onOpen,
}: {
  skill: SkillSummary;
  isPhone: boolean;
  onOpen: () => void;
}) {
  const { t } = useTranslation(["library", "common"]);
  return (
    <div className="q-li q-skill-row">
      <button type="button" className="grow min-w-0 text-left" onClick={onOpen}>
        <div className="t flex min-w-0 items-center gap-2">
          <span className="truncate">{skill.name}</span>
          <span className="q-mono text-xs q-faint shrink-0">v{shortVersion(skill.version)}</span>
          {skill.conflicts > 0 ? (
            <span className="q-badge warn shrink-0">
              <TriangleAlertIcon className="q-icon s14" aria-hidden />{" "}
              {t("skills.row.conflicts", { count: skill.conflicts })}
            </span>
          ) : null}
        </div>
        {skill.description ? (
          <TruncatedText className="q-skill-desc">{skill.description}</TruncatedText>
        ) : null}
      </button>
      <HarnessPicker skill={skill} />
      {isPhone ? null : <ChevronRightIcon className="q-icon s14 q-faint q-li-chev" aria-hidden />}
    </div>
  );
}

function SkeletonList({ label }: { label: string }) {
  return (
    <LoadingState label={label} bodyClassName="q-list">
      {[0, 1, 2].map((row) => (
        <div className="q-li" key={row} style={{ pointerEvents: "none" }}>
          <Skeleton shape="block" width={26} height={26} />
          <div className="grow">
            <Skeleton width={`${44 + row * 10}%`} height={12} />
            <Skeleton width={`${62 - row * 8}%`} height={9} style={{ marginTop: 6 }} />
            <Skeleton width="38%" height={8} style={{ marginTop: 6 }} />
          </div>
          <Skeleton shape="block" className="w-45 h-6" />
        </div>
      ))}
    </LoadingState>
  );
}

/**
 * The summary line's placeholder while the registry is first read. The list
 * below announces the load, so this bar only waits and shows.
 */
function SummarySkeleton({ width }: { width: number }) {
  return (
    // The summary's own 18 px line (desktop and phone), as a fixed height
    // rather than `1lh`, which older WebKit and Chromium do not support; the
    // heading block does not move when the words replace the bar.
    <span className="q-skel-wait flex h-4.5 items-center">
      <Skeleton width={width} height={10} />
    </span>
  );
}

export function SkillsPage() {
  const isPhone = useIsPhone();
  const localHost = useApp((state) => state.localHostId);
  const inventory = useSkills((state) => state.inventory);
  const loading = useSkills((state) => state.loading);
  const error = useSkills((state) => state.error);
  const errorAction = useSkills((state) => state.errorAction);
  const { t } = useTranslation(["library", "settings", "dialogs", "common"]);
  const conflicts = useSkills((state) => state.conflicts);
  const [addOpen, setAddOpen] = useState(false);
  const [importOpen, setImportOpen] = useState(false);
  const [details, setDetails] = useState<SkillSummary | null>(null);
  const preview = useSkills((state) => state.preview);
  const [foundDismissed, setFoundDismissed] = useState(false);

  useEffect(() => {
    ensureSkillEvents();
  }, []);

  // Look for skills the harnesses already have, so the page can offer to
  // bring them in. The scan only reads.
  useEffect(() => {
    if (localHost) void previewSkillImport({ quiet: true });
  }, [localHost]);
  const unmanaged = preview?.candidates.filter(isUnmanagedCandidate) ?? [];

  // A deep link can mount this page before the daemon's hello reports the
  // local host; retry as soon as it arrives instead of leaving the error up.
  useEffect(() => {
    if (localHost) void loadSkills();
  }, [localHost]);

  const skills = inventory?.skills ?? [];
  const detected = inventory?.harnesses.filter((entry) => entry.detected).length ?? 0;

  return (
    <>
      <main className="q-main" aria-label={t("settings:nav.skills")}>
        {isPhone ? (
          <PhoneLargeTitle
            title={t("settings:nav.skills")}
            back={<PhoneSettingsBack />}
            summary={
              loading && !inventory ? (
                <SummarySkeleton width={150} />
              ) : (
                t("skills.summaryShort", { installed: skills.length, count: detected })
              )
            }
            actions={
              <>
                <PhoneNavButton
                  label={t("skills.findExisting")}
                  onClick={() => setImportOpen(true)}
                >
                  <DownloadIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
                </PhoneNavButton>
                <PhoneNavButton
                  label={t("dialogs:skills.add.submit")}
                  onClick={() => setAddOpen(true)}
                >
                  <PlusIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
                </PhoneNavButton>
              </>
            }
          />
        ) : null}
        <div className="q-page">
          <div className="q-form wide">
            {isPhone ? null : (
              <div className="mb-5 flex flex-wrap items-start gap-3">
                <div className="grow basis-0">
                  <h1 className="text-xl font-semibold">{t("settings:nav.skills")}</h1>
                  <div className="q-muted mt-1">
                    {loading && !inventory ? (
                      <SummarySkeleton width={260} />
                    ) : (
                      t("skills.summary", { installed: skills.length, count: detected })
                    )}
                  </div>
                </div>
                <Button variant="secondary" onClick={() => setImportOpen(true)}>
                  <DownloadIcon className="q-icon s14" aria-hidden /> {t("skills.findExisting")}
                </Button>
                <Button onClick={() => setAddOpen(true)}>
                  <PlusIcon className="q-icon s14" aria-hidden /> {t("dialogs:skills.add.submit")}
                </Button>
              </div>
            )}

            <SyncBanner />

            {unmanaged.length > 0 && !foundDismissed && !inventory?.managed ? (
              <div className="q-banner q-banner-stack" style={{ margin: "0 0 18px" }} role="status">
                <span className="ic">
                  <BlocksIcon className="q-icon s14" aria-hidden />
                </span>
                <span className="grow">
                  <b>
                    {unmanaged.length === 1
                      ? t("skills.found.one", { name: unmanaged[0]?.name ?? "" })
                      : t("skills.found.many", { count: unmanaged.length })}
                  </b>{" "}
                  {unmanaged.length === 1
                    ? t("skills.found.bringOne")
                    : t("skills.found.bringMany")}
                </span>
                <Button variant="ghost" size="sm" onClick={() => setFoundDismissed(true)}>
                  {t("skills.found.notNow")}
                </Button>
                <Button size="sm" onClick={() => setImportOpen(true)}>
                  {t("skills.found.review")}
                </Button>
              </div>
            ) : null}

            <LibraryErrorBanner
              error={error}
              action={errorAction}
              style={{ margin: "0 0 18px" }}
              onRetry={() => void loadSkills({ force: true })}
            />

            {/* Managed mode is a Labs feature (ADR-076); off, the page has none of it. */}
            {inventory?.managed_labs ? <ManagedMode /> : null}

            <Conflicts conflicts={conflicts} />

            <div className="q-sec" style={{ marginTop: conflicts.length > 0 ? 24 : 0 }}>
              <div className="q-sec-h">
                <h2>{t("skills.installed.title")}</h2>
                {isPhone ? null : <span className="aside">{t("skills.installed.aside")}</span>}
              </div>
              {loading && !inventory ? (
                <SkeletonList label={t("skills.loading")} />
              ) : skills.length === 0 ? (
                <div className="q-empty">
                  <h3>{t("skills.installed.emptyTitle")}</h3>
                  <p>{t("skills.installed.emptyBody")}</p>
                  <div className="flex gap-2">
                    <Button onClick={() => setAddOpen(true)}>
                      <PlusIcon className="q-icon s14" aria-hidden />{" "}
                      {t("dialogs:skills.add.submit")}
                    </Button>
                    <Button variant="secondary" onClick={() => setImportOpen(true)}>
                      <DownloadIcon className="q-icon s14" aria-hidden /> {t("skills.import")}
                    </Button>
                  </div>
                </div>
              ) : (
                <div className="q-list">
                  {skills.map((skill) => (
                    <SkillRow
                      key={skill.id}
                      skill={skill}
                      isPhone={isPhone}
                      onOpen={() => setDetails(skill)}
                    />
                  ))}
                </div>
              )}
            </div>

            <DisabledSkills />

            {inventory && inventory.harnesses.length > 0 ? (
              <div className="q-sec">
                <div className="q-sec-h">
                  <h2>{t("skills.directories.title")}</h2>
                  <span className="aside">{t("skills.directories.aside")}</span>
                </div>
                <div className="q-list">
                  {inventory.harnesses.map((entry) => (
                    <div className="q-li" key={entry.harness}>
                      <span
                        className={cn("inline-flex", entry.detected ? "q-ok" : "q-faint")}
                        aria-hidden
                      >
                        {entry.detected ? (
                          <CheckCircle2Icon className="q-icon s14" />
                        ) : (
                          <WifiOffIcon className="q-icon s14" />
                        )}
                      </span>
                      <div className="grow">
                        <div className="t">{HARNESS_LABELS[entry.harness]}</div>
                        <div className="s q-mono">
                          {entry.user_root ?? t("skills.directories.noUserRoot")}
                        </div>
                      </div>
                      <span className="q-faint" style={{ fontSize: 12 }}>
                        {entry.detected
                          ? t("skills.directories.detected")
                          : t("skills.directories.notInstalled")}
                      </span>
                    </div>
                  ))}
                </div>
              </div>
            ) : null}
          </div>
        </div>
      </main>

      <SkillAddDialog open={addOpen} onClose={() => setAddOpen(false)} />
      <SkillImportDialog open={importOpen} onClose={() => setImportOpen(false)} />
      <SkillDetailsDialog
        open={Boolean(details)}
        skill={details}
        onClose={() => setDetails(null)}
      />
    </>
  );
}
