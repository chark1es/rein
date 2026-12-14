import {
  ChevronRightIcon,
  CloudOffIcon,
  CopyIcon,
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
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { TruncatedText } from "@/components/ui/tooltip";
import type {
  SkillConflict,
  SkillDuplicate,
  SkillInventory,
  SkillPlace,
  SkillSummary,
  SkillTwin,
} from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { useNow } from "@/hooks/use-now";
import { HARNESS_LABELS } from "@/lib/entities";
import { formatList, formatRelativeTime } from "@/lib/i18n";
import { navigate, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { useRemote } from "../remote/remoteStore";
import { homePath, placeLabel, rowSource, shortVersion } from "./labels";
import { DisabledSkills, ManagedMode } from "./ManagedSkills";
import { SkillAddDialog, SkillDetailsDialog, SkillImportDialog } from "./SkillDialogs";
import {
  ensureSkillEvents,
  isSkillOn,
  loadSkills,
  resolveSkillConflict,
  resolveSkillDuplicate,
  setSkillOn,
  skillNeedsAttention,
  useSkills,
} from "./store";

/**
 * Sync runs by itself (ADR-130); this line only says where it stands. Skill
 * sync runs on the computer, under the daemon's own rein-connect session: the
 * app's sign-in does not carry over, and the line says so. Another machine's
 * change arrives within seconds (ADR-135), and the line follows it. While the
 * account's sync switch is off, the line says so and links to it.
 */
function SyncStatusLine() {
  const sync = useSkills((state) => state.sync);
  const conflicts = useSkills((state) => state.conflicts.length);
  const connection = useApp((state) => state.connection.status);
  const appSignedIn = useRemote((state) => state.user !== null);
  const connectUrl = useRemote((state) => state.connectUrl);
  const now = useNow();
  const { t } = useTranslation(["library", "common"]);
  if (!sync && connection !== "offline") return null;

  let icon = <RotateCwIcon className="q-icon s14" aria-hidden />;
  let tone = "q-faint";
  let text: React.ReactNode;
  if (connection === "offline") {
    icon = <WifiOffIcon className="q-icon s14" aria-hidden />;
    text = t("skills.sync.appOffline");
  } else if (sync?.state === "signed_out") {
    icon = <LogInIcon className="q-icon s14" aria-hidden />;
    text = (
      <>
        {appSignedIn ? t("skills.sync.signedOutApp") : t("skills.sync.signedOutDaemon")}{" "}
        <Trans
          t={t}
          i18nKey="skills.sync.signedOutHint"
          values={{ command: `reind login --connect ${connectUrl}` }}
          components={{ code: <span className="q-mono" /> }}
        />
      </>
    );
  } else if (sync?.state === "off") {
    icon = <CloudOffIcon className="q-icon s14" aria-hidden />;
    text = (
      <>
        {t("skills.sync.off")}{" "}
        <button
          type="button"
          className="q-link"
          onClick={() =>
            navigate({ kind: "placeholder", surface: "settings", path: "/settings/account" })
          }
        >
          {t("skills.sync.openSettings")}
        </button>
      </>
    );
  } else if (sync?.state === "blocked" && sync.last_sync && (sync.blocked?.length ?? 0) > 1) {
    // Everything else synced; several skills stayed here, each with what
    // to fix (ADR-135).
    const blocked = sync.blocked ?? [];
    icon = <TriangleAlertIcon className="q-icon s14" aria-hidden />;
    tone = "q-warn";
    text = (
      <>
        {t("skills.sync.blockedSkills", {
          when: formatRelativeTime(sync.last_sync, now),
          count: blocked.length,
        })}
        <ul className="q-skill-sync-list">
          {blocked.map((skill) => (
            <li key={skill.name}>
              <span className="q-mono">{skill.name}</span>
              {skill.hint ? ` · ${skill.hint}` : null}
            </li>
          ))}
        </ul>
      </>
    );
  } else if (sync?.state === "blocked" && sync.last_sync) {
    // Everything else synced; one skill stayed here (ADR-135).
    icon = <TriangleAlertIcon className="q-icon s14" aria-hidden />;
    tone = "q-warn";
    text = t("skills.sync.blockedSkill", {
      when: formatRelativeTime(sync.last_sync, now),
      names: sync.message ?? "",
      hint: sync.hint ?? "",
    });
  } else if (sync?.state === "blocked") {
    icon = <TriangleAlertIcon className="q-icon s14" aria-hidden />;
    tone = "q-warn";
    text = t("skills.sync.blocked", { hint: sync.hint ?? sync.message ?? "" });
  } else if (sync?.state === "offline") {
    icon = <WifiOffIcon className="q-icon s14" aria-hidden />;
    text = t("skills.sync.offline");
  } else if (sync?.state === "syncing") {
    text = t("skills.sync.syncing");
  } else if (sync?.last_sync) {
    tone = "q-ok";
    text = t("skills.sync.synced", { when: formatRelativeTime(sync.last_sync, now) });
  } else {
    text = t("skills.sync.waiting");
  }
  return (
    <div className="q-skill-sync" role="status">
      <span className={cn("inline-flex", tone)}>{icon}</span>
      <span className="grow">
        {text}
        {conflicts > 0 ? (
          <span className="q-warn"> · {t("skills.sync.conflicts", { count: conflicts })}</span>
        ) : null}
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

function PlaceDetail({
  place,
  recommended,
  inventory,
}: {
  place: SkillPlace;
  recommended: boolean;
  inventory: SkillInventory | null;
}) {
  const { t } = useTranslation(["library", "common"]);
  return (
    <span className="min-w-0 grow">
      <span className="q-mono block truncate text-xs">{homePath(place.path, inventory)}</span>
      <span className="q-faint text-xs">
        {[
          placeLabel(place, t),
          place.version
            ? t("skills.place.version", { version: shortVersion(place.version) })
            : null,
          recommended ? t("skills.duplicates.recommended") : null,
        ]
          .filter(Boolean)
          .join(" · ")}
      </span>
    </span>
  );
}

function DuplicateCard({ duplicate }: { duplicate: SkillDuplicate }) {
  const isPhone = useIsPhone();
  const { t } = useTranslation(["library", "common"]);
  const inventory = useSkills((state) => state.inventory);
  const pending = useSkills((state) => Boolean(state.pending[`duplicate:${duplicate.name}`]));
  const [keep, setKeep] = useState(duplicate.places[0]?.path ?? "");
  const harnesses = formatList(duplicate.harnesses.map((harness) => HARNESS_LABELS[harness]));
  const group = `dup-${duplicate.name}`;
  return (
    <div className="q-conflict q-skill-dup">
      <CopyIcon className="q-icon q-warn" aria-hidden />
      {/* On a phone the text takes the row and the button wraps below it. */}
      <div className="grow min-w-0" style={{ minWidth: isPhone ? "calc(100% - 28px)" : undefined }}>
        <div className="t">
          {t("skills.duplicates.loadedTwice", { name: duplicate.name, harnesses })}
        </div>
        <div className="q-muted text-xs mt-0.5">
          {duplicate.same_version
            ? t("skills.duplicates.sameVersion")
            : t("skills.duplicates.differentVersions")}
        </div>
        <fieldset className="q-skill-dup-places">
          <legend className="sr-only">
            {t("skills.duplicates.keepWhich", { name: duplicate.name })}
          </legend>
          {duplicate.places.map((place, index) => {
            const detail = (
              <PlaceDetail
                key={place.path}
                place={place}
                recommended={index === 0 && !duplicate.same_version}
                inventory={inventory}
              />
            );
            // Same version: nothing to choose, so the folders are only listed.
            return duplicate.same_version ? (
              <div key={place.path} className="q-skill-dup-place">
                {detail}
              </div>
            ) : (
              <label key={place.path} className="q-skill-dup-place">
                <input
                  type="radio"
                  name={group}
                  checked={keep === place.path}
                  onChange={() => setKeep(place.path)}
                />
                {detail}
              </label>
            );
          })}
        </fieldset>
      </div>
      <Button
        variant="secondary"
        size="sm"
        disabled={pending || !keep}
        onClick={() => void resolveSkillDuplicate(duplicate.name, keep)}
      >
        {pending
          ? t("skills.duplicates.fixing")
          : duplicate.same_version
            ? t("skills.duplicates.fix")
            : t("skills.duplicates.keepSelected")}
      </Button>
    </div>
  );
}

function Duplicates({ duplicates, twins }: { duplicates: SkillDuplicate[]; twins: SkillTwin[] }) {
  const { t } = useTranslation(["library", "common"]);
  if (duplicates.length === 0 && twins.length === 0) return null;
  return (
    <div className="q-sec">
      <div className="q-sec-h">
        <h2>{t("skills.duplicates.title")}</h2>
        <span className="aside">{t("skills.duplicates.aside")}</span>
      </div>
      <div className="flex flex-col gap-2">
        {duplicates.map((duplicate) => (
          <DuplicateCard key={duplicate.name} duplicate={duplicate} />
        ))}
        {twins.map((twin) => (
          <div className="q-skill-twin" key={twin.skill_ids.join(":")}>
            <CopyIcon className="q-icon s14 q-faint" aria-hidden />
            <span>{t("skills.duplicates.twins", { names: formatList(twin.names) })}</span>
          </div>
        ))}
      </div>
    </div>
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
  const inventory = useSkills((state) => state.inventory);
  const pending = useSkills((state) => Boolean(state.pending[`${skill.id}:on`]));
  const on = isSkillOn(skill);
  const attention = skillNeedsAttention(skill, inventory);
  return (
    <div className={cn("q-li q-skill-row", !on && "q-li-off")}>
      <button type="button" className="grow min-w-0 text-left" onClick={onOpen}>
        <div className="t flex min-w-0 items-center gap-2">
          <span className="truncate">{skill.name}</span>
          {attention ? (
            <span
              className="q-skill-drift"
              role="img"
              aria-label={t("skills.row.attention")}
              title={t("skills.row.attention")}
            />
          ) : null}
        </div>
        {skill.description ? (
          <TruncatedText className="q-skill-desc">{skill.description}</TruncatedText>
        ) : null}
        <div className="q-skill-src">{rowSource(skill, t)}</div>
      </button>
      <Switch
        checked={on}
        disabled={pending}
        aria-label={t("skills.row.toggle", { name: skill.name })}
        onCheckedChange={(next) => void setSkillOn(skill.id, next)}
      />
      {isPhone ? null : <ChevronRightIcon className="q-icon s14 q-faint q-li-chev" aria-hidden />}
    </div>
  );
}

function SkeletonList({ label }: { label: string }) {
  return (
    <LoadingState label={label} bodyClassName="q-list">
      {[0, 1, 2].map((row) => (
        <div className="q-li" key={row} style={{ pointerEvents: "none" }}>
          <div className="grow">
            <Skeleton width={`${44 + row * 10}%`} height={12} />
            <Skeleton width={`${62 - row * 8}%`} height={9} style={{ marginTop: 6 }} />
            <Skeleton width="38%" height={8} style={{ marginTop: 6 }} />
          </div>
          <Skeleton shape="block" width={32} height={18} style={{ borderRadius: 9 }} />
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

/** Which folders each harness reads, folded away: rarely needed, never hidden. */
function Folders({ inventory }: { inventory: SkillInventory }) {
  const { t } = useTranslation(["library", "common"]);
  return (
    <details className="q-skill-folders">
      <summary>
        <ChevronRightIcon className="q-icon s14 q-faint q-skill-folders-chev" aria-hidden />
        {t("skills.directories.title")}
      </summary>
      <div className="q-list">
        {inventory.harnesses.map((entry) => (
          <div className="q-li" key={entry.harness}>
            <div className="grow min-w-0">
              <div className="t">
                {HARNESS_LABELS[entry.harness]}{" "}
                <span className="q-faint text-xs">
                  ·{" "}
                  {entry.detected
                    ? t("skills.directories.detected")
                    : t("skills.directories.notInstalled")}
                </span>
              </div>
              {entry.reads.length > 0 ? (
                entry.reads.map((root) => (
                  <div className="s q-mono truncate" key={root}>
                    {homePath(root, inventory)}
                    {root === inventory.shared_root ? ` · ${t("skills.directories.shared")}` : null}
                  </div>
                ))
              ) : (
                <div className="s">{t("skills.directories.noUserRoot")}</div>
              )}
            </div>
          </div>
        ))}
      </div>
      {inventory.links ? null : (
        <p className="q-faint text-xs">{t("skills.directories.noLinks")}</p>
      )}
    </details>
  );
}

export function SkillsPage() {
  const isPhone = useIsPhone();
  const localHost = useApp((state) => state.localHostId);
  const inventory = useSkills((state) => state.inventory);
  const loading = useSkills((state) => state.loading);
  const error = useSkills((state) => state.error);
  const errorAction = useSkills((state) => state.errorAction);
  const { t } = useTranslation(["library", "sidebar", "dialogs", "common"]);
  const conflicts = useSkills((state) => state.conflicts);
  const [addOpen, setAddOpen] = useState(false);
  const [importOpen, setImportOpen] = useState(false);
  const [detailsId, setDetailsId] = useState<string | null>(null);
  // The dialog follows the live row, so a change made in it shows at once.
  const details = inventory?.skills.find((skill) => skill.id === detailsId) ?? null;

  useEffect(() => {
    ensureSkillEvents();
  }, []);

  // A deep link can mount this page before the daemon's hello reports the
  // local host; retry as soon as it arrives instead of leaving the error up.
  useEffect(() => {
    if (localHost) void loadSkills();
  }, [localHost]);

  const skills = inventory?.skills ?? [];
  const detected = (inventory?.harnesses ?? [])
    .filter((entry) => entry.detected)
    .map((entry) => HARNESS_LABELS[entry.harness]);
  const summary =
    detected.length === 0
      ? t("skills.summaryNone", { count: skills.length })
      : t("skills.summary", { count: skills.length, harnesses: formatList(detected) });

  return (
    <>
      <main className="q-main" aria-label={t("sidebar:settingsNav.skills")}>
        {isPhone ? (
          <PhoneLargeTitle
            title={t("sidebar:settingsNav.skills")}
            back={<PhoneSettingsBack />}
            summary={loading && !inventory ? <SummarySkeleton width={150} /> : summary}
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
                  <h1 className="text-xl font-semibold">{t("sidebar:settingsNav.skills")}</h1>
                  <div className="q-muted mt-1">
                    {loading && !inventory ? <SummarySkeleton width={260} /> : summary}
                  </div>
                </div>
                <Button variant="ghost" onClick={() => setImportOpen(true)}>
                  <DownloadIcon className="q-icon s14" aria-hidden /> {t("skills.findExisting")}
                </Button>
                <Button onClick={() => setAddOpen(true)}>
                  <PlusIcon className="q-icon s14" aria-hidden /> {t("dialogs:skills.add.submit")}
                </Button>
              </div>
            )}

            <SyncStatusLine />

            <LibraryErrorBanner
              error={error}
              action={errorAction}
              style={{ margin: "0 0 18px" }}
              onRetry={() => void loadSkills({ force: true })}
            />

            {/* Managed mode is a Labs feature (ADR-076); off, the page has none of it. */}
            {inventory?.managed_labs ? <ManagedMode /> : null}

            <Conflicts conflicts={conflicts} />
            <Duplicates duplicates={inventory?.duplicates ?? []} twins={inventory?.twins ?? []} />

            <div className="q-sec">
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
                  </div>
                </div>
              ) : (
                <div className="q-list">
                  {skills.map((skill) => (
                    <SkillRow
                      key={skill.id}
                      skill={skill}
                      isPhone={isPhone}
                      onOpen={() => setDetailsId(skill.id)}
                    />
                  ))}
                </div>
              )}
            </div>

            <DisabledSkills />

            {inventory && inventory.harnesses.length > 0 ? <Folders inventory={inventory} /> : null}
          </div>
        </div>
      </main>

      <SkillAddDialog open={addOpen} onClose={() => setAddOpen(false)} />
      <SkillImportDialog open={importOpen} onClose={() => setImportOpen(false)} />
      <SkillDetailsDialog
        open={Boolean(details)}
        skill={details}
        onClose={() => setDetailsId(null)}
      />
    </>
  );
}
