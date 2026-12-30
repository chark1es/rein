import { ChevronRightIcon, FolderGit2Icon, FolderIcon, FolderPlusIcon } from "lucide-react";
import {
  type ReactElement,
  type ReactNode,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { Trans, useTranslation } from "react-i18next";
import {
  Command,
  CommandEmpty,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command";
import { Popover, PopoverContent, PopoverTitle, PopoverTrigger } from "@/components/ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { shortPath } from "@/features/projects/store";
import { cutText } from "@/lib/cutText";
import { observeResize } from "@/lib/observeResize";
import { openNewThread } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { type ChooserTarget, useProjectChooser } from "./ProjectChooser";

/**
 * Stands where the project goes in "What should we build in {{project}}?",
 * so the sentence stays one string for translators and the layout puts the
 * picker at that spot (T3 Code's `DraftHeroProjectHeading`).
 */
const PROJECT_SLOT = "";

/** The sentence around the project, split at its placeholder. */
export function useBuildInParts(): { before: string; after: string } {
  const { t } = useTranslation("dialogs");
  const [before = "", after = ""] = t("newThread.hero.buildIn", { project: PROJECT_SLOT }).split(
    PROJECT_SLOT,
  );
  return { before, after };
}

/** What the draft starts in: a project, a chat (no project), or nothing chosen yet. */
export type DraftHeroMode = "project" | "chat" | "choose";

/** The project the draft is in (its computer, host and folder), for the picker to mark. */
export type DraftHeroTarget = ChooserTarget | null;

/**
 * The draft's heading above the composer, after T3 Code's draft hero:
 * "What should we build in ‹project›?" with the project an inline picker, or
 * "What should we work on?" over a "No project" picker for a chat, or
 * "‹Choose a project› to start". Under it, "or start without a project" when
 * a chat is possible.
 */
export function DraftHero({
  mode,
  projectName,
  target,
  onStartWithoutProject,
}: {
  mode: DraftHeroMode;
  /** The project's name, or the picker's label when there is none. */
  projectName: string;
  target: DraftHeroTarget;
  /** Offered under a project's heading; absent when no chat can start. */
  onStartWithoutProject?: (() => void) | undefined;
}) {
  const { t } = useTranslation("dialogs");
  const picker = <DraftProjectPicker label={projectName} target={target} chat={mode === "chat"} />;
  return (
    <div className="q-hero" data-testid="draft-hero">
      {mode === "project" ? (
        <DraftHeroProjectHeading projectName={projectName}>{picker}</DraftHeroProjectHeading>
      ) : (
        <h1 className="q-hero-title">
          {mode === "chat" ? (
            t("newThread.hero.chat")
          ) : (
            <Trans
              t={t}
              i18nKey="newThread.hero.toStart"
              values={{ name: projectName }}
              components={{ picker }}
            />
          )}
        </h1>
      )}
      {mode === "chat" ? (
        <p className="q-hero-alt">{picker}</p>
      ) : onStartWithoutProject ? (
        <p className="q-hero-alt">
          <button type="button" className="q-hero-muted" onClick={onStartWithoutProject}>
            {t("newThread.hero.withoutProject")}
          </button>
        </p>
      ) : null}
    </div>
  );
}

/**
 * "What should we build in ‹project›?" on one line when it fits (and the
 * window is at least 1024 px wide), else "What should we build?" with the
 * picker on its own line under it. The full inline sentence is measured in a
 * hidden copy, so moving the picker below cannot make the check flip back.
 */
export function DraftHeroProjectHeading({
  projectName,
  children,
}: {
  projectName: string;
  children: ReactNode;
}) {
  const { t } = useTranslation("dialogs");
  const { before, after } = useBuildInParts();
  // The flex gap stands in for the space before the picker; the suffix keeps
  // its own leading space (none in English, one in Japanese).
  const buildIn = before.trim();
  const suffix = after.trimEnd();
  const containerRef = useRef<HTMLDivElement>(null);
  const inlineRef = useRef<HTMLSpanElement>(null);
  const [fitsInline, setFitsInline] = useState(false);

  useLayoutEffect(() => {
    const container = containerRef.current;
    const inline = inlineRef.current;
    if (!container || !inline) return;
    const update = () =>
      setFitsInline(
        inline.getBoundingClientRect().width <= container.getBoundingClientRect().width,
      );
    update();
    // In the same frame: one line that no longer fits would be drawn cut off.
    return observeResize([container, inline], update);
  }, []);

  return (
    <div ref={containerRef} className="q-hero-head" data-inline={fitsInline}>
      <span aria-hidden className="q-hero-measure">
        <span ref={inlineRef} className="q-hero-measure-in">
          <span>{buildIn}</span>
          <span>
            <span className="font-medium">{projectName}</span>
            {suffix}
          </span>
        </span>
      </span>
      <h1 className="q-hero-title q-hero-split">
        <span className="q-hero-lead">
          <span className="q-hero-stacked">{t("newThread.hero.build")}</span>
          <span className="q-hero-inline">{buildIn}</span>
        </span>
        <span className="q-hero-pickline">
          <span className="min-w-0">{children}</span>
          <span className="q-hero-inline q-hero-suffix">{suffix}</span>
        </span>
      </h1>
    </div>
  );
}

/**
 * The name as it fits in `room` px: whole when it does, else the longest
 * start of it that fits with an ellipsis after it. `rights` are each
 * character's right edge, measured unclipped from the name's left. The
 * phone heading shortens the name itself rather than letting the browser
 * clip it: a clipped name keeps its full box, so up to a character's width
 * of blank would sit between the "…" and the "?" after it.
 */
export function fitName(
  label: string,
  rights: readonly number[],
  ellipsis: number,
  room: number,
): string {
  if (rights.length === 0 || (rights.at(-1) ?? 0) <= room) return label;
  let fit = 0;
  for (let index = 0; index < rights.length; index += 1) {
    if ((rights[index] ?? 0) + ellipsis > room) break;
    fit = index + 1;
  }
  return `${cutText(label, fit)}…`;
}

/**
 * The phone heading's project name, shortened to the room its line leaves
 * after the words around it (see `fitName`); again when that room changes.
 * Elsewhere (and before anything is measured) the whole name.
 */
function useFittedName(ref: { current: HTMLElement | null }, label: string, active: boolean) {
  const [shown, setShown] = useState(label);
  useLayoutEffect(() => {
    const name = ref.current;
    const body = name?.closest<HTMLElement>(".q-ph-hero-body");
    const button = name?.parentElement;
    const line = button?.parentElement;
    if (!active || !name || !body || !button || !line) {
      setShown(label);
      return;
    }
    const measure = () => {
      // Until it is measured, the whole of the current name.
      setShown(label);
      const style = getComputedStyle(name);
      const probe = document.createElement("span");
      probe.style.cssText =
        "position:absolute;visibility:hidden;white-space:pre;left:-9999px;top:0";
      for (const key of ["fontFamily", "fontSize", "fontWeight", "letterSpacing"] as const) {
        probe.style[key] = style[key];
      }
      const text = document.createTextNode(label);
      const dots = document.createElement("span");
      dots.textContent = "…";
      probe.append(text, dots);
      document.body.append(probe);
      try {
        const left = probe.getBoundingClientRect().left;
        const range = document.createRange();
        if (typeof range.getBoundingClientRect !== "function") return;
        const rights: number[] = [];
        for (let index = 0; index < text.length; index += 1) {
          range.setStart(text, index);
          range.setEnd(text, index + 1);
          rights.push(range.getBoundingClientRect().right - left);
        }
        // The line's room: the heading's width, less the words beside the
        // name and the picker's own cap.
        const others = [...line.children]
          .filter((child) => child !== button)
          .reduce((sum, child) => sum + child.getBoundingClientRect().width, 0);
        const cap = Number.parseFloat(getComputedStyle(button).maxWidth);
        // A pixel to spare: subpixel widths must not clip the shortened name.
        const room = Math.min(body.clientWidth - others, Number.isNaN(cap) ? Infinity : cap) - 1;
        if (room <= 0 || rights.length === 0) return;
        setShown(fitName(label, rights, dots.getBoundingClientRect().width, room));
      } finally {
        probe.remove();
      }
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    // The heading's width, not the line's: the line follows the name. A plain
    // observer: a phone's heading changes width only when the phone is turned.
    const observer = new ResizeObserver(measure);
    observer.observe(body);
    return () => observer.disconnect();
  }, [ref, label, active]);
  return shown;
}

/**
 * The project in the heading, T3 Code's inline picker: the name in the
 * heading's own text, underlined on hover and while open. On a desktop it
 * opens a searchable list under it; on a phone it opens the full-screen
 * chooser, as T3's phone app pushes its project screen.
 */
export function DraftProjectPicker({
  label,
  target,
  chat,
  phone = false,
}: {
  label: string;
  target: DraftHeroTarget;
  /** The draft is a chat: the trigger reads "No project". */
  chat: boolean;
  phone?: boolean;
}) {
  const { t } = useTranslation("dialogs");
  const [open, setOpen] = useState(false);
  const nameRef = useRef<HTMLSpanElement | null>(null);
  const shown = useFittedName(nameRef, label, phone);
  const ariaLabel = t("newThread.changeProjectNamed", { name: label });
  // In whatever type it sits in: the heading's, or the 14 px line under it.
  const className = "q-hero-picker";
  // The name reads in its own direction (an Arabic or Hebrew project in an
  // English sentence), as T3's DraftProjectName does.
  const name = (
    <span ref={nameRef} dir="auto" className="min-w-0 truncate">
      {shown}
    </span>
  );
  if (phone) {
    return (
      <NameTip name={label} nameRef={nameRef} cut={shown !== label}>
        <button
          type="button"
          className={className}
          aria-label={ariaLabel}
          data-draft-project-trigger=""
          onClick={() => openNewThread()}
        >
          {name}
        </button>
      </NameTip>
    );
  }
  return (
    // Rendered on the page's body, not inside the heading it opens from.
    <Popover
      open={open}
      onOpenChange={setOpen}
      container={typeof document === "undefined" ? null : document.body}
    >
      <NameTip name={label} nameRef={nameRef} disabled={open}>
        <PopoverTrigger
          className={className}
          aria-label={ariaLabel}
          data-draft-project-trigger=""
          data-open={open ? "" : undefined}
        >
          {name}
        </PopoverTrigger>
      </NameTip>
      <PopoverContent
        side="bottom"
        align="center"
        sideOffset={4}
        className="flex w-72 flex-col overflow-hidden p-0 [scrollbar-gutter:auto]"
        data-draft-project-picker=""
      >
        <PopoverTitle className="sr-only">{t("newThread.chooser.title")}</PopoverTitle>
        {open ? (
          <DraftProjectList target={target} chat={chat} onClose={() => setOpen(false)} />
        ) : null}
      </PopoverContent>
    </Popover>
  );
}

/**
 * The project's full name over its picker, only while the name is cut off
 * (T3 shows it on its trigger too).
 */
function NameTip({
  name,
  nameRef,
  cut = false,
  disabled = false,
  children,
}: {
  name: string;
  nameRef: { current: HTMLElement | null };
  /** The name is shown shortened (the phone heading shortens it itself). */
  cut?: boolean;
  disabled?: boolean;
  children: ReactElement;
}) {
  return (
    // No type: the trigger keeps its own name ("Change project (…)"), and
    // the full name describes it.
    <Tooltip
      disabled={disabled}
      // On the page's body, so the heading's text stays the sentence alone.
      container={typeof document === "undefined" ? null : document.body}
      onOpenChange={(next, details) => {
        const node = nameRef.current;
        if (next && !cut && node && node.scrollWidth <= node.clientWidth) details.cancel();
      }}
    >
      <TooltipTrigger render={children} />
      <TooltipContent side="top">
        <span dir="auto">{name}</span>
      </TooltipContent>
    </Tooltip>
  );
}

/**
 * The picker's list: the chooser's projects (the one the draft is in
 * highlighted), then "Add project…". "No project" is the line under the
 * heading, not a row, as in T3 Code; a chat's picker lists projects only.
 */
function DraftProjectList({
  target,
  chat,
  onClose,
}: {
  target: DraftHeroTarget;
  chat: boolean;
  onClose: () => void;
}) {
  const { t } = useTranslation("dialogs");
  const { rows, rowOf, choose, query, setQuery, controller, onKeyDown, manyHosts, where, home } =
    useProjectChooser(true, onClose, { chat: false });
  const selected = chat ? undefined : rowOf(target);
  const initial = selected?.value;
  // The list opens on the draft's own project, like T3's selected row.
  useEffect(() => {
    if (initial) controller.setValue(initial);
  }, [controller, initial]);
  return (
    <Command
      filter={false}
      autoHighlight
      loop={false}
      controller={controller}
      query={query}
      onQueryChange={setQuery}
      className="max-h-[min(var(--available-height),23rem)]"
    >
      <CommandInput
        compact
        aria-label={t("newThread.chooser.placeholder")}
        onKeyDown={onKeyDown}
        placeholder={t("newThread.chooser.placeholder")}
      />
      <CommandEmpty className="py-4">{t("newThread.chooser.empty")}</CommandEmpty>
      <CommandList aria-label={t("newThread.chooser.title")} className="p-1">
        {rows.map((row) =>
          row.kind === "project" ? (
            <CommandItem
              key={row.value}
              value={row.value}
              icon={row.project.git ? <FolderGit2Icon aria-hidden /> : <FolderIcon aria-hidden />}
              trailing={manyHosts ? where(row.project.host) : undefined}
              title={shortPath(row.project.path, home(row.project.host))}
              className={cn(row === selected && "bg-fill")}
              onSelect={() => choose(row)}
            >
              <span dir="auto">{row.project.name}</span>
            </CommandItem>
          ) : row.kind === "add" ? (
            <CommandItem
              key={row.value}
              value={row.value}
              icon={<FolderPlusIcon aria-hidden />}
              onSelect={() => choose(row)}
            >
              {t("newThread.chooser.addProject")}
            </CommandItem>
          ) : null,
        )}
      </CommandList>
    </Command>
  );
}

/**
 * The project as a phone control (T3's folder chip): "No project" beside the
 * machine on a chat's heading, and the project itself in the row over the
 * composer when the screen is too short for the heading.
 */
export function PhoneProjectChip({ label }: { label: string }) {
  const { t } = useTranslation("dialogs");
  return (
    <button
      type="button"
      className="q-ph-hero-chip"
      aria-label={t("newThread.changeProjectNamed", { name: label })}
      data-draft-project-trigger=""
      onClick={() => openNewThread()}
    >
      <FolderIcon className="size-4 shrink-0 text-fg-3" aria-hidden />
      <span dir="auto" className="truncate">
        {label}
      </span>
      <ChevronRightIcon className="size-3.5 shrink-0 text-fg-3" aria-hidden />
    </button>
  );
}

/**
 * The phone's heading, after T3 Code's new-task screen: the question in two
 * lines, "What should we build" over "in ‹project›?", the project underlined
 * and tappable; a chat reads "What should we work on?". `children` (the
 * machine, a chat's "No project") sits under it.
 */
export function PhoneDraftHero({
  mode,
  projectName,
  children,
}: {
  mode: DraftHeroMode;
  projectName: string;
  children?: ReactNode;
}) {
  const { t } = useTranslation("dialogs");
  const { before, after } = useBuildInParts();
  const picker = <DraftProjectPicker label={projectName} target={null} chat={false} phone />;
  // The last word before the project moves down with it ("in ‹project›?").
  const at = before.trimEnd().lastIndexOf(" ");
  const firstLine = (at < 0 ? before : before.slice(0, at)).trim();
  const lead = at < 0 ? "" : before.slice(at + 1);
  return (
    <div className={cn("q-ph-hero", mode === "chat" && "chat")} data-testid="draft-hero">
      <h1 className="q-ph-hero-title">
        {mode === "project" ? (
          <>
            {firstLine ? <span className="block">{firstLine}</span> : null}
            <span className="q-ph-hero-line">
              {lead ? <span className="whitespace-pre">{lead}</span> : null}
              {picker}
              <span className="whitespace-pre">{after.trimEnd()}</span>
            </span>
          </>
        ) : mode === "chat" ? (
          t("newThread.hero.chat")
        ) : (
          <Trans
            t={t}
            i18nKey="newThread.hero.toStart"
            values={{ name: projectName }}
            components={{ picker }}
          />
        )}
      </h1>
      {children ? <div className="q-ph-hero-row">{children}</div> : null}
    </div>
  );
}

/**
 * T3 Code's dock: when the composer moves between its place under the
 * heading and the bottom of the view, it slides from where it was (one
 * transform, 200 ms). The old place is read when `docked` changes, before the
 * new layout commits. Nothing moves under reduced motion.
 */
export function useDockTransition(docked: boolean) {
  const ref = useRef<HTMLDivElement | null>(null);
  const shown = useRef(docked);
  const from = useRef<number | null>(null);
  if (shown.current !== docked) {
    shown.current = docked;
    from.current = ref.current?.getBoundingClientRect().top ?? null;
  }
  // biome-ignore lint/correctness/useExhaustiveDependencies: runs when the dock state changes.
  useLayoutEffect(() => {
    const element = ref.current;
    const start = from.current;
    from.current = null;
    if (!element || start === null || typeof element.animate !== "function") return;
    if (window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) return;
    const offset = start - element.getBoundingClientRect().top;
    if (Math.abs(offset) < 0.5) return;
    const animation = element.animate(
      [{ transform: `translateY(${offset}px)` }, { transform: "none" }],
      { duration: 240, easing: "cubic-bezier(0.22, 1, 0.36, 1)" },
    );
    return () => animation.cancel();
  }, [docked]);
  return ref;
}
