import { i18n } from "@/lib/i18n";
import { pushToast } from "@/lib/toast";

/**
 * Copies through the browser's own command, for a page without the clipboard
 * API (plain http) or one it refuses. Some browsers run it only with something
 * selected: then it selects a field of its own for a moment, and puts the
 * focus and the selection back.
 */
function copyWithCommand(text: string): boolean {
  if (typeof document.execCommand !== "function") return false;
  let taken = false;
  const onCopy = (event: ClipboardEvent) => {
    if (!event.clipboardData) return;
    event.clipboardData.setData("text/plain", text);
    event.preventDefault();
    event.stopImmediatePropagation();
    taken = true;
  };
  const run = () => document.execCommand("copy") && taken;
  document.addEventListener("copy", onCopy, { capture: true });
  try {
    return run() || withSelection(run);
  } catch {
    return false;
  } finally {
    document.removeEventListener("copy", onCopy, { capture: true });
  }
}

/** Runs `run` with a field of its own selected. */
function withSelection(run: () => boolean): boolean {
  const active = document.activeElement;
  const selection = document.getSelection();
  const ranges = Array.from({ length: selection?.rangeCount ?? 0 }, (_, index) =>
    selection?.getRangeAt(index),
  );
  const field = document.createElement("textarea");
  // Read-only: no on-screen keyboard.
  field.readOnly = true;
  field.value = " ";
  field.setAttribute("aria-hidden", "true");
  field.style.cssText = "position:fixed;top:0;left:0;opacity:0;pointer-events:none";
  // An open dialog keeps the focus inside it.
  (active?.closest('[role="dialog"]') ?? document.body).append(field);
  try {
    field.focus({ preventScroll: true });
    field.select();
    return run();
  } finally {
    field.remove();
    selection?.removeAllRanges();
    for (const range of ranges) if (range) selection?.addRange(range);
    if (active instanceof HTMLElement) active.focus({ preventScroll: true });
  }
}

/** Puts `text` on the clipboard. False, and a notice, when the browser did not take it. */
export async function copyText(text: string): Promise<boolean> {
  let copied = false;
  if (navigator.clipboard?.writeText) {
    copied = await navigator.clipboard.writeText(text).then(
      () => true,
      () => copyWithCommand(text),
    );
  } else {
    copied = copyWithCommand(text);
  }
  if (!copied) {
    pushToast({
      variant: "error",
      title: i18n.t("common:copyFailed.title"),
      description: i18n.t("common:copyFailed.description"),
    });
  }
  return copied;
}
