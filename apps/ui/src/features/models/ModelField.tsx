import { RotateCwIcon } from "lucide-react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import { SuggestInput, type Suggestion } from "@/components/ui/autocomplete";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import { proxyStoreOf, useProxy } from "@/features/proxy/proxyStore";
import type { HarnessKind, HarnessModel, HarnessModelCatalog } from "@/gen";
import { isModelPlaceholder } from "@/lib/models";
import type { MachineKey } from "@/lib/store/machines";
import { cn } from "@/lib/utils";

import { catalogKey, refreshModels, useHarnessModels, useModels } from "./modelStore";

/** The label a model shows: its listed name, else its id. */
export function modelLabel(id: string, models: readonly HarnessModel[]): string {
  return models.find((model) => model.id === id)?.display_name ?? id;
}

/**
 * Suggestions for a model field: each id with the name the harness gave it
 * beside it. A placeholder (an older daemon's `default` alias) is no model,
 * so it is never suggested.
 */
export function modelSuggestions(
  ids: readonly string[],
  models: readonly HarnessModel[],
): Suggestion[] {
  return ids
    .filter((id) => !isModelPlaceholder(id))
    .map((id) => {
      const model = models.find((candidate) => candidate.id === id);
      const label = model?.display_name ?? undefined;
      return label && label !== id ? { value: id, label } : id;
    });
}

/**
 * Another computer's list for a model field (Settings, ADR-159): the field's
 * suggestions, status line, count and Refresh all come from it, never from
 * the computer in front's.
 */
export type RemoteModels = {
  /** The computer the list is from: a routed harness names that computer's profile. */
  computer: MachineKey;
  /** Its list; `undefined` while it is read. */
  catalog: HarnessModelCatalog | undefined;
  /** The read failed. */
  failed: boolean;
  /** Asks that computer to detect the list again. */
  refresh: () => void;
};

/**
 * A model field fed by the daemon's detected list for one harness (or one
 * configured ACP agent). Any text is accepted: a custom alias or a model the
 * CLI does not advertise is legitimate. The form owns the value (see
 * `useModelChoice`, which starts on the model the harness reports as its
 * default).
 */
export function ModelField({
  id,
  harness,
  agentId = null,
  name,
  value,
  onChange,
  extra = [],
  ariaLabel,
  placeholder,
  className,
  remote = null,
}: {
  id?: string;
  harness: HarnessKind;
  agentId?: string | null;
  /** The harness or agent as people know it, for the status line. */
  name: string;
  value: string;
  onChange: (model: string) => void;
  /** More ids to offer after the detected ones (a live session's catalogue). */
  extra?: readonly string[];
  ariaLabel?: string;
  /** The empty field's hint; "Choose a model" by default. */
  placeholder?: string;
  className?: string;
  /** Another computer's list for this harness, when the model runs there. */
  remote?: RemoteModels | null;
}) {
  const { t } = useTranslation("common");
  const here = useHarnessModels(harness, agentId);
  const models = remote ? (remote.catalog?.models ?? []) : here;
  const ids = [...new Set([...models.map((model) => model.id), ...extra])];
  return (
    <div className={cn("flex min-w-0 flex-col gap-1.5", className)}>
      <SuggestInput
        id={id}
        aria-label={ariaLabel}
        value={value}
        onValueChange={onChange}
        suggestions={modelSuggestions(ids, models)}
        showLabel={t("showSuggestions")}
        placeholder={placeholder ?? t("models.choose")}
        mono
      />
      <ModelStatus harness={harness} agentId={agentId} name={name} remote={remote} />
    </div>
  );
}

/** What a model list's status line says, and whether a refresh is running. */
export type ModelStatusLine = {
  line: { text: string; tone: "muted" | "error" } | null;
  /** The first list is still being read: a picker shows a skeleton for it. */
  detecting: boolean;
  /** "Routed through <profile>." for a proxy-routed harness. */
  routed: string | null;
  busy: boolean;
};

/**
 * The status of one detected list in words: detecting, not installed, failed
 * (with or without the last list kept), empty, or how many models there are.
 */
export function useModelStatus(
  harness: HarnessKind,
  agentId: string | null,
  name: string,
  remote: RemoteModels | null = null,
): ModelStatusLine {
  const { t } = useTranslation("common");
  const frontCatalog = useModels((state) => state.catalogs[catalogKey(harness, agentId)]);
  const frontFailed = useModels(
    (state) => state.error !== null && !state.catalogs[catalogKey(harness, agentId)],
  );
  // Another computer's list stands in for the front's entirely.
  const catalog = remote ? remote.catalog : frontCatalog;
  const listFailed = remote ? remote.failed && !remote.catalog : frontFailed;
  const profileId = catalog?.source.kind === "proxy" ? catalog.source.profile_id : null;
  const frontName = useProxy((state) =>
    profileId ? state.profiles.find((profile) => profile.id === profileId)?.name : undefined,
  );
  // The profile is the list's own computer's: its CLIProxyAPI, never the front's.
  const profileName = remote
    ? profileId
      ? proxyStoreOf(remote.computer)
          .getProxyState()
          .profiles.find((profile) => profile.id === profileId)?.name
      : undefined
    : frontName;
  const count = catalog?.models.length ?? 0;

  let line: ModelStatusLine["line"] = null;
  const detecting = !listFailed && (!catalog || catalog.status === "detecting") && count === 0;
  if (listFailed) {
    line = { text: `${t("models.listFailed")} ${t("models.typeHint")}`, tone: "error" };
  } else if (!catalog || catalog.status === "detecting") {
    line = count === 0 ? { text: t("models.detecting", { harness: name }), tone: "muted" } : null;
  } else if (catalog.status === "unavailable") {
    line = { text: t("models.unavailable", { harness: name }), tone: "muted" };
  } else if (catalog.status === "error") {
    const error = catalog.error ?? t("unknown");
    line =
      count === 0
        ? {
            text: `${t("models.failed", { harness: name, error })} ${t("models.typeHint")}`,
            tone: "error",
          }
        : { text: t("models.failedKept", { error }), tone: "error" };
  } else if (count === 0) {
    line = {
      text: `${t("models.none", { harness: name })} ${t("models.typeHint")}`,
      tone: "muted",
    };
  } else {
    line = { text: t("models.count", { count, harness: name }), tone: "muted" };
  }
  return {
    line,
    detecting,
    routed: profileId ? t("models.routed", { profile: profileName ?? "CLIProxyAPI" }) : null,
    busy: catalog?.refreshing ?? false,
  };
}

/**
 * One quiet line under a model field: how many models there are or why the
 * list failed, and a Refresh control. Refresh is never disabled: the daemon
 * runs one detection per harness however often it is asked, and a click also
 * re-reads a list whose event was missed.
 *
 * The first read is a skeleton, never a sentence (ADR-072): a placeholder bar
 * where the count will be, or, with `quietWhileDetecting`, nothing at all
 * because the caller's model picker shows placeholder rows. While that first
 * read runs, Refresh keeps its own label and only spins; "Detecting…" is for a
 * re-read of a list that is already on screen.
 */
export function ModelStatus({
  harness,
  agentId = null,
  name,
  quietWhileDetecting = false,
  className,
  remote = null,
}: {
  harness: HarnessKind;
  agentId?: string | null;
  name: string;
  quietWhileDetecting?: boolean;
  className?: string;
  /** Another computer's list and refresh, in place of the front's. */
  remote?: RemoteModels | null;
}) {
  const { t } = useTranslation("common");
  const status = useModelStatus(harness, agentId, name, remote);
  const { routed, busy, detecting } = status;
  const line = detecting ? null : status.line;

  return (
    <div
      className={cn(
        "flex min-w-0 items-start gap-2 text-xs leading-4 text-muted-foreground",
        className,
      )}
    >
      <span className="min-w-0 flex-1">
        {detecting && !quietWhileDetecting ? (
          <LoadingState
            inline
            label={status.line?.text ?? t("models.refreshing")}
            bodyClassName="py-1"
          >
            <Skeleton width="11rem" height={8} />
          </LoadingState>
        ) : null}
        {line ? (
          <span
            role={line.tone === "error" ? "alert" : "status"}
            className={line.tone === "error" ? "text-destructive" : undefined}
          >
            {line.text}
          </span>
        ) : null}
        {routed ? <span className="block">{routed}</span> : null}
      </span>
      <Tip
        label={
          busy && !detecting ? t("models.refreshing") : t("models.refreshTitle", { harness: name })
        }
        type="description"
      >
        <button
          type="button"
          onClick={() => (remote ? remote.refresh() : void refreshModels(harness, agentId))}
          aria-label={t("models.refreshAria", { harness: name })}
          aria-busy={busy}
          className="hit-area relative -my-0.5 inline-flex h-5 shrink-0 items-center gap-1 rounded-md px-1 text-xs text-fg-2 transition-colors duration-micro hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring"
        >
          <RotateCwIcon className={cn("size-3", busy && "q-spin")} aria-hidden />
          <SwapLabel
            labels={[t("models.refresh"), t("models.refreshing")]}
            on={busy && !detecting}
          />
        </button>
      </Tip>
    </div>
  );
}
