/**
 * One tab of the computer's own browser, live (ADR-283): its newest still, and
 * the person's pointer and keyboard while they have control.
 *
 * What is typed goes through a text field nobody sees, so an input method and
 * a phone's keyboard work. The field is emptied as it is read: a password
 * stays nowhere in this page.
 */

import {
  type CompositionEvent,
  type FormEvent,
  type KeyboardEvent,
  type PointerEvent,
  useEffect,
  useRef,
  type WheelEvent,
} from "react";
import { useTranslation } from "react-i18next";

import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { usePageVisible } from "@/features/devices/deviceStream";
import type { BrowserButton, BrowserModifier, ServerBrowserInput, ServerBrowserTab } from "@/gen";
import { errorWords } from "@/lib/client/errors";
import { cn } from "@/lib/utils";
import { useServerTab } from "./serverBrowser";

/** A press that moves less than this share of the page is a click. */
const CLICK_SLOP = 0.01;
/** Clicks this close together are one double or triple click. */
const SERIES_MS = 400;
/** Between two wheel turns, or two moves of the pointer, that are sent. */
const PACE_MS = 80;

/** Keys that go to the page by name; anything else types text. */
const NAMED = new Set([
  "Enter",
  "Tab",
  "Escape",
  "Backspace",
  "Delete",
  "ArrowUp",
  "ArrowDown",
  "ArrowLeft",
  "ArrowRight",
  "Home",
  "End",
  "PageUp",
  "PageDown",
]);

const BUTTONS: readonly (BrowserButton | undefined)[] = ["left", "middle", "right"];

/** The keys held during an event. ⌘ is the page's Control: its computer decides, not this one. */
function held(event: {
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
}): BrowserModifier[] {
  const keys: BrowserModifier[] = [];
  if (event.altKey) keys.push("alt");
  if (event.ctrlKey || event.metaKey) keys.push("control");
  if (event.shiftKey) keys.push("shift");
  return keys;
}

export function ServerTabScreen({
  tab,
  title,
  onInput,
}: {
  tab: ServerBrowserTab;
  title: string;
  onInput: (input: ServerBrowserInput) => void;
}) {
  const { t } = useTranslation("browser");
  const visible = usePageVisible();
  const stream = useServerTab(tab.id, visible);
  const image = useRef<HTMLImageElement | null>(null);
  const field = useRef<HTMLTextAreaElement | null>(null);
  const press = useRef<{ x: number; y: number; id: number; button: BrowserButton } | null>(null);
  const series = useRef({ at: 0, x: 0, y: 0, count: 0 });
  const turned = useRef({ dx: 0, dy: 0, x: 0, y: 0 });
  const wheel = useRef<ReturnType<typeof setTimeout> | null>(null);
  const moved = useRef(0);
  useEffect(
    () => () => {
      if (wheel.current) clearTimeout(wheel.current);
    },
    [],
  );
  const mine = tab.control === "person" && !tab.dialog && stream.status === "live";

  /** Where an event is on the page, as shares of it. */
  const point = (event: { clientX: number; clientY: number }) => {
    const box = image.current?.getBoundingClientRect();
    if (!box?.width || !box.height) return null;
    const x = (event.clientX - box.left) / box.width;
    const y = (event.clientY - box.top) / box.height;
    return x >= 0 && x <= 1 && y >= 0 && y <= 1 ? { x, y } : null;
  };

  const onPointerDown = (event: PointerEvent) => {
    const button = BUTTONS[event.button];
    const at = point(event);
    if (!mine || !at || !button) return;
    event.preventDefault();
    event.currentTarget.setPointerCapture?.(event.pointerId);
    press.current = { ...at, id: event.pointerId, button };
  };
  const onPointerUp = (event: PointerEvent) => {
    const start = press.current;
    press.current = null;
    const end = point(event);
    if (!mine || !start || start.id !== event.pointerId || !end) return;
    field.current?.focus({ preventScroll: true });
    if (Math.hypot(end.x - start.x, end.y - start.y) > CLICK_SLOP && start.button === "left") {
      onInput({ type: "drag", from_x: start.x, from_y: start.y, to_x: end.x, to_y: end.y });
      return;
    }
    const last = series.current;
    const now = performance.now();
    const same = now - last.at < SERIES_MS && Math.hypot(end.x - last.x, end.y - last.y) < 0.02;
    const count = same ? (last.count % 3) + 1 : 1;
    series.current = { at: now, ...end, count };
    onInput({ type: "click", ...end, button: start.button, count, modifiers: held(event) });
  };
  const onPointerMove = (event: PointerEvent) => {
    if (!mine || press.current || event.pointerType !== "mouse") return;
    const now = performance.now();
    const at = point(event);
    if (!at || now - moved.current < PACE_MS) return;
    moved.current = now;
    onInput({ type: "move", ...at });
  };
  const onWheel = (event: WheelEvent) => {
    const at = point(event);
    if (!mine || !at) return;
    const { dx, dy } = turned.current;
    turned.current = { ...at, dx: dx + event.deltaX, dy: dy + event.deltaY };
    wheel.current ??= setTimeout(() => {
      wheel.current = null;
      const turn = turned.current;
      turned.current = { dx: 0, dy: 0, x: 0, y: 0 };
      onInput({ type: "scroll", ...turn });
    }, PACE_MS);
  };

  const sendText = (area: HTMLTextAreaElement) => {
    const text = area.value;
    area.value = "";
    if (text && mine) onInput({ type: "text", text });
  };
  const onKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (!mine || event.nativeEvent.isComposing) return;
    // The way out for a keyboard: Tab and Escape belong to the page.
    if (event.key === "Escape" && event.shiftKey) {
      event.currentTarget.blur();
      return;
    }
    const command = event.ctrlKey || event.metaKey;
    const paste = command && event.key.toLowerCase() === "v";
    if (paste || !(NAMED.has(event.key) || (command && event.key.length === 1))) return;
    event.preventDefault();
    onInput({ type: "key", key: event.key, modifiers: held(event) });
  };

  if (stream.status === "ended" || stream.status === "error") {
    return (
      <div className="q-sub-empty q-bw-state" role="status">
        <p>
          {stream.ended
            ? t(`server.ended.${stream.ended}`)
            : stream.error
              ? errorWords(stream.error).message
              : null}
        </p>
      </div>
    );
  }
  return (
    <div
      role="application"
      aria-label={t("frame", { title })}
      className={cn("q-bw-live", mine && "mine")}
      data-own-drag=""
      aria-busy={stream.status !== "live" || undefined}
      onPointerDown={onPointerDown}
      onPointerUp={onPointerUp}
      onPointerMove={onPointerMove}
      onPointerCancel={() => {
        press.current = null;
      }}
      onWheel={onWheel}
      onContextMenu={(event) => mine && event.preventDefault()}
    >
      {stream.url ? (
        <img
          ref={image}
          src={stream.url}
          alt=""
          draggable={false}
          onLoad={() => stream.drew(stream.seq)}
        />
      ) : (
        <LoadingState label={t("server.connecting")} className="q-bw-live-wait" bodyClassName="">
          <Skeleton shape="block" width="100%" height="100%" />
        </LoadingState>
      )}
      <textarea
        ref={field}
        className="q-bw-live-in"
        aria-label={t("server.type")}
        readOnly={!mine}
        tabIndex={mine ? 0 : -1}
        autoCapitalize="off"
        autoComplete="off"
        autoCorrect="off"
        spellCheck={false}
        onKeyDown={onKeyDown}
        onInput={(event: FormEvent<HTMLTextAreaElement>) => {
          if (!(event.nativeEvent as InputEvent).isComposing) sendText(event.currentTarget);
        }}
        onCompositionEnd={(event: CompositionEvent<HTMLTextAreaElement>) =>
          sendText(event.currentTarget)
        }
      />
    </div>
  );
}
