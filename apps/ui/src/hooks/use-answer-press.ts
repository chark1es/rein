import type { MouseEvent } from "react";
import { useTranslation } from "react-i18next";

import { pushToast } from "@/lib/store/appStore";
import { usePress } from "./use-press";

/** What each pointer last went down on, the newest last. */
const wentDownOn = new Map<number, Element>();
/** More than there are fingers: every touch has a number of its own. */
const POINTERS = 12;
const CONTROL = 'button, a[href], [role="button"]';

if (typeof window !== "undefined") {
  window.addEventListener(
    "pointerdown",
    (event) => {
      if (!(event.target instanceof Element)) return;
      wentDownOn.delete(event.pointerId);
      // The control itself: what is drawn in it can be drawn anew while it is down.
      wentDownOn.set(event.pointerId, event.target.closest(CONTROL) ?? event.target);
      for (const id of wentDownOn.keys()) {
        if (wentDownOn.size <= POINTERS) break;
        wentDownOn.delete(id);
      }
    },
    { capture: true, passive: true },
  );
}

/** Whether the pointer that clicked went down on this very control; a key's click has none. */
function beganHere(event: MouseEvent<HTMLElement>): boolean {
  if (event.detail === 0) return true;
  // Older browsers send a click without its pointer's number.
  const { pointerId } = event.nativeEvent as Partial<PointerEvent>;
  const began =
    pointerId === undefined ? [...wentDownOn.values()].at(-1) : wentDownOn.get(pointerId);
  return began !== undefined && event.currentTarget.contains(began);
}

/**
 * {@link usePress} for the buttons of a request, whose card can go while a finger
 * is down (ADR-322). The next card's button is another element there, and a touch
 * clicks what is under it when it is let go. `usePress` remembers a press with the
 * element it is on, so for that new button none is known, and the click would pass
 * for one that began just now. Here a pointer's click counts only where the
 * pointer went down. A key's or a screen reader's has no pointer and still does.
 */
export function useAnswerPress() {
  const { t } = useTranslation("common");
  const press = usePress();
  return {
    button: <Props extends Parameters<typeof press.button>[1]>(about: string, props: Props) =>
      press.button(about, {
        ...props,
        onClick: (event: MouseEvent<HTMLElement>) => {
          if (beganHere(event)) props.onClick(event);
          else {
            event.preventDefault();
            pushToast({ title: t("pressChanged"), variant: "info" });
          }
        },
      }),
  };
}
