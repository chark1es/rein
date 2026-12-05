/**
 * Managed mode (ADR-073): rein decides exactly which skills each harness
 * sees. Folders rein does not manage are moved aside, never deleted unless
 * the person confirms a delete for that folder by name.
 */
import { Link2Icon, Trash2Icon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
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
import type {
  SkillDisabledEntry,
  SkillForeignEntry,
  SkillManagedAction,
  SkillManagedChoice,
  SkillManagedPreview,
} from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { HARNESS_LABELS } from "@/lib/entities";
import { formatList, i18n } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { actOnDisabledSkill, previewManagedSkills, setSkillsManaged, useSkills } from "./store";

/** A stable empty list, so the store selector does not change on every read. */
const NONE_DISABLED: SkillDisabledEntry[] = [];
const NONE_FOREIGN: SkillForeignEntry[] = [];

/** What the review does with one folder rein does not manage. */
export type ManagedChoice = SkillManagedAction;

/** The actions each kind of folder offers, in display order. */
export function choicesFor(entry: SkillForeignEntry): ManagedChoice[] {
  switch (entry.kind) {
    case "new":
      return ["import", "disable", "remove"];
    case "in_registry":
      return ["keep", "disable", "remove"];
    case "conflict":
      return ["disable", "remove"];
  }
}

/** The default keeps what the agent sees today wherever rein can. */
export function defaultChoice(entry: SkillForeignEntry): ManagedChoice {
  return choicesFor(entry)[0] ?? "disable";
}

/**
 * One explicit choice per reviewed folder. The daemon sets aside any folder
 * without a valid choice, so every row is sent, defaults included.
 */
export function managedChoices(
  foreign: SkillForeignEntry[],
  picked: Record<string, ManagedChoice>,
): SkillManagedChoice[] {
  return foreign.map((entry) => {
    const choice = picked[entry.id];
    const action = choice && choicesFor(entry).includes(choice) ? choice : defaultChoice(entry);
    return { id: entry.id, action };
  });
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
  // Only folders that go back when the mode turns off: a brought-in
  // original stays aside.
  const disabled = useSkills(
    (state) => state.inventory?.disabled.filter((entry) => !entry.imported_as).length ?? 0,
  );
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

function choiceLabel(entry: SkillForeignEntry, choice: ManagedChoice): string {
  switch (choice) {
    case "import":
      return i18n.t("library:skills.review.import");
    case "keep":
      // Kept as it is, or replaced by rein's own copy with the original set aside.
      return entry.in_place
        ? i18n.t("library:skills.review.keep")
        : i18n.t("library:skills.review.useReins");
    case "disable":
      return i18n.t("library:skills.review.disable");
    case "remove":
      return i18n.t("library:skills.review.remove");
  }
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
  const options = choicesFor(entry);
  return (
    <SegmentedControl
      size="sm"
      aria-label={t("skills.review.choiceFor", { name: entry.name })}
      value={value}
      onValueChange={(next) => {
        const match = options.find((option) => option === next);
        if (match) onChange(match);
      }}
    >
      {options.map((option) => (
        <SegmentedControlItem key={option} value={option}>
          {choiceLabel(entry, option)}
        </SegmentedControlItem>
      ))}
    </SegmentedControl>
  );
}

function ReviewRow({
  entry,
  choice,
  onChange,
}: {
  entry: SkillForeignEntry;
  choice: ManagedChoice;
  onChange: (next: ManagedChoice) => void;
}) {
  const { t } = useTranslation(["library", "common"]);
  const isPhone = useIsPhone();
  const note =
    entry.kind === "conflict"
      ? t("skills.review.conflict")
      : entry.clash
        ? t("skills.review.clash")
        : entry.kind === "in_registry"
          ? entry.in_place
            ? t("skills.review.inRegistry")
            : t("skills.review.inRegistryElsewhere")
          : null;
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
        {note ? (
          <div
            className={cn(
              "text-xs mt-0.5",
              entry.kind === "conflict" || entry.clash ? "q-warn" : "q-faint",
            )}
          >
            {note}
          </div>
        ) : null}
      </div>
      <ChoiceControl entry={entry} value={choice} onChange={onChange} />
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

  // Scan once per opening, after render; a fresh opening rescans. The ref
  // marks the opening being scanned, so StrictMode's second effect run (and
  // any re-render) never sends a second request, and a result that arrives
  // after the dialog closed or reopened is dropped.
  const opening = useRef<object | null>(null);
  useEffect(() => {
    if (!open) {
      opening.current = null;
      return;
    }
    if (opening.current) return;
    const current = {};
    opening.current = current;
    setPreview(null);
    setChoices({});
    setScanning(true);
    void previewManagedSkills().then((result) => {
      if (opening.current !== current) return;
      setPreview(result);
      setScanning(false);
    });
  }, [open]);

  const foreign = preview?.foreign ?? NONE_FOREIGN;
  const plan = managedChoices(foreign, choices);
  const count = (action: ManagedChoice) => plan.filter((choice) => choice.action === action).length;
  const deleting = foreign.filter((entry) =>
    plan.some((choice) => choice.id === entry.id && choice.action === "remove"),
  );

  const apply = async () => {
    setBusy(true);
    const ok = await setSkillsManaged({ enabled: true, choices: plan });
    setBusy(false);
    if (ok) onClose();
  };

  const summary = [
    count("import") > 0 ? t("skills.review.summaryImport", { count: count("import") }) : null,
    count("keep") > 0 ? t("skills.review.summaryKeep", { count: count("keep") }) : null,
    count("disable") > 0 ? t("skills.review.summaryDisable", { count: count("disable") }) : null,
    count("remove") > 0 ? t("skills.review.summaryRemove", { count: count("remove") }) : null,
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
        {entry.imported_as ? (
          <div className="q-faint text-xs mt-0.5">
            {t("skills.disabled.imported", { name: entry.imported_as })}
          </div>
        ) : null}
        {entry.original_incomplete ? (
          <div className="q-warn text-xs mt-0.5">
            {t("skills.disabled.incomplete", { path: entry.original_path })}
          </div>
        ) : null}
      </div>
      <div className="flex shrink-0 items-center gap-1">
        {entry.imported_as ? null : (
          <Button variant="secondary" size="sm" disabled={busy} onClick={() => run("import")}>
            {t("skills.disabled.import")}
          </Button>
        )}
        {managed || entry.imported_as ? null : (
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
