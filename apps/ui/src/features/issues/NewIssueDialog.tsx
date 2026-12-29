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
import type { ForgeIssueCapabilities, ForgeRepoRef, JiraIssueType } from "@/gen";
import { formatList } from "@/lib/i18n";
import { getClient, pushToast } from "@/lib/store/appStore";

import { JiraApi, jiraIssueRow } from "./jira";
import {
  forgeIssueRow,
  type IssueApi,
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
} & ({ kind: "forge"; repo: ForgeRepoRef } | { kind: "linear" | "jira"; projectId: string });

const defaultJira = () => new JiraApi((request) => getClient().request(request));

/**
 * Files an issue on the tracker. The draft stays when the tracker refuses it,
 * and while the dialog is closed, so nothing typed is lost to a mistake.
 */
export function NewIssueDialog({
  open,
  onOpenChange,
  targets,
  api,
  jira = defaultJira,
  onCreated,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  targets: IssueTarget[];
  api: () => IssueApi;
  jira?: () => JiraApi;
  onCreated: (row: IssueRow, capabilities: ForgeIssueCapabilities) => void;
}) {
  const { t } = useTranslation(["issues", "common"]);
  const [targetKey, setTargetKey] = useState("");
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [labels, setLabels] = useState("");
  const [assignees, setAssignees] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const errorId = useId();
  // A project that was hidden or removed meanwhile leaves the first one.
  const target = targets.find((candidate) => candidate.key === targetKey) ?? targets[0];
  const jiraProject = open && target?.kind === "jira" ? target.projectId : null;
  const [types, setTypes] = useState<{ project: string; list: JiraIssueType[] } | null>(null);
  const [typeId, setTypeId] = useState("");
  const shownTypes = types !== null && types.project === jiraProject ? types.list : [];
  // The daemon picks the same one when none is named.
  const issueType =
    shownTypes.find((kind) => kind.id === typeId) ??
    shownTypes.find((kind) => kind.name.toLowerCase() === "task") ??
    shownTypes[0];
  const ready = target !== undefined && title.trim() !== "" && !busy;

  // biome-ignore lint/correctness/useExhaustiveDependencies: `jira` is a factory; only another project has other types
  useEffect(() => {
    if (jiraProject === null) return;
    let cancelled = false;
    jira()
      .issueTypes(jiraProject)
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
    setBusy(true);
    setError(null);
    const issue = {
      title: title.trim(),
      body,
      labels: nameList(labels),
      assignees: nameList(assignees),
    };
    try {
      let row: IssueRow;
      if (target.kind === "forge") {
        const created = await api().createForgeIssue(target.accountId, target.repo, issue);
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
        const created = await jira().create(target.projectId, issue, issueType?.id ?? null);
        row = jiraIssueRow(target.accountId, created.summary);
      } else {
        const created = await api().createLinearIssue(target.projectId, issue);
        row = linearIssueRow(target.accountId, created.summary);
      }
      setTitle("");
      setBody("");
      setLabels("");
      setAssignees("");
      onOpenChange(false);
      onCreated(row, target.capabilities);
    } catch (cause) {
      setError(issueError(cause));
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
              options={targets.map((option) => ({ value: option.key, label: option.label }))}
              onChange={setTargetKey}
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
              {target && target.kind !== "forge" ? t("create.assignee") : t("detail.assignees")}
            </span>
            <input
              className="q-input"
              value={assignees}
              readOnly={busy}
              placeholder={
                target && target.kind !== "forge"
                  ? t("create.assigneePlaceholder")
                  : t("detail.assigneesPlaceholder")
              }
              onChange={(event) => setAssignees(event.target.value)}
            />
          </label>
          {error ? (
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
