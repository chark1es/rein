import { useEffect, useId, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { Button, buttonVariants } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { ActButton, SwapLabel } from "@/features/forge/SwapLabel";
import { WriteUnconfirmedError, wasRefused } from "@/features/forge/writeOnce";
import type {
  ForgeIssueCapabilities,
  ForgeRepoRef,
  HostId,
  JiraIssueType,
  JiraProjectChoice,
  LinearTeamChoice,
} from "@/gen";
import { useFormDraft } from "@/hooks/use-form-draft";
import { usePress } from "@/hooks/use-press";
import { neverDispatched } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { formatList } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { newThreadHost } from "@/lib/keptHost";
import { formDrafts } from "@/lib/sideDrafts";
import { pushToast } from "@/lib/store/appStore";

import { jiraIssueRow } from "./jira";
import { type IssuePress, issueApis } from "./press";
import {
  forgeIssueRow,
  type IssueRow,
  issueError,
  linearIssueRow,
  nameList,
  namesLeftOut,
} from "./store";

/** Somewhere a new issue can go: a project's repository, Linear team or Jira project. */
export type IssueTarget = {
  key: string;
  label: string;
  accountId: string;
  capabilities: ForgeIssueCapabilities;
  /** Read on this visit. One an earlier visit left is shown, and nothing is sent to it. */
  current: boolean;
} & (
  | { kind: "forge"; repo: ForgeRepoRef }
  | { kind: "linear"; projectId: string; expected: LinearTeamChoice }
  | { kind: "jira"; projectId: string; expected: JiraProjectChoice }
);

/** What is typed for a new issue; a field left empty is not kept. */
const FIELDS = ["title", "body", "labels", "assignees"] as const;
type Field = (typeof FIELDS)[number];

/** Names one send, so that its answer settles its own mark and no other's. */
const newMark = () => `${Date.now()}-${Math.random().toString(36).slice(2)}`;

/**
 * Files an issue on the tracker. The draft stays when the tracker refuses it,
 * while the dialog is closed and when the page is left, so nothing typed is lost
 * to a mistake (ADR-260). It belongs to one computer, as the projects do.
 *
 * The draft also remembers where it was to go (`to`, by its name `toName`). Once
 * that is not here any more, the person says where it goes instead.
 *
 * An issue that was sent and not answered may be filed. The draft remembers that
 * (`asked`, which names the send), and says so until it was filed, refused or emptied.
 */
export function NewIssueDialog({
  host,
  open,
  onOpenChange,
  targets,
  settled,
  press,
  recheck,
  onCreated,
  onUnconfirmed,
}: {
  /** The computer the issue is filed from; null until its handshake named it. */
  host: HostId | null;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  targets: IssueTarget[];
  /** All of them are known. Until then one that is missing may only be late. */
  settled: boolean;
  /** Asked when the issue is sent: what it goes through, or null while it may not be. */
  press: () => IssuePress | null;
  /**
   * Reads where the target's project files issues once more. Linear and Jira are
   * asked for a project, and the computer picks its team as it is by then, so a
   * mapping changed elsewhere would file the issue where nobody chose.
   */
  recheck: (target: IssueTarget, go: IssuePress) => Promise<boolean>;
  onCreated: (row: IssueRow, capabilities: ForgeIssueCapabilities) => void;
  /** Nobody knows whether it was filed: the list is read again, and may show it. */
  onUnconfirmed: () => void;
}) {
  const { t } = useTranslation(["issues", "common"]);
  // The target on screen when the dialog opened, or picked since. Another one never
  // takes its place without being asked for.
  const [seen, setSeen] = useState<IssueTarget | null>(null);
  const [wasOpen, setWasOpen] = useState(false);
  const place = useMemo(() => ["new-issue", newThreadHost(host ?? ""), "draft"], [host]);
  const draft = useFormDraft(place);
  const { title = "", body = "", labels = "", assignees = "", asked, to, toName } = draft.typed;
  const hold = usePress();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const errorId = useId();
  // What was typed goes where it was typed for, whatever is offered by now.
  const wanted = to ?? seen?.key;
  const known = targets.find((candidate) => candidate.key === wanted);
  if (open !== wasOpen) {
    setWasOpen(open);
    if (open) setSeen(known ?? (to === undefined ? (targets[0] ?? null) : seen));
  } else if (open && seen === null && targets[0]) {
    setSeen(targets[0]);
  }
  const target = known ?? null;
  /** The one that is gone, where this visit has seen it. */
  const gone = target === null && seen?.key === wanted ? seen : null;
  const changed = wanted !== undefined && target === null;
  // The project files somewhere else now, or was hidden or removed.
  const instead = !changed
    ? null
    : (targets.find(
        (candidate) =>
          candidate.kind !== "forge" &&
          gone !== null &&
          gone.kind !== "forge" &&
          candidate.projectId === gone.projectId,
      ) ??
      targets[0] ??
      null);
  const kind = (target ?? seen)?.kind ?? "forge";
  const hasWords = FIELDS.some((field) => draft.typed[field] !== undefined);
  const type = (field: Field, text: string) => {
    // Kept under no computer it could be offered on another one.
    if (host === null) return;
    const where = target ?? gone;
    draft.type({
      ...(to === undefined && where ? { to: where.key, toName: where.label } : {}),
      [field]: text === "" ? undefined : text,
    });
    const now = draft.read();
    if (FIELDS.every((each) => now[each] === undefined)) draft.clear();
  };
  /** Only the person sends what is typed somewhere else. */
  const choose = (next: IssueTarget | null) => {
    setSeen(next);
    if (next && hasWords) draft.type({ to: next.key, toName: next.label });
    setError(null);
  };
  const jiraProject = open && target?.kind === "jira" ? target.projectId : null;
  const [types, setTypes] = useState<{ project: string; list: JiraIssueType[] } | null>(null);
  const [typeId, setTypeId] = useState("");
  const shownTypes = types !== null && types.project === jiraProject ? types.list : [];
  // The daemon picks the same one when none is named.
  const issueType =
    shownTypes.find((kind) => kind.id === typeId) ??
    shownTypes.find((kind) => kind.name.toLowerCase() === "task") ??
    shownTypes[0];
  const ready = target?.current === true && title.trim() !== "" && !busy && host !== null;

  useEffect(() => {
    if (jiraProject === null) return;
    let cancelled = false;
    issueApis()
      .jira.issueTypes(jiraProject)
      .then((list) => {
        if (!cancelled) setTypes({ project: jiraProject, list });
      })
      .catch((cause: unknown) => {
        if (!cancelled) setError(issueError(cause));
      });
    return () => {
      cancelled = true;
    };
  }, [jiraProject]);

  const submit = async () => {
    if (!target || !ready) return;
    // From here on it is this computer's, whichever is in front when it answers.
    const go = press();
    if (!go) {
      setError(t("detail.notReadYet"));
      return;
    }
    setBusy(true);
    setError(null);
    const issue = {
      title: title.trim(),
      body,
      labels: nameList(labels),
      assignees: nameList(assignees),
    };
    // What this press sends. The dialog can be left and opened again while the
    // mapping is read, and what is typed there since is not sent.
    let sent = draft.read();
    let isSent = false;
    const mark = newMark();
    let earlier: string | undefined;
    /** The draft goes on its way; the answer may never come, also when the app is closed. */
    const sending = () => {
      isSent = true;
      const now = draft.read();
      if (FIELDS.every((field) => now[field] === undefined)) return;
      earlier = now.asked;
      draft.type({ asked: mark });
      formDrafts.flush();
      if (now === sent) sent = draft.read();
    };
    /** Takes this send's mark away, and leaves that of a later one. */
    const settle = (next?: string) => {
      if (draft.read().asked === mark) draft.type({ asked: next });
    };
    try {
      if (!(await recheck(target, go))) {
        setError(t("create.targetChanged"));
        return;
      }
      // The mapping can still change between that answer and the issue: the
      // daemon compares it once more as it files, where it can (ADR-324).
      const compares = go.expects && target.capabilities.expected_destination === true;
      let row: IssueRow;
      sending();
      if (target.kind === "forge") {
        const created = await go.issues.createForgeIssue(target.accountId, target.repo, issue);
        row = forgeIssueRow(target.accountId, created.summary);
        // GitHub files the issue but drops what the account may not set.
        const dropped = namesLeftOut(issue, row);
        if (dropped.length > 0) {
          pushToast({
            title: t("create.leftOut"),
            description: formatList(dropped, "conjunction", "narrow"),
            variant: "info",
          });
        }
      } else if (target.kind === "jira") {
        const created = await go.jira.create(
          target.projectId,
          issue,
          issueType?.id ?? null,
          compares ? target.expected : undefined,
        );
        row = jiraIssueRow(target.accountId, created.summary);
      } else {
        const created = await go.issues.createLinearIssue(
          target.projectId,
          issue,
          compares ? target.expected : undefined,
        );
        row = linearIssueRow(target.accountId, created.summary);
      }
      // Typed on another visit meanwhile, it is another issue's.
      draft.clear(sent);
      settle();
      onOpenChange(false);
      onCreated(row, target.capabilities);
    } catch (cause) {
      // Older daemons can return a conflict while reading back a filed issue.
      // Only a compared destination that moved explains a refusal here.
      const conflict = isSent && !neverDispatched(cause) && toProtoError(cause).code === "conflict";
      const moved =
        conflict &&
        target.kind !== "forge" &&
        go.expects &&
        target.capabilities.expected_destination === true &&
        !(await recheck(target, go).catch(() => true));
      if (isSent && !moved && (conflict || !wasRefused(cause))) {
        setError(
          joinSentences([
            conflict || cause instanceof WriteUnconfirmedError ? null : issueError(cause),
            t("create.unconfirmed"),
          ]),
        );
        onUnconfirmed();
        return;
      }
      // An earlier send that nobody answered is as unknown as before.
      settle(earlier);
      setError(moved ? t("create.targetChanged") : issueError(cause));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("create.title")}</DialogTitle>
          <DialogDescription>{t("create.description")}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          {targets.length > 1 ? (
            <ChipSelect
              block
              label={t("create.target")}
              value={target?.key ?? ""}
              placeholder={t("create.target")}
              options={targets.map((option) => ({ value: option.key, label: option.label }))}
              onChange={(key) => choose(targets.find((option) => option.key === key) ?? null)}
              disabled={busy}
            />
          ) : null}
          {shownTypes.length > 0 ? (
            <ChipSelect
              block
              label={t("jira.issueType")}
              value={issueType?.id ?? ""}
              options={shownTypes.map((kind) => ({ value: kind.id, label: kind.name }))}
              onChange={setTypeId}
              disabled={busy}
            />
          ) : null}
          <label className="q-field" style={{ display: "block" }}>
            <span className="t">{t("create.titleField")}</span>
            <input
              className="q-input"
              data-autofocus
              value={title}
              readOnly={busy || host === null}
              onChange={(event) => type("title", event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && !event.nativeEvent.isComposing) {
                  event.preventDefault();
                  void submit();
                }
              }}
            />
          </label>
          <label className="q-field" style={{ display: "block" }}>
            <span className="t">{t("create.bodyField")}</span>
            <textarea
              className="q-input"
              rows={6}
              value={body}
              readOnly={busy || host === null}
              onChange={(event) => type("body", event.target.value)}
            />
          </label>
          <label className="q-field" style={{ display: "block" }}>
            <span className="t">{t("detail.labels")}</span>
            <input
              className="q-input"
              value={labels}
              readOnly={busy || host === null}
              placeholder={t("detail.labelsPlaceholder")}
              onChange={(event) => type("labels", event.target.value)}
            />
          </label>
          <label className="q-field" style={{ display: "block" }}>
            <span className="t">
              {kind !== "forge" ? t("create.assignee") : t("detail.assignees")}
            </span>
            <input
              className="q-input"
              value={assignees}
              readOnly={busy || host === null}
              placeholder={
                kind !== "forge"
                  ? t("create.assigneePlaceholder")
                  : t("detail.assigneesPlaceholder")
              }
              onChange={(event) => type("assignees", event.target.value)}
            />
          </label>
          {changed && gone === null && !settled ? (
            <p className="m-0 text-xs text-fg-3" role="status">
              {t("create.checking")}
            </p>
          ) : changed ? (
            <p className="m-0 text-xs text-danger" role="alert">
              {gone ? t("create.targetChanged") : t("create.away", { target: toName ?? "" })}{" "}
              {instead ? (
                <button type="button" className="q-link" onClick={() => choose(instead)}>
                  {t("create.useTarget", { target: instead.label })}
                </button>
              ) : null}
            </p>
          ) : target && !target.current ? (
            <p className="m-0 text-xs text-fg-3" role="status">
              {t("create.checking")}
            </p>
          ) : null}
          {error && !changed ? (
            <p id={errorId} className="m-0 text-xs text-danger" role="alert">
              {error}
            </p>
          ) : asked !== undefined && !busy && !changed ? (
            <p id={errorId} className="m-0 text-xs text-danger" role="alert">
              {t("create.unconfirmed")}
            </p>
          ) : null}
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={() => onOpenChange(false)}>
            {t("common:cancel")}
          </Button>
          <ActButton
            className={buttonVariants()}
            busy={busy}
            disabled={!ready}
            aria-describedby={error || asked !== undefined ? errorId : undefined}
            {...hold.button(JSON.stringify([target?.key, issueType?.id]), {
              onClick: () => void submit(),
            })}
          >
            <SwapLabel on={busy ? 1 : 0} labels={[t("create.submit"), t("create.submitting")]} />
          </ActButton>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
