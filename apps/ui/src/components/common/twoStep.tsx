import {
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
  useCallback,
  useEffect,
  useId,
  useRef,
  useState,
} from "react";

import { focusPlace } from "@/lib/focus";

/**
 * How long nobody may press before the second press counts. Longer than a
 * double click or a double tap; every press inside it starts it again.
 */
export const SECOND_PRESS_MS = 600;

/**
 * A button that asks for a second press in the same place, for what cannot be
 * undone (ADR-266). The one way to do it: a double click, a double tap (which
 * iOS sends as two single ones), quick presses of a key and a held key are all
 * one press. `Step` names the button that asks, where a place has several.
 *
 * `shown` is what the first press was about, as a string: when it changes, the
 * first press is taken back. Say what the second press does in a
 * {@link TwoStepNote} that is always there.
 */
export function useTwoStep<Step extends string>(shown = "") {
  const id = useId();
  const [armed, setArmed] = useState<Step | null>(null);
  const asking = useRef<HTMLElement | null>(null);
  const cancel = useRef<HTMLButtonElement | null>(null);
  /** The timer that waits for a pause; null once there was one. */
  const pause = useRef<ReturnType<typeof setTimeout> | null>(null);

  const waitForPause = () => {
    if (pause.current !== null) clearTimeout(pause.current);
    // A timer, not the clock: on a busy page the presses that queued up are
    // delivered before it.
    pause.current = setTimeout(() => {
      pause.current = null;
    }, SECOND_PRESS_MS);
  };

  const disarm = useCallback(() => {
    // Cancel goes away with this: the focus goes back to the button it was
    // pressed for, whose next press only asks again.
    if (cancel.current !== null && cancel.current === document.activeElement) {
      asking.current?.focus();
    }
    setArmed(null);
  }, []);

  useEffect(() => {
    void shown;
    // What it is about changed: the focus stays beside the button, not on it.
    if (cancel.current !== null && cancel.current === document.activeElement) {
      focusPlace(asking.current);
    }
    setArmed(null);
  }, [shown]);
  useEffect(
    () => () => {
      if (pause.current !== null) clearTimeout(pause.current);
    },
    [],
  );

  const onKeyDown = (event: KeyboardEvent) => {
    // A held key presses nothing: neither the first press nor the second.
    if (event.repeat && (event.key === "Enter" || event.key === " ")) event.preventDefault();
    if (event.key !== "Escape" || armed === null) return;
    event.preventDefault();
    event.stopPropagation();
    disarm();
  };
  const noteId = (step: Step) => `${id}-${step}`;

  return {
    /** The button that was pressed once and waits for the second press. */
    armed,
    disarm,
    noteId,
    /** The asking button's props. Keep it one element, armed or not. */
    button: (step: Step, send: () => void) => ({
      "aria-describedby": armed === step ? noteId(step) : undefined,
      onKeyDown,
      onClick: (event: MouseEvent<HTMLElement>) => {
        if (armed !== step) {
          asking.current = event.currentTarget;
          waitForPause();
          setArmed(step);
          return;
        }
        if (event.detail > 1 || pause.current !== null) {
          waitForPause();
          return;
        }
        disarm();
        send();
      },
    }),
    /** Cancel's props; render it only while `armed`. */
    cancel: { ref: cancel, onKeyDown, onClick: disarm },
  };
}

/**
 * What the second press does, said when the first one was made. It is there
 * from the start and empty, since a screen reader announces text that changes
 * and often misses an element that arrives with its text.
 */
export function TwoStepNote({
  id,
  className,
  children,
}: {
  /** `noteId` of the button it belongs to. */
  id: string;
  className?: string;
  /** Null while the button was not pressed. */
  children: ReactNode;
}) {
  return (
    <p id={id} role="status" className={children ? className : "sr-only"}>
      {children}
    </p>
  );
}
