/**
 * When the phone may switch to a downloaded interface on its own.
 *
 * A downloaded interface used to wait for a cold start or a tap on Restart,
 * and iOS and Android keep an app's process for days, so a fix could take a
 * long time to arrive. Switching reloads the page, so it happens only at a
 * moment nobody is in the middle of anything: the person comes back to the
 * app after it was away for {@link OTA_APPLY_AWAY_MS}, and
 *
 * - no upload is under way ({@link holdBusy});
 * - no text field with something typed in it has the focus;
 * - the app was not left for a hand-off that comes back to this page: the
 *   sign-in browser ({@link noteHandOff}, called by `openExternalUrl`) or a
 *   file picker.
 *
 * Drafts are written before the reload (`phoneOtaStore.ts`), and the saved
 * threads draw at once afterwards (ADR-094), so the person sees the app as it
 * was, on the new interface.
 */

/** How long the app must have been away for its return to apply an update. */
export const OTA_APPLY_AWAY_MS = 5 * 60_000;

let busyHolds = 0;
let handOff = false;

/**
 * Marks work that a reload would lose (an upload). Returns the release;
 * calling it more than once releases once.
 */
export function holdBusy(): () => void {
  busyHolds += 1;
  let held = true;
  return () => {
    if (!held) return;
    held = false;
    busyHolds -= 1;
  };
}

/** Whether something holds the page busy. */
export function isBusy(): boolean {
  return busyHolds > 0;
}

/**
 * The app is about to hand the person to something that comes back to this
 * page (the sign-in browser, a picker): the next return applies nothing.
 */
export function noteHandOff(): void {
  handOff = true;
}

type Focused = {
  tagName?: string;
  type?: string;
  value?: string;
  isContentEditable?: boolean;
  textContent?: string | null;
};

/** Whether the focused element is a text field with something typed in it. */
export function composing(active: Element | null): boolean {
  if (!active) return false;
  const element = active as unknown as Focused;
  const tag = element.tagName?.toUpperCase();
  if (tag === "TEXTAREA") return (element.value ?? "").trim() !== "";
  if (tag === "INPUT") {
    const type = (element.type ?? "text").toLowerCase();
    const textual = ["text", "search", "url", "email", "tel", "password", ""].includes(type);
    return textual && (element.value ?? "").trim() !== "";
  }
  if (element.isContentEditable) return (element.textContent ?? "").trim() !== "";
  return false;
}

export type SafeApplyEnvironment = {
  document: Pick<
    Document,
    "visibilityState" | "activeElement" | "addEventListener" | "removeEventListener"
  >;
  /** Switches to the staged interface, if there is one. */
  apply: () => void;
  now?: () => number;
};

/**
 * Calls `apply` at each safe return to the app (see the module comment).
 * Returns a function that stops watching.
 */
export function watchSafeApply({
  document,
  apply,
  now = Date.now,
}: SafeApplyEnvironment): () => void {
  let hiddenAt: number | null = document.visibilityState === "hidden" ? now() : null;
  const onVisibility = () => {
    if (document.visibilityState === "hidden") {
      if (hiddenAt === null) hiddenAt = now();
      return;
    }
    if (hiddenAt === null) return;
    const away = now() - hiddenAt;
    hiddenAt = null;
    const handedOff = handOff;
    handOff = false;
    if (away < OTA_APPLY_AWAY_MS || handedOff || isBusy()) return;
    if (composing(document.activeElement)) return;
    apply();
  };
  // A file picker hides the page and comes back to it with the files.
  const onClick = (event: Event) => {
    const target = event.target as { tagName?: string; type?: string } | null;
    if (target?.tagName?.toUpperCase() === "INPUT" && target.type?.toLowerCase() === "file") {
      noteHandOff();
    }
  };
  document.addEventListener("visibilitychange", onVisibility);
  document.addEventListener("click", onClick, true);
  return () => {
    document.removeEventListener("visibilitychange", onVisibility);
    document.removeEventListener("click", onClick, true);
  };
}

export function resetSafeApplyForTests(): void {
  busyHolds = 0;
  handOff = false;
}
