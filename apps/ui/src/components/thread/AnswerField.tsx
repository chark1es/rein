import { useLayoutEffect, useRef } from "react";

import { useMultilineEnter } from "@/lib/chatSettings";
import { isAltGraph } from "@/lib/keybindings";
import { isImeKey, isSoftwareKeyboardEnter } from "@/lib/softwareKeyboard";

/** Where CSS sizes the field to its text (`.q-ask-q-in`), nothing is measured. */
export function sizesItself(): boolean {
  return typeof CSS !== "undefined" && !!CSS.supports?.("field-sizing", "content");
}

function fitToText(element: HTMLTextAreaElement): void {
  // Keep the space occupied while measuring so the surrounding sheet or
  // chat doesn't scroll upwards and stop following the reply.
  element.style.marginBottom = `${element.offsetHeight}px`;
  element.style.height = "auto";
  element.style.height = `${element.scrollHeight}px`;
  element.style.marginBottom = "";
}

/**
 * The person's own words for a question: a field that grows with them, up to
 * the height the stylesheet allows. It takes the composer's Enter rules
 * (ADR-180): `↵` sends and `⇧↵` adds a line, an on-screen keyboard's `↵` or the
 * "Enter inserts a new line" setting always adds one, and `⌘↵`/`Ctrl+↵` sends.
 */
export function AnswerField({
  value,
  onChange,
  onSend,
  disabled,
  placeholder,
  label,
}: {
  value: string;
  onChange: (value: string) => void;
  onSend: () => void;
  disabled: boolean;
  placeholder: string;
  label: string;
}) {
  const field = useRef<HTMLTextAreaElement | null>(null);
  const multiline = useMultilineEnter();
  // biome-ignore lint/correctness/useExhaustiveDependencies: the text is what changes the height
  useLayoutEffect(() => {
    const element = field.current;
    if (element && !sizesItself()) fitToText(element);
  }, [value]);
  useLayoutEffect(() => {
    const element = field.current;
    if (!element || sizesItself() || typeof ResizeObserver === "undefined") return;
    // Rotation or a resized panel changes line wrapping without editing the
    // answer. Ignore the height changes caused by measuring the field itself.
    let width = element.offsetWidth;
    const observer = new ResizeObserver(() => {
      if (element.offsetWidth === width) return;
      width = element.offsetWidth;
      fitToText(element);
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  return (
    <textarea
      ref={field}
      rows={1}
      className="q-input q-ask-q-in"
      value={value}
      disabled={disabled}
      placeholder={placeholder}
      aria-label={label}
      onChange={(event) => onChange(event.target.value)}
      onKeyDown={(event) => {
        const mod = event.metaKey || event.ctrlKey;
        // Over typed words this chord deletes some of them. It must not reach
        // the page's Deny shortcut, which would skip the question and lose them.
        if (mod && event.key === "Backspace" && value !== "") {
          event.stopPropagation();
          return;
        }
        if (event.key !== "Enter" || event.shiftKey || event.altKey) return;
        if (isAltGraph(event) || isImeKey(event)) return;
        if (!mod && (multiline || isSoftwareKeyboardEnter(event))) return;
        event.preventDefault();
        if (!disabled) onSend();
      }}
    />
  );
}
