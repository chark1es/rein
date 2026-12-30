/**
 * Managed mode (ADR-076): rein decides exactly which skills each harness
 * sees. Folders rein does not manage are moved aside, never deleted unless
 * the person confirms a delete for that folder by name.
 */

import { Link2Icon, Trash2Icon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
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
import { TruncatedText } from "@/components/ui/tips";
import { Tip } from "@/components/ui/tooltip";
import type {
  ProtoError,
  SkillDisabledEntry,
  SkillForeignEntry,
  SkillManagedAction,
  SkillManagedChoice,
  SkillManagedPreview,
} from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { useOpenedOn } from "@/hooks/use-opened-on";
import { HARNESS_LABELS } from "@/lib/entities";
import { formatList, i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { pushToast, useApp } from "@/lib/store/appStore";
import { isInFront, openedOn } from "@/lib/store/openedOn";
import { frontOwner } from "@/lib/store/pageOwner";
import { cn } from "@/lib/utils";
import { SkillRowsSkeleton } from "./SkillDialogs";
import { BulkErrors, checkStyle, NAME_LIMIT, toggleRows, useEscapeClears } from "./selection";
import {
  actOnDisabledSkill,
  getSkillsState,
  previewManagedSkills,
  setSkillsManaged,
  useSkills,
} from "./store";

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
  useOpenedOn(offOpen, () => setOffOpen(false));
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
  // after the dialog closed or reopened is dropped. Another computer in front has
  // folders of its own, so for that one it is a fresh opening as well.
  const owner = useApp(() => frontOwner());
  const opening = useRef<{ owner: string } | null>(null);
  useEffect(() => {
    if (!open) {
      opening.current = null;
      return;
    }
    if (opening.current?.owner === owner) return;
    const current = { owner };
    opening.current = current;
    setPreview(null);
    setChoices({});
    setConfirmDelete(false);
    setScanning(true);
    void previewManagedSkills().then((result) => {
      if (opening.current !== current) return;
      setPreview(result);
      setScanning(false);
    });
  }, [open, owner]);

  const foreign = preview?.foreign ?? NONE_FOREIGN;
  const plan = managedChoices(foreign, choices);
  const count = (action: ManagedChoice) => plan.filter((choice) => choice.action === action).length;
  const deleting = foreign.filter((entry) =>
    plan.some((choice) => choice.id === entry.id && choice.action === "remove"),
  );

  const apply = async () => {
    setBusy(true);
    const ok = await setSkillsManaged({ enabled: true, choices: plan, owner });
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
                <SkillRowsSkeleton label={t("skills.review.scanning")} kind="review" />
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
              <SwapLabel
                labels={[t("skills.review.confirm"), t("skills.review.working")]}
                on={busy}
              />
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

type DisabledAction = "import" | "restore" | "delete";

/** What each row can do: a brought-in original can only be deleted, and in
 * managed mode nothing goes back to a harness folder. */
function allows(entry: SkillDisabledEntry, action: DisabledAction, managed: boolean): boolean {
  if (action === "delete") return true;
  if (entry.imported_as) return false;
  return action === "import" || !managed;
}

const doneKey = {
  import: "skills.disabled.bulk.imported",
  restore: "skills.disabled.bulk.restored",
  delete: "skills.disabled.bulk.deleted",
} as const;

function DisabledRow({
  entry,
  managed,
  isPhone,
  selecting,
  selected,
  busy: listBusy,
  onSelect,
}: {
  entry: SkillDisabledEntry;
  managed: boolean;
  isPhone: boolean;
  selecting: boolean;
  selected: boolean;
  busy: boolean;
  onSelect: (range: boolean) => void;
}) {
  const { t } = useTranslation(["library", "common"]);
  const [rowBusy, setRowBusy] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  useOpenedOn(confirmDelete, () => setConfirmDelete(false));
  const busy = rowBusy || listBusy;
  const picking = isPhone && selecting;
  const run = (action: DisabledAction) => {
    setRowBusy(true);
    void actOnDisabledSkill(entry.id, action).finally(() => setRowBusy(false));
  };
  const about = (
    <>
      <div className="t flex min-w-0 items-center gap-1.5">
        <span className="truncate">{entry.name}</span>
        {entry.link ? (
          <Link2Icon className="q-icon s14 q-faint shrink-0" aria-label={t("skills.review.link")} />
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
    </>
  );
  return (
    <div
      className={cn("q-li q-skill-row", selected && "bg-sel")}
      style={{ flexWrap: isPhone && !picking ? "wrap" : undefined }}
    >
      {selecting ? (
        <Checkbox
          className={checkStyle}
          disabled={listBusy}
          checked={selected}
          aria-label={t("skills.bulk.selectOne", { name: entry.name })}
          onCheckedChange={(_, { event }) =>
            onSelect(event instanceof MouseEvent && event.shiftKey)
          }
        />
      ) : null}
      {picking ? (
        <button
          type="button"
          className="grow min-w-0 text-left"
          disabled={listBusy}
          aria-pressed={selected}
          onClick={() => onSelect(false)}
        >
          {about}
        </button>
      ) : (
        <>
          <div className="grow min-w-0">{about}</div>
          <div className="flex shrink-0 items-center gap-1">
            {allows(entry, "import", managed) ? (
              <Button variant="secondary" size="sm" disabled={busy} onClick={() => run("import")}>
                {t("skills.disabled.import")}
              </Button>
            ) : null}
            {allows(entry, "restore", managed) ? (
              <Button variant="ghost" size="sm" disabled={busy} onClick={() => run("restore")}>
                {t("skills.disabled.restore")}
              </Button>
            ) : null}
            <Tip label={t("skills.disabled.delete", { name: entry.name })}>
              <Button
                variant="ghost"
                size="icon-sm"
                disabled={busy}
                aria-label={t("skills.disabled.delete", { name: entry.name })}
                onClick={() => setConfirmDelete(true)}
              >
                <Trash2Icon className="q-icon s14" aria-hidden />
              </Button>
            </Tip>
          </div>
        </>
      )}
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
  const isPhone = useIsPhone();
  const [phoneSelect, setPhoneSelect] = useState(false);
  const [picked, setPicked] = useState(() => new Set<string>());
  const anchor = useRef<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState(false);
  useOpenedOn(confirm, () => setConfirm(false));
  const [report, setReport] = useState<{
    action: DisabledAction;
    succeeded: number;
    failures: { id: string; name: string; error: ProtoError }[];
  } | null>(null);
  // Derived from the live rows: a sync can remove one while it is ticked.
  const chosen = entries.filter((entry) => picked.has(entry.id));
  const count = chosen.length;
  const selecting = !isPhone || phoneSelect || count > 0 || !!report;

  function pick(ids: Iterable<string>, last: string | null = null) {
    anchor.current = last;
    setPicked(new Set(ids));
    setReport(null);
    setConfirm(false);
  }

  function clear() {
    pick([]);
    setPhoneSelect(false);
  }

  useEscapeClears(entries.length > 0 && (count > 0 || phoneSelect || !!report), picked, () => {
    if (!busy) clear();
  });

  if (entries.length === 0) return null;

  const eligible = (action: DisabledAction) =>
    chosen.filter((entry) => allows(entry, action, managed));

  /** One request at a time: there is no bulk request, and each moves folders. */
  async function run(action: DisabledAction) {
    const rows = eligible(action);
    const host = getSkillsState().host;
    const began = openedOn();
    setBusy(true);
    setReport(null);
    const failures: { id: string; name: string; error: ProtoError }[] = [];
    let succeeded = 0;
    for (const { id, name } of rows) {
      // Another computer came to the front: the rest were not asked for there.
      if (getSkillsState().host !== host || (began && !isInFront(began))) break;
      const ok = await actOnDisabledSkill(id, action, (error) =>
        failures.push({ id, name, error }),
      );
      if (ok) succeeded += 1;
    }
    setBusy(false);
    anchor.current = null;
    // What failed stays selected, to try again.
    setPicked(new Set(failures.map(({ id }) => id)));
    if (failures.length) setReport({ action, succeeded, failures });
    else {
      setPhoneSelect(false);
      if (succeeded) pushToast({ title: t(doneKey[action], { count: succeeded }) });
    }
  }

  const names = chosen.slice(0, NAME_LIMIT).map((entry) => entry.name);
  if (count > NAME_LIMIT) names.push(t("skills.bulk.more", { count: count - NAME_LIMIT }));
  const toggle = (index: number, range: boolean) => {
    const row = entries[index];
    if (!row) return;
    const next = toggleRows(
      entries.map((entry) => entry.id),
      chosen.map((entry) => entry.id),
      anchor.current,
      index,
      range,
    );
    pick(next, row.id);
  };
  return (
    <div className="q-sec">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 py-2">
        {selecting ? (
          <Checkbox
            className={checkStyle}
            aria-label={t("skills.disabled.bulk.all")}
            disabled={busy}
            checked={count === 0 ? false : count === entries.length ? true : "indeterminate"}
            onCheckedChange={(checked) => pick(checked ? entries.map((entry) => entry.id) : [])}
          />
        ) : null}
        <h2 className="m-0 text-base font-semibold" aria-live="polite">
          {busy
            ? t("common:saving")
            : count
              ? t("skills.bulk.selected", { count })
              : t("skills.disabled.title")}
        </h2>
        <span className="q-faint grow text-xs phone:basis-full phone:order-last">
          {count ? null : managed ? t("skills.disabled.asideManaged") : t("skills.disabled.aside")}
        </span>
        {isPhone && !selecting ? (
          <Button
            variant="ghost"
            className="ms-auto text-accent-tx"
            onClick={() => setPhoneSelect(true)}
          >
            {t("skills.bulk.select")}
          </Button>
        ) : null}
        {count || report || (isPhone && selecting) ? (
          <Button variant="ghost" disabled={busy} onClick={clear}>
            <SwapLabel
              labels={[t("common:cancel"), t("skills.bulk.clear")]}
              on={Boolean(count || report)}
            />
          </Button>
        ) : null}
        {count ? (
          <div className="flex flex-wrap items-center gap-2 phone:basis-full phone:pb-2 phone:[&>button]:flex-1">
            <Button
              variant="secondary"
              disabled={busy || !eligible("import").length}
              onClick={() => void run("import")}
            >
              {t("skills.disabled.import")}
            </Button>
            {managed ? null : (
              <Button
                variant="secondary"
                disabled={busy || !eligible("restore").length}
                onClick={() => void run("restore")}
              >
                {t("skills.disabled.restore")}
              </Button>
            )}
            <Button variant="destructive" disabled={busy} onClick={() => setConfirm(true)}>
              {t("skills.disabled.deleteConfirm")}
            </Button>
          </div>
        ) : null}
        {report ? (
          <BulkErrors
            summary={`${t(doneKey[report.action], { count: report.succeeded })} · ${t("skills.bulk.failed", { count: report.failures.length })}`}
            failures={report.failures}
          />
        ) : null}
      </div>
      <div className="q-list" aria-busy={busy}>
        {entries.map((entry, index) => (
          <DisabledRow
            key={entry.id}
            entry={entry}
            managed={managed}
            isPhone={isPhone}
            selecting={selecting}
            selected={picked.has(entry.id)}
            busy={busy}
            onSelect={(range) => toggle(index, range)}
          />
        ))}
      </div>
      <ConfirmDialog
        open={confirm && count > 0}
        onOpenChange={setConfirm}
        title={t("skills.disabled.bulk.confirm", { count })}
        description={joinSentences([
          t("skills.disabled.bulk.deleteBody", { names: formatList(names) }),
          chosen.some((entry) => entry.link) ? t("skills.disabled.bulk.linkNote") : undefined,
        ])}
        confirmLabel={t("skills.disabled.deleteConfirm")}
        onConfirm={() => void run("delete")}
      />
    </div>
  );
}
