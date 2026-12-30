import "@/styles/viewParts.css";
import "@/styles/memory.css";
import {
  BookMarkedIcon,
  ChevronDownIcon,
  FileTextIcon,
  FolderInputIcon,
  PinIcon,
  PlusIcon,
  SearchIcon,
} from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";

import { EmptyState } from "@/components/common/EmptyState";
import {
  PhoneBackButton,
  PhoneLargeTitle,
  PhoneNavButton,
  PhoneSettingsBack,
} from "@/components/shell/PhoneNav";
import { Button } from "@/components/ui/button";
import {
  Menu,
  MenuCheckboxItem,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuTrigger,
} from "@/components/ui/menu";
import {
  SegmentedControl,
  SegmentedControlCount,
  SegmentedControlItem,
} from "@/components/ui/segmented-control";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import type { Memory, MemoryAuthor, MemoryKind, MemoryScopeKind } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { errorWords } from "@/lib/client/errors";
import { harnessLabel } from "@/lib/entities";
import { formatAge, formatNumber } from "@/lib/i18n";
import { goUp } from "@/lib/platform/goBack";
import { settingsPath } from "@/lib/settings";
import { navigate } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { loadMoreMemories, setMemoryFilter, setMemoryQuery, setMemoryView } from "./changes";
import {
  AUTHORS,
  authorLabel,
  awaitsAcceptance,
  KINDS,
  kindLabel,
  SCOPES,
  scopeKindLabel,
  scopeLabel,
} from "./labels";
import { MarkdownEditor } from "./MarkdownEditor";
import { MemoryDetail } from "./MemoryDetail";
import { MemoryEditor } from "./MemoryEditor";
import { MoveNotesDialog, ProjectSuggestions } from "./ProjectIdentity";
import { memoryPath, openMemory } from "./routes";
import {
  isMemoryOff,
  loadMemories,
  loadMemorySettings,
  type MemoryView,
  useMemory,
  useMemoryCanWrite,
  useMemoryProjects,
} from "./store";

export { memoryPath, openMemory };

const VIEWS: MemoryView[] = ["active", "suggested", "review", "archived"];

/**
 * The memory list, opened from Settings → Memory: one list in the main area,
 * and a memory's detail pushed in its place (DESIGN.md, Layout: no second
 * column). It has no button or tab of its own; the desktop shows the Settings
 * sidebar beside it and the phone pushes it from Settings (ADR-166).
 */
export function MemoryPage({ path }: { path: string }) {
  const id = path.split("/")[2];
  const supported = useMemory((state) => state.supported);
  const settings = useMemory((state) => state.settings);
  const settingsError = useMemory((state) => state.settingsError);

  useEffect(() => {
    if (supported === null) void loadMemorySettings();
  }, [supported]);

  if (supported === false) return <MemoryUnavailable kind="unsupported" />;
  if (supported === null || !settings) {
    if (settingsError) return <MemoryUnavailable kind="error" />;
    return <MemoryListShell loading />;
  }
  if (!settings.settings.enabled) return <MemoryUnavailable kind="off" />;
  // Keyed: Accept and Reject on one suggestion are never the next one's.
  if (id) return <MemoryDetail key={id} id={decodeURIComponent(id)} />;
  return <MemoryList />;
}

/**
 * The phone list's back control: it returns to Settings → Memory, the page
 * the list opens from (ADR-166). Until this computer says it has memory that
 * page may not exist, so it returns to Settings itself.
 */
function MemorySettingsBack() {
  const { t } = useTranslation("memory");
  const supported = useMemory((state) => state.supported);
  if (supported !== true) return <PhoneSettingsBack />;
  return (
    <PhoneBackButton
      label={t("backToSettings")}
      onClick={() =>
        goUp({ kind: "placeholder", surface: "settings", path: settingsPath("memory") })
      }
    />
  );
}

function MemoryUnavailable({ kind }: { kind: "off" | "unsupported" | "error" }) {
  const { t } = useTranslation("memory");
  const isPhone = useIsPhone();
  const error = useMemory((state) => state.settingsError);
  return (
    <main className="q-main" aria-label={t("title")}>
      {isPhone ? (
        <div className="q-ph-nav">
          <MemorySettingsBack />
          <span className="ttl" />
          <span />
        </div>
      ) : null}
      <EmptyState
        fill
        icon={BookMarkedIcon}
        tone={kind === "error" ? "error" : "empty"}
        title={t(`gate.${kind}.title`)}
        description={kind === "error" && error ? errorWords(error).message : t(`gate.${kind}.body`)}
        action={
          kind === "off" ? (
            <Button
              variant="secondary"
              onClick={() =>
                navigate({ kind: "placeholder", surface: "settings", path: settingsPath("labs") })
              }
            >
              {t("gate.off.action")}
            </Button>
          ) : kind === "error" ? (
            <Button variant="secondary" onClick={() => void loadMemorySettings()}>
              {t("retry")}
            </Button>
          ) : undefined
        }
      />
    </main>
  );
}

function MemoryList() {
  const { t } = useTranslation("memory");
  const isPhone = useIsPhone();
  const view = useMemory((state) => state.view);
  const listLoaded = useMemory((state) => state.listLoaded);
  const canWrite = useMemoryCanWrite();
  const projects = useMemoryProjects();
  const [editorOpen, setEditorOpen] = useState(false);
  const [moveOpen, setMoveOpen] = useState(false);
  const [textOpen, setTextOpen] = useState(false);
  const onCreate = canWrite ? () => setEditorOpen(true) : undefined;
  // Notes move between projects (ADR-247): two projects and one with notes.
  const canMove =
    canWrite && projects.length > 1 && projects.some((project) => project.memory_count > 0);

  useEffect(() => {
    void loadMemories();
  }, []);

  const editor = (
    <>
      <MemoryEditor open={editorOpen} onClose={() => setEditorOpen(false)} />
      {canMove ? <MoveNotesDialog open={moveOpen} onClose={() => setMoveOpen(false)} /> : null}
      {canWrite ? <MarkdownEditor open={textOpen} onClose={() => setTextOpen(false)} /> : null}
    </>
  );

  if (isPhone) {
    return (
      <main className="q-main" aria-label={t("title")}>
        <PhoneLargeTitle
          title={t("title")}
          back={<MemorySettingsBack />}
          actions={
            canWrite ? (
              <>
                <PhoneNavButton label={t("text.open")} onClick={() => setTextOpen(true)}>
                  <FileTextIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
                </PhoneNavButton>
                {canMove ? (
                  <PhoneNavButton label={t("projects.move.open")} onClick={() => setMoveOpen(true)}>
                    <FolderInputIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
                  </PhoneNavButton>
                ) : null}
                <PhoneNavButton label={t("new")} onClick={() => setEditorOpen(true)}>
                  <PlusIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
                </PhoneNavButton>
              </>
            ) : null
          }
        />
        <div className="q-ph-body">
          <div className="q-mem-ph-tools">
            <SearchField />
            <div className="q-mem-views-scroll">
              <ViewSwitch />
            </div>
          </div>
          <ReviewNote />
          {view === "active" ? <ProjectSuggestions /> : null}
          <div className="q-ph-group">
            <Rows loading={!listLoaded} view={view} onCreate={onCreate} />
          </div>
        </div>
        {editor}
      </main>
    );
  }

  return (
    <main className="q-main" aria-label={t("title")}>
      <header className="q-page-head q-mem-head">
        <h1>{t("title")}</h1>
        <span className="grow" />
        <SearchField />
        <ScopeFilter />
        <KindFilter />
        <AuthorFilter />
        <OutOfDateFilter />
        {canMove ? (
          <Button variant="ghost" onClick={() => setMoveOpen(true)}>
            {t("projects.move.open")}
          </Button>
        ) : null}
        {canWrite ? (
          <Button variant="ghost" onClick={() => setTextOpen(true)}>
            {t("text.open")}
          </Button>
        ) : null}
        {canWrite ? (
          <Button variant="secondary" onClick={() => setEditorOpen(true)}>
            <PlusIcon strokeWidth={1.5} aria-hidden />
            {t("new")}
          </Button>
        ) : null}
      </header>
      <div className="q-page">
        <div className="q-mem-wrap">
          <ViewSwitch />
          <ReviewNote />
          {view === "active" ? <ProjectSuggestions /> : null}
          <Rows loading={!listLoaded} view={view} onCreate={onCreate} />
        </div>
      </div>
      {editor}
    </main>
  );
}

/** The loading frame before settings say whether memory is on. */
function MemoryListShell({ loading }: { loading: boolean }) {
  const { t } = useTranslation("memory");
  const isPhone = useIsPhone();
  if (isPhone) {
    // Opened cold from a link on the phone, it is still the pushed screen.
    return (
      <main className="q-main" aria-label={t("title")}>
        <PhoneLargeTitle title={t("title")} back={<MemorySettingsBack />} />
        <div className="q-ph-body">{loading ? <RowsSkeleton /> : null}</div>
      </main>
    );
  }
  return (
    <main className="q-main" aria-label={t("title")}>
      <header className="q-page-head q-mem-head">
        <h1>{t("title")}</h1>
      </header>
      <div className="q-page">
        <div className="q-mem-wrap">{loading ? <RowsSkeleton /> : null}</div>
      </div>
    </main>
  );
}

function SearchField() {
  const { t } = useTranslation("memory");
  const query = useMemory((state) => state.query);
  return (
    <label className="q-mem-search">
      <SearchIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
      <input
        type="search"
        spellCheck={false}
        autoCapitalize="none"
        autoCorrect="off"
        value={query}
        placeholder={t("search")}
        aria-label={t("search")}
        onChange={(event) => setMemoryQuery(event.target.value)}
      />
    </label>
  );
}

function ViewSwitch() {
  const { t } = useTranslation("memory");
  const view = useMemory((state) => state.view);
  const suggested = useMemory((state) => state.suggestedCount);
  const review = useMemory((state) => state.needsReviewCount);
  return (
    <SegmentedControl
      className="q-mem-views"
      aria-label={t("views.label")}
      value={view}
      onValueChange={(next) => {
        const match = VIEWS.find((entry) => entry === next);
        if (match) setMemoryView(match);
      }}
    >
      {VIEWS.map((key) => (
        <SegmentedControlItem key={key} value={key}>
          {t(`views.${key}`)}
          {key === "suggested" && suggested > 0 ? (
            <SegmentedControlCount>{formatNumber(suggested)}</SegmentedControlCount>
          ) : null}
          {key === "review" && review > 0 ? (
            <SegmentedControlCount>{formatNumber(review)}</SegmentedControlCount>
          ) : null}
        </SegmentedControlItem>
      ))}
    </SegmentedControl>
  );
}

/** Suggestions wait for the person: the one line on the page that is blue. */
function ReviewNote() {
  const { t } = useTranslation("memory");
  const view = useMemory((state) => state.view);
  const suggested = useMemory((state) => state.suggestedCount);
  const review = useMemory((state) => state.needsReviewCount);
  if (view !== "active" || (suggested === 0 && review === 0)) return null;
  return (
    <p className="q-mem-note">
      <span className="q-dot you" aria-hidden />
      <span className="grow">
        {suggested > 0 && review > 0
          ? t("note.both", {
              suggestions: t("note.suggestions", { count: suggested }),
              reviews: t("note.reviews", { count: review }),
            })
          : suggested > 0
            ? t("note.suggestionsWait", { count: suggested })
            : t("note.reviewsWait", { count: review })}
      </span>
      <button
        type="button"
        className="q-link"
        onClick={() => setMemoryView(suggested > 0 ? "suggested" : "review")}
      >
        {t("note.review")}
      </button>
    </p>
  );
}

function FilterMenu<T extends string>({
  label,
  allLabel,
  options,
  selected,
  onChange,
}: {
  label: string;
  allLabel: string;
  options: { value: T; label: string }[];
  selected: T[];
  onChange: (next: T[]) => void;
}) {
  const current =
    selected.length === 0
      ? allLabel
      : selected.length === 1
        ? (options.find((option) => option.value === selected[0])?.label ?? allLabel)
        : `${label} · ${formatNumber(selected.length)}`;
  return (
    <Menu>
      <MenuTrigger className="q-btn ghost q-mem-filter" aria-label={`${label}: ${current}`}>
        <span>{current}</span>
        <ChevronDownIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
      </MenuTrigger>
      <MenuContent align="end">
        <MenuGroup>
          <MenuGroupLabel>{label}</MenuGroupLabel>
          {options.map((option) => (
            <MenuCheckboxItem
              key={option.value}
              value={option.value}
              checked={selected.includes(option.value)}
              onCheckedChange={(checked) =>
                onChange(
                  checked
                    ? [...selected, option.value]
                    : selected.filter((value) => value !== option.value),
                )
              }
            >
              {option.label}
            </MenuCheckboxItem>
          ))}
        </MenuGroup>
      </MenuContent>
    </Menu>
  );
}

function ScopeFilter() {
  const { t } = useTranslation("memory");
  const scopes = useMemory((state) => state.filter.scopes);
  return (
    <FilterMenu<MemoryScopeKind>
      label={t("filters.scope")}
      allLabel={t("filters.allScopes")}
      options={SCOPES.map((scope) => ({ value: scope, label: scopeKindLabel(t, scope) }))}
      selected={scopes}
      onChange={(next) => setMemoryFilter({ scopes: next })}
    />
  );
}

function KindFilter() {
  const { t } = useTranslation("memory");
  const kinds = useMemory((state) => state.filter.kinds);
  return (
    <FilterMenu<MemoryKind>
      label={t("filters.kind")}
      allLabel={t("filters.allKinds")}
      options={KINDS.map((kind) => ({ value: kind, label: kindLabel(t, kind) }))}
      selected={kinds}
      onChange={(next) => setMemoryFilter({ kinds: next })}
    />
  );
}

function AuthorFilter() {
  const { t } = useTranslation("memory");
  const authors = useMemory((state) => state.filter.authors);
  return (
    <FilterMenu<MemoryAuthor>
      label={t("filters.author")}
      allLabel={t("filters.allAuthors")}
      options={AUTHORS.map((author) => ({ value: author, label: authorLabel(t, author) }))}
      selected={authors}
      onChange={(next) => setMemoryFilter({ authors: next })}
    />
  );
}

/** "May be out of date": notes that name a path found missing. */
function OutOfDateFilter() {
  const { t } = useTranslation("memory");
  const on = useMemory((state) => state.filter.outOfDate);
  return (
    <Button
      variant="ghost"
      className="q-mem-filter"
      aria-pressed={on}
      data-on={on ? "" : undefined}
      onClick={() => setMemoryFilter({ outOfDate: !on })}
    >
      {t("filters.outOfDate")}
    </Button>
  );
}

function Rows({
  loading,
  view,
  onCreate,
}: {
  loading: boolean;
  view: MemoryView;
  /** Absent on a device that cannot change memory. */
  onCreate: (() => void) | undefined;
}) {
  const { t } = useTranslation("memory");
  const memories = useMemory((state) => state.memories);
  const error = useMemory((state) => state.listError);
  const query = useMemory((state) => state.query.trim());
  const nextCursor = useMemory((state) => state.nextCursor);
  const moreLoading = useMemory((state) => state.moreLoading);
  const listLoading = useMemory((state) => state.listLoading);

  if (loading && memories.length === 0 && !error) return <RowsSkeleton />;
  if (error && memories.length === 0) {
    return (
      <div className="q-empty q-mem-empty" role="alert">
        <h3>{isMemoryOff(error) ? t("gate.off.title") : t("errors.list")}</h3>
        <p>{errorWords(error).message}</p>
        <Button variant="secondary" onClick={() => void loadMemories()}>
          {t("retry")}
        </Button>
      </div>
    );
  }
  if (memories.length === 0) {
    return (
      <div className="q-empty q-mem-empty">
        <h3>{query ? t("empty.search", { query }) : t(`empty.${view}.title`)}</h3>
        {query ? null : <p>{t(`empty.${view}.body`)}</p>}
        {!query && view === "active" && onCreate ? (
          <Button variant="secondary" onClick={onCreate}>
            <PlusIcon strokeWidth={1.5} aria-hidden />
            {t("new")}
          </Button>
        ) : null}
      </div>
    );
  }
  return (
    <>
      <ul
        className="q-mem-list"
        aria-label={t(`views.${view}`)}
        aria-busy={listLoading || undefined}
      >
        {memories.map((memory) => (
          <li key={memory.id}>
            <MemoryRow memory={memory} />
          </li>
        ))}
      </ul>
      {nextCursor && !query ? (
        <div className="q-mem-more">
          <Button variant="ghost" disabled={moreLoading} onClick={() => void loadMoreMemories()}>
            {t("more")}
          </Button>
        </div>
      ) : null}
    </>
  );
}

export function MemoryRow({ memory }: { memory: Memory }) {
  const { t } = useTranslation("memory");
  const conflict = memory.status === "active" && Boolean(memory.conflicts_with);
  const waiting = memory.status === "suggested" || conflict;
  const meta = useMemo(() => {
    const parts = [scopeLabel(t, memory), kindLabel(t, memory.kind)];
    if (memory.status === "suggested") {
      const agent = memory.source_harness ? harnessLabel(memory.source_harness) : null;
      parts.push(
        memory.proposal?.kind === "update"
          ? t("row.proposesChange", { agent: agent ?? t("row.anAgent") })
          : memory.proposal?.kind === "forget"
            ? t("row.proposesForget", { agent: agent ?? t("row.anAgent") })
            : agent
              ? t("row.suggestedBy", { agent })
              : t("row.suggestedOutside"),
      );
    } else if (memory.author === "person") {
      parts.push(t("row.yours"));
    } else if (memory.author === "outside") {
      parts.push(t("row.outside"));
    } else if (memory.source_harness) {
      parts.push(harnessLabel(memory.source_harness));
    }
    if (memory.status === "active" && memory.author !== "person" && memory.accepted) {
      parts.push(t("row.accepted"));
    }
    if (awaitsAcceptance(memory) && !conflict) parts.push(t("row.notAccepted"));
    if (conflict) parts.push(t("row.conflict"));
    if (memory.files_missing_at) parts.push(t("row.outOfDate"));
    if (memory.local_only) parts.push(t("row.localOnly"));
    return parts;
  }, [memory, conflict, t]);
  return (
    <button
      type="button"
      className={cn("q-mem-row", memory.status === "archived" && "dim")}
      onClick={() => openMemory(memory.id)}
    >
      <span className="st" aria-hidden>
        {waiting ? <span className="q-dot you" /> : null}
      </span>
      <span className="body">
        <span className="l1">
          <span className="ttl">{memory.title}</span>
          {memory.pinned ? (
            <PinIcon className="q-icon s12 q-faint" strokeWidth={1.5} aria-label={t("pinned")} />
          ) : null}
          <span className="when">{formatAge(memory.updated_at)}</span>
        </span>
        <span className="l2">
          {meta.map((part, index) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: the parts are a fixed sequence
            <span key={index} className={index === 0 ? "first" : undefined}>
              {part}
            </span>
          ))}
        </span>
      </span>
    </button>
  );
}

const SKELETON_WIDTHS = ["54%", "38%", "62%", "46%", "58%", "34%"];

function RowsSkeleton() {
  const { t } = useTranslation("memory");
  return (
    <LoadingState label={t("loading")} className="q-mem-list">
      {SKELETON_WIDTHS.map((width) => (
        <div key={width} className="q-mem-row q-mem-row-skel">
          <span className="st" />
          <span className="body">
            <span className="l1">
              <Skeleton width={width} height={10} />
            </span>
            <span className="l2">
              <Skeleton width="28%" height={8} />
            </span>
          </span>
        </div>
      ))}
    </LoadingState>
  );
}
