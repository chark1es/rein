import {
  type FocusEvent,
  type KeyboardEvent,
  type MouseEvent,
  type PointerEvent,
  useRef,
} from "react";
import { useTranslation } from "react-i18next";

import { pushToast } from "@/lib/store/appStore";

type ButtonProps = {
  onClick: (event: MouseEvent<HTMLElement>) => void;
  onKeyDown?: (event: KeyboardEvent<HTMLElement>) => void;
  onPointerDown?: (event: PointerEvent<HTMLElement>) => void;
  onBlur?: (event: FocusEvent<HTMLElement>) => void;
};

/**
 * For a button that sends, approves, merges or deletes: what it does is decided
 * when the press begins (pointer down, Space down, the first Enter), not when it
 * ends. A browser clicks at the release, and what is on screen can change while
 * the button is down; such a press does nothing and says so. A held Enter is one
 * press, also when it was begun somewhere else.
 *
 * `about` is everything the press is a yes to, as a string: the commit, the
 * place it goes to, the request that is approved. One hook serves every button
 * of a component. A click with no press before it (a screen reader's) counts as
 * one that began just now.
 */
export function usePress() {
  const { t } = useTranslation("common");
  const held = useRef<{ on: EventTarget; by: "pointer" | "key"; about: string } | null>(null);

  const down = (about: string, by: "pointer" | "key", on: EventTarget) => {
    held.current = { on, by, about };
  };
  /**
   * Whether what was pressed is still what is asked, for a control that reports
   * its press some other way than by a click. It ends the press.
   */
  const kept = (about: string, by?: "pointer" | "key"): boolean => {
    const was = held.current;
    held.current = null;
    if (!was || (by && was.by !== by) || was.about === about) return true;
    pushToast({ title: t("pressChanged"), variant: "info" });
    return false;
  };

  /** Notes where a press on this button begins; `kept` ends it. */
  const begins = (about: string) => ({
    onPointerDown: (event: PointerEvent<HTMLElement>) => {
      if (!event.button) down(about, "pointer", event.currentTarget);
    },
    onKeyDown: (event: KeyboardEvent<HTMLElement>) => {
      if (event.key !== "Enter" && event.key !== " ") return;
      if (!event.repeat) down(about, "key", event.currentTarget);
      // Space goes on being held; Enter would press again, and so would a
      // Space that was put down on something else.
      else if (event.key === "Enter" || held.current?.on !== event.currentTarget) {
        event.preventDefault();
      }
    },
    onBlur: () => {
      if (held.current?.by === "key") held.current = null;
    },
  });

  return {
    kept,
    begins,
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
          start.onBlur();
          props.onBlur?.(event);
        },
        onClick: (event: MouseEvent<HTMLElement>) => {
          // A key's click has no pointer behind it (`detail` is 0).
          if (kept(about, event.detail > 0 ? "pointer" : "key")) props.onClick(event);
          else event.preventDefault();
        },
      };
    },
    /** The same for a menu's row. A key chooses it when it goes down. */
    item: (about: string, onSelect: () => void) => ({
      onPointerDown: begins(about).onPointerDown,
      onSelect: (event: Event) => {
        const key = event.type === "keydown";
        // Held since before the menu was there: it stays open.
        if (key && (event as globalThis.KeyboardEvent).repeat) event.preventDefault();
        else if (kept(about, key ? "key" : "pointer")) onSelect();
      },
    }),
  };
}
