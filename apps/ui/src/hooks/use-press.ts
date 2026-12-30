import {
  type FocusEvent,
  type KeyboardEvent,
  type MouseEvent,
  type PointerEvent,
  type ReactNode,
  useCallback,
  useEffect,
  useRef,
} from "react";
import { useTranslation } from "react-i18next";

import { SAME_PLACE_PX, SECOND_PRESS_MS } from "@/lib/secondPress";
import { pushToast } from "@/lib/store/appStore";

type ButtonProps = {
  onClick: (event: MouseEvent<HTMLElement>) => void;
  onKeyDown?: (event: KeyboardEvent<HTMLElement>) => void;
  onPointerDown?: (event: PointerEvent<HTMLElement>) => void;
  onBlur?: (event: FocusEvent<HTMLElement>) => void;
};

/** One finger, pen, mouse or key that is down on a control. */
type Press = {
  on: Node;
  /** What the control was about then; null when nobody can say any more. */
  about: string | null;
  /** It came onto a menu's row while it was down, having begun somewhere else. */
  over?: boolean;
  /** Let go: its click is on its way, or never comes. */
  up?: boolean;
  /** Where and when a pointer went down; a script's or a screen reader's has no place. */
  down?: { x: number; y: number; at: number };
};

/** The last pointer press that did something, whichever component it was in. */
let lastPress: { on: Node; x: number; y: number; at: number } | null = null;

/**
 * Whether `press` is the second half of a double click whose first half took its
 * button away: what stands there now came under the pointer, unread (the next
 * request of a queue). It is kept outside the hook, since the component that knew
 * of the first press went with it. By the events' own times: on a busy page both
 * presses may be delivered late. Every such press starts the wait again.
 */
function isSecondHalf({ on, down }: Press, now: number): boolean {
  if (!lastPress || !down || on === lastPress.on || lastPress.on.isConnected) return false;
  if (down.at - lastPress.at >= SECOND_PRESS_MS) return false;
  if (Math.hypot(down.x - lastPress.x, down.y - lastPress.y) > SAME_PLACE_PX) return false;
  lastPress = { ...lastPress, at: now };
  return true;
}

/** A click follows its pointer at once, or after the wait for a double tap. */
const CLICK_LATE_MS = 1_000;

/** A press can wait this long for a page that stood still, in ms. */
const LATE_PRESS_MS = 10_000;

/** What every pointer that is down, or was a moment ago, went down on: anywhere in the window. */
const wentDownOn = new Map<number, { target: EventTarget | null }>();

if (typeof window !== "undefined") {
  const dropLater = (id: number) => {
    const down = wentDownOn.get(id);
    if (!down) return;
    setTimeout(() => {
      if (wentDownOn.get(id) === down) wentDownOn.delete(id);
    }, CLICK_LATE_MS);
  };
  const passive = { capture: true, passive: true };
  window.addEventListener(
    "pointerdown",
    (event) => void wentDownOn.set(event.pointerId, { target: event.target }),
    passive,
  );
  window.addEventListener("pointerup", (event) => dropLater(event.pointerId), passive);
  window.addEventListener("pointercancel", (event) => wentDownOn.delete(event.pointerId), passive);
  // A release outside the window may never be seen.
  window.addEventListener("focus", () => [...wentDownOn.keys()].forEach(dropLater));
}

/**
 * Whether the pointer that clicked `on` is known to have gone down on something
 * else: a touch clicks what is under it when it is let go, and that can be a new
 * card's button in the old one's place. Unknown is not elsewhere: some screen
 * readers click like a pointer that never went down. A click with a number
 * nobody knows can be a browser's that numbers clicks another way, so for a
 * second after any touch elsewhere it is refused, and has to be made again.
 */
function beganElsewhere(on: Node | null, event: Event): boolean {
  const pointer = pointerOf(event);
  if (pointer === null) return false;
  const own = pointer === "some" ? undefined : wentDownOn.get(pointer);
  const downs = own ? [own] : [...wentDownOn.values()];
  return (
    downs.length > 0 &&
    !downs.some(({ target }) => target instanceof Node && on !== null && on.contains(target))
  );
}

/** Whose event it is: a pointer's id, some pointer's, or a key's or a screen reader's. */
function pointerOf(event: Event): number | "some" | null {
  const { pointerType, pointerId, detail } = event as Partial<globalThis.PointerEvent>;
  if (pointerType && pointerId !== undefined && pointerId >= 0) return pointerId;
  if (event.type === "pointerup") return pointerId ?? "some";
  // Older browsers send a click without its pointer's id.
  return event.type === "click" && (detail ?? 0) > 0 ? "some" : null;
}

/**
 * For a button that sends, approves, merges or deletes: what it does is decided
 * when the press begins (pointer down, Space down, the first Enter), not when it
 * ends. A browser clicks at the release, and what is on screen can change while
 * the button is down; such a press does nothing and says so. A held Enter is one
 * press, also when it was begun somewhere else.
 *
 * `about` is everything the press is a yes to, as a string: the commit, the
 * place it goes to, the request that is approved. One hook serves every button
 * of a component. Each pointer and each key is remembered by itself, with the
 * control it is on, so two at once never answer for each other. A click that
 * none of them began (a screen reader's, a script's) counts as one that began
 * just now, unless something else is down on the same control, or its pointer
 * went down on another one. The second press of a double click never counts for
 * what took the first one's place.
 *
 * `asks`: this component is a request that comes by itself and may take another's
 * place under the pointer. Nobody has read it in its first moment, so a press that
 * begins then is not for it. In a list of them, say what stands above this one (as a
 * string): when that changes, it has moved to where another one was. Where what it asks can
 * change on the spot, that belongs in its key.
 */
export function usePress({ asks = false }: { asks?: boolean | string } = {}) {
  const { t } = useTranslation("common");
  const pointers = useRef(new Map<number, Press>());
  const keys = useRef(new Map<string, Press>());
  /** When it was there to be read; events count from the same start. */
  const shownAt = useRef(Number.NEGATIVE_INFINITY);
  useEffect(() => {
    if (asks !== false) shownAt.current = performance.now();
  }, [asks]);

  // On the window, so that a press that ends elsewhere, or that a scroll takes
  // over, is not kept for a later click it has nothing to do with.
  useEffect(() => {
    const down = pointers.current;
    const held = keys.current;
    const timers = new Set<ReturnType<typeof setTimeout>>();
    const later = (work: () => void, wait: number) => {
      const timer = setTimeout(() => {
        timers.delete(timer);
        work();
      }, wait);
      timers.add(timer);
    };
    const drop = <Key>(from: Map<Key, Press>, key: Key, press: Press, wait: number) =>
      later(() => {
        if (from.get(key) === press) from.delete(key);
      }, wait);
    const onUp = (event: globalThis.PointerEvent) => {
      const press = down.get(event.pointerId);
      if (!press) return;
      if (!press.on.contains(event.target as Node | null)) {
        down.delete(event.pointerId);
        return;
      }
      press.up = true;
      drop(down, event.pointerId, press, CLICK_LATE_MS);
    };
    const onCancel = (event: globalThis.PointerEvent) => down.delete(event.pointerId);
    const onKeyUp = (event: globalThis.KeyboardEvent) => {
      const press = held.get(event.key);
      // Space clicks after this event, before any timer.
      if (press) drop(held, event.key, press, 0);
    };
    const onLeave = () => {
      held.clear();
      // The release may never be seen, and may still click here.
      for (const press of down.values()) press.about = null;
    };
    const onReturn = () => {
      for (const [id, press] of down) {
        if (press.about === null) drop(down, id, press, CLICK_LATE_MS);
      }
    };
    window.addEventListener("pointerup", onUp, true);
    window.addEventListener("pointercancel", onCancel, true);
    window.addEventListener("keyup", onKeyUp, true);
    window.addEventListener("blur", onLeave);
    window.addEventListener("focus", onReturn);
    return () => {
      window.removeEventListener("pointerup", onUp, true);
      window.removeEventListener("pointercancel", onCancel, true);
      window.removeEventListener("keyup", onKeyUp, true);
      window.removeEventListener("blur", onLeave);
      window.removeEventListener("focus", onReturn);
      for (const timer of timers) clearTimeout(timer);
      down.clear();
      held.clear();
    };
  }, []);

  /** The presses that `event` on `on` ends, taken away; and whether others go on there. */
  const take = (on: Node | null, event: Event | undefined) => {
    const here = <Key>(from: Map<Key, Press>) =>
      [...from].filter(([, press]) => on !== null && press.on.contains(on));
    const [down, held] = [here(pointers.current), here(keys.current)];
    const pointer = event ? pointerOf(event) : "some";
    let mine: [number, Press][] = [];
    let key: [string, Press] | undefined;
    if (pointer === "some") mine = down;
    else if (pointer !== null) {
      mine = down.filter(([id]) => id === pointer);
      // A browser that numbers the click some other way: the one let go of. Not
      // for a pointer that is known: it went down on something else.
      if (mine.length === 0 && !wentDownOn.has(pointer)) {
        mine = down.filter(([, press]) => press.up);
      }
    } else {
      // Enter clicks while it goes down, so it is the one that clicks first.
      key = held.find(([name]) => name === "Enter") ?? held[0];
    }
    for (const [id] of mine) pointers.current.delete(id);
    if (key) keys.current.delete(key[0]);
    const ended = [...mine, ...(key ? [key] : [])].map(([, press]) => press);
    const others = [...down, ...held].some(([, press]) => !press.up && !ended.includes(press));
    return { ended, others };
  };

  /**
   * Whether what was pressed on `on` is still what is asked, for a control that
   * reports its press some other way than by a click; `event` is what ended it.
   */
  const kept = (about: string, on: Node | null, event?: Event): boolean => {
    const { ended, others } = take(on, event);
    const fresh = !others && !(event && beganElsewhere(on, event));
    const pointer = ended.find((press) => press.down);
    const now = event?.timeStamp ?? pointer?.down?.at ?? 0;
    const second = pointer !== undefined && isSecondHalf(pointer, now);
    // A press from before it was there can come late, from a page that stood still. Some
    // webviews count an event's time from another start: far off says nothing.
    const age = (pointer?.down?.at ?? Number.POSITIVE_INFINITY) - shownAt.current;
    const unread = age > -LATE_PRESS_MS && age < SECOND_PRESS_MS;
    if (
      !second &&
      !unread &&
      (ended.length > 0 ? ended.every((press) => press.about === about) : fresh)
    ) {
      if (pointer?.down) lastPress = { ...pointer.down, on: pointer.on, at: now };
      return true;
    }
    pushToast({ title: t(unread ? "pressTooSoon" : "pressChanged"), variant: "info" });
    return false;
  };

  /** Notes where a press on this control begins; `kept` ends it. */
  const begins = (about: string) => ({
    onPointerDown: (event: PointerEvent<HTMLElement>) => {
      if (event.button) return;
      const { clientX: x, clientY: y, currentTarget: on, timeStamp: at } = event;
      const down = x || y ? { down: { x, y, at } } : {};
      pointers.current.set(event.pointerId, { on, about, ...down });
    },
    onKeyDown: (event: KeyboardEvent<HTMLElement>) => {
      if (event.key !== "Enter" && event.key !== " ") return;
      const press = keys.current.get(event.key);
      if (!event.repeat) keys.current.set(event.key, { on: event.currentTarget, about });
      // Space goes on being held; Enter would press again, and so would a
      // Space that was put down on something else.
      else if (event.key === "Enter" || press?.on !== event.currentTarget) event.preventDefault();
    },
    // A key let go of elsewhere clicks nothing; a pointer clicks all the same.
    onBlur: (event: FocusEvent<HTMLElement>) => {
      for (const [key, press] of keys.current) {
        if (press.on === event.currentTarget) keys.current.delete(key);
      }
    },
  });

  /** Every press is over: what it was on has gone, such as a closed dialog. */
  const forget = useCallback(() => {
    pointers.current.clear();
    keys.current.clear();
  }, []);

  return {
    kept,
    begins,
    forget,
    /** The button's own props, with its press decided when it begins. */
    button: <Props extends ButtonProps>(about: string, props: Props) => {
      const start = begins(about);
      return {
        ...props,
        onPointerDown: (event: PointerEvent<HTMLElement>) => {
          start.onPointerDown(event);
          props.onPointerDown?.(event);
        },
        onKeyDown: (event: KeyboardEvent<HTMLElement>) => {
          start.onKeyDown(event);
          props.onKeyDown?.(event);
        },
        onBlur: (event: FocusEvent<HTMLElement>) => {
          start.onBlur(event);
          props.onBlur?.(event);
        },
        onClick: (event: MouseEvent<HTMLElement>) => {
          if (kept(about, event.currentTarget, event.nativeEvent)) props.onClick(event);
          else event.preventDefault();
        },
      };
    },
    /**
     * The same for a menu's row. A key chooses it when it goes down. A press on
     * the menu's button can be dragged onto the row and let go there: then it is
     * decided by what the row said when the pointer came onto it.
     */
    item: (about: string, onSelect: () => void) => ({
      onPointerDown: begins(about).onPointerDown,
      onPointerEnter: (event: PointerEvent<HTMLElement>) => {
        const press = pointers.current.get(event.pointerId);
        if (event.buttons === 0 || press?.on === event.currentTarget) return;
        pointers.current.set(event.pointerId, { on: event.currentTarget, about, over: true });
      },
      onPointerLeave: (event: PointerEvent<HTMLElement>) => {
        const press = pointers.current.get(event.pointerId);
        if (press?.over && press.on === event.currentTarget) {
          pointers.current.delete(event.pointerId);
        }
      },
      onSelect: (event: Event) => {
        const on = event.target instanceof Node ? event.target : null;
        const began = [...pointers.current.values()].some((press) => press.on.contains(on));
        // Held since before the menu was there, or let go on a row that came
        // under the pointer: nobody chose it, and the menu stays open.
        if (
          (event.type === "keydown" && (event as globalThis.KeyboardEvent).repeat) ||
          (event.type === "pointerup" && !began)
        ) {
          event.preventDefault();
        } else if (kept(about, on, event)) onSelect();
      },
    }),
  };
}

/** One row of a list of requests, with a {@link usePress} of its own; `above` as in `asks`. */
export function AskingRow({
  above,
  children,
}: {
  above: string;
  children: (press: ReturnType<typeof usePress>) => ReactNode;
}): ReactNode {
  return children(usePress({ asks: above }));
}

/** What stands above each of `ids`, for {@link AskingRow}. */
export function aboveIn(ids: readonly string[]): (id: string) => string {
  return (id) => JSON.stringify(ids.slice(0, ids.indexOf(id)));
}
