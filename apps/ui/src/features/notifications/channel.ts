/**
 * The OS notification channel under the view.
 *
 * Three shells, three honest answers:
 *
 * - desktop: `tauri-plugin-notification`, whose `notify` command shows the
 *   notification and whose Rust `on_action` handler forwards a click back as
 *   `rein://notification-click`; its permission answer is a hard-coded
 *   "granted" on desktop, so this reports `unknown` instead of claiming a
 *   state it cannot see;
 * - browser: the Web Notification API, with `onclick` focusing the tab and
 *   opening the thread;
 * - mobile: not wired yet, so there is no channel and Settings does not offer
 *   switches that would do nothing.
 */

import { useSyncExternalStore } from "react";

import type { ThreadId } from "@/gen";
import { secretShell } from "@/lib/platform/secrets";
import { listenOnShell, tauriInternals } from "@/lib/platform/tauri";

/**
 * What this shell can honestly say about the OS permission.
 *
 * `unknown` is the desktop app: the pinned Tauri notification plugin always
 * answers "granted" there, so the view cannot tell a blocked notification
 * from a working one and should not claim either.
 */
export type NotificationPermissionState = "granted" | "denied" | "default" | "unknown";

export type NotificationMessage = {
  /** A stable positive id for the desktop plugin. */
  id: number;
  /** Coalescing key; also the browser tag. */
  key: string;
  title: string;
  body: string;
  threadId: ThreadId | null;
};

export type NotificationChannel = {
  readonly kind: "browser" | "desktop";
  permission(): Promise<NotificationPermissionState>;
  requestPermission(): Promise<NotificationPermissionState>;
  show(message: NotificationMessage): void;
  /** Takes a shown message away again, where the shell can. */
  dismiss?(key: string): void;
  onClick(listener: (threadId: ThreadId | null) => void): () => void;
};

/**
 * A deterministic 31-bit id, so a repeat for the same key replaces the old one.
 *
 * On macOS and Windows the desktop plugin replaces the notification with the
 * same id. On Linux and the BSDs it does not: the plugin builds
 * `notify_rust::Notification::new()` without `id(...)`, so the freedesktop
 * server always receives `replaces_id = 0` and a repeat stacks below the old
 * one. Coalescing still keeps same-key repeats to one message per quiet
 * period; only the OS-side replacement differs by platform.
 */
export function notificationId(key: string): number {
  let hash = 2166136261;
  for (let index = 0; index < key.length; index += 1) {
    hash ^= key.charCodeAt(index);
    hash = Math.imul(hash, 16777619);
  }
  return (hash >>> 1) & 0x7fffffff;
}

function normalizePermission(value: unknown): NotificationPermissionState {
  if (value === "granted") return "granted";
  if (value === "denied") return "denied";
  if (
    value === "default" ||
    value === "prompt" ||
    value === "prompt-with-rationale" ||
    value === "promptWithRationale"
  ) {
    return "default";
  }
  return value === null ? "default" : "denied";
}

/**
 * Whether this page's notification delivery has stopped working.
 *
 * The browser `Notification` constructor can throw even when the OS permission
 * still reads `granted` (the permission was revoked between the check and the
 * call, or the context forbids notifications). That is a property of the page,
 * not of the OS permission: one fact for the whole page, shared by Settings
 * and the notifier, so Settings can say delivery stopped here without also
 * claiming the OS blocked it. A reload starts over.
 */
let pageUnavailable = false;
const pageUnavailableListeners = new Set<() => void>();

function markPageUnavailable(): void {
  if (pageUnavailable) return;
  pageUnavailable = true;
  for (const listener of pageUnavailableListeners) listener();
}

/** Whether the browser channel stopped delivering on this page. */
export function browserNotificationsUnavailable(): boolean {
  return pageUnavailable;
}

/** Subscribes to the page's delivery state; returns the unsubscribe. */
export function onBrowserNotificationsUnavailable(listener: () => void): () => void {
  pageUnavailableListeners.add(listener);
  return () => pageUnavailableListeners.delete(listener);
}

/** Re-renders a view when delivery on this page stops working. */
export function useBrowserNotificationsUnavailable(): boolean {
  return useSyncExternalStore(
    onBrowserNotificationsUnavailable,
    browserNotificationsUnavailable,
    browserNotificationsUnavailable,
  );
}

/** Resets the shared page state between tests. */
export function resetBrowserNotificationsForTests(): void {
  pageUnavailable = false;
  pageUnavailableListeners.clear();
}

function browserChannel(): NotificationChannel | null {
  if (typeof window === "undefined" || !("Notification" in window)) return null;
  const listeners = new Set<(threadId: ThreadId | null) => void>();
  const shown = new Map<string, Notification>();

  const emit = (threadId: ThreadId | null) => {
    for (const listener of listeners) listener(threadId);
  };

  return {
    kind: "browser",
    // The OS permission is what it is, even after the constructor started
    // throwing: the page-level failure is reported separately.
    permission: async () => normalizePermission(Notification.permission),
    requestPermission: async () => normalizePermission(await Notification.requestPermission()),
    show: (message) => {
      if (pageUnavailable) return;
      try {
        shown.get(message.key)?.close();
        const notification = new Notification(message.title, {
          body: message.body,
          tag: message.key,
        });
        shown.set(message.key, notification);
        notification.onclick = () => {
          notification.close();
          shown.delete(message.key);
          window.focus();
          emit(message.threadId);
        };
        notification.onclose = () => {
          if (shown.get(message.key) === notification) shown.delete(message.key);
        };
      } catch (error) {
        // Some browsers throw when permission was revoked between the check
        // and the constructor, or when the context forbids notifications
        // outright. Say it once, then degrade quietly: every later message
        // would hit the same wall. Settings reads the same fact.
        markPageUnavailable();
        console.warn("rein: the browser notification channel is unavailable.", error);
      }
    },
    dismiss: (key) => {
      shown.get(key)?.close();
      shown.delete(key);
    },
    onClick: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

type ShellAction = {
  actionId?: string;
  notification?: { extra?: Record<string, unknown> | null } | null;
};

function desktopChannel(): NotificationChannel | null {
  const shell = tauriInternals();
  if (!shell) return null;
  const listeners = new Set<(threadId: ThreadId | null) => void>();
  let listening: Promise<() => void> | null = null;

  const ensureListener = (): void => {
    listening ??= listenOnShell<ShellAction>("rein://notification-click", (payload) => {
      // A click is `tap`; a dismiss is not a request to open anything.
      if (payload.actionId && payload.actionId !== "tap") return;
      const extra = payload.notification?.extra ?? null;
      const threadId =
        typeof extra?.threadId === "string" && extra.threadId.length > 0 ? extra.threadId : null;
      for (const listener of listeners) listener(threadId);
    }).catch(() => () => undefined);
  };

  return {
    kind: "desktop",
    // The pinned plugin's desktop `permission_state()` returns Granted
    // unconditionally, so asking it would only repeat a claim the shell cannot
    // verify. The OS still decides whether the notification appears; Settings
    // says nothing about a permission it cannot detect.
    permission: async () => "unknown",
    requestPermission: async () => "unknown",
    show: (message) => {
      ensureListener();
      void shell
        .invoke("plugin:notification|notify", {
          options: {
            id: message.id,
            title: message.title,
            body: message.body,
            extra: { threadId: message.threadId },
          },
        })
        .catch((error: unknown) => {
          // A shell without a notification host (or with the plugin missing)
          // must not take the page down, but the reason belongs in the log.
          console.warn("rein: the desktop notification shell rejected a message.", error);
        });
    },
    onClick: (listener) => {
      ensureListener();
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
        if (listeners.size === 0) {
          void listening?.then((unlisten) => {
            unlisten();
            listening = null;
          });
        }
      };
    },
  };
}

/** The channel for this shell, or `null` when notifications are unavailable. */
export function notificationChannel(): NotificationChannel | null {
  if (typeof window === "undefined") return null;
  const shell = secretShell();
  if (shell === "desktop") return desktopChannel();
  if (shell === "mobile") return null;
  return browserChannel();
}
