import {
  ArrowRightIcon,
  CheckIcon,
  FolderIcon,
  GitBranchIcon,
  PackageIcon,
  Trash2Icon,
  TriangleAlertIcon,
} from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import type {
  HarnessKind,
  ProtoError,
  SkillDiff,
  SkillImportCandidate,
  SkillImportPreview,
  SkillInstallState,
  SkillPackageEntry,
  SkillSource,
  SkillSummary,
} from "@/gen";
import { useOpenedOn } from "@/hooks/use-opened-on";
import { HARNESS_LABELS } from "@/lib/entities";
import { formatDateTime, formatList, formatNumber, i18n } from "@/lib/i18n";
import { formatRelativeTime } from "@/lib/i18n/durations";
import { useApp } from "@/lib/store/appStore";
import { frontOwner } from "@/lib/store/pageOwner";
import { cn } from "@/lib/utils";
import { homePath, placeLabel } from "./labels";
import { parseSkillsShInput } from "./skillsSh";
import {
  addSkill,
  addSkillPackage,
  commitSkillImport,
  diffSkill,
  getSkillsState,
  isUnmanagedCandidate,
  listSkillPackage,
  previewSkillImport,
  removeSkill,
  setSkillEnabled,
  useSkills,
} from "./store";

const ALL_HARNESSES: HarnessKind[] = ["claude_code", "codex", "opencode", "antigravity"];
const NO_AVAILABILITY: never[] = [];
/** An example repository for the placeholder: a URL, the same in every language. */
const EXAMPLE_REPO = "git@github.com:acme/skills.git";
/** An example skills.sh package for the placeholder, the same in every language. */
const EXAMPLE_PACKAGE = "vercel-labs/agent-skills";

function FieldLabel({
  children,
  htmlFor,
  hint,
}: {
  children: React.ReactNode;
  htmlFor?: string;
  hint?: string;
}) {
  return (
    <label htmlFor={htmlFor} className="flex items-baseline justify-between">
      <span className="text-xs text-[var(--fg-3)]">{children}</span>
      {hint ? <span className="text-xs text-[var(--fg-3)]">{hint}</span> : null}
    </label>
  );
}

/** A size with one decimal in the active language's digits; the unit stays B, KB or MB. */
function bytes(count: number): string {
  const tenth = { minimumFractionDigits: 1, maximumFractionDigits: 1 };
  if (count >= 1_048_576) return `${formatNumber(count / 1_048_576, tenth)} MB`;
  if (count >= 1024) return `${formatNumber(count / 1024, tenth)} KB`;
  return `${formatNumber(count)} B`;
}

export function sourceLabel(source: SkillSource): string {
  switch (source.type) {
    case "local_folder":
      return i18n.t("dialogs:skills.source.folder", { path: source.path });
    case "git":
      return source.commit && source.commit !== "HEAD"
        ? i18n.t("dialogs:skills.source.gitAt", {
            url: source.url,
            commit: source.commit.slice(0, 7),
          })
        : i18n.t("dialogs:skills.source.git", { url: source.url });
    case "harness_dir":
      return i18n.t("dialogs:skills.source.harness", { harness: HARNESS_LABELS[source.harness] });
    case "connect":
      return i18n.t("dialogs:skills.source.connect");
    case "skills_sh":
      return i18n.t("dialogs:skills.source.skillsSh", {
        package: source.package,
        skill: source.skill,
      });
  }
}

// ---------------------------------------------------------------------------
// Add
// ---------------------------------------------------------------------------

export function SkillAddDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const [mode, setMode] = useState<"skills_sh" | "local_folder" | "git">("skills_sh");
  const [pkg, setPkg] = useState("");
  const [path, setPath] = useState("");
  const [url, setUrl] = useState("");
  const [commit, setCommit] = useState("");
  const [subdir, setSubdir] = useState("");
  const [name, setName] = useState("");
  const { t } = useTranslation(["dialogs", "common", "shell"]);
  // What is typed stays to be copied, though it is sent to no other computer.
  const isReplaced = useOpenedOn(open);
  const [busy, setBusy] = useState(false);
  const [listing, setListing] = useState(false);
  const [offered, setOffered] = useState<SkillPackageEntry[] | null>(null);
  const [picked, setPicked] = useState<Record<string, boolean>>({});
  const [problem, setProblem] = useState<
    | { kind: "noFolder" | "noRepo" | "noPackage" | "badPackage" | "secret" | "pickOne" }
    | { kind: "daemon"; message: string }
    | null
  >(null);

  useEffect(() => {
    if (!open) return;
    setMode("skills_sh");
    setPkg("");
    setPath("");
    setUrl("");
    setCommit("");
    setSubdir("");
    setName("");
    setBusy(false);
    setListing(false);
    setOffered(null);
    setPicked({});
    setProblem(null);
  }, [open]);

  const parsed = mode === "skills_sh" ? parseSkillsShInput(pkg) : null;
  // A new package means a new list.
  // biome-ignore lint/correctness/useExhaustiveDependencies: reset when the package changes
  useEffect(() => {
    setOffered(null);
    setPicked({});
  }, [parsed?.package]);

  const chosenSkills = (): string[] => {
    const fromList = Object.entries(picked)
      .filter(([, on]) => on)
      .map(([skill]) => skill);
    return Array.from(new Set([...(parsed?.skills ?? []), ...fromList]));
  };

  const listPackage = async () => {
    if (!parsed) {
      setProblem({ kind: pkg.trim() ? "badPackage" : "noPackage" });
      return;
    }
    setListing(true);
    setProblem(null);
    const result = await listSkillPackage(parsed.package);
    setListing(false);
    if ("error" in result) {
      setProblem({
        kind: "daemon",
        message: [result.error.message, result.error.hint].filter(Boolean).join(" "),
      });
      return;
    }
    setOffered(result.skills);
    setPicked(Object.fromEntries((parsed.skills ?? []).map((skill) => [skill, true])));
  };

  const submit = async () => {
    setProblem(null);
    if (mode === "skills_sh") {
      if (!parsed) {
        setProblem({ kind: pkg.trim() ? "badPackage" : "noPackage" });
        return;
      }
      const skills = chosenSkills();
      if (offered && offered.length > 1 && skills.length === 0) {
        setProblem({ kind: "pickOne" });
        return;
      }
      setBusy(true);
      const result = await addSkillPackage(parsed.package, skills);
      setBusy(false);
      if ("error" in result) {
        setProblem({
          kind: "daemon",
          message: [result.error.message, result.error.hint].filter(Boolean).join(" "),
        });
        return;
      }
      onClose();
      return;
    }
    if (mode === "local_folder" && !path.trim()) {
      setProblem({ kind: "noFolder" });
      return;
    }
    if (mode === "git" && !url.trim()) {
      setProblem({ kind: "noRepo" });
      return;
    }
    const source: SkillSource =
      mode === "local_folder"
        ? { type: "local_folder", path: path.trim() }
        : {
            type: "git",
            url: url.trim(),
            commit: commit.trim() || "HEAD",
            subdir: subdir.trim() || null,
          };
    // On for every harness this computer has, like the switch.
    const detected = (getSkillsState().inventory?.harnesses ?? NO_AVAILABILITY)
      .filter((entry) => entry.detected)
      .map((entry) => entry.harness);
    setBusy(true);
    const added = await addSkill({
      source,
      harnesses: detected.length > 0 ? detected : ALL_HARNESSES,
      name: name.trim() || null,
    });
    setBusy(false);
    if (added) onClose();
    else setProblem({ kind: "secret" });
  };

  const preview = parsed
    ? parsed.skills.length > 0
      ? t("skills.add.skillsSh.willInstall", {
          skills: formatList(parsed.skills),
          package: parsed.package,
        })
      : t("skills.add.skillsSh.willInstallPackage", { package: parsed.package })
    : null;

  return (
    <Dialog open={open} onOpenChange={(value) => (value ? undefined : onClose())}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("skills.add.title")}</DialogTitle>
          <DialogDescription>{t("skills.add.description")}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <div className="grid gap-3">
            <div className="flex flex-col gap-1">
              <FieldLabel>{t("skills.add.source")}</FieldLabel>
              <SegmentedControl
                className="self-start"
                aria-label={t("skills.add.sourceLabel")}
                value={mode}
                onValueChange={(value) => {
                  if (value === "skills_sh" || value === "local_folder" || value === "git") {
                    setMode(value);
                    setProblem(null);
                  }
                }}
              >
                <SegmentedControlItem value="skills_sh">
                  <PackageIcon aria-hidden /> {t("skills.add.skillsShTab")}
                </SegmentedControlItem>
                <SegmentedControlItem value="local_folder">
                  <FolderIcon aria-hidden /> {t("skills.add.folder")}
                </SegmentedControlItem>
                <SegmentedControlItem value="git">
                  <GitBranchIcon aria-hidden /> {t("skills.add.git")}
                </SegmentedControlItem>
              </SegmentedControl>
            </div>

            {mode === "skills_sh" ? (
              <div className="flex flex-col gap-1">
                <FieldLabel htmlFor="skill-package">{t("skills.add.skillsSh.field")}</FieldLabel>
                <div className="flex gap-2">
                  <Input
                    id="skill-package"
                    className="grow"
                    value={pkg}
                    onChange={(event) => setPkg(event.target.value)}
                    placeholder={EXAMPLE_PACKAGE}
                    spellCheck={false}
                    autoComplete="off"
                  />
                  <Button
                    variant="secondary"
                    onClick={() => void listPackage()}
                    disabled={isReplaced || listing || busy || !parsed}
                  >
                    <SwapLabel
                      labels={[t("skills.add.skillsSh.list"), t("skills.add.skillsSh.listing")]}
                      on={listing}
                    />
                  </Button>
                </div>
                <span className="text-xs text-[var(--fg-3)]">
                  {preview ?? t("skills.add.skillsSh.hint")}
                </span>
                {offered ? (
                  offered.length === 0 ? (
                    <span className="text-xs text-[var(--fg-3)]">
                      {t("skills.add.skillsSh.noneListed")}
                    </span>
                  ) : (
                    <fieldset className="q-list mt-1" style={{ maxHeight: 220, overflow: "auto" }}>
                      <legend className="sr-only">{t("skills.add.skillsSh.pick")}</legend>
                      {offered.map((entry) => (
                        <label className="q-li" key={entry.name}>
                          <input
                            type="checkbox"
                            className="q-check"
                            checked={Boolean(picked[entry.name])}
                            onChange={(event) =>
                              setPicked((current) => ({
                                ...current,
                                [entry.name]: event.target.checked,
                              }))
                            }
                          />
                          <span className="grow min-w-0">
                            <span className="t block">{entry.name}</span>
                            {entry.description ? (
                              <span className="s block truncate">{entry.description}</span>
                            ) : null}
                          </span>
                        </label>
                      ))}
                    </fieldset>
                  )
                ) : null}
              </div>
            ) : mode === "local_folder" ? (
              <div className="flex flex-col gap-1">
                <FieldLabel htmlFor="skill-path">{t("skills.add.folderField")}</FieldLabel>
                <Input
                  id="skill-path"
                  value={path}
                  onChange={(event) => setPath(event.target.value)}
                  placeholder="~/code/skills/release-notes"
                  spellCheck={false}
                  autoComplete="off"
                />
                <span className="text-xs text-[var(--fg-3)]">{t("skills.add.folderHint")}</span>
              </div>
            ) : (
              <>
                <div className="flex flex-col gap-1">
                  <FieldLabel htmlFor="skill-url">{t("fields.repository")}</FieldLabel>
                  <Input
                    id="skill-url"
                    value={url}
                    onChange={(event) => setUrl(event.target.value)}
                    placeholder={EXAMPLE_REPO}
                    spellCheck={false}
                    autoComplete="off"
                  />
                </div>
                <div className="grid gap-3 sm:grid-cols-2">
                  <div className="flex flex-col gap-1">
                    <FieldLabel htmlFor="skill-commit" hint={t("skills.add.commitHint")}>
                      {t("skills.add.commit")}
                    </FieldLabel>
                    <Input
                      id="skill-commit"
                      value={commit}
                      onChange={(event) => setCommit(event.target.value)}
                      placeholder="main"
                      spellCheck={false}
                      autoComplete="off"
                    />
                  </div>
                  <div className="flex flex-col gap-1">
                    <FieldLabel htmlFor="skill-subdir" hint={t("fields.optional")}>
                      {t("skills.add.subdir")}
                    </FieldLabel>
                    <Input
                      id="skill-subdir"
                      value={subdir}
                      onChange={(event) => setSubdir(event.target.value)}
                      placeholder="skills/release-notes"
                      spellCheck={false}
                      autoComplete="off"
                    />
                  </div>
                </div>
              </>
            )}

            {mode === "skills_sh" ? null : (
              <div className="flex flex-col gap-1">
                <FieldLabel htmlFor="skill-name" hint={t("fields.optional")}>
                  {t("skills.add.nameOverride")}
                </FieldLabel>
                <Input
                  id="skill-name"
                  value={name}
                  onChange={(event) => setName(event.target.value)}
                  placeholder="release-notes"
                  spellCheck={false}
                  autoComplete="off"
                />
              </div>
            )}

            {isReplaced ? (
              <div className="q-banner err" role="alert">
                {t("shell:computerReplaced.stays")}
              </div>
            ) : problem ? (
              <div className="q-banner err">
                {problem.kind === "secret"
                  ? t("skills.secretRefusal")
                  : problem.kind === "daemon"
                    ? problem.message
                    : t(`skills.add.problems.${problem.kind}`)}
              </div>
            ) : null}
          </div>
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            {t("common:cancel")}
          </Button>
          <Button onClick={() => void submit()} disabled={isReplaced || busy || listing}>
            <SwapLabel
              labels={[
                t("skills.add.submit"),
                t("skills.add.skillsSh.installing"),
                t("skills.add.adding"),
              ]}
              on={busy ? (mode === "skills_sh" ? 1 : 2) : 0}
            />
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

type CandidateKind = "new" | "unmanaged" | "managed" | "conflict";

function candidateKind(candidate: SkillImportCandidate): CandidateKind {
  if (candidate.conflict) return "conflict";
  if (candidate.managed) return "managed";
  return candidate.duplicate ? "unmanaged" : "new";
}

/** Each kind's badge tone; its label is `skills.import.kinds.<kind>`. */
const KIND_TONE: Record<CandidateKind, "warn" | "ok" | undefined> = {
  new: undefined,
  unmanaged: undefined,
  managed: "ok",
  conflict: "warn",
};

type ImportProblem =
  | { kind: "scanFailed"; message: string }
  | { kind: "scanFailedRetry" }
  | { kind: "partial" };

/**
 * Brings skills a harness already has into rein. New skills join the
 * registry (and so the rein-connect sync); with "Manage" on, rein also takes
 * over each folder so a newer version from another machine replaces it.
 */
export function SkillImportDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const [preview, setPreview] = useState<SkillImportPreview | null>(null);
  const [selected, setSelected] = useState<Record<string, boolean>>({});
  const { t } = useTranslation(["dialogs", "common"]);
  const [manageChoice, setManage] = useState(true);
  // In managed mode an unmarked folder is set aside by the next sweep, so
  // the daemon always takes imported folders over; the switch would lie.
  const managedMode = useSkills((state) => state.inventory?.managed ?? false);
  const manage = managedMode || manageChoice;
  const [busy, setBusy] = useState(false);
  // The folder scan is its own state: it shows placeholder rows, while
  // `busy` is the import the person started and says so on its button.
  const [scanning, setScanning] = useState(false);
  const [problem, setProblem] = useState<ImportProblem | null>(null);
  // Another computer in front has folders of its own: they are scanned instead.
  const owner = useApp(() => frontOwner());

  // biome-ignore lint/correctness/useExhaustiveDependencies: the scan is of the computer in front.
  useEffect(() => {
    if (!open) return;
    setPreview(null);
    setSelected({});
    setProblem(null);
    setManage(true);
    let cancelled = false;
    setScanning(true);
    let reason: ProtoError | null = null;
    void previewSkillImport({
      quiet: true,
      onError: (error) => {
        reason = error;
      },
    }).then((result) => {
      if (cancelled) return;
      setScanning(false);
      setPreview(result);
      if (!result) {
        // The daemon's own message and hint are shown as sent.
        const failure = reason as ProtoError | null;
        setProblem(
          failure
            ? {
                kind: "scanFailed",
                message: failure.hint ? `${failure.message} ${failure.hint}` : failure.message,
              }
            : { kind: "scanFailedRetry" },
        );
        return;
      }
      setSelected(
        Object.fromEntries(
          result.candidates.filter(isUnmanagedCandidate).map((candidate) => [candidate.id, true]),
        ),
      );
    });
    return () => {
      cancelled = true;
    };
  }, [open, owner]);

  const candidates = preview?.candidates ?? [];
  const selectable = (candidate: SkillImportCandidate) => {
    const kind = candidateKind(candidate);
    return kind === "new" || (kind === "unmanaged" && manage);
  };
  const chosen = candidates.filter((candidate) => selected[candidate.id] && selectable(candidate));
  const adding = chosen.filter((candidate) => !candidate.duplicate).length;
  const managing = manage ? chosen.length : 0;
  const pending = candidates.filter(isUnmanagedCandidate).length;

  const importNow = async () => {
    setBusy(true);
    const ok = await commitSkillImport(
      chosen.map((candidate) => candidate.id),
      { manage, owner },
    );
    setBusy(false);
    if (ok) onClose();
    else setProblem({ kind: "partial" });
  };

  // While the scan runs there is nothing to count yet, so the button just
  // says Add (disabled) rather than "Add 0 skills".
  const actionLabels = [
    scanning
      ? t("common:add")
      : managing > 0 && adding === 0
        ? t("skills.import.manage", { count: managing })
        : t("skills.import.add", { count: chosen.length }),
    t("skills.import.working"),
    // The most it can say, so ticking a skill never moves Cancel.
    t("skills.import.add", { count: candidates.length }),
    ...(manage ? [t("skills.import.manage", { count: candidates.length })] : []),
  ];

  return (
    <Dialog open={open} onOpenChange={(value) => (value ? undefined : onClose())}>
      <DialogContent size="lg">
        <DialogHeader>
          <DialogTitle>{t("skills.import.title")}</DialogTitle>
          <DialogDescription>{t("skills.import.description")}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          {managedMode ? (
            <p className="q-muted text-xs">{t("skills.import.manageForced")}</p>
          ) : (
            <label className="q-skill-manage">
              <input
                type="checkbox"
                className="sr-only"
                checked={manage}
                onChange={(event) => setManage(event.target.checked)}
              />
              <span className={cn("q-check", manage && "on")} aria-hidden>
                {manage ? <CheckIcon className="q-icon s14" strokeWidth={2} /> : null}
              </span>
              <span>
                <span className="q-skill-manage-t">{t("skills.import.manageTitle")}</span>
                <span className="q-skill-manage-s">{t("skills.import.manageBody")}</span>
              </span>
            </label>
          )}

          <div className="q-sec-h">
            <h2>{t("skills.import.found")}</h2>
            <span className="aside">
              {scanning
                ? null
                : preview
                  ? t("skills.import.summary", {
                      pending,
                      handled: candidates.length - pending,
                    })
                  : null}
            </span>
          </div>

          <div className="q-list" style={{ maxHeight: 320, overflow: "auto" }}>
            {scanning ? (
              <SkillRowsSkeleton label={t("skills.import.scanningFolders")} kind="import" />
            ) : !preview ? (
              <div className="q-li">
                <span className="q-faint">{t("skills.import.noResults")}</span>
              </div>
            ) : candidates.length === 0 ? (
              <div className="q-li">
                <span className="q-faint">{t("skills.import.none")}</span>
              </div>
            ) : (
              candidates.map((candidate) => {
                const kind = candidateKind(candidate);
                const enabled = selectable(candidate);
                const tone = KIND_TONE[kind];
                const on = enabled && Boolean(selected[candidate.id]);
                return (
                  <label
                    key={candidate.id}
                    className={cn("q-li", !enabled && "q-li-off")}
                    style={{ cursor: enabled ? "pointer" : "default" }}
                  >
                    <input
                      type="checkbox"
                      className="sr-only"
                      checked={on}
                      disabled={!enabled}
                      onChange={(event) =>
                        setSelected((current) => ({
                          ...current,
                          [candidate.id]: event.target.checked,
                        }))
                      }
                      aria-label={t("skills.import.bringIn", { name: candidate.name })}
                    />
                    <span className={cn("q-check", on && "on")} aria-hidden>
                      {on ? <CheckIcon className="q-icon s14" strokeWidth={2} /> : null}
                    </span>
                    <div className="grow" style={{ minWidth: 0 }}>
                      <div className="t">{candidate.name}</div>
                      <div className="s truncate">
                        {HARNESS_LABELS[candidate.harness]} ·{" "}
                        <span className="q-mono">{candidate.source_path}</span>
                      </div>
                      {candidate.conflict ? (
                        <div
                          className="q-warn"
                          style={{ display: "flex", gap: 4, fontSize: 12, marginTop: 3 }}
                        >
                          <TriangleAlertIcon
                            className="q-icon s14"
                            style={{ flex: "none", marginTop: 2 }}
                            aria-hidden
                          />
                          <span>
                            {t("skills.import.conflict", { conflict: candidate.conflict })}
                          </span>
                        </div>
                      ) : null}
                    </div>
                    <span className={cn("q-badge", tone)}>{t(`skills.import.kinds.${kind}`)}</span>
                  </label>
                );
              })
            )}
          </div>

          {problem ? (
            <div className="q-banner err">
              {problem.kind === "scanFailed"
                ? t("skills.import.problems.scanFailed", { message: problem.message })
                : t(`skills.import.problems.${problem.kind}`)}
            </div>
          ) : null}
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            {t("common:cancel")}
          </Button>
          <Button
            onClick={() => void importNow()}
            disabled={busy || scanning || chosen.length === 0}
          >
            <SwapLabel labels={actionLabels} on={busy} />
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/**
 * Placeholder rows while the harness folders are scanned, in the rows' own
 * shape: the import list's check box, name, source line and kind badge, or the
 * managed review's name, source line and choice control.
 */
export function SkillRowsSkeleton({ label, kind }: { label: string; kind: "import" | "review" }) {
  return (
    <LoadingState label={label}>
      {["44%", "58%", "36%"].map((width) => (
        <div key={width} className="q-li" style={{ pointerEvents: "none" }}>
          {kind === "import" ? (
            <Skeleton shape="block" width={16} height={16} style={{ borderRadius: 4 }} />
          ) : null}
          <div className="grow q-skel-text" style={{ gap: 6 }}>
            <Skeleton width={width} height={11} />
            <Skeleton width="72%" height={9} />
          </div>
          {kind === "import" ? (
            <Skeleton shape="block" width={56} height={20} />
          ) : (
            <Skeleton shape="block" width={168} height={28} />
          )}
        </div>
      ))}
    </LoadingState>
  );
}

// ---------------------------------------------------------------------------
// Details, versions and diff
// ---------------------------------------------------------------------------

/**
 * One harness in the details dialog: whether the skill is on for it, and
 * where it reads it from. This is where the old per-harness choice lives now
 * (ADR-130); the list has one switch per skill.
 */
function HarnessChoice({ skill, install }: { skill: SkillSummary; install: SkillInstallState }) {
  const { t } = useTranslation(["dialogs", "common"]);
  const { t: library } = useTranslation(["library", "common"]);
  const inventory = useSkills((state) => state.inventory);
  const pending = useSkills((state) => Boolean(state.pending[`${skill.id}:${install.harness}`]));
  const availability = inventory?.harnesses.find((entry) => entry.harness === install.harness);
  const detected = availability?.detected ?? true;
  const from = install.from;
  const notes: string[] = [];
  if (!detected) notes.push(t("skills.details.notOnThisComputer"));
  else if (from) {
    notes.push(
      t("skills.details.readsFrom", {
        path: homePath(from.path, inventory),
        place: placeLabel(from, library),
      }),
    );
  } else if (install.enabled) notes.push(t("skills.details.notSeen"));
  if (install.seen > 1) notes.push(t("skills.details.seenTimes", { count: install.seen }));
  if (install.installed && from?.version && from.version !== skill.version) {
    notes.push(
      t("skills.details.olderVersion", {
        version: from.version.slice(0, 6),
        current: skill.version.slice(0, 6),
      }),
    );
  }
  if (!install.enabled && install.installed) notes.push(t("skills.details.stillSees"));
  if (install.copy_fallback) notes.push(t("skills.details.copyFallback"));
  const warn =
    install.seen > 1 ||
    (install.enabled && !install.installed && detected) ||
    (!install.enabled && install.installed) ||
    Boolean(install.installed && from?.version && from.version !== skill.version);
  return (
    <label className={cn("q-li", !detected && "q-li-off")}>
      <input
        type="checkbox"
        className="q-check"
        checked={install.enabled}
        disabled={!detected || pending}
        onChange={(event) => void setSkillEnabled(skill.id, install.harness, event.target.checked)}
        aria-label={t("skills.details.onFor", { harness: HARNESS_LABELS[install.harness] })}
      />
      <span className="grow min-w-0">
        <span className="t block">{HARNESS_LABELS[install.harness]}</span>
        {notes.map((note) => (
          <span className={cn("s block", warn ? "q-warn" : undefined)} key={note}>
            {note}
          </span>
        ))}
      </span>
    </label>
  );
}

export function SkillDetailsDialog({
  open,
  skill,
  onClose,
}: {
  open: boolean;
  skill: SkillSummary | null;
  onClose: () => void;
}) {
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  const [diff, setDiff] = useState<SkillDiff | null>(null);
  const [busy, setBusy] = useState(false);
  const { t } = useTranslation(["dialogs", "common"]);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const [problem, setProblem] = useState<"compare" | "remove" | null>(null);

  const versions = useMemo(() => {
    if (!skill) return [];
    return Array.from(
      new Set([
        skill.version,
        ...skill.installs.flatMap((install) => (install.version ? [install.version] : [])),
      ]),
    );
  }, [skill]);

  useEffect(() => {
    if (!open || !skill) return;
    setFrom("");
    setTo(skill.version);
    setDiff(null);
    setBusy(false);
    setConfirmRemove(false);
    setProblem(null);
  }, [open, skill]);

  if (!skill) return null;

  const compare = async () => {
    setBusy(true);
    setProblem(null);
    const result = await diffSkill(skill.id, from || null, to || skill.version);
    setBusy(false);
    if (result) setDiff(result);
    else setProblem("compare");
  };

  const remove = async () => {
    setBusy(true);
    const ok = await removeSkill(skill.id);
    setBusy(false);
    if (ok) onClose();
    else setProblem("remove");
  };

  return (
    <Dialog open={open} onOpenChange={(value) => (value ? undefined : onClose())}>
      <DialogContent size="lg">
        <DialogHeader>
          <DialogTitle>{skill.name}</DialogTitle>
          <DialogDescription>{skill.description}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <div className="grid gap-1 text-sm">
            <div className="flex items-baseline gap-2">
              <span className="w-24 text-[var(--fg-3)]">{t("skills.details.version")}</span>
              <span className="q-mono">{skill.version.slice(0, 12)}</span>
              <span className="q-faint">· {bytes(skill.total_bytes)}</span>
            </div>
            <div className="flex items-baseline gap-2">
              <span className="w-24 text-[var(--fg-3)]">{t("skills.details.source")}</span>
              <span className="q-mono break-all">{sourceLabel(skill.source)}</span>
            </div>
            <div className="flex items-baseline gap-2">
              <span className="w-24 text-[var(--fg-3)]">{t("skills.details.updated")}</span>
              <span>
                {formatDateTime(skill.updated_at)}{" "}
                <span className="q-faint">({formatRelativeTime(skill.updated_at)})</span>
              </span>
            </div>
          </div>

          <div className="q-sec-h" style={{ marginTop: 4 }}>
            <h2>{t("skills.details.installs")}</h2>
            <span className="aside">{t("skills.details.thisMachine")}</span>
          </div>
          <div className="q-list">
            {skill.installs.map((install) => (
              <HarnessChoice key={install.harness} skill={skill} install={install} />
            ))}
          </div>

          <div className="q-sec-h" style={{ marginTop: 4 }}>
            <h2>{t("skills.details.compareTitle")}</h2>
            <span className="aside">{t("skills.details.compareAside")}</span>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <ChipSelect
              label={t("skills.details.fromVersion")}
              className="w-50 phone:w-0 phone:flex-1"
              value={from}
              options={[
                { value: "", label: t("skills.details.newSkill") },
                ...versions.map((version) => ({ value: version, label: version.slice(0, 12) })),
              ]}
              onChange={setFrom}
            />
            <ArrowRightIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
            <ChipSelect
              label={t("skills.details.toVersion")}
              className="w-50 phone:w-0 phone:flex-1"
              value={to}
              options={versions.map((version) => ({ value: version, label: version.slice(0, 12) }))}
              onChange={setTo}
            />
            <Button variant="secondary" onClick={() => void compare()} disabled={busy}>
              <SwapLabel
                labels={[t("skills.details.compare"), t("skills.details.comparing")]}
                on={busy}
              />
            </Button>
          </div>

          {diff ? (
            <div className="q-list" style={{ maxHeight: 190, overflow: "auto" }}>
              {diff.files.length === 0 ? (
                <div className="q-li">
                  <span className="q-faint">{t("skills.details.same")}</span>
                </div>
              ) : (
                diff.files.map((file) => (
                  <div className="q-li" key={file.path}>
                    <span
                      className={cn(
                        "q-badge",
                        file.change === "added" && "ok",
                        file.change === "removed" && "danger",
                      )}
                    >
                      {t(`skills.details.change.${file.change}`)}
                    </span>
                    <span className="grow q-mono" style={{ fontSize: 12 }}>
                      {file.path}
                    </span>
                    <span className="q-faint q-num" style={{ fontSize: 12 }}>
                      {file.old_size !== null ? bytes(file.old_size) : "—"} →{" "}
                      {file.new_size !== null ? bytes(file.new_size) : "—"}
                    </span>
                  </div>
                ))
              )}
            </div>
          ) : null}

          {problem ? (
            <div className="q-banner err">{t(`skills.details.problems.${problem}`)}</div>
          ) : null}

          {confirmRemove ? (
            <div className="q-conflict">
              <TriangleAlertIcon className="q-icon q-warn" aria-hidden />
              <div className="grow">
                <div className="t">{t("skills.details.removeTitle", { name: skill.name })}</div>
                <div className="q-muted" style={{ fontSize: 12, marginTop: 2 }}>
                  {t("skills.details.removeBody")}
                </div>
              </div>
              <Button variant="ghost" size="sm" onClick={() => setConfirmRemove(false)}>
                {t("common:cancel")}
              </Button>
              <Button variant="destructive" size="sm" onClick={() => void remove()} disabled={busy}>
                <SwapLabel labels={[t("common:remove"), t("removing")]} on={busy} />
              </Button>
            </div>
          ) : null}
        </DialogBody>
        <DialogFooter>
          {confirmRemove ? null : (
            <Button variant="ghost" onClick={() => setConfirmRemove(true)}>
              <Trash2Icon className="q-icon s14" aria-hidden /> {t("skills.details.removeSkill")}
            </Button>
          )}
          <span className="grow" />
          <Button variant="ghost" onClick={onClose}>
            {t("common:close")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
