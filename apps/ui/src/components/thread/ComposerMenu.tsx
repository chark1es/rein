import type { TFunction } from "i18next";
import {
  BlocksIcon,
  BoxIcon,
  Code2Icon,
  FileDiffIcon,
  FileIcon,
  FolderIcon,
  GitPullRequestIcon,
  LayersIcon,
  MessageCircleQuestionIcon,
  MessageSquareIcon,
  PlusIcon,
  SlashIcon,
  SquareIcon,
  TerminalIcon,
  WorkflowIcon,
} from "lucide-react";
import {
  type MouseEvent,
  memo,
  type UIEvent,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { useLatest } from "@/hooks/use-latest";
import { useRootFlag } from "@/hooks/use-root-flag";
import type { ComposerCommandIcon } from "@/lib/composerCommands";
import {
  fitPopover,
  PHONE_SHEET_TIGHT_HEIGHT,
  type PhoneSheetGeometry,
  type PopoverPlacement,
  phoneSheetGeometry,
  placePopover,
  splitPath,
} from "@/lib/composerMenu";
import { KEYBOARD_CHANGE_EVENT, keyboardCover } from "@/lib/platform/keyboardInset";

/** What a mention, pull request or harness row stands for. */
export type ComposerEntityKind = "thread" | "project" | "model" | "pr" | "slash" | "skill";

export type ComposerMenuRow = (
  | { kind: "file"; id: string; path: string }
  | {
      kind: "command";
      id: string;
      label: string;
      hint?: string;
      icon: ComposerCommandIcon;
    }
  | {
      kind: "entity";
      id: string;
      entity: ComposerEntityKind;
      label: string;
      /** The harness's argument hint (`<model>`), after the label. */
      detail?: string;
      hint?: string;
    }
) & {
  /** The heading the row sits under; a new value starts a new group. */
  group?: string;
};

/** The kinds of menu, by the trigger that opened it. */
export type ComposerMenuKind = "file" | "command" | "pr";

const ENTITY_ICONS = {
  thread: MessageSquareIcon,
  project: FolderIcon,
  model: BoxIcon,
  pr: GitPullRequestIcon,
  slash: SlashIcon,
  skill: BlocksIcon,
} as const;

const COMMAND_ICONS = {
  changes: FileDiffIcon,
  compact: LayersIcon,
  ide: Code2Icon,
  "new-thread": PlusIcon,
  "side-chat": MessageCircleQuestionIcon,
  stop: SquareIcon,
  subagents: WorkflowIcon,
  terminal: TerminalIcon,
} as const;

function cappedNote(t: TFunction<["composer", "common"]>, indexed: number, truncated: boolean) {
  if (!truncated) return null;
  return indexed > 0 ? t("menu.capped", { count: indexed }) : t("menu.cappedUnknown");
}

function emptyText(
  t: TFunction<["composer", "common"]>,
  kind: ComposerMenuKind,
  query: string,
  error: string | null,
  workspaceName: string,
): string {
  // The daemon's own reason for an unreadable workspace is shown as sent.
  if ((kind === "file" || kind === "pr") && error) return error;
  const needle = query.trim();
  if (needle.length > 0) {
    return kind === "file"
      ? t("menu.noFilesMatch", { query: needle })
      : kind === "pr"
        ? t("menu.noPullsMatch", { query: needle })
        : t("menu.noCommandsMatch", { query: needle });
  }
  // A chat draft has no folder to name: say so instead of "No files in ."
  if (kind === "file") {
    return workspaceName
      ? t("menu.noFiles", { workspace: workspaceName })
      : t("menu.noFilesNoFolder");
  }
  if (kind === "pr") {
    return workspaceName
      ? t("menu.noPulls", { workspace: workspaceName })
      : t("menu.noPullsNoFolder");
  }
  return t("menu.noCommands");
}

/** Rows drawn at first, and added as the list nears its end. */
export const MENU_PAGE = 50;
/** How near its end the list draws more, in px. */
const MENU_PAGE_MARGIN = 200;

type MenuRowProps = {
  row: ComposerMenuRow;
  /** Its place among all rows, drawn or not. */
  index: number;
  listId: string;
  active: boolean;
  /** How many rows there are, when not all are drawn. */
  total: number | undefined;
  onSelect: (index: number) => void;
  onPoint: (index: number, event: MouseEvent) => void;
};

/**
 * One row. Memoised: a move of the highlight redraws the row it left and the
 * one it reached, however many skills a harness lists.
 */
const MenuRow = memo(function MenuRow({
  row,
  index,
  listId,
  active,
  total,
  onSelect,
  onPoint,
}: MenuRowProps) {
  const option = {
    type: "button",
    role: "option",
    id: `${listId}-option-${index}`,
    "aria-selected": active,
    "aria-setsize": total,
    "aria-posinset": total === undefined ? undefined : index + 1,
    onMouseMove: (event: MouseEvent) => onPoint(index, event),
    onMouseDown: (event: MouseEvent) => event.preventDefault(),
    onClick: () => onSelect(index),
  } as const;
  if (row.kind === "file") {
    const { directory, name } = splitPath(row.path);
    return (
      <button {...option} className="q-comp-menu-item">
        <FileIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
        <span className="q-mono truncate">
          <span className="q-faint">{directory}</span>
          {name}
        </span>
      </button>
    );
  }
  const Icon = row.kind === "command" ? COMMAND_ICONS[row.icon] : ENTITY_ICONS[row.entity];
  const mono = row.kind === "entity" && (row.entity === "slash" || row.entity === "skill");
  return (
    <button
      {...option}
      className="q-comp-menu-item q-comp-menu-cmd"
      data-entity={row.kind === "entity" ? row.entity : undefined}
    >
      <Icon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
      <span className={mono ? "q-mono shrink-0" : "truncate"}>{row.label}</span>
      {row.kind === "entity" && row.detail ? (
        <span className="q-mono q-faint shrink truncate">{row.detail}</span>
      ) : null}
      {row.hint ? <span className="q-comp-menu-hint truncate">{row.hint}</span> : null}
    </button>
  );
});

function menuLabel(t: TFunction<["composer", "common"]>, kind: ComposerMenuKind): string {
  return kind === "file"
    ? t("menu.mentions")
    : kind === "pr"
      ? t("menu.pulls")
      : t("menu.commands");
}

export function ComposerMenu({
  kind,
  rows,
  activeIndex,
  anchor,
  lineHeight,
  loading,
  error,
  workspaceName,
  query,
  isPhone,
  indexedCount,
  truncated,
  listId,
  onSelect,
  onHighlight,
  onClose,
}: {
  kind: ComposerMenuKind;
  rows: ComposerMenuRow[];
  activeIndex: number;
  anchor: { left: number; bottom: number };
  /** The caret line's measured height, for the flip-below fallback. */
  lineHeight?: number;
  loading: boolean;
  error: string | null;
  workspaceName: string;
  query: string;
  isPhone: boolean;
  /** How many files the index holds, for the cap footer. */
  indexedCount: number;
  /** The index stopped at a cap, so a thin result may just be outside it. */
  truncated: boolean;
  listId: string;
  onSelect: (index: number) => void;
  onHighlight: (index: number) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation(["composer", "common"]);
  // The phone's sheet sits under the floating notices: they step aside.
  useRootFlag("pane-modal", isPhone);
  const label = menuLabel(t, kind);
  const empty = emptyText(t, kind, query, error, workspaceName);
  // Rows still being read show rows shaped like results, not a sentence.
  const emptyView =
    loading && !error ? (
      <LoadingState label={t("menu.searching")}>
        {["46%", "62%", "38%"].map((width) => (
          <div key={width} className="q-comp-menu-item">
            <Skeleton shape="block" width={14} height={14} style={{ borderRadius: 3 }} />
            <Skeleton width={width} height={10} />
          </div>
        ))}
      </LoadingState>
    ) : (
      <p className="q-comp-menu-empty">{empty}</p>
    );
  const note = kind === "file" ? cappedNote(t, indexedCount, truncated) : null;
  const menuRef = useRef<HTMLDivElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);
  const measured = useRef<PopoverPlacement | null>(null);
  const [placement, setPlacement] = useState<PopoverPlacement | null>(null);
  /** The measured sheet geometry on a phone, or null before layout. */
  const [sheet, setSheet] = useState<PhoneSheetGeometry | null>(null);
  // A long list is drawn a page at a time, and always as far as the highlight.
  const listKey = `${kind}\u0000${query}`;
  const [drawn, setDrawn] = useState({ list: listKey, count: MENU_PAGE });
  const wanted = Math.max(
    drawn.list === listKey ? drawn.count : MENU_PAGE,
    Math.ceil((activeIndex + 1) / MENU_PAGE) * MENU_PAGE,
  );
  const shown = wanted < rows.length ? rows.slice(0, wanted) : rows;
  const total = shown === rows ? undefined : rows.length;
  const onListScroll = (event: UIEvent<HTMLDivElement>) => {
    const { scrollHeight, scrollTop, clientHeight } = event.currentTarget;
    if (total === undefined || scrollHeight - scrollTop - clientHeight > MENU_PAGE_MARGIN) return;
    setDrawn({ list: listKey, count: wanted + MENU_PAGE });
  };
  const handlers = useLatest({ onSelect, onHighlight, activeIndex });
  const select = useCallback((index: number) => handlers.current.onSelect(index), []);
  /** The highlight came from the pointer: its row is under it, and stays there. */
  const pointed = useRef(false);
  /** Where the pointer last was, on the screen. */
  const pointer = useRef<{ x: number; y: number } | null>(null);
  // A pointer that moved picks the row. One at rest does not: rows that open or
  // scroll under it would otherwise change what Enter inserts. Some browsers
  // report that as a move to the same place, so the first report says only
  // where the pointer is; `movementX` is not filled in everywhere.
  const point = useCallback((index: number, event: MouseEvent) => {
    const before = pointer.current;
    const now = { x: event.screenX, y: event.screenY };
    pointer.current = now;
    if (before === null || (before.x === now.x && before.y === now.y)) return;
    // Said for the highlighted row too: the pointer is on it, so it must stay.
    if (handlers.current.activeIndex !== index) pointed.current = true;
    handlers.current.onHighlight(index);
  }, []);
  // Rows of one group sit in a group (a fieldset) named by its heading, as in
  // the APG grouped listbox: the heading is not an option, so the highlighted
  // index still counts rows only, and a screen reader names the group.
  const runs: { group: string | undefined; start: number; rows: ComposerMenuRow[] }[] = [];
  shown.forEach((row, index) => {
    const last = runs[runs.length - 1];
    if (last && row.group && last.group === row.group) last.rows.push(row);
    else runs.push({ group: row.group, start: index, rows: [row] });
  });
  const rowsView = runs.flatMap((run) => {
    const options = run.rows.map((row, offset) => {
      const index = run.start + offset;
      return (
        <MenuRow
          key={`${row.kind}:${row.id}`}
          row={row}
          index={index}
          listId={listId}
          active={index === activeIndex}
          total={total}
          onSelect={select}
          onPoint={point}
        />
      );
    });
    if (!run.group) return options;
    const headingId = `${listId}-group-${run.start}`;
    return [
      <fieldset
        key={`group:${run.start}:${run.group}`}
        className="q-comp-menu-groupbox"
        aria-labelledby={headingId}
      >
        <div id={headingId} role="presentation" className="q-comp-menu-group">
          {run.group}
        </div>
        {options}
      </fieldset>,
    ];
  });

  // Follow the highlight with the keyboard, and back to the best match for a
  // new query: a long list must show the row it is about to insert. Not for a
  // row the pointer picked, or a half-hidden one would slide from under it.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `query` is a trigger
  useEffect(() => {
    if (pointed.current) {
      pointed.current = false;
      return;
    }
    const active = listRef.current?.querySelector<HTMLElement>(
      `[id="${listId}-option-${activeIndex}"]`,
    );
    active?.scrollIntoView?.({ block: "nearest" });
  }, [activeIndex, query, listId]);

  // Measure the popover before placing it: long paths make it wider than the
  // viewport guess, and a tall list near the top has to flip below the caret.
  // Runs after every render because the list (and so the height) follows the
  // query; the comparison keeps a re-measure from looping.
  useLayoutEffect(() => {
    if (isPhone) return;
    const element = menuRef.current;
    if (!element) return;
    const parent = element.offsetParent;
    if (!(parent instanceof HTMLElement)) return;
    const parentRect = parent.getBoundingClientRect();
    const viewport = { width: window.innerWidth, height: window.innerHeight - keyboardCover() };
    const line = lineHeight === undefined ? {} : { lineHeight };
    let next: PopoverPlacement;
    if (document.documentElement.hasAttribute("data-keyboard")) {
      // The draft's pane starts under its header and cuts off what is over it.
      const pane = element.closest(".q-draft-stage")?.getBoundingClientRect();
      next = fitPopover({
        anchor,
        width: element.offsetWidth,
        parent: parentRect,
        bounds: {
          left: Math.max(0, pane?.left ?? 0),
          right: Math.min(viewport.width, pane?.right ?? viewport.width),
          top: Math.max(0, pane?.top ?? 0),
          bottom: Math.min(viewport.height, pane?.bottom ?? viewport.height),
        },
        ...line,
      });
    } else {
      next = placePopover({
        anchor,
        size: { width: element.offsetWidth, height: element.offsetHeight },
        parent: {
          left: parentRect.left,
          top: parentRect.top,
          width: parentRect.width,
          height: parentRect.height,
        },
        viewport,
        ...line,
      });
    }
    const previous = measured.current;
    if (
      previous &&
      previous.left === next.left &&
      previous.bottom === next.bottom &&
      previous.top === next.top &&
      previous.maxHeight === next.maxHeight &&
      previous.maxWidth === next.maxWidth
    ) {
      return;
    }
    measured.current = next;
    setPlacement(next);
  });

  // Measure the phone sheet before placing it: it grows upwards from the
  // composer, but it must stay inside the visible viewport on both edges.
  // Without this an open keyboard (which can leave the composer itself below
  // the visible viewport) pushes the sheet under it, and an expanded composer
  // can leave no room for the header and Done at all.
  useLayoutEffect(() => {
    if (!isPhone) return;
    const element = menuRef.current;
    if (!element) return;
    const measure = () => {
      const parent = element.offsetParent;
      if (!(parent instanceof HTMLElement)) return;
      const rect = parent.getBoundingClientRect();
      const visual = window.visualViewport;
      const next = phoneSheetGeometry({
        composerTop: rect.top,
        containerBottom: rect.bottom,
        viewportTop: visual?.offsetTop ?? 0,
        viewportHeight: visual?.height ?? window.innerHeight,
        ...(document.documentElement.hasAttribute("data-keyboard-tight")
          ? { minHeight: PHONE_SHEET_TIGHT_HEIGHT }
          : {}),
      });
      setSheet((current) =>
        current &&
        current.bottom === next.bottom &&
        current.maxHeight === next.maxHeight &&
        current.coversComposer === next.coversComposer
          ? current
          : next,
      );
    };
    measure();
    // The keyboard changes the visual viewport first, then the layout makes room.
    const visual = window.visualViewport;
    window.addEventListener("resize", measure);
    window.addEventListener(KEYBOARD_CHANGE_EVENT, measure);
    visual?.addEventListener("resize", measure);
    visual?.addEventListener("scroll", measure);
    return () => {
      window.removeEventListener("resize", measure);
      window.removeEventListener(KEYBOARD_CHANGE_EVENT, measure);
      visual?.removeEventListener("resize", measure);
      visual?.removeEventListener("scroll", measure);
    };
  });

  if (isPhone) {
    return (
      <div
        ref={menuRef}
        className="q-ph-sheet q-comp-sheet"
        role="dialog"
        aria-label={label}
        style={sheet ? { bottom: sheet.bottom, maxHeight: sheet.maxHeight } : undefined}
      >
        <div className="q-grab" />
        <div className="q-comp-sheet-head">
          <span>
            {kind === "file" && workspaceName
              ? t("menu.filesIn", { workspace: workspaceName })
              : label}
          </span>
          <span className="grow" />
          <button type="button" className="q-comp-sheet-done" onClick={onClose}>
            {t("common:done")}
          </button>
        </div>
        <div
          className="q-comp-sheet-list"
          role="listbox"
          aria-label={label}
          id={listId}
          ref={listRef}
          onScroll={onListScroll}
        >
          {rows.length > 0 ? rowsView : emptyView}
        </div>
        {note ? <p className="q-comp-menu-note">{note}</p> : null}
      </div>
    );
  }

  // Until the first measurement the anchor is the best guess; after it the
  // measured placement keeps the popover inside the viewport.
  const style = placement
    ? {
        left: placement.left,
        ...(placement.top !== null
          ? { top: placement.top }
          : { bottom: placement.bottom ?? anchor.bottom }),
        ...(placement.maxHeight === undefined
          ? {}
          : { maxHeight: placement.maxHeight, maxWidth: placement.maxWidth }),
      }
    : { left: anchor.left, bottom: anchor.bottom };

  return (
    <div ref={menuRef} className="q-comp-menu" style={style}>
      <div
        className="q-comp-menu-list"
        role="listbox"
        aria-label={label}
        id={listId}
        ref={listRef}
        onScroll={onListScroll}
      >
        {rows.length > 0 ? rowsView : emptyView}
      </div>
      {note ? <p className="q-comp-menu-note">{note}</p> : null}
      <div className="q-comp-menu-foot" aria-hidden>
        <span>{t("menu.keys.move")}</span>
        <span>{t("menu.keys.choose")}</span>
        <span>{t("menu.keys.close")}</span>
      </div>
    </div>
  );
}
