/**
 * A conversation in a desktop window of its own.
 *
 * The shell opens it (`conversation_windows.rs`) on this same bundle, with
 * the conversation named in the boot address, and labels the window
 * `conversation-…`. The label is what makes a page a conversation window: the
 * shell writes it, so no link can claim it.
 *
 * Such a page is a second view of the same computers. It leaves to the main
 * window whatever the app must do once: notifications, deep links, window
 * capture, updates and answering agents that ask for the app.
 */
import { tauriInternals } from "./tauri";

const LABEL_PREFIX = "conversation-";
/** The boot parameter that names the conversation, scoped to its computer. */
const PARAM = "conversation";

type ShellMetadata = {
  metadata?: { currentWebview?: { label?: unknown } };
};

/** This window's label when it shows one conversation, else null. */
export function conversationWindowLabel(): string | null {
  if (typeof window === "undefined") return null;
  const shell = (window as unknown as { __TAURI_INTERNALS__?: ShellMetadata }).__TAURI_INTERNALS__;
  const label = shell?.metadata?.currentWebview?.label;
  return typeof label === "string" && label.startsWith(LABEL_PREFIX) ? label : null;
}

/** Whether this page is a window that shows one conversation. */
export function isConversationWindow(): boolean {
  return conversationWindowLabel() !== null;
}

/** The conversation this window was opened for (`thread@@machine`), or null. */
export function windowConversation(): string | null {
  if (!isConversationWindow()) return null;
  return new URLSearchParams(window.location.search).get(PARAM) || null;
}

/** Whether this app can open another window: the desktop shell only. */
export function canOpenConversationWindow(): boolean {
  return (
    tauriInternals() !== null && !/Android|iPhone|iPad|iPod/i.test(window.navigator.userAgent)
  );
}

/**
 * Opens a conversation in its own window, or brings that window forward.
 * `thread` names its computer too (`stableThreadId`). Rejects when the shell
 * could not open it.
 */
export async function openConversationWindow(thread: string, title: string): Promise<void> {
  const shell = tauriInternals();
  // i18n-ignore-next-line: a caller's bug, not a state; the menu item is hidden without a shell
  if (!shell) throw new Error("No desktop shell");
  await shell.invoke("conversation_window_open", { thread, title });
}

/** Names this conversation window after its thread; nothing elsewhere. */
export function nameConversationWindow(title: string): void {
  if (!isConversationWindow()) return;
  void tauriInternals()
    ?.invoke("conversation_window_title", { title })
    .catch(() => undefined);
}
