/**
 * Dragging thread rows in the desktop sidebar, as T3 Code does it: between
 * sections to pin, unpin, settle, un-settle or wake, and within Pinned and
 * Active to reorder. Also the range action: press a row's Settle, Un-settle
 * or Wake button and drag across rows to apply it to all of them.
 *
 * Pointer events, not HTML5 drag and drop: the dragged row has to stay the
 * real row (so it can show the drop's verb and hide its status while it
 * moves), the rows around it slide to open the gap, Escape cancels, and the
 * list auto-scrolls. A native drag shows a frozen snapshot instead of the
 * row, cannot update a badge mid-drag, and a Tauri window's file-drop
 * handling intercepts it on Windows. Dragging by pointer needs no new
 * dependency, and the same geometry drives the phone's arrange sheet.
 *
 * Positions are measured when a drag starts, in the scroll container's
 * content coordinates, so scrolling during the drag only moves the pointer.
 * A change to the list mid-drag (another device moved a thread) measures
 * again, so the drop lands where the rows now are; if the dragged thread
 * itself leaves its section, the drag cancels, as in T3.
 * Rows slide by inline transforms, so a pointer move never re-renders React;
 * only a change of target section or verb does. A pointer outside the list
 * (beside it or above or below it) has no target, so releasing there does
 * nothing. Every exit but a release (Escape, blur, a hidden page, a lost
 * pointer, unmounting) cancels, through the shared drag session.
 */

import { moveClosed } from "@/lib/threadMenu";
import {
  type PointerEvent as ReactPointerEvent,
  type RefObject,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import type { ThreadSection, ThreadSummary } from "@/gen";
import {
  composerDropTarget,
  REFERENCE_THREAD_EVENT,
  type ReferenceThreadDetail,
} from "@/lib/composerReferences";
import { type DragSession, startDragSession } from "@/lib/dragSession";
import type { InboxPartition } from "@/lib/inbox";
import { dropInFlight, dropThread } from "@/lib/store/appStore";
import {
  type DropVerb,
  dragGapOffset,
  dropProbe,
  type ListItem,
  listItemId,
  planDrop,
  resolveDropTarget,
  resolveDropVerb,
  resolveSweepKeys,
  slotAt,
} from "@/lib/threadDrop";

/** How far the pointer moves before a press becomes a drag (T3's activation distance). */
const DRAG_DISTANCE = 4;
/**
 * When there are no pins, a pointer within this much of the list's top pins
 * (T3's "drag to the top edge"), wherever the row was grabbed; just below
 * it, the row goes to Active.
 */
const PIN_EDGE = 12;
/** Auto-scroll starts this close to the list's top or bottom. */
const SCROLL_EDGE = 40;

export type DragView = {
  key: string;
  from: ThreadSection;
  /** The thread group a drop would join (its heading takes the accent), ADR-145. */
  group: string | null;
  /** The section a drop would land in, or `null` where nothing can drop. */
  target: ThreadSection | null;
  /** The verb a drop into another section shows on the row. */
  verb: DropVerb | null;
  /**
   * A second thing the same drop does, shown after the verb: a move to
   * another section that also takes the row out of its group (ADR-145).
   */
  also: DropVerb | null;
  /**
   * Where the Pinned/Active boundary sits, in the list's own coordinates,
   * and whether Pinned holds any rows (with none, the top edge pins).
   */
  labels: { active: number; pins: boolean };
};

export type SweepAction = "settle" | "unsettle" | "wake";
export type SweepView = { action: SweepAction; keys: ReadonlySet<string> };

type Measured = {
  id: string;
  /** Content-y of the element's top (or the marker's line). */
  top: number;
  height: number;
  /** The point a dragged row's centre is compared with. */
  center: number;
};

type Session = {
  key: string;
  from: ThreadSection;
  pointerId: number;
  startX: number;
  startY: number;
  /** Content-y at press. */
  startContentY: number;
  started: boolean;
  row: HTMLElement;
  scroller: HTMLElement;
  rootTop: number;
  measured: Measured[];
  /** The list's ids as last measured, to notice a change mid-drag. */
  itemsKey: string;
  slides: Array<{ element: HTMLElement; top: number }>;
  source: Measured | null;
  clientX: number;
  clientY: number;
  frame: number | null;
  exit: DragSession | null;
  plan: ReturnType<typeof planDrop> | null;
  dropSection: "pinned" | "active" | "settled" | null;
  /** What a release does to the thread's group (ADR-145). */
  groupDrop: { join: string } | { leave: true } | null;
  view: DragView | null;
};

/** Joining and leaving thread groups by dragging (ADR-145). */
export type GroupDrag = {
  /**
   * Whether a row can join or leave a group by dragging: its own computer
   * has Thread groups on (a daemon from before them, or one with the switch
   * off, offers no group drop and is never asked).
   */
  can: (key: string) => boolean;
  /** The group a row is in, while its computer lists groups. */
  of: (key: string) => string | null;
  join: (key: string, groupId: string) => void;
  leave: (key: string) => void;
};

/** The thread group block under a point, skipping the dragged row itself. */
function groupUnder(
  root: HTMLElement,
  row: HTMLElement,
  clientX: number,
  clientY: number,
): string | null {
  if (typeof document.elementsFromPoint !== "function") return null;
  for (const element of document.elementsFromPoint(clientX, clientY)) {
    if (row.contains(element)) continue;
    const block = element.closest<HTMLElement>("[data-group-drop]");
    if (block && root.contains(block)) return block.dataset.groupDrop ?? null;
    if (root.contains(element)) return null;
  }
  return null;
}

function contentY(scroller: HTMLElement, clientY: number): number {
  return clientY - scroller.getBoundingClientRect().top + scroller.scrollTop;
}

function elementTop(scroller: HTMLElement, element: Element): number {
  return contentY(scroller, element.getBoundingClientRect().top);
}

function itemsKeyOf(items: readonly ListItem[]): string {
  return items
    .map((item) => (item.kind === "thread" ? `${item.section}:${item.key}` : item.marker))
    .join("\n");
}

function scrollerOf(root: HTMLElement): HTMLElement {
  return (root.closest(".q-scroll") as HTMLElement | null) ?? root.parentElement ?? root;
}

/** Whether a pointer is over the list's visible area (T3's drop needs a target under it). */
function overList(scroller: HTMLElement, clientX: number, clientY: number): boolean {
  const bounds = scroller.getBoundingClientRect();
  return (
    clientX >= bounds.left &&
    clientX <= bounds.right &&
    clientY >= bounds.top &&
    clientY <= bounds.bottom
  );
}

/** Swallows the click a drag's release would otherwise send to the row. */
function swallowNextClick(): void {
  const stop = (event: MouseEvent) => {
    event.preventDefault();
    event.stopPropagation();
  };
  window.addEventListener("click", stop, { capture: true, once: true });
  setTimeout(() => window.removeEventListener("click", stop, { capture: true }), 0);
}

export function useThreadDrag(input: {
  enabled: boolean;
  /**
   * Whether a drop may move the thread between sections or reorder it. Off
   * (rows of several computers) a drag only joins or leaves a group.
   */
  arrange?: boolean;
  /** Joining and leaving thread groups, while any computer lists them. */
  groups?: GroupDrag | null;
  rootRef: RefObject<HTMLElement | null>;
  parts: InboxPartition;
  items: readonly ListItem[];
  /** Active is ordered by return time (the Working section is on). */
  activeTimeOrdered: boolean;
  threads: Record<string, ThreadSummary>;
  /** Runs the range action on each swept thread. */
  onSweep: (action: SweepAction, keys: string[]) => void;
}) {
  const [view, setView] = useState<DragView | null>(null);
  const [sweep, setSweep] = useState<SweepView | null>(null);
  const latest = useRef(input);
  latest.current = input;
  const session = useRef<Session | null>(null);
  /** The composer a drag is held over, outlined while it would take the thread. */
  const heldOver = useRef<HTMLElement | null>(null);
  const sweepSession = useRef<DragSession | null>(null);

  const clearSlides = (current: Session) => {
    for (const { element } of current.slides) element.style.transform = "";
    current.row.style.transform = "";
  };

  // After the render that shows the drop, take the transforms off, so rows
  // land in their new places without sliding a second time.
  useLayoutEffect(() => {
    if (view === null && session.current === null) {
      const root = latest.current.rootRef.current;
      for (const element of root?.querySelectorAll<HTMLElement>("[data-drag-slide]") ?? []) {
        element.style.transform = "";
      }
    }
  }, [view]);

  // Unmounting ends any drag or sweep: listeners, auto-scroll and transforms.
  useEffect(
    () => () => {
      session.current?.exit?.cancel();
      sweepSession.current?.cancel();
    },
    [],
  );

  // The list changed under a drag (another device moved, added or removed a
  // thread): measure again so the drop lands where the rows now are. A
  // dragged thread that left its section ends the drag, as T3 does.
  const itemsKey = itemsKeyOf(input.items);
  // biome-ignore lint/correctness/useExhaustiveDependencies: the list's ids are the trigger; the session and helpers are read through refs.
  useLayoutEffect(() => {
    const current = session.current;
    const root = latest.current.rootRef.current;
    if (!current?.started || !root || current.itemsKey === itemsKey) return;
    const still = latest.current.items.some(
      (item) => item.kind === "thread" && item.key === current.key && item.section === current.from,
    );
    if (!still) {
      current.exit?.cancel();
      return;
    }
    // Measure the rows where they sit, not where the drag slid them, and keep
    // the dragged row under the pointer if rows above it came or went.
    clearSlides(current);
    const before = current.source?.top ?? 0;
    measure(current, root);
    current.startContentY += (current.source?.top ?? before) - before;
    current.view = null;
    update(current);
  }, [itemsKey]);

  function measure(current: Session, root: HTMLElement): void {
    const { scroller } = current;
    const rootTop = elementTop(scroller, root);
    const byId = new Map<string, HTMLElement>();
    for (const element of root.querySelectorAll<HTMLElement>("[data-drag-item]")) {
      byId.set(element.dataset.dragItem ?? "", element);
    }
    for (const element of root.querySelectorAll<HTMLElement>("[data-drag-marker]")) {
      byId.set(`marker:${element.dataset.dragMarker}`, element);
    }
    const { items, parts } = latest.current;
    current.itemsKey = itemsKeyOf(items);
    const lastPinned = parts.pinned.at(-1);
    const lastPinnedElement = lastPinned ? byId.get(lastPinned.thread_id) : undefined;
    const pinnedBottom = lastPinnedElement
      ? elementTop(scroller, lastPinnedElement) + lastPinnedElement.offsetHeight
      : null;
    current.rootTop = rootTop;
    current.measured = items.map((item) => {
      const id = listItemId(item);
      if (item.kind === "marker" && item.marker === "pinned-header") {
        return { id, top: rootTop - 1, height: 0, center: rootTop - 1 };
      }
      if (item.kind === "marker" && item.marker === "pinned-divider") {
        const line = pinnedBottom ?? rootTop + PIN_EDGE;
        return { id, top: line, height: 0, center: line };
      }
      const element = byId.get(id);
      if (!element)
        return { id, top: Number.POSITIVE_INFINITY, height: 0, center: Number.POSITIVE_INFINITY };
      const top = elementTop(scroller, element);
      const height = element.offsetHeight;
      return { id, top, height, center: item.kind === "thread" ? top + height / 2 : top };
    });
    current.slides = [...root.querySelectorAll<HTMLElement>("[data-drag-slide]")].map(
      (element) => ({ element, top: elementTop(scroller, element) }),
    );
    current.source = current.measured.find((entry) => entry.id === current.key) ?? null;
  }

  function update(current: Session): void {
    const { scroller, source } = current;
    if (!source) return;
    const pointer = contentY(scroller, current.clientY);
    const delta = pointer - current.startContentY;
    // The row never leaves the top of the list, so it is never clipped; the
    // drop still follows the pointer, so the top edge stays reachable.
    const shown = Math.max(delta, current.rootTop - source.top);
    current.row.style.transform = `translateY(${shown}px)`;
    const { items, parts, activeTimeOrdered, threads } = latest.current;
    const draggedIndex = current.measured.findIndex((entry) => entry.id === current.key);
    const pinLine = current.measured.find((entry) => entry.id === "marker:pinned-divider")?.top;
    const edge =
      parts.pinned.length === 0 && pinLine !== undefined
        ? { top: current.rootTop, line: pinLine }
        : null;
    const centers = current.measured.map((entry) => entry.center);
    const inList = overList(scroller, current.clientX, current.clientY);
    const arrange = latest.current.arrange !== false;
    // One reading says where the drop lands, and it decides everything a
    // release does: the section move, its cue, and whether the thread leaves
    // its group (ADR-145), so the cue can never disagree with the outcome.
    // A list that reorders reads the row's centre, as T3 sorts, and opens
    // the gap there; one that does not (rows of several computers) moves no
    // row, so it reads the pointer.
    const slot = slotAt(
      centers,
      draggedIndex,
      dropProbe(arrange ? source.center + delta : pointer, pointer, edge),
    );
    const landing = inList ? resolveDropTarget(items, current.key, slot) : null;
    // A thread group under the pointer takes the drop (ADR-145): over
    // another group's block it joins that group; dragged off its own
    // group's block, it leaves it.
    const offered = latest.current.groups ?? null;
    const groupDrag = offered?.can(current.key) ? offered : null;
    const root = latest.current.rootRef.current;
    const own = groupDrag?.of(current.key) ?? null;
    const under =
      groupDrag && inList && root
        ? groupUnder(root, current.row, current.clientX, current.clientY)
        : null;
    const joins = under !== null && under !== own ? under : null;
    // A section move only where the list reorders and no group takes the drop.
    const target = arrange && joins === null ? landing : null;
    const thread = threads[current.key];
    const plan =
      target && thread
        ? planDrop({
            activeKey: current.key,
            activeSection: current.from,
            activePinned: thread.pinned,
            activeSettled: thread.settled_override === "settled",
            target,
            pinnedOrder: parts.pinned.map((row) => row.thread_id),
            pinnedKeysById: new Map(parts.pinned.map((row) => [row.thread_id, row.pin_order_key])),
            activeOrder: parts.active.map((row) => row.thread_id),
            activeKeysById: new Map(
              parts.active.map((row) => [row.thread_id, row.active_order_key]),
            ),
            activeTimeOrdered,
          })
        : null;
    const valid = plan !== null && plan.kind !== "none";
    // Only a landing outside the group, in Pinned or Active, leaves it.
    // Settling by dragging keeps the thread in its group, as in T3, and so
    // does a release anywhere else.
    const leaves =
      own !== null &&
      joins === null &&
      under !== own &&
      (landing?.section === "pinned" || landing?.section === "active");
    current.groupDrop = joins ? { join: joins } : leaves ? { leave: true } : null;
    current.plan = valid ? plan : null;
    current.dropSection = valid && target ? target.section : null;

    // Open the gap where the row will land; a settle or a drop into a
    // time-ordered Active keeps no place, so nothing slides for those.
    const keepsPlace =
      valid &&
      target !== null &&
      target.section !== "settled" &&
      !(target.section === "active" && activeTimeOrdered);
    let insertion = source.top;
    if (keepsPlace) {
      // The first real element at or after the slot is where the gap opens;
      // the Pinned markers are lines, not elements, and can sit below it.
      const rest = current.measured.filter((entry) => entry.id !== current.key);
      const after = rest.slice(slot).find((entry) => entry.height > 0);
      const last = rest.filter((entry) => entry.height > 0).at(-1);
      insertion = after ? after.top : last ? last.top + last.height : source.top;
    }
    for (const { element, top } of current.slides) {
      if (element === current.row) continue;
      const offset = dragGapOffset(top, source.top, source.height, insertion);
      element.style.transform = offset === 0 ? "" : `translateY(${offset}px)`;
    }

    const section = target ? target.section : null;
    const move = valid ? resolveDropVerb(current.from, section) : null;
    const verb = joins ? "group" : (move ?? (leaves ? "ungroup" : null));
    // A drop that moves sections and leaves the group says both.
    const also = !joins && move !== null && leaves ? "ungroup" : null;
    const previous = current.view;
    if (
      !previous ||
      previous.target !== (valid ? section : null) ||
      previous.verb !== verb ||
      previous.also !== also ||
      previous.group !== joins
    ) {
      const pinnedLine =
        current.measured.find((entry) => entry.id === "marker:pinned-divider")?.top ??
        current.rootTop;
      current.view = {
        key: current.key,
        from: current.from,
        group: joins,
        target: valid ? section : null,
        verb,
        also,
        labels: { active: pinnedLine - current.rootTop, pins: parts.pinned.length > 0 },
      };
      setView(current.view);
    }
  }

  function autoScroll(current: Session): void {
    const tick = () => {
      if (session.current !== current) return;
      const bounds = current.scroller.getBoundingClientRect();
      const y = current.clientY;
      const speed =
        y < bounds.top + SCROLL_EDGE
          ? -Math.min(1, (bounds.top + SCROLL_EDGE - y) / SCROLL_EDGE)
          : y > bounds.bottom - SCROLL_EDGE
            ? Math.min(1, (y - bounds.bottom + SCROLL_EDGE) / SCROLL_EDGE)
            : 0;
      if (speed !== 0) {
        const before = current.scroller.scrollTop;
        current.scroller.scrollTop = before + speed * 12;
        if (current.scroller.scrollTop !== before) update(current);
      }
      current.frame = requestAnimationFrame(tick);
    };
    current.frame = requestAnimationFrame(tick);
  }

  function holdOver(target: HTMLElement | null): void {
    if (heldOver.current === target) return;
    heldOver.current?.classList.remove("q-drop-ref");
    heldOver.current = target;
    target?.classList.add("q-drop-ref");
  }

  function end(current: Session, commit: boolean): void {
    holdOver(null);
    current.exit?.stop();
    if (session.current === current) session.current = null;
    if (current.frame !== null) cancelAnimationFrame(current.frame);
    current.frame = null;
    if (!current.started) return;
    swallowNextClick();
    const plan = current.plan;
    const section = current.dropSection;
    const groupDrop = commit ? current.groupDrop : null;
    const groups = latest.current.groups;
    if (groupDrop && groups) {
      if ("join" in groupDrop) groups.join(current.key, groupDrop.join);
      else groups.leave(current.key);
    }
    if (commit && plan && section) {
      // The store shows the drop in this same render; the layout effect then
      // takes the transforms off before the frame paints.
      void dropThread(current.key, plan, section);
    } else {
      clearSlides(current);
    }
    setView(null);
  }

  function listen(current: Session): void {
    const move = (event: PointerEvent) => {
      current.clientX = event.clientX;
      current.clientY = event.clientY;
      if (!current.started) {
        if (
          Math.hypot(event.clientX - current.startX, event.clientY - current.startY) < DRAG_DISTANCE
        ) {
          return;
        }
        const root = latest.current.rootRef.current;
        if (!root || !latest.current.enabled || dropInFlight()) {
          end(current, false);
          return;
        }
        current.started = true;
        current.exit?.capture();
        measure(current, root);
        autoScroll(current);
      }
      event.preventDefault();
      update(current);
      // Held over a composer, the drop makes a reference chip there (ADR-119).
      holdOver(composerDropTarget(event.clientX, event.clientY, current.key));
    };
    current.exit = startDragSession({
      pointerId: current.pointerId,
      target: current.row,
      onMove: move,
      onRelease: (event) => {
        // Released on a composer: the thread becomes a reference chip there,
        // and the list stays as it was.
        const composer = current.started
          ? composerDropTarget(event.clientX, event.clientY, current.key)
          : null;
        if (composer) {
          window.dispatchEvent(
            new CustomEvent<ReferenceThreadDetail>(REFERENCE_THREAD_EVENT, {
              detail: { threadId: current.key, target: composer },
            }),
          );
          end(current, false);
          return;
        }
        // The drop goes where the pointer is released, which may be outside.
        if (current.started) {
          current.clientX = event.clientX;
          current.clientY = event.clientY;
          update(current);
        }
        end(current, true);
      },
      onCancel: () => end(current, false),
      escapes: () => current.started,
    });
  }

  /** The row's `onPointerDown`: a press that moves far enough becomes a drag. */
  function onRowPointerDown(
    event: ReactPointerEvent<HTMLElement>,
    thread: ThreadSummary,
    section: ThreadSection,
  ): void {
    if (!latest.current.enabled || session.current !== null) return;
    if (event.button !== 0 || event.pointerType === "touch") return;
    // Working rows stay put, as in T3; the row's own buttons keep their press.
    if (section === "working" || moveClosed(thread)) return;
    if ((event.target as Element).closest("button:not([role='option'])")) {
      return;
    }
    const root = latest.current.rootRef.current;
    if (!root) return;
    const scroller = scrollerOf(root);
    const current: Session = {
      key: thread.thread_id,
      from: section,
      pointerId: event.pointerId,
      startX: event.clientX,
      startY: event.clientY,
      startContentY: contentY(scroller, event.clientY),
      started: false,
      row: event.currentTarget,
      scroller,
      rootTop: 0,
      measured: [],
      itemsKey: "",
      slides: [],
      source: null,
      clientX: event.clientX,
      clientY: event.clientY,
      frame: null,
      exit: null,
      plan: null,
      dropSection: null,
      groupDrop: null,
      view: null,
    };
    session.current = current;
    listen(current);
  }

  /**
   * The range action (T3's sweep): pressing Settle, Un-settle or Wake and
   * dragging up or down applies it to every row of that section between the
   * pressed row and the one under the pointer. A press that does not move is
   * the button's ordinary click.
   */
  function onSweepPointerDown(
    event: ReactPointerEvent<HTMLElement>,
    thread: ThreadSummary,
    section: ThreadSection,
    action: SweepAction,
    canApply: (key: string) => boolean,
  ): void {
    if (event.button !== 0 || session.current !== null) return;
    const root = latest.current.rootRef.current;
    if (!root) return;
    const origin = thread.thread_id;
    const startX = event.clientX;
    const startY = event.clientY;
    const pointerId = event.pointerId;
    let started = false;
    let keys: string[] = [];
    const rowsInSection = () => [
      ...root.querySelectorAll<HTMLElement>(`[data-drag-item][data-drag-section="${section}"]`),
    ];
    const keyAt = (y: number): string | null => {
      let key: string | null = null;
      for (const row of rowsInSection()) {
        if (key !== null && row.getBoundingClientRect().top > y) break;
        key = row.dataset.dragItem ?? null;
      }
      return key;
    };
    const finish = (commit: boolean) => {
      if (sweepSession.current === exit) sweepSession.current = null;
      if (!started) return;
      swallowNextClick();
      setSweep(null);
      if (commit && keys.length > 0) latest.current.onSweep(action, keys);
    };
    const move = (moved: PointerEvent) => {
      if (!started) {
        if (Math.hypot(moved.clientX - startX, moved.clientY - startY) < DRAG_DISTANCE) return;
        started = true;
        exit.capture();
      }
      moved.preventDefault();
      const order = rowsInSection().map((row) => row.dataset.dragItem ?? "");
      const target = keyAt(moved.clientY);
      if (target === null) return;
      keys = resolveSweepKeys(order, origin, target, canApply);
      setSweep({ action, keys: new Set(keys) });
    };
    sweepSession.current?.cancel();
    const exit = startDragSession({
      pointerId,
      target: event.currentTarget,
      onMove: move,
      onRelease: () => finish(true),
      onCancel: () => finish(false),
      escapes: () => started,
    });
    sweepSession.current = exit;
  }

  return { view, sweep, onRowPointerDown, onSweepPointerDown };
}
