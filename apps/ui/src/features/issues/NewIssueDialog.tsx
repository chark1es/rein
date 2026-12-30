import { useEffect, useId, useState } from "react";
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
import type {
  ForgeIssueCapabilities,
  ForgeRepoRef,
  JiraIssueType,
  JiraProjectChoice,
  LinearTeamChoice,
} from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { formatList } from "@/lib/i18n";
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

/**
 * Files an issue on the tracker. The draft stays when the tracker refuses it,
 * and while the dialog is closed, so nothing typed is lost to a mistake.
 */
export function NewIssueDialog({
  open,
  onOpenChange,
  targets,
  press,
  recheck,
  onCreated,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  targets: IssueTarget[];
  /** Asked when the issue is sent: what it goes through, or null while it may not be. */
  press: () => IssuePress | null;
  /**
   * Reads where the target's project files issues once more. Linear and Jira are
   * asked for a project, and the computer picks its team as it is by then, so a
   * mapping changed elsewhere would file the issue where nobody chose.
   */
  recheck: (target: IssueTarget, go: IssuePress) => Promise<boolean>;
  onCreated: (row: IssueRow, capabilities: ForgeIssueCapabilities) => void;
}) {
  const { t } = useTranslation(["issues", "common"]);
  // The target on screen when the dialog opened, or picked since. Another one never
  // takes its place without being asked for.
  const [seen, setSeen] = useState<IssueTarget | null>(null);
  const [wasOpen, setWasOpen] = useState(false);
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [labels, setLabels] = useState("");
  const [assignees, setAssignees] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const errorId = useId();
  const known = targets.find((candidate) => candidate.key === seen?.key);
  if (open !== wasOpen) {
    setWasOpen(open);
    if (open) setSeen(known ?? targets[0] ?? null);
  } else if (open && seen === null && targets[0]) {
    setSeen(targets[0]);
  }
  const target = known ?? null;
  // The project files somewhere else now, or was hidden or removed.
  const instead =
    seen === null || target
      ? null
      : (targets.find(
          (candidate) =>
            candidate.kind !== "forge" &&
            seen.kind !== "forge" &&
            candidate.projectId === seen.projectId,
        ) ??
        targets[0] ??
        null);
  const changed = seen !== null && target === null;
  const kind = (target ?? seen)?.kind ?? "forge";
  const jiraProject = open && target?.kind === "jira" ? target.projectId : null;
  const [types, setTypes] = useState<{ project: string; list: JiraIssueType[] } | null>(null);
  const [typeId, setTypeId] = useState("");
  const shownTypes = types !== null && types.project === jiraProject ? types.list : [];
  // The daemon picks the same one when none is named.
  const issueType =
    shownTypes.find((kind) => kind.id === typeId) ??
    shownTypes.find((kind) => kind.name.toLowerCase() === "task") ??
    shownTypes[0];
  const ready = target?.current === true && title.trim() !== "" && !busy;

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
    try {
      if (!(await recheck(target, go))) {
        setError(t("create.targetChanged"));
        return;
      }
      // The mapping can still change between that answer and the issue: the
      // daemon compares it once more as it files, where it can (ADR-324).
      const compares = go.expects && target.capabilities.expected_destination === true;
      let row: IssueRow;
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
      setTitle("");
      setBody("");
      setLabels("");
      setAssignees("");
      onOpenChange(false);
      onCreated(row, target.capabilities);
    } catch (cause) {
      // Refused for its destination: say where it goes now. Nothing is sent again.
      const moved =
        target.kind !== "forge" &&
        toProtoError(cause).code === "conflict" &&
        !(await recheck(target, go).catch(() => true));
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
              onChange={(key) => {
                setSeen(targets.find((option) => option.key === key) ?? null);
                setError(null);
              }}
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
              readOnly={busy}
              onChange={(event) => setTitle(event.target.value)}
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
              readOnly={busy}
              onChange={(event) => setBody(event.target.value)}
            />
          </label>
          <label className="q-field" style={{ display: "block" }}>
            <span className="t">{t("detail.labels")}</span>
            <input
              className="q-input"
              value={labels}
              readOnly={busy}
              placeholder={t("detail.labelsPlaceholder")}
              onChange={(event) => setLabels(event.target.value)}
            />
          </label>
          <label className="q-field" style={{ display: "block" }}>
            <span className="t">
              {kind !== "forge" ? t("create.assignee") : t("detail.assignees")}
            </span>
            <input
              className="q-input"
              value={assignees}
              readOnly={busy}
              placeholder={
                kind !== "forge"
                  ? t("create.assigneePlaceholder")
                  : t("detail.assigneesPlaceholder")
              }
              onChange={(event) => setAssignees(event.target.value)}
            />
          </label>
          {changed ? (
            <p className="m-0 text-xs text-danger" role="alert">
              {t("create.targetChanged")}{" "}
              {instead ? (
                <button
                  type="button"
                  className="q-link"
                  onClick={() => {
                    setSeen(instead);
                    setError(null);
                  }}
                >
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
            aria-describedby={error ? errorId : undefined}
            onClick={() => void submit()}
          >
            <SwapLabel on={busy ? 1 : 0} labels={[t("create.submit"), t("create.submitting")]} />
          </ActButton>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
