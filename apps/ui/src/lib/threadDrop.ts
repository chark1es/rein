/**
 * Dragging threads between and within the list's sections, ported from T3
 * Code's `Sidebar.logic.ts` (drop targets, drop verbs, drop plans and the
 * optimistic apply) and its mobile `threadOrder.ts` (Move up and Move down,
 * the arrange sheet's moves and the gap rows slide into).
 *
 * The list is a flat run of items: thread rows and the markers that start
 * each section. A drag removes the dragged row and inserts it at a slot; the
 * markers before the slot say which section it lands in, and the rows around
 * it give the order keys to write.
 */
import type { ThreadSection, ThreadSummary } from "@/gen";
import { type OrderAssignment, planReorder } from "@/lib/orderKey";

/** The sections a thread can be dropped into. Working and Snoozed take no drops. */
export type DropSection = "pinned" | "active" | "settled";

/**
 * What a drop into another section does, shown on the dragged row; `group`
 * and `ungroup` join or leave a thread group (ADR-145).
 */
export type DropVerb = "pin" | "unpin" | "settle" | "unsettle" | "wake" | "group" | "ungroup";

export type ListMarker =
  | "pinned-header"
  | "pinned-divider"
  | "working-header"
  | "snoozed-header"
  | "settled-header";

export type ListItem =
  | { kind: "thread"; key: string; section: ThreadSection }
  | { kind: "marker"; marker: ListMarker };

export function listItemId(item: ListItem): string {
  return item.kind === "thread" ? item.key : `marker:${item.marker}`;
}

/**
 * The list as the sidebar lays it out: Pinned, the boundary, Active, then
 * each folding section's header and the rows it shows. Working and Snoozed
 * have a header only while they hold a thread; Settled always has one.
 */
export function buildListItems(rows: {
  pinned: readonly string[];
  active: readonly string[];
  working?: { count: number; shown: readonly string[] };
  snoozed?: { count: number; shown: readonly string[] };
  settled: readonly string[];
}): ListItem[] {
  const threads = (keys: readonly string[], section: ThreadSection): ListItem[] =>
    keys.map((key) => ({ kind: "thread", key, section }));
  const items: ListItem[] = [{ kind: "marker", marker: "pinned-header" }];
  items.push(...threads(rows.pinned, "pinned"));
  items.push({ kind: "marker", marker: "pinned-divider" });
  items.push(...threads(rows.active, "active"));
  if (rows.working && rows.working.count > 0) {
    items.push({ kind: "marker", marker: "working-header" });
    items.push(...threads(rows.working.shown, "working"));
  }
  if (rows.snoozed && rows.snoozed.count > 0) {
    items.push({ kind: "marker", marker: "snoozed-header" });
    items.push(...threads(rows.snoozed.shown, "snoozed"));
  }
  items.push({ kind: "marker", marker: "settled-header" });
  items.push(...threads(rows.settled, "settled"));
  return items;
}

function sectionAtSlot(items: readonly ListItem[], index: number): ThreadSection {
  let section: ThreadSection = "pinned";
  for (let i = 0; i < index && i < items.length; i += 1) {
    const item = items[i];
    if (item?.kind !== "marker") continue;
    if (item.marker === "pinned-divider") section = "active";
    else if (item.marker === "working-header") section = "working";
    else if (item.marker === "snoozed-header") section = "snoozed";
    else if (item.marker === "settled-header") section = "settled";
  }
  return section;
}

export type DropTarget = {
  section: DropSection;
  /** Pinned's rows in order once the dragged row is inserted. */
  pinnedOrder: string[];
  /** Active's rows in order once the dragged row is inserted. */
  activeOrder: string[];
};

/**
 * Where the dragged row lands when inserted at `slot` of the list without
 * it, or `null` for a slot in Working or Snoozed (T3's
 * `resolveSidebarDropTarget`).
 */
export function resolveDropTarget(
  items: readonly ListItem[],
  activeKey: string,
  slot: number,
): DropTarget | null {
  const active = items.find((item) => item.kind === "thread" && item.key === activeKey);
  if (!active) return null;
  const moved = items.filter((item) => item !== active);
  const at = Math.max(0, Math.min(slot, moved.length));
  moved.splice(at, 0, active);
  const section = sectionAtSlot(moved, at);
  if (section === "working" || section === "snoozed") return null;
  const pinnedOrder: string[] = [];
  const activeOrder: string[] = [];
  let current: ThreadSection = "pinned";
  for (const item of moved) {
    if (item.kind === "marker") {
      if (item.marker === "pinned-divider") current = "active";
      else if (item.marker !== "pinned-header") break;
    } else if (current === "pinned") pinnedOrder.push(item.key);
    else activeOrder.push(item.key);
  }
  return { section, pinnedOrder, activeOrder };
}

/** The verb a drop from one section into another shows; none within a section (T3). */
export function resolveDropVerb(from: ThreadSection, to: ThreadSection | null): DropVerb | null {
  if (to === null || to === from || to === "working" || to === "snoozed") return null;
  if (to === "pinned") return "pin";
  if (to === "settled") return "settle";
  if (from === "pinned") return "unpin";
  if (from === "settled") return "unsettle";
  return "wake";
}

export type DropPlan =
  | { kind: "none" }
  | { kind: "reorder-pinned"; order: string[]; assignments: OrderAssignment[] }
  | {
      kind: "pin";
      order: string[];
      /** The dragged row's key, sent with the pin. */
      orderKey: string | undefined;
      /** Other pinned rows that need a new key for the drop to hold. */
      extraAssignments: OrderAssignment[];
    }
  | {
      kind: "move-active";
      /** `null` while Active is ordered by return time and keeps no order. */
      order: string[] | null;
      assignments: OrderAssignment[];
      unpin: boolean;
      unsettle: boolean;
      unsnooze: boolean;
    }
  | { kind: "settle" };

/**
 * What a drop does (T3's `planSidebarThreadDrop`). A Working row never
 * moves; with the Working section on, Active is ordered by when threads came
 * back, so a drop there only changes the section and writes no order.
 */
export function planDrop(input: {
  activeKey: string;
  activeSection: ThreadSection;
  activePinned?: boolean;
  activeSettled?: boolean;
  target: DropTarget;
  pinnedOrder: readonly string[];
  pinnedKeysById: ReadonlyMap<string, string | null | undefined>;
  activeOrder: readonly string[];
  activeKeysById: ReadonlyMap<string, string | null | undefined>;
  activeTimeOrdered?: boolean;
}): DropPlan {
  const {
    activeKey,
    activeSection,
    activePinned = activeSection === "pinned",
    activeSettled = activeSection === "settled",
    target,
  } = input;
  if (activeSection === "working") return { kind: "none" };
  const same = (left: readonly string[], right: readonly string[]) =>
    left.length === right.length && left.every((key, index) => key === right[index]);
  switch (target.section) {
    case "active": {
      if (input.activeTimeOrdered) {
        return activeSection === "active"
          ? { kind: "none" }
          : {
              kind: "move-active",
              order: null,
              assignments: [],
              unpin: activePinned,
              unsettle: activeSettled,
              unsnooze: activeSection === "snoozed",
            };
      }
      const order = target.activeOrder;
      if (activeSection === "active" && same(order, input.activeOrder)) return { kind: "none" };
      return {
        kind: "move-active",
        order,
        assignments: planReorder({
          orderedIds: order,
          keysById: input.activeKeysById,
          movedId: activeKey,
        }),
        unpin: activePinned,
        unsettle: activeSettled,
        unsnooze: activeSection === "snoozed",
      };
    }
    case "settled":
      return activeSection === "settled" ? { kind: "none" } : { kind: "settle" };
    case "pinned": {
      const order = target.pinnedOrder;
      if (activeSection === "pinned" && same(order, input.pinnedOrder)) return { kind: "none" };
      const assignments = planReorder({
        orderedIds: order,
        keysById: input.pinnedKeysById,
        movedId: activeKey,
      });
      if (activeSection === "pinned") {
        return assignments.length === 0
          ? { kind: "none" }
          : { kind: "reorder-pinned", order, assignments };
      }
      return {
        kind: "pin",
        order,
        orderKey: assignments.find((assignment) => assignment.id === activeKey)?.orderKey,
        extraAssignments: activePinned
          ? assignments
          : assignments.filter((assignment) => assignment.id !== activeKey),
      };
    }
  }
}

/** Every key a plan writes, the dragged row's first. */
export function planAssignments(plan: DropPlan, activeKey: string): OrderAssignment[] {
  switch (plan.kind) {
    case "pin":
      return [
        ...(plan.orderKey === undefined ? [] : [{ id: activeKey, orderKey: plan.orderKey }]),
        ...plan.extraAssignments,
      ];
    case "reorder-pinned":
    case "move-active":
      return plan.assignments;
    default:
      return [];
  }
}

/** The summary fields a drop changes; the overlay shows these and nothing else. */
export const PLACEMENT_FIELDS = [
  "pinned",
  "pinned_at",
  "pin_order_key",
  "active_order_key",
  "settled_override",
  "settled_at",
  "unsettled_at",
  "snoozed_until",
  "snooze_until",
  "snoozed_at",
] as const satisfies ReadonlyArray<keyof ThreadSummary>;

/** `live` with the placement a drop gave it in `dropped`; everything else stays live. */
export function withPlacement(live: ThreadSummary, dropped: ThreadSummary): ThreadSummary {
  const next: Record<string, unknown> = { ...live };
  for (const field of PLACEMENT_FIELDS) {
    if (field in dropped) next[field] = dropped[field];
    else delete next[field];
  }
  return next as ThreadSummary;
}

/**
 * Whether the daemon's summary shows what the drop expected: the same pin,
 * keys, settlement and snooze. Times differ (the daemon stamps its own).
 */
export function placementAgrees(live: ThreadSummary, expected: ThreadSummary): boolean {
  return (
    live.pinned === expected.pinned &&
    (live.pin_order_key ?? null) === (expected.pin_order_key ?? null) &&
    (live.active_order_key ?? null) === (expected.active_order_key ?? null) &&
    (live.settled_override === "settled") === (expected.settled_override === "settled") &&
    (live.snoozed_until == null) === (expected.snoozed_until == null)
  );
}

function without<T extends object, K extends keyof T>(value: T, keys: readonly K[]): Omit<T, K> {
  const copy = { ...value };
  for (const key of keys) delete copy[key];
  return copy;
}

/**
 * The thread as the daemon will store it after a drop into `section` (T3's
 * `applySidebarThreadDrop`), so the list shows the drop at once. Any drop
 * wakes a snooze; settling clears the pin and both order keys; leaving
 * Settled un-settles; leaving Pinned unpins.
 */
export function applyDrop(
  thread: ThreadSummary,
  section: DropSection,
  now: string,
  orderKey?: string,
): ThreadSummary {
  const wasSettled = thread.settled_override === "settled";
  const awake: ThreadSummary = {
    ...without(thread, ["snooze_until", "snoozed_at"]),
    snoozed_until: null,
  };
  if (section === "settled") {
    return {
      ...without(awake, ["pinned_at", "pin_order_key", "active_order_key", "unsettled_at"]),
      pinned: false,
      settled_override: "settled",
      settled_at: wasSettled ? (thread.settled_at ?? now) : now,
    };
  }
  const resumed: ThreadSummary = wasSettled
    ? { ...without(awake, ["settled_at"]), settled_override: "active", unsettled_at: now }
    : awake;
  if (section === "pinned") {
    const key = orderKey ?? thread.pin_order_key;
    return {
      ...without(resumed, ["pin_order_key"]),
      pinned: true,
      pinned_at: thread.pinned_at ?? now,
      ...(key ? { pin_order_key: key } : {}),
    };
  }
  return {
    ...without(resumed, ["pinned_at", "pin_order_key"]),
    pinned: false,
    ...(orderKey !== undefined ? { active_order_key: orderKey } : {}),
  };
}

/**
 * The rows between the pressed row and the one under the pointer, both
 * included, that the action still applies to (T3's `resolveSidebarSweepKeys`).
 */
export function resolveSweepKeys(
  orderedKeys: readonly string[],
  originKey: string,
  targetKey: string,
  canApply: (key: string) => boolean,
): string[] {
  const origin = orderedKeys.indexOf(originKey);
  const target = orderedKeys.indexOf(targetKey);
  if (origin === -1 || target === -1) return [];
  return orderedKeys.slice(Math.min(origin, target), Math.max(origin, target) + 1).filter(canApply);
}

/**
 * How far a row slides while another is dragged, so the gap opens where the
 * dragged row will land (T3's `threadDragGapOffset`). Offsets are in the
 * list's own coordinates.
 */
export function dragGapOffset(
  rowOffset: number,
  sourceOffset: number,
  sourceHeight: number,
  insertionOffset: number,
): number {
  if (rowOffset === sourceOffset) return 0;
  if (insertionOffset <= sourceOffset) {
    return rowOffset >= insertionOffset && rowOffset < sourceOffset ? sourceHeight : 0;
  }
  return rowOffset > sourceOffset && rowOffset < insertionOffset ? -sourceHeight : 0;
}

/**
 * The slot a pointer at `y` drops into: how many of the other items sit
 * above it. `centers` are the items' drop points in list order, the dragged
 * row's included (it is skipped).
 */
export function slotAt(centers: readonly number[], draggedIndex: number, y: number): number {
  let slot = 0;
  for (let index = 0; index < centers.length; index += 1) {
    if (index === draggedIndex) continue;
    if ((centers[index] ?? Number.POSITIVE_INFINITY) < y) slot += 1;
  }
  return slot;
}

/**
 * The point a drag's slot is read from. Elsewhere it is the dragged row's
 * centre, as T3's closest-centre sorting uses. With no pins, the top edge
 * that pins is decided by the pointer instead (T3 reads the pointer at the
 * Pinned/Active boundary), so where the row was grabbed does not move the
 * band: a pointer within `edge.line` pins, and a pointer below it never does.
 * `edge.top` is the list's top and `edge.line` the edge's lower bound, both
 * in the list's content coordinates.
 */
export function dropProbe(
  rowCenter: number,
  pointer: number,
  edge: { top: number; line: number } | null,
): number {
  if (edge === null) return rowCenter;
  // Between the Pinned header (just above the top) and the edge line.
  if (pointer < edge.line) return (edge.top + edge.line) / 2;
  return Math.max(rowCenter, edge.line + 0.5);
}

/** Where a move sends a thread: a step, or a place next to another row of a section. */
export type MoveDestination =
  | "up"
  | "down"
  | { targetId: string | null; section?: DropSection; placement: "before" | "after" };

/**
 * A section's order after a move (T3's `threadOrderAfterMove`), or `null`
 * when the move goes nowhere: past either end, onto itself, or into Settled
 * (which keeps no order).
 */
export function orderAfterMove(
  orderedIds: readonly string[],
  movedId: string,
  destination: MoveDestination,
): string[] | null {
  if (typeof destination === "object" && destination.section === "settled") return null;
  const from = orderedIds.indexOf(movedId);
  if (from < 0 && (typeof destination === "string" || destination.section === undefined)) {
    return null;
  }
  const result = orderedIds.filter((id) => id !== movedId);
  let to: number;
  if (typeof destination === "string") {
    to = from + (destination === "up" ? -1 : 1);
    if (to < 0 || to >= orderedIds.length) return null;
  } else if (destination.targetId === null) {
    if (destination.section === undefined) return null;
    to = destination.placement === "before" ? 0 : result.length;
  } else {
    const target = result.indexOf(destination.targetId);
    if (target < 0) return null;
    to = target + (destination.placement === "after" ? 1 : 0);
  }
  if (to === from) return null;
  result.splice(to, 0, movedId);
  return result;
}

/**
 * The key writes for moving `movedId` within or into a keyed section (T3's
 * `createThreadMovePlanner`), or `null` when the move changes nothing.
 * `keysById` holds every thread in the section, listed or not.
 */
export function planMove(input: {
  orderedIds: readonly string[];
  keysById: ReadonlyMap<string, string | null | undefined>;
  movedId: string;
  destination: MoveDestination;
}): { order: string[]; assignments: OrderAssignment[] } | null {
  const order = orderAfterMove(input.orderedIds, input.movedId, input.destination);
  if (order === null) return null;
  const assignments = planReorder({
    orderedIds: order,
    keysById: input.keysById,
    movedId: input.movedId,
  });
  return assignments.length === 0 ? null : { order, assignments };
}

/** The verb the arrange sheet shows on a card it carries from one section to another. */
export type ArrangeVerb = DropVerb | "reorder";

/**
 * T3's mobile `threadDragAction`: moving inside Pinned or Active reorders,
 * into Pinned pins, onto Settled settles, out of Pinned unpins, out of
 * Settled un-settles and out of Snoozed wakes. Nothing drops into Snoozed.
 */
export function arrangeVerb(
  source: "pinned" | "active" | "snoozed" | "settled",
  destination: "pinned" | "active" | "snoozed" | "settled",
): ArrangeVerb | null {
  if (destination === "snoozed") return null;
  if (destination === "settled") return source === "settled" ? null : "settle";
  if (source === destination) return "reorder";
  if (destination === "pinned") return "pin";
  if (source === "pinned") return "unpin";
  if (source === "settled") return "unsettle";
  return "wake";
}
