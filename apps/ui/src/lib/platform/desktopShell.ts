/**
 * The desktop shell's startup switches and its Quit, as the view sees them.
 *
 * "Open at login" is the autostart plugin's own OS registration. "Keep running
 * in tray" lives in the shell (`apps/desktop/src-tauri/src/settings.rs`)
 * because the window's close handler has to know it before the UI loads.
 * Closing the window never quits rein; quitting is `quit()`, the tray menu or
 * the macOS app menu. The browser and mobile builds have none of this, so the
 * bridge is `null` there.
 */

import { useCallback, useEffect, useState } from "react";
import { commandForBinding, eventKey, isApplePlatform } from "@/lib/keybindings";
import { secretShell } from "@/lib/platform/secrets";
import { listenOnShell, tauriInternals } from "@/lib/platform/tauri";

/**
 * Where closing the window puts it while rein keeps running: hidden to the
 * tray, hidden to the macOS Dock, or minimized to the taskbar or window list.
 */
export type CloseTarget = "tray" | "dock" | "taskbar";

export type ShellSettings = {
  keep_in_tray: boolean;
  /**
   * Whether the shell actually created its tray icon. Without one the tray
   * switch is not offered, and closing the window minimizes it instead.
   */
  tray_available: boolean;
  /** Where closing the window puts it now, as the shell decides it. */
  close_target: CloseTarget;
};

export type DesktopShellBridge = {
  autostartEnabled(): Promise<boolean>;
  setAutostart(enabled: boolean): Promise<void>;
  shellSettings(): Promise<ShellSettings>;
  setKeepInTray(enabled: boolean): Promise<ShellSettings>;
  /**
   * Quits rein: the shell stops the daemon it started, then exits. While
   * agents run it asks first ({@link useQuitQuestion}).
   */
  quit(): Promise<void>;
  /** Answers the shell's question about running agents (ADR-261). */
  answerQuit(answer: QuitAnswer): Promise<void>;
};

/**
 * What the view tells the shell about its question: that it is on screen (a
 * page that never says so cannot hold the quit), or the person's choice.
 */
export type QuitAnswer = "shown" | "keep" | "cancel" | "quit";

/** The desktop shell bridge, or `null` in the browser and on mobile. */
export function desktopShellBridge(): DesktopShellBridge | null {
  if (typeof window === "undefined" || secretShell() !== "desktop") return null;
  const shell = tauriInternals();
  if (!shell) return null;
  return {
    autostartEnabled: () => shell.invoke<boolean>("plugin:autostart|is_enabled"),
    setAutostart: async (enabled) => {
      await shell.invoke(`plugin:autostart|${enabled ? "enable" : "disable"}`);
    },
    shellSettings: () => shell.invoke<ShellSettings>("shell_settings"),
    setKeepInTray: (enabled) => shell.invoke<ShellSettings>("shell_set_keep_in_tray", { enabled }),
    quit: async () => {
      await shell.invoke("shell_quit");
    },
    answerQuit: async (answer) => {
      await shell.invoke("shell_quit_answer", { answer });
    },
  };
}

/** The quit shortcut's binding, shown in Settings beside the Quit button. */
export const QUIT_BINDING = "mod+q";

/**
 * Whether a key press is the desktop app's quit shortcut that the view must
 * carry itself: Ctrl+Q on Windows and Linux, which have no app menu. On macOS
 * the app menu's own Cmd+Q does it. A key the terminal already took (xterm
 * sends Ctrl+Q to the shell and cancels it) or a binding a person gave to a
 * command is left alone.
 */
export function isQuitShortcut(
  event: Pick<
    KeyboardEvent,
    "key" | "code" | "ctrlKey" | "metaKey" | "altKey" | "shiftKey" | "defaultPrevented" | "repeat"
  >,
  apple = isApplePlatform,
): boolean {
  if (apple || event.defaultPrevented || event.repeat) return false;
  if (!event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return false;
  if (eventKey(event) !== "q") return false;
  return commandForBinding(QUIT_BINDING) === null;
}

/** Quits on Ctrl+Q in the Windows and Linux desktop app; nothing elsewhere. */
export function useDesktopQuitShortcut(): void {
  useEffect(() => {
    const shell = desktopShellBridge();
    if (!shell || isApplePlatform) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (!isQuitShortcut(event)) return;
      event.preventDefault();
      void shell.quit();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);
}

/** The shell asks before a quit that would stop agents (`quit.rs`). */
const EVENT_QUIT_QUESTION = "rein://quit-question";

/**
 * The shell's open question before a quit: how many turns it would stop, or
 * null, and the way to answer it. Always null outside the desktop app.
 */
export function useQuitQuestion(): {
  turns: number | null;
  answer: (answer: QuitAnswer) => void;
} {
  const [turns, setTurns] = useState<number | null>(null);
  useEffect(() => {
    if (!desktopShellBridge()) return;
    let stopped = false;
    let unlisten: (() => void) | null = null;
    void listenOnShell<{ turns: number }>(EVENT_QUIT_QUESTION, (question) => {
      if (!stopped) setTurns(question.turns);
    })
      .then((stop) => {
        if (stopped) stop();
        else unlisten = stop;
      })
      // Without the event nothing asks, and the shell quits as it always did.
      .catch(() => undefined);
    return () => {
      stopped = true;
      unlisten?.();
    };
  }, []);
  const answer = useCallback((next: QuitAnswer) => {
    if (next !== "shown") setTurns(null);
    void desktopShellBridge()
      ?.answerQuit(next)
      .catch(() => undefined);
  }, []);
  return { turns, answer };
}
