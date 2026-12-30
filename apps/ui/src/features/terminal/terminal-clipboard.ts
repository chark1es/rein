import { i18n } from "@/lib/i18n";
import { dismissToast, pushToast } from "@/lib/toast";

/** Some webviews send no paste event for the platform's second paste chord. */
const PASTE_EVENT_WAIT_MS = 150;
// A permission prompt can stay open indefinitely.
const READ_LIMIT_MS = 10_000;
// Some native menus deliver only a paste event, without any preceding
// gesture in the webview. Never suppress an unmarked event indefinitely.
const LATE_PASTE_MS = 1500;
/** Long enough to read the notice and press its button. */
const OFFER_MS = 8000;
let offers = 0;

/** Says that a paste was cancelled, and that what was typed behind it went with it. */
export const pasteCancelled = () => ({
  title: i18n.t("thread:terminal.pasteCancelled"),
  description: i18n.t("thread:terminal.pasteCancelledHint"),
});

/** Says that a text was pasted, but not the keys that were held behind it. */
const pastedAlone = () => ({
  title: i18n.t("thread:terminal.pastedAlone"),
  description: i18n.t("thread:terminal.pastedAloneHint"),
});

/** Runs `then` for the pointer and menu gestures that can begin a paste of their own. */
function onGesture(then: () => void): () => void {
  window.addEventListener("pointerdown", then, true);
  window.addEventListener("contextmenu", then, true);
  document.addEventListener("pointerleave", then);
  return () => {
    window.removeEventListener("pointerdown", then, true);
    window.removeEventListener("contextmenu", then, true);
    document.removeEventListener("pointerleave", then);
  };
}

/** A clipboard read belongs to one gesture in one terminal, including its phone key row. */
export class TerminalClipboard {
  private finish: ((cancelled: boolean, text?: string, isQuiet?: boolean) => void) | null = null;
  /** A pointer or menu gesture came since: a paste event may be of another paste now. */
  private hadGesture = false;
  /** Reading was refused, so only the browser's own event can still bring the paste. */
  private isRefused = false;
  /** Ends the wait for an event of a gesture that is over with. */
  private late: (() => void) | null = null;
  /** That gesture was cancelled, so nothing of it was pasted. */
  private lateCancelled = false;
  private offer: string | null = null;

  constructor(
    private readonly paste: (text: string) => void,
    private readonly reserve?: () => (text: string | null) => void,
    /** Whether something was typed behind the paste that is reserved. */
    private readonly hasKeys?: () => boolean,
  ) {}

  /** The terminal is hidden, closed or cut off, or something else is done in it. */
  cancel(): void {
    this.withdraw();
    this.finish?.(true);
  }

  /** Ends the paste that waits, with the keys behind it, for another one. */
  private giveWay(isQuiet = false): void {
    this.withdraw();
    this.finish?.(true, undefined, isQuiet);
    this.late?.();
  }

  /** Ends the offer of a paste: it was for the terminal as the person saw it then. */
  withdraw(): void {
    if (this.offer === null) return;
    dismissToast(this.offer);
    this.offer = null;
  }

  /** Intercept the textarea and the xterm root before either can send
   * unfiltered clipboard bytes. This covers context menus and middle click. */
  bind(surface: HTMLElement): () => void {
    const native = (event: ClipboardEvent) => {
      event.preventDefault();
      event.stopImmediatePropagation();
      this.withdraw();
      const text = event.clipboardData?.getData("text/plain") ?? "";
      // The keys that were held are not for that one. After a refusal it can also come
      // from a native menu, which sends nothing else: nobody can tell, so it goes alone.
      const isUnsure = this.hadGesture || (this.isRefused && this.hasKeys?.());
      if (this.finish && isUnsure) {
        const hadKeys = this.hasKeys?.() ?? false;
        // A text comes all the same, so this is no cancelled paste to the person.
        this.giveWay(text !== "");
        if (text) this.paste(text);
        if (text && hadKeys) pushToast(pastedAlone());
        return;
      }
      if (this.finish) this.finish(false, text);
      else if (this.late) {
        const wasCancelled = this.lateCancelled;
        this.late();
        if (wasCancelled && text) this.offerLate(text);
      } else if (text) this.paste(text);
    };
    const drag = (event: DragEvent) => {
      const transfer = event.dataTransfer;
      if (!transfer?.types.includes("text/plain") || transfer.files.length) return;
      event.preventDefault();
      if (event.type !== "drop") return;
      event.stopImmediatePropagation();
      this.cancel();
      this.paste(transfer.getData("text/plain"));
    };
    // Keys and not the bytes that go out: a program can be told of the pointer or the
    // focus too, which move on the way to the notice.
    const typed = () => this.withdraw();
    surface.addEventListener("keydown", typed, true);
    surface.addEventListener("beforeinput", typed, true);
    surface.addEventListener("paste", native, true);
    surface.addEventListener("dragover", drag, true);
    surface.addEventListener("drop", drag, true);
    return () => {
      surface.removeEventListener("keydown", typed, true);
      surface.removeEventListener("beforeinput", typed, true);
      surface.removeEventListener("paste", native, true);
      surface.removeEventListener("dragover", drag, true);
      surface.removeEventListener("drop", drag, true);
      this.late?.();
      this.withdraw();
    };
  }

  /**
   * A paste event does not say what it came from: the late one of the cancelled
   * gesture and a new paste from a menu look the same. Pasted unasked it could run a
   * command that somebody called off, so it is one press away instead.
   */
  private offerLate(text: string): void {
    offers += 1;
    const id = `terminal-paste-${offers}`;
    this.offer = id;
    pushToast({
      id,
      title: i18n.t("thread:terminal.pasteHeld"),
      description: i18n.t("thread:terminal.pasteHeldHint"),
      ttlMs: OFFER_MS,
      action: {
        label: i18n.t("thread:terminal.pasteNow"),
        onClick: () => {
          // A notice can still be pressed while it goes.
          if (this.offer !== id) return;
          this.offer = null;
          this.paste(text);
        },
      },
    });
  }

  /**
   * Some webviews deliver the native paste after keyup, even after the asynchronous
   * fallback has finished, or the person cancelled it. That one event is not pasted,
   * whatever is typed meanwhile, unless another way to paste is taken first. After a
   * cancelled one it is offered (`offerLate`).
   */
  private ignoreLate(area: HTMLElement, wasCancelled: boolean): void {
    const end = () => {
      if (this.late !== end) return;
      this.late = null;
      clearTimeout(timer);
      stop();
      area.removeEventListener("beforeinput", command, true);
    };
    const command = (event: InputEvent) => {
      if (event.inputType === "insertFromPaste") end();
    };
    const timer = setTimeout(end, LATE_PASTE_MS);
    this.late = end;
    this.lateCancelled = wasCancelled;
    const stop = onGesture(end);
    area.addEventListener("beforeinput", command, true);
  }

  /** A keyboard paste gives the browser first chance. The key row reads immediately. */
  start(area: HTMLElement, input?: HTMLTextAreaElement): void {
    this.cancel();
    this.late?.();
    if (document.hidden) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    this.isRefused = false;
    this.hadGesture = false;
    // A read that succeeds after a gesture is still this paste, with its keys.
    const stop = onGesture(() => {
      this.hadGesture = true;
      if (this.isRefused) this.giveWay();
    });
    const resolve = this.reserve?.() ?? ((text: string | null) => text && this.paste(text));
    const finish = (cancelled = false, text?: string, isQuiet = false) => {
      if (this.finish !== finish) return;
      this.finish = null;
      clearTimeout(timer);
      stop();
      window.removeEventListener("blur", cancel);
      document.removeEventListener("visibilitychange", visibility);
      document.removeEventListener("focusin", focus, true);
      area.removeEventListener("blur", blur, true);
      if (cancelled && input) this.ignoreLate(area, true);
      resolve(text ?? null);
      if (cancelled && !isQuiet) pushToast(pasteCancelled());
    };
    const cancel = () => finish(true);
    const visibility = () => {
      if (document.hidden) cancel();
    };
    const focus = (event: FocusEvent) => {
      if (!area.contains(event.target as Node)) cancel();
    };
    const blur = (event: FocusEvent) => {
      if (!event.relatedTarget || !area.contains(event.relatedTarget as Node)) cancel();
    };
    const read = async () => {
      timer = setTimeout(cancel, READ_LIMIT_MS);
      let text: string;
      try {
        text = await navigator.clipboard.readText();
      } catch {
        if (this.finish !== finish) return;
        if (input) {
          if (this.hadGesture) return this.giveWay();
          // Where reading is refused, the browser's own event is the only way to paste,
          // and it can be late. Keys typed by then are dropped, whatever comes.
          this.isRefused = true;
          clearTimeout(timer);
          timer = setTimeout(cancel, LATE_PASTE_MS);
          return;
        }
        finish();
        pushToast({
          title: i18n.t("thread:terminal.pasteFailed"),
          description: i18n.t("thread:terminal.pasteFailedHint"),
          variant: "error",
        });
        return;
      }
      if (this.finish !== finish) return;
      if (
        document.hidden ||
        area.isConnected === false ||
        (input && document.activeElement && document.activeElement !== input)
      ) {
        return cancel();
      }
      if (input && text) this.ignoreLate(area, false);
      finish(false, text);
    };
    this.finish = finish;
    window.addEventListener("blur", cancel);
    document.addEventListener("visibilitychange", visibility);
    document.addEventListener("focusin", focus, true);
    area.addEventListener("blur", blur, true);
    if (input) timer = setTimeout(read, PASTE_EVENT_WAIT_MS);
    else void read();
  }
}
