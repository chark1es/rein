import { i18n } from "@/lib/i18n";
import { pushToast } from "@/lib/toast";

/** Some webviews send no paste event for the platform's second paste chord. */
const PASTE_EVENT_WAIT_MS = 150;

/** A clipboard read belongs to one gesture in one terminal, including its phone key row. */
export class TerminalClipboard {
  private finish: ((cancelled: boolean) => void) | null = null;

  constructor(private readonly paste: (text: string) => void) {}

  cancel(): void {
    this.finish?.(true);
  }

  /** A keyboard paste gives the browser first chance. The key row reads immediately. */
  start(area: HTMLElement, input?: HTMLTextAreaElement): void {
    this.cancel();
    if (document.hidden) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let sent: string | null = null;
    const finish = (cancelled = false) => {
      if (this.finish !== finish) return;
      this.finish = null;
      clearTimeout(timer);
      area.removeEventListener("paste", native, true);
      window.removeEventListener("keydown", nextGesture, true);
      window.removeEventListener("pointerdown", nextGesture, true);
      window.removeEventListener("contextmenu", nextGesture, true);
      window.removeEventListener("blur", cancel);
      document.removeEventListener("visibilitychange", visibility);
      document.removeEventListener("focusin", focus, true);
      area.removeEventListener("blur", blur, true);
      if (cancelled && sent === null) {
        pushToast({ title: i18n.t("thread:terminal.pasteCancelled") });
      }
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
    // Some webviews deliver the native paste after keyup, even after
    // the asynchronous fallback has finished. Only a new gesture is a
    // reason to accept another identical paste.
    const nextGesture = () => {
      if (sent !== null) finish();
    };
    const native = (event: ClipboardEvent) => {
      if (this.finish !== finish) return;
      // xterm owns the native paste unless the fallback already sent this gesture.
      const text = event.clipboardData?.getData("text/plain");
      if (sent !== null && text?.replaceAll("\r\n", "\n") === sent.replaceAll("\r\n", "\n")) {
        event.preventDefault();
        event.stopImmediatePropagation();
      }
      finish();
    };
    const read = async () => {
      let text: string;
      try {
        text = await navigator.clipboard.readText();
      } catch {
        if (this.finish !== finish) return;
        finish();
        if (!input) {
          pushToast({
            title: i18n.t("thread:terminal.pasteFailed"),
            description: i18n.t("thread:terminal.pasteFailedHint"),
            variant: "error",
          });
        }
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
      sent = text;
      if (!input || !text) finish();
      if (text) this.paste(text);
    };
    this.finish = finish;
    window.addEventListener("blur", cancel);
    document.addEventListener("visibilitychange", visibility);
    document.addEventListener("focusin", focus, true);
    area.addEventListener("blur", blur, true);
    if (input) {
      area.addEventListener("paste", native, true);
      window.addEventListener("keydown", nextGesture, true);
      window.addEventListener("pointerdown", nextGesture, true);
      window.addEventListener("contextmenu", nextGesture, true);
      timer = setTimeout(read, PASTE_EVENT_WAIT_MS);
    } else void read();
  }
}
