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
 * - nothing unsaved lives only in this page ({@link addBusyCheck}), such as a
 *   file edited in the IDE;
 * - no text field with something typed in it has the focus, and none on the page
 *   holds words that are kept nowhere else (`typedWords.ts`);
 * - the app was not left for a hand-off that comes back to this page: the
 *   sign-in browser ({@link noteHandOff}, called by `openExternalUrl`) or a
 *   file picker;
 * - the return did not bring something with it: a link or a notification tap
 *   (`rein-deep-link`, which calls {@link noteLinkArrived}). Reloading then
 *   would lose a pairing offer the link just put up. Such a link can arrive a
 *   moment after the page is visible again, so the apply waits
 *   {@link OTA_APPLY_DELAY_MS} and is cancelled by a link, a touch, a key or
 *   the page hiding again. So it is while the shell is then asked what is staged.
 *
 * Drafts are written before the reload (`phoneOtaStore.ts`), and the saved
 * threads draw at once afterwards (ADR-094), so the person sees the app as it
 * was, on the new interface.
 */

/** How long the app must have been away for its return to apply an update. */
export const OTA_APPLY_AWAY_MS = 5 * 60_000;
/**
 * How long a safe return waits before it applies, so a link or notification
 * tap delivered just after the page shows again can cancel it.
 */
export const OTA_APPLY_DELAY_MS = 1_000;

let busyHolds = 0;
let handOff = false;
/** Cancels an apply that waits, for {@link OTA_APPLY_DELAY_MS} or for the shell, if any. */
let cancelWaiting: (() => void) | null = null;
/** Whether the watcher last saw the page hidden. */
let pageHidden = false;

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

const busyChecks = new Set<() => boolean>();

/**
 * Asks `check` whether a reload would lose something, each time that matters.
 * For state that is easier to look at than to hold and release. Returns the
 * removal.
 */
export function addBusyCheck(check: () => boolean): () => void {
  busyChecks.add(check);
  return () => {
    busyChecks.delete(check);
  };
}

/** Whether something holds the page busy. */
export function isBusy(): boolean {
  return busyHolds > 0 || [...busyChecks].some((check) => check());
}

/**
 * The app is about to hand the person to something that comes back to this
 * page (the sign-in browser, a picker): the next return applies nothing.
 */
export function noteHandOff(): void {
  handOff = true;
}

/**
 * A link or notification tap reached the page (`rein-deep-link`). It came
 * with a return to the app, so that return applies nothing: one that lands
 * while the return's apply waits cancels it, and one that lands before the
 * page is visible again marks the coming return. One that lands while the
 * person is already using the app marks nothing.
 */
export function noteLinkArrived(): void {
  if (cancelWaiting) {
    const cancel = cancelWaiting;
    cancelWaiting = null;
    cancel();
    return;
  }
  if (pageHidden) handOff = true;
}

type Focused = {
  tagName?: string;
  type?: string;
  value?: string;
  isContentEditable?: boolean;
  textContent?: string | null;
};

/** Whether the focused element is a field for text or a number with something in it. */
export function composing(active: Element | null): boolean {
  if (!active) return false;
  const element = active as unknown as Focused;
  const tag = element.tagName?.toUpperCase();
  if (tag === "TEXTAREA") return (element.value ?? "").trim() !== "";
  if (tag === "INPUT") {
    const type = (element.type ?? "text").toLowerCase();
    const textual = ["text", "search", "url", "email", "tel", "password", "number", ""].includes(
      type,
    );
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
  /**
   * Switches to the staged interface, if there is one. It asks `isStillSafe` again
   * right before that, after whatever it had to wait for.
   */
  apply: (isStillSafe: () => boolean) => void | Promise<void>;
  /** Whether a field holds typed words that are nowhere else. */
  holdsWords?: () => boolean;
  now?: () => number;
  /** Runs `run` after `ms`; returns a cancel function. */
  schedule?: (run: () => void, ms: number) => () => void;
};

function scheduleTimeout(run: () => void, ms: number): () => void {
  const timer = setTimeout(run, ms);
  return () => clearTimeout(timer);
}

/** What the person does that means they are using the page again. */
const INPUT_EVENTS = ["pointerdown", "keydown", "touchstart"] as const;

/**
 * Calls `apply` at each safe return to the app (see the module comment).
 * Returns a function that stops watching.
 */
export function watchSafeApply({
  document,
  apply,
  holdsWords = () => false,
  now = Date.now,
  schedule = scheduleTimeout,
}: SafeApplyEnvironment): () => void {
  let hiddenAt: number | null = document.visibilityState === "hidden" ? now() : null;
  pageHidden = hiddenAt !== null;
  const safe = () => !isBusy() && !holdsWords() && !composing(document.activeElement);
  const cancel = () => {
    const stop = cancelWaiting;
    cancelWaiting = null;
    stop?.();
  };
  const onVisibility = () => {
    if (document.visibilityState === "hidden") {
      cancel();
      pageHidden = true;
      if (hiddenAt === null) hiddenAt = now();
      return;
    }
    pageHidden = false;
    if (hiddenAt === null) return;
    const away = now() - hiddenAt;
    hiddenAt = null;
    const handedOff = handOff;
    handOff = false;
    if (away < OTA_APPLY_AWAY_MS || handedOff || !safe()) return;
    cancel();
    let stopTimer = () => {};
    const waiting = () => stopTimer();
    cancelWaiting = waiting;
    stopTimer = schedule(() => {
      // Checked again: an upload or typing may have started in the wait.
      const isStillSafe = () =>
        cancelWaiting === waiting && document.visibilityState !== "hidden" && safe();
      const over = () => {
        if (cancelWaiting === waiting) cancelWaiting = null;
      };
      // What cancels the wait goes on doing so until the page is left.
      const applied = isStillSafe() ? apply(isStillSafe) : undefined;
      if (applied) void applied.finally(over);
      else over();
    }, OTA_APPLY_DELAY_MS);
  };
  // A touch or a key during the wait: the person is using the app again.
  const onInput = () => cancel();
  // A file picker hides the page and comes back to it with the files.
  const onClick = (event: Event) => {
    const target = event.target as { tagName?: string; type?: string } | null;
    if (target?.tagName?.toUpperCase() === "INPUT" && target.type?.toLowerCase() === "file") {
      noteHandOff();
    }
  };
  document.addEventListener("visibilitychange", onVisibility);
  document.addEventListener("click", onClick, true);
  for (const name of INPUT_EVENTS) document.addEventListener(name, onInput, true);
  return () => {
    cancel();
    document.removeEventListener("visibilitychange", onVisibility);
    document.removeEventListener("click", onClick, true);
    for (const name of INPUT_EVENTS) document.removeEventListener(name, onInput, true);
  };
}

export function resetSafeApplyForTests(): void {
  busyHolds = 0;
  handOff = false;
  cancelWaiting = null;
  pageHidden = false;
}
