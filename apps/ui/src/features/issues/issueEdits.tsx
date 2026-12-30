import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { onAccountRemovedElsewhere } from "@/features/forge/removedAccounts";
import { ActButton } from "@/features/forge/SwapLabel";
import type { ForgeIssueUpdate, HostId } from "@/gen";
import { useFormDraft } from "@/hooks/use-form-draft";
import { useLatest } from "@/hooks/use-latest";
import { type FormDraft, formDrafts } from "@/lib/sideDrafts";

import { type IssueRow, nameList } from "./store";

/**
 * What is typed on an issue and not saved: its fields, and a Jira comment.
 *
 * The page mounts afresh when the client is replaced (a sign-in, a pairing,
 * another computer in front), so the text is kept outside it, with the other
 * form drafts (ADR-260). It belongs to one account on one computer whose
 * handshake named it, and is only ever shown there.
 *
 * A field saves when the person leaves it. That is only for what they typed in
 * this pane: text that was brought back can be weeks old, so it waits for Save
 * or Reset, and merely passing through the field sends nothing.
 */

export const ISSUE_FIELDS = ["title", "body", "labels", "assignees"] as const;
export type IssueField = (typeof ISSUE_FIELDS)[number];
/** The fields as they are typed: lists are split on commas when saved. */
export type IssueText = Record<IssueField, string>;

/** An update, with the typed text it was made from. */
export type IssueSave = { change: Partial<ForgeIssueUpdate>; sent: FormDraft };

const FORM = "issue";

/** The account comes first, so removing it finds all of its text. */
function editsPlace(host: HostId, row: IssueRow): string[] {
  return [FORM, row.accountId, host, row.key];
}

/** Drops what was typed for an account: without it nothing can be saved. */
export function forgetIssueEdits(accountId: string): void {
  for (const { rest } of formDrafts.list([FORM, accountId])) {
    formDrafts.write([FORM, accountId, ...rest], null);
  }
}

onAccountRemovedElsewhere(forgetIssueEdits);

/** Open panes, told when another one (perhaps no longer on screen) saved an issue. */
const panes = new Set<(place: string, by: object) => void>();

/** What a field's text asks of the tracker; null when it cannot be saved. */
function changeFor(
  field: IssueField,
  text: string,
  people: (text: string) => string[],
): Partial<ForgeIssueUpdate> | null {
  switch (field) {
    case "title":
      return text.trim() ? { title: text.trim() } : null;
    case "body":
      return { body: text };
    case "labels":
      return { labels: nameList(text) };
    case "assignees":
      return { assignees: people(text) };
  }
}

export function useIssueEdits({
  host,
  row,
  tracker,
  editable,
  people = nameList,
}: {
  /** The computer the issue was read from, as its handshake named it. */
  host: HostId;
  row: IssueRow;
  /** What the tracker has; null while it is being read. */
  tracker: IssueText | null;
  /** The fields that can be changed here. */
  editable: readonly IssueField[];
  /** The people an Assignees text names. */
  people?: (text: string) => string[];
}) {
  const parts = editsPlace(host, row);
  const place = JSON.stringify(parts);
  const draft = useFormDraft(parts);
  // Text brought back, or typed in another window, is not in here.
  const [typedHere, setTypedHere] = useState<Partial<Record<IssueField, string>>>({});
  // What the tracker had when typing in a field began: the edit is made from it.
  const [startedFrom, setStartedFrom] = useState<Partial<Record<IssueField, string>>>({});
  const [pane] = useState(() => ({}));
  const [savedElsewhere, setSavedElsewhere] = useState(0);

  useEffect(() => {
    const listener = (saved: string, by: object) => {
      if (saved === place && by !== pane) setSavedElsewhere((count) => count + 1);
    };
    panes.add(listener);
    return () => {
      panes.delete(listener);
    };
  }, [place, pane]);

  const typed = (field: IssueField): string | undefined => draft.typed[field];
  /** Whether saving `text` would change nothing. */
  const isSaved = (field: IssueField, text: string): boolean =>
    tracker !== null &&
    (text === tracker[field] ||
      JSON.stringify(changeFor(field, text, people)) ===
        JSON.stringify(changeFor(field, tracker[field], people)));

  const waiting = editable.filter((field) => {
    const text = typed(field);
    return (
      tracker !== null && text !== undefined && text !== typedHere[field] && !isSaved(field, text)
    );
  });

  // A save whose answer was lost may have arrived: text the tracker turns out
  // to have is not an edit any more. Neither is a title left empty.
  const settleRead = useLatest(() => {
    const kept = draft.read();
    const done = ISSUE_FIELDS.filter((field) => {
      const text: string | undefined = kept[field];
      if (text === undefined || text === typedHere[field]) return false;
      return isSaved(field, text) || changeFor(field, text, people) === null;
    });
    if (done.length > 0) draft.type(Object.fromEntries(done.map((field) => [field, undefined])));
  });
  // Each text it has, not only the first: two reads can be drawn as one.
  const known = tracker && JSON.stringify(ISSUE_FIELDS.map((field) => tracker[field]));
  useEffect(() => {
    if (known !== null) settleRead.current();
  }, [known]);

  const saveOf = (fields: readonly IssueField[]): IssueSave | null => {
    const kept = draft.read();
    let change: Partial<ForgeIssueUpdate> = {};
    const sent: Record<string, string> = {};
    for (const field of fields) {
      const text: string | undefined = kept[field];
      const asked = text === undefined ? null : changeFor(field, text, people);
      if (text === undefined || asked === null) continue;
      change = { ...change, ...asked };
      sent[field] = text;
    }
    if (Object.keys(sent).length === 0) return null;
    // The tracker refuses the edit when somebody changed the field meanwhile,
    // rather than have their words replaced. People are left out: a tracker
    // names them in more than one way.
    const from = (field: IssueField): string | null =>
      sent[field] === undefined ? null : (startedFrom[field] ?? tracker?.[field] ?? null);
    const labels = from("labels");
    const expect = {
      title: from("title"),
      body: from("body"),
      labels: labels === null ? null : nameList(labels),
    };
    return { change: { ...change, expect }, sent };
  };

  return {
    /** What a field shows: `known` while the tracker is read again. */
    text: (field: IssueField, known = ""): string => typed(field) ?? tracker?.[field] ?? known,
    type: (field: IssueField, text: string): void => {
      const before: string | undefined = draft.read()[field];
      draft.type({ [field]: text === tracker?.[field] ? undefined : text });
      if (before === undefined && tracker !== null) {
        setStartedFrom((current) => ({ ...current, [field]: tracker[field] }));
      }
      // Text that waits for Save still does after a correction.
      if (before === undefined || before === typedHere[field]) {
        setTypedHere((current) => ({ ...current, [field]: text }));
      }
    },
    /** The person left a field: what to save, if they changed it here. */
    leave: (field: IssueField): IssueSave | null => {
      const text: string | undefined = draft.read()[field];
      if (tracker === null || text === undefined || text !== typedHere[field]) return null;
      if (isSaved(field, text)) {
        draft.type({ [field]: undefined });
        return null;
      }
      return saveOf([field]);
    },
    /** Fields with text that waits for Save or Reset. */
    waiting,
    /** What Save sends; null when none of it can be saved. */
    save: saveOf(waiting),
    reset: (): void => {
      draft.type(Object.fromEntries(waiting.map((field) => [field, undefined])));
    },
    /**
     * The tracker took `sent`. Text typed since is another edit and stays. The
     * answer can come after the page mounted afresh, whose pane then reads the
     * issue again: what it read may be from before the save.
     */
    saved: (sent: FormDraft): void => {
      const now = draft.read();
      const done = Object.keys(sent).filter((field) => now[field] === sent[field]);
      if (done.length > 0) draft.type(Object.fromEntries(done.map((field) => [field, undefined])));
      for (const listener of [...panes]) listener(place, pane);
    },
    /**
     * The tracker had something newer, so nothing was saved, or nobody knows
     * whether it was. The issue is read again, and what was typed waits beside it
     * for Save or Reset, unless the tracker turns out to have it.
     */
    refused: (): void => {
      setStartedFrom({});
      setTypedHere({});
      setSavedElsewhere((count) => count + 1);
    },
    /** Grows each time another pane saved this issue, which is then read again. */
    savedElsewhere,
    comment: draft.typed.comment ?? "",
    writeComment: (text: string): void => {
      draft.type({ comment: text === "" ? undefined : text });
    },
  };
}

/** Says that text which was brought back is not saved, and saves or drops it. */
export function UnsavedEdits({
  edits,
  busy,
  onSave,
}: {
  edits: ReturnType<typeof useIssueEdits>;
  busy: boolean;
  onSave: (save: IssueSave) => void;
}) {
  const { t } = useTranslation("common");
  if (edits.waiting.length === 0) return null;
  const { save } = edits;
  return (
    <div className="q-issues-actions">
      <span className="q-faint">{t("unsavedChanges")}</span>
      <ActButton className="q-btn ghost" disabled={busy} onClick={edits.reset}>
        {t("reset")}
      </ActButton>
      <ActButton
        className="q-btn secondary"
        disabled={busy || save === null}
        onClick={() => {
          if (save) onSave(save);
        }}
      >
        {t("save")}
      </ActButton>
    </div>
  );
}
