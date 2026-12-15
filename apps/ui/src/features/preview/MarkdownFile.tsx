import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Markdown } from "@/components/thread/Markdown";
import { LoadingState } from "@/components/ui/skeleton";
import type { ThreadSummary } from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { getClient } from "@/lib/store/appStore";

/** The most text a Markdown preview reads; a larger file says so instead. */
const MAX_MARKDOWN_BYTES = 512 * 1024;

type State =
  | { kind: "loading" }
  | { kind: "ready"; text: string }
  | { kind: "tooLarge" }
  | { kind: "failed"; message: string };

/** A workspace Markdown file, rendered as the thread renders replies (ADR-110). */
export function MarkdownFile({
  thread,
  path,
  revision,
}: {
  thread: ThreadSummary;
  path: string;
  /** Changes on Reload. */
  revision: number;
}) {
  const { t } = useTranslation("ide");
  const [state, setState] = useState<State>({ kind: "loading" });
  // biome-ignore lint/correctness/useExhaustiveDependencies: `revision` is the Reload trigger
  useEffect(() => {
    let live = true;
    setState({ kind: "loading" });
    getClient()
      .request({
        type: "fs_read",
        host: thread.host,
        workspace: thread.workspace_path,
        path,
        bytes_base64: false,
        max_bytes: MAX_MARKDOWN_BYTES,
      })
      .then((response) => {
        if (!live || response.type !== "fs_file") return;
        const file = response.file;
        if (file.content_omitted === "too_large" || file.truncated) setState({ kind: "tooLarge" });
        else setState({ kind: "ready", text: file.content ?? "" });
      })
      .catch((cause) => {
        if (live) setState({ kind: "failed", message: toProtoError(cause).message });
      });
    return () => {
      live = false;
    };
  }, [thread.host, thread.workspace_path, path, revision]);

  if (state.kind === "loading") {
    return (
      <LoadingState label={t("workspace.markdownLoading")} bodyClassName="q-pv-state">
        <div className="q-skel" style={{ height: 10, width: "44%" }} />
        <div className="q-skel" style={{ height: 10, width: "66%", marginTop: 8 }} />
      </LoadingState>
    );
  }
  if (state.kind !== "ready") {
    return (
      <div className="q-sub-empty q-pv-state">
        <p className="q-pv-state-t">
          {state.kind === "tooLarge"
            ? t("workspace.markdownTooLarge")
            : t("workspace.markdownFailed")}
        </p>
        {state.kind === "failed" ? <p>{state.message}</p> : null}
      </div>
    );
  }
  return (
    <div className="q-pv-md q-scroll">
      <Markdown text={state.text} math />
    </div>
  );
}
