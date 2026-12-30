import "@/styles/pages.css";
import "@/styles/viewParts.css";

import { GitPullRequestIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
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
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import type { ForgePrSummary, ForgeRemote, ThreadSummary } from "@/gen";
import { useFormDraft } from "@/hooks/use-form-draft";
import type { FormDraft } from "@/lib/sideDrafts";
import { isImeKey } from "@/lib/softwareKeyboard";
import { getClient, pushToast } from "@/lib/store/appStore";
import { threadKey } from "@/lib/store/pageOwner";
import { ForgeApi, parsePullRequestUrl, prWebUrl, stateLabel } from "./store";
import { notifyThreadLinks } from "./threadLinks";

const defaultApi = () => new ForgeApi((request) => getClient().request(request));

/**
 * "Link pull request…" from the command palette.
 *
 * Pasting a URL is the exact path (any supported host, including a custom one
 * the workspace already knows); picking from the repository's open PRs is the
 * shortcut. Nothing is listed when the workspace has no forge remote.
 */
export function LinkPullRequestDialog({
  open,
  thread,
  onClose,
  api = defaultApi,
}: {
  open: boolean;
  /** The thread in view; the dialog closes when it is another than it was opened for. */
  thread: ThreadSummary | null;
  onClose: () => void;
  api?: () => ForgeApi;
}) {
  const key = thread ? threadKey(thread.thread_id, thread.host) : null;
  const openedFor = useRef<string | null>(null);
  useEffect(() => {
    if (!open) openedFor.current = null;
    else if (openedFor.current === null) openedFor.current = key;
    else if (openedFor.current !== key) onClose();
  }, [open, key, onClose]);
  if (!thread) return null;
  return <LinkForm key={key} open={open} thread={thread} onClose={onClose} api={api} />;
}

function LinkForm({
  open,
  thread,
  onClose,
  api,
}: {
  open: boolean;
  thread: ThreadSummary;
  onClose: () => void;
  api: () => ForgeApi;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  // An address typed and not linked is there when the dialog opens again.
  const written = useFormDraft(["link-pr", thread.host, thread.thread_id]);
  const url = written.typed.url ?? "";
  /** This opening of the form, while it is on screen: a late answer closes no other. */
  const opening = useRef<object | null>(null);
  useEffect(() => {
    opening.current = open ? {} : null;
    return () => {
      opening.current = null;
    };
  }, [open]);
  const [repos, setRepos] = useState<ForgeRemote[]>([]);
  const [candidates, setCandidates] = useState<ForgePrSummary[]>([]);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const workspace = thread.workspace_path;

  useEffect(() => {
    if (!open || !workspace) return;
    let cancelled = false;
    setError(null);
    setRepos([]);
    setCandidates([]);
    setLoading(true);
    const client = api();
    client
      .detectRepo(workspace)
      .then(async (found) => {
        if (cancelled) return;
        setRepos(found);
        const repo = found[0]?.repo;
        if (!repo) return;
        const page = await client.listPrs(repo, { type: "open" }, 1);
        if (!cancelled) setCandidates(page.prs.slice(0, 8));
      })
      .catch((cause: unknown) => {
        if (!cancelled) setError(cause instanceof Error ? cause.message : String(cause));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [open, workspace, api]);

  /** `sent` is the typed address, when that is what is linked: only it is forgotten. */
  const link = async (repo: ForgeRemote["repo"], number: number, sent: FormDraft | null) => {
    if (busy) return;
    const from = opening.current;
    const typed = written.read();
    setBusy(true);
    setError(null);
    try {
      await api().linkPullRequest(thread.thread_id, repo, number);
      notifyThreadLinks(thread.thread_id);
      pushToast({ title: t("linkDialog.linked", { number }), variant: "success" });
      // Opened again, or typed in since: that is about the next one.
      const done = from !== null && opening.current === from && written.read() === typed;
      if (sent) written.clear(sent);
      if (done) onClose();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  };

  const submitUrl = () => {
    const reference = parsePullRequestUrl(
      url,
      repos.map((entry) => entry.repo),
    );
    if (!reference) {
      setError(t("linkDialog.invalid"));
      return;
    }
    void link(reference.repo, reference.number, written.read());
  };

  const knownRepo = repos[0]?.repo;

  return (
    <Dialog open={open} onOpenChange={(value) => (value ? undefined : onClose())}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("linkDialog.title")}</DialogTitle>
          <DialogDescription>
            {knownRepo
              ? t("linkDialog.pickFrom", { repo: `${knownRepo.owner}/${knownRepo.repo}` })
              : t("linkDialog.noRemote")}
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          <div className="q-pr-link-form">
            <Input
              value={url}
              onChange={(event) => written.type({ url: event.target.value })}
              onKeyDown={(event) => {
                if (event.key === "Enter" && !isImeKey(event)) submitUrl();
              }}
              placeholder="https://github.com/owner/repo/pull/12"
              aria-label={t("linkDialog.urlLabel")}
              data-autofocus
            />
            <button
              type="button"
              className="q-btn primary"
              disabled={busy || url.trim().length === 0}
              onClick={submitUrl}
            >
              {t("linkDialog.link")}
            </button>
          </div>

          {error ? (
            <p className="q-field-error" role="alert">
              {error}
            </p>
          ) : null}

          {loading ? (
            <LoadingState label={t("linkDialog.reading")} bodyClassName="q-pr-picks">
              {["62%", "48%", "70%"].map((width) => (
                <div key={width} className="q-pr-pick">
                  <Skeleton shape="circle" width={14} height={14} />
                  <Skeleton width={28} height={9} />
                  <Skeleton width={width} height={10} />
                </div>
              ))}
            </LoadingState>
          ) : candidates.length > 0 ? (
            <ul className="q-pr-picks" aria-label={t("linkDialog.openList")}>
              {candidates.map((pr) => (
                <li key={pr.number}>
                  <Tip lazy label={prWebUrl(pr.repo, pr.number)}>
                    <button
                      type="button"
                      className="q-pr-pick"
                      disabled={busy}
                      onClick={() => void link(pr.repo, pr.number, null)}
                    >
                      <GitPullRequestIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                      <span className="q-num">#{pr.number}</span>
                      <span className="q-pr-pick-title">{pr.title}</span>
                      <span className="q-faint">{stateLabel(pr.state).label}</span>
                    </button>
                  </Tip>
                </li>
              ))}
            </ul>
          ) : knownRepo && !loading && !error ? (
            <p className="q-faint" style={{ fontSize: 12 }}>
              {t("linkDialog.noneOpen", { repo: `${knownRepo.owner}/${knownRepo.repo}` })}
            </p>
          ) : null}
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            {t("common:cancel")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
