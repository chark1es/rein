import { i18n } from "@/lib/i18n";
import { dismissToast, pushToast, type ToastId } from "@/lib/toast";

/** Some webviews send no paste event for the platform's second paste chord. */
const PASTE_EVENT_WAIT_MS = 150;
// A permission prompt can stay open indefinitely.
const READ_LIMIT_MS = 10_000;
// Some native menus deliver only a paste event, without any preceding
// gesture in the webview. Never suppress an unmarked event indefinitely.
const LATE_PASTE_MS = 1500;
/** Long enough to read the notice and press its button. */
const OFFER_MS = 8000;

/** Says that a paste was cancelled, and that what was typed behind it went with it. */
export const pasteCancelled = () => ({
  title: i18n.t("thread:terminal.pasteCancelled"),
  description: i18n.t("thread:terminal.pasteCancelledHint"),
});

/** A clipboard read belongs to one gesture in one terminal, including its phone key row. */
export class TerminalClipboard {
  private finish: ((cancelled: boolean, text?: string) => void) | null = null;
  /** Ends the wait for an event of a gesture that is over with. */
  private late: (() => void) | null = null;
  /** That gesture was cancelled, so nothing of it was pasted. */
  private lateCancelled = false;
  private offer: ToastId | null = null;

  constructor(
    private readonly paste: (text: string) => void,
    private readonly reserve?: () => (text: string | null) => void,
  ) {}

  cancel(): void {
    this.finish?.(true);
  }

  /** Intercept the textarea and the xterm root before either can send
   * unfiltered clipboard bytes. This covers context menus and middle click. */
  bind(surface: HTMLElement): () => void {
    const native = (event: ClipboardEvent) => {
      event.preventDefault();
      event.stopImmediatePropagation();
      const text = event.clipboardData?.getData("text/plain") ?? "";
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
    surface.addEventListener("paste", native, true);
    surface.addEventListener("dragover", drag, true);
    surface.addEventListener("drop", drag, true);
    return () => {
      surface.removeEventListener("paste", native, true);
      surface.removeEventListener("dragover", drag, true);
      surface.removeEventListener("drop", drag, true);
      this.late?.();
      if (this.offer !== null) dismissToast(this.offer);
    };
  }

  /**
   * A paste event does not say what it came from: the late one of the cancelled
   * gesture and a new paste from a menu look the same. Pasted unasked it could run a
   * command that somebody called off, so it is one press away instead.
   */
  private offerLate(text: string): void {
    this.offer = pushToast({
      title: i18n.t("thread:terminal.pasteHeld"),
      description: i18n.t("thread:terminal.pasteHeldHint"),
      ttlMs: OFFER_MS,
      action: { label: i18n.t("thread:terminal.pasteNow"), onClick: () => this.paste(text) },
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
      window.removeEventListener("pointerdown", end, true);
      window.removeEventListener("contextmenu", end, true);
      document.removeEventListener("pointerleave", end);
      area.removeEventListener("beforeinput", command, true);
    };
    const command = (event: InputEvent) => {
      if (event.inputType === "insertFromPaste") end();
    };
    const timer = setTimeout(end, LATE_PASTE_MS);
    this.late = end;
    this.lateCancelled = wasCancelled;
    window.addEventListener("pointerdown", end, true);
    window.addEventListener("contextmenu", end, true);
    document.addEventListener("pointerleave", end);
    area.addEventListener("beforeinput", command, true);
  }

  /** A keyboard paste gives the browser first chance. The key row reads immediately. */
  start(area: HTMLElement, input?: HTMLTextAreaElement): void {
    this.cancel();
    this.late?.();
    if (document.hidden) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const resolve = this.reserve?.() ?? ((text: string | null) => text && this.paste(text));
    const finish = (cancelled = false, text?: string) => {
      if (this.finish !== finish) return;
      this.finish = null;
      clearTimeout(timer);
      window.removeEventListener("blur", cancel);
      document.removeEventListener("visibilitychange", visibility);
      document.removeEventListener("focusin", focus, true);
      area.removeEventListener("blur", blur, true);
      if (cancelled && input) this.ignoreLate(area, true);
      resolve(text ?? null);
      if (cancelled) pushToast(pasteCancelled());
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
          // Where reading is refused, the browser's own event is the only way to paste,
          // and it can be late. The gesture, with the keys behind it, waits for it.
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
