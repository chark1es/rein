/**
 * Managed mode (ADR-073): rein decides exactly which skills each harness
 * sees. Folders rein does not manage are moved aside, never deleted unless
 * the person confirms a delete for that folder by name.
 */
import { Link2Icon, Trash2Icon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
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
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { Switch } from "@/components/ui/switch";
import { TruncatedText } from "@/components/ui/tooltip";
import type { SkillDisabledEntry, SkillForeignEntry, SkillManagedPreview } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { HARNESS_LABELS } from "@/lib/entities";
import { formatList } from "@/lib/i18n";
import { actOnDisabledSkill, previewManagedSkills, setSkillsManaged, useSkills } from "./store";

/** A stable empty list, so the store selector does not change on every read. */
const NONE_DISABLED: SkillDisabledEntry[] = [];

/** What the review does with one folder rein does not manage. */
export type ManagedChoice = "import" | "disable" | "remove";

/** The default keeps what the agent sees today wherever rein can. */
export function defaultChoice(entry: SkillForeignEntry): ManagedChoice | null {
  if (entry.kind === "in_registry") return null;
  return entry.kind === "new" ? "import" : "disable";
}

/** Splits the review's choices into the request's lists. */
export function managedRequest(
  foreign: SkillForeignEntry[],
  choices: Record<string, ManagedChoice>,
): { import: string[]; remove: string[]; disable: string[] } {
  const result = { import: [] as string[], remove: [] as string[], disable: [] as string[] };
  for (const entry of foreign) {
    const choice = choices[entry.id] ?? defaultChoice(entry);
    if (choice === "import" && entry.kind === "new") result.import.push(entry.id);
    else if (choice === "remove") result.remove.push(entry.id);
    else if (choice !== null) result.disable.push(entry.id);
  }
  return result;
}

function harnessList(harnesses: SkillForeignEntry["harnesses"]): string {
  return formatList(
    harnesses.map((harness) => HARNESS_LABELS[harness]),
    "unit",
    "short",
  );
}

/** The mode switch, as one settings row above the skill list. */
export function ManagedMode() {
  const { t } = useTranslation(["library", "common"]);
  const managed = useSkills((state) => state.inventory?.managed ?? false);
  const disabled = useSkills((state) => state.inventory?.disabled.length ?? 0);
  const loaded = useSkills((state) => state.inventory !== null);
  const [reviewOpen, setReviewOpen] = useState(false);
  const [offOpen, setOffOpen] = useState(false);
  const [busy, setBusy] = useState(false);

  return (
    <>
      <div className="q-field q-skill-mode" style={{ margin: "0 0 18px" }}>
        <div className="grow">
          <div className="q-skill-mode-t">{t("skills.managed.title")}</div>
          <div className="q-skill-mode-s">{t("skills.managed.body")}</div>
        </div>
        <Switch
          checked={managed}
          disabled={!loaded || busy}
          aria-label={t("skills.managed.title")}
          onCheckedChange={(next) => {
            if (next) setReviewOpen(true);
            else setOffOpen(true);
          }}
        />
      </div>
      <ManagedReviewDialog open={reviewOpen} onClose={() => setReviewOpen(false)} />
      <ConfirmDialog
        open={offOpen}
        tone="default"
        title={t("skills.managed.offTitle")}
        description={
          disabled > 0
            ? t("skills.managed.offBody", { count: disabled })
            : t("skills.managed.offBodyNone")
        }
        confirmLabel={t("skills.managed.offConfirm")}
        onOpenChange={setOffOpen}
        onConfirm={() => {
          setBusy(true);
          void setSkillsManaged({ enabled: false }).finally(() => setBusy(false));
        }}
      />
    </>
  );
}

function ChoiceControl({
  entry,
  value,
  onChange,
}: {
  entry: SkillForeignEntry;
  value: ManagedChoice;
  onChange: (next: ManagedChoice) => void;
}) {
  const { t } = useTranslation(["library", "common"]);
  return (
    <SegmentedControl
      size="sm"
      aria-label={t("skills.review.choiceFor", { name: entry.name })}
      value={value}
      onValueChange={(next) => {
        if (next === "import" || next === "disable" || next === "remove") onChange(next);
      }}
    >
      {entry.kind === "new" ? (
        <SegmentedControlItem value="import">{t("skills.review.import")}</SegmentedControlItem>
      ) : null}
      <SegmentedControlItem value="disable">{t("skills.review.disable")}</SegmentedControlItem>
      <SegmentedControlItem value="remove">{t("skills.review.remove")}</SegmentedControlItem>
    </SegmentedControl>
  );
}

function ReviewRow({
  entry,
  choice,
  onChange,
}: {
  entry: SkillForeignEntry;
  choice: ManagedChoice | null;
  onChange: (next: ManagedChoice) => void;
}) {
  const { t } = useTranslation(["library", "common"]);
  const isPhone = useIsPhone();
  return (
    <div className="q-li" style={{ flexWrap: isPhone ? "wrap" : undefined }}>
      <div className="grow">
        <div className="t flex min-w-0 items-center gap-1.5">
          <span className="truncate">{entry.name}</span>
          {entry.link ? (
            <Link2Icon
              className="q-icon s14 q-faint shrink-0"
              aria-label={t("skills.review.link")}
            />
          ) : null}
        </div>
        <TruncatedText className="s">
          {`${harnessList(entry.harnesses)} · ${entry.path}`}
        </TruncatedText>
        {entry.kind === "conflict" ? (
          <div className="q-warn text-xs mt-0.5">{t("skills.review.conflict")}</div>
        ) : null}
      </div>
      {choice === null ? (
        <span className="q-faint text-xs shrink-0">{t("skills.review.kept")}</span>
      ) : (
        <ChoiceControl entry={entry} value={choice} onChange={onChange} />
      )}
    </div>
  );
}

/** Choose, folder by folder, what turning managed mode on does. */
export function ManagedReviewDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { t } = useTranslation(["library", "common"]);
  const [preview, setPreview] = useState<SkillManagedPreview | null>(null);
  const [scanning, setScanning] = useState(false);
  const [choices, setChoices] = useState<Record<string, ManagedChoice>>({});
  const [busy, setBusy] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [wasOpen, setWasOpen] = useState(false);

  // Scan once per opening; a fresh opening rescans.
  if (open !== wasOpen) {
    setWasOpen(open);
    if (open) {
      setPreview(null);
      setChoices({});
      setScanning(true);
      void previewManagedSkills().then((result) => {
        setPreview(result);
        setScanning(false);
      });
    }
  }

  const foreign = preview?.foreign ?? [];
  const plan = managedRequest(foreign, choices);
  const deleting = foreign.filter((entry) => plan.remove.includes(entry.id));

  const apply = async () => {
    setBusy(true);
    const ok = await setSkillsManaged({
      enabled: true,
      import: plan.import,
      remove: plan.remove,
    });
    setBusy(false);
    if (ok) onClose();
  };

  const summary = [
    plan.import.length > 0 ? t("skills.review.summaryImport", { count: plan.import.length }) : null,
    plan.disable.length > 0
      ? t("skills.review.summaryDisable", { count: plan.disable.length })
      : null,
    plan.remove.length > 0 ? t("skills.review.summaryRemove", { count: plan.remove.length }) : null,
  ]
    .filter(Boolean)
    .join(" · ");

  return (
    <>
      <Dialog open={open} onOpenChange={(value) => (value ? undefined : onClose())}>
        <DialogContent size="lg">
          <DialogHeader>
            <DialogTitle>{t("skills.review.title")}</DialogTitle>
            <DialogDescription>{t("skills.review.description")}</DialogDescription>
          </DialogHeader>
          <DialogBody>
            <div className="q-list" style={{ maxHeight: 360, overflow: "auto" }}>
              {scanning ? (
                <div className="q-li">
                  <span className="q-faint">{t("skills.review.scanning")}</span>
                </div>
              ) : foreign.length === 0 ? (
                <div className="q-li">
                  <span className="q-faint">
                    {preview ? t("skills.review.none") : t("skills.review.failed")}
                  </span>
                </div>
              ) : (
                foreign.map((entry) => (
                  <ReviewRow
                    key={entry.id}
                    entry={entry}
                    choice={choices[entry.id] ?? defaultChoice(entry)}
                    onChange={(next) => setChoices((current) => ({ ...current, [entry.id]: next }))}
                  />
                ))
              )}
            </div>
            {summary ? <p className="q-muted text-xs mt-3">{summary}</p> : null}
          </DialogBody>
          <DialogFooter>
            <Button variant="ghost" onClick={onClose}>
              {t("common:cancel")}
            </Button>
            <Button
              disabled={busy || scanning || !preview}
              onClick={() => {
                if (deleting.length > 0) setConfirmDelete(true);
                else void apply();
              }}
            >
              {busy ? t("skills.review.working") : t("skills.review.confirm")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
      <ConfirmDialog
        open={confirmDelete}
        title={t("skills.review.deleteTitle", { count: deleting.length })}
        description={t("skills.review.deleteBody", {
          names: formatList(deleting.map((entry) => entry.name)),
        })}
        confirmLabel={t("skills.review.deleteConfirm")}
        onOpenChange={setConfirmDelete}
        onConfirm={() => void apply()}
      />
    </>
  );
}

function DisabledRow({ entry, managed }: { entry: SkillDisabledEntry; managed: boolean }) {
  const { t } = useTranslation(["library", "common"]);
  const isPhone = useIsPhone();
  const [busy, setBusy] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const run = (action: "restore" | "import" | "delete") => {
    setBusy(true);
    void actOnDisabledSkill(entry.id, action).finally(() => setBusy(false));
  };
  return (
    <div className="q-li" style={{ flexWrap: isPhone ? "wrap" : undefined }}>
      <div className="grow">
        <div className="t flex min-w-0 items-center gap-1.5">
          <span className="truncate">{entry.name}</span>
          {entry.link ? (
            <Link2Icon
              className="q-icon s14 q-faint shrink-0"
              aria-label={t("skills.review.link")}
            />
          ) : null}
        </div>
        <TruncatedText className="s">
          {`${harnessList(entry.harnesses)} · ${entry.original_path}`}
        </TruncatedText>
      </div>
      <div className="flex shrink-0 items-center gap-1">
        <Button variant="secondary" size="sm" disabled={busy} onClick={() => run("import")}>
          {t("skills.disabled.import")}
        </Button>
        {managed ? null : (
          <Button variant="ghost" size="sm" disabled={busy} onClick={() => run("restore")}>
            {t("skills.disabled.restore")}
          </Button>
        )}
        <Button
          variant="ghost"
          size="icon-sm"
          disabled={busy}
          aria-label={t("skills.disabled.delete", { name: entry.name })}
          title={t("skills.disabled.delete", { name: entry.name })}
          onClick={() => setConfirmDelete(true)}
        >
          <Trash2Icon className="q-icon s14" aria-hidden />
        </Button>
      </div>
      <ConfirmDialog
        open={confirmDelete}
        title={t("skills.disabled.deleteTitle", { name: entry.name })}
        description={
          entry.link
            ? t("skills.disabled.deleteLinkBody", { path: entry.original_path })
            : t("skills.disabled.deleteBody", { path: entry.original_path })
        }
        confirmLabel={t("skills.disabled.deleteConfirm")}
        onOpenChange={setConfirmDelete}
        onConfirm={() => run("delete")}
      />
    </div>
  );
}

/** Skills rein moved out of a harness folder; they stay until deleted. */
export function DisabledSkills() {
  const { t } = useTranslation(["library", "common"]);
  const entries = useSkills((state) => state.inventory?.disabled ?? NONE_DISABLED);
  const managed = useSkills((state) => state.inventory?.managed ?? false);
  if (entries.length === 0) return null;
  return (
    <div className="q-sec">
      <div className="q-sec-h">
        <h2>{t("skills.disabled.title")}</h2>
        <span className="aside">
          {managed ? t("skills.disabled.asideManaged") : t("skills.disabled.aside")}
        </span>
      </div>
      <div className="q-list">
        {entries.map((entry) => (
          <DisabledRow key={entry.id} entry={entry} managed={managed} />
        ))}
      </div>
    </div>
  );
}
