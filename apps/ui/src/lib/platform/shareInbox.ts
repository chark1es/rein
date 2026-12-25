/**
 * What other Android apps shared into rein (ADR-270).
 *
 * The shell copies a share into a private inbox before the page hears of it
 * (`ShareIntake.kt`), so it outlives a killed app. The page takes it piece by
 * piece and says when a draft holds each one; only then does the inbox let go
 * of it. Only the Android shell has one: an iPhone needs a share extension
 * first (docs/mobile.md).
 */

import { deviceAlertsPlatform } from "./push";
import { tauriInternals } from "./tauri";

/** The shell finished copying a share in, or turned one away (`MainActivity.kt`). */
export const SHARE_RECEIVED_EVENT = "rein-share-received";

export type SharedFile = { key: number; name: string; mime: string; size: number };

export type Share = {
  id: string;
  text: string | null;
  files: SharedFile[];
  /** How many of the offered items the shell refused. */
  leftOut: number;
};

export type ShareInboxBridge = {
  /** The shares not yet in a draft, oldest first, and how many were turned away whole. */
  pending: () => Promise<{ shares: Share[]; refused: number }>;
  /** One shared file, read whole. Rejects when it cannot be. */
  read: (share: Share, file: SharedFile) => Promise<File>;
  /** A draft holds the words, and what was left out has been said. */
  wordsDone: (share: Share) => Promise<void>;
  /** A tray holds the file. */
  fileDone: (share: Share, file: SharedFile) => Promise<void>;
  /** The person does not want it. */
  discard: (share: Share) => Promise<void>;
};

/** The Android shell's inbox, or null anywhere else. */
export function shareInboxBridge(): ShareInboxBridge | null {
  const shell = tauriInternals();
  if (!shell || deviceAlertsPlatform() !== "android") return null;
  return {
    pending: () => shell.invoke("shared_pending"),
    read: async (share, file) => {
      const parts: Uint8Array<ArrayBuffer>[] = [];
      let offset = 0;
      while (offset < file.size) {
        const chunk = await shell.invoke<{ data: string }>("shared_read", {
          id: share.id,
          file: file.key,
          offset,
        });
        const part = Uint8Array.from(atob(chunk.data), (character) => character.charCodeAt(0));
        // i18n-ignore-next-line: caught by the flow, which counts the file as not added
        if (part.byteLength === 0) throw new Error("the shared file ended early");
        parts.push(part);
        offset += part.byteLength;
      }
      return new File(parts, file.name, { type: file.mime });
    },
    wordsDone: (share) => shell.invoke("shared_done", { id: share.id, file: null }),
    fileDone: (share, file) => shell.invoke("shared_done", { id: share.id, file: file.key }),
    discard: (share) => shell.invoke("shared_discard", { id: share.id }),
  };
}
