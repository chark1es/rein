import { type RefObject, useCallback, useEffect, useRef, useState } from "react";

import type { Attachment } from "@/gen";
import {
  installDraftFlushHandlers,
  onThreadDraftDiscarded,
  onThreadDraftMoved,
} from "@/lib/drafts";
import { formatNumber, i18n } from "@/lib/i18n";
import { getClient } from "@/lib/store/appStore";

import { MAX_ATTACHMENTS, pastedTextName, TEXT_ATTACHMENT_THRESHOLD } from "./chunker";
import { blobExists } from "./download";
import {
  base64ToBytes,
  bytesToBase64,
  createAttachmentStore,
  isPersistentTrayKey,
  MAX_STORED_FILE_BYTES,
  readBrowserStorage,
  type StoredAttachment,
  threadTrayKey,
} from "./persistence";
import { pickWithDesktop } from "./picker";
import {
  AttachmentUploader,
  toAttachment,
  type UploadFailure,
  type UploadSnapshot,
  validateFile,
} from "./upload";

type DraftTask = {
  key: string;
  file: File;
  uploader: AttachmentUploader;
  previewUrl: string | null;
  invalid: UploadFailure | null;
  /**
   * An attachment already committed on the daemon (a rewind returned it, or
   * a reload restored it): it has no upload to run and is sent by id exactly
   * like an uploaded one.
   */
  restored?: Attachment;
  /**
   * The file's bytes as base64 while it is small enough to store, so a reload
   * during the upload can finish it. Undefined while they are being read;
   * null when the file is too large to keep.
   */
  data?: string | null;
  /**
   * When the daemon last confirmed it holds this committed file: null for a
   * reference a reload restored, which must be checked before it is sent.
   * The daemon sweeps unsent uploads after a grace window, so a check that
   * is old is made again (see `needsCheck`).
   */
  checkedAt?: number | null;
  /** A check in flight; the tray cannot be sent until it answers. */
  checking?: Promise<void> | null;
  /** Whether the daemon made a thumbnail; false skips asking for one. */
  thumbnail?: boolean;
};

export type AttachmentDraft = DraftTask & {
  snapshot: UploadSnapshot;
  failure: UploadFailure | null;
};

export type AttachmentDrafts = {
  tasks: AttachmentDraft[];
  attachments: Attachment[];
  uploading: boolean;
  failed: boolean;
  blockedReason: string | null;
  inputRef: RefObject<HTMLInputElement | null>;
  addFiles: (files: Iterable<File>) => void;
  addPastedText: (text: string) => boolean;
  openPicker: () => void;
  onInputChange: (files: FileList | null) => void;
  remove: (key: string) => void;
  retry: (key: string) => void;
  clear: () => void;
  /**
   * What Send or Start may submit now, captured and confirmed: every
   * committed file in the tray, each checked with the daemon first when it
   * has not vouched for it lately. Null when the tray cannot be sent (an
   * upload still running, a failure, or a file the check found gone).
   */
  prepareSubmit: () => Promise<Attachment[] | null>;
  /**
   * Removes the submitted files (by id) from this tray, wherever the composer
   * is now: a send that finished after the pane moved to another thread
   * still takes what it sent out of the tray it was sent from, and files
   * added while it waited stay.
   */
  discard: (ids: readonly string[]) => void;
  /** Puts already-committed attachments back in the tray, without re-uploading. */
  restore: (attachments: Attachment[]) => void;
};

/**
 * Trays by key. In memory they survive navigation and reconnects with their
 * uploads still running; storage carries them across a reload (ADR-072).
 */
const draftsByThread = new Map<string, DraftTask[]>();
/** Keys this session already read from storage; memory is the truth after that. */
const hydrated = new Set<string>();
let taskCounter = 0;
/** Mounted trays, told when a tray changes from outside (a clear, a move, a check). */
const trayListeners = new Set<() => void>();

const store = createAttachmentStore(readBrowserStorage());
const PERSIST_DELAY_MS = 250;
/**
 * A committed file not confirmed for this long is checked again before it can
 * be sent. Far below the daemon's sweep window (24 hours by default), so a
 * draft left open, or reopened, never offers a blob the daemon has dropped.
 */
export const RECHECK_AFTER_MS = 10 * 60 * 1000;
const persistTimers = new Map<string, ReturnType<typeof setTimeout>>();

function notifyTrays(): void {
  for (const listener of [...trayListeners]) listener();
}

function trayOf(task: DraftTask): string | null {
  for (const [key, tasks] of draftsByThread) if (tasks.includes(task)) return key;
  return null;
}

/** What one task leaves in storage, or null when it cannot outlive the page. */
function storedItem(task: DraftTask): StoredAttachment | null {
  if (task.invalid) return null;
  if (task.restored) {
    const { id, name, mime, size } = task.restored;
    const thumbnail = task.thumbnail === undefined ? {} : { thumbnail: task.thumbnail };
    return { name, mime, size, blob: { id, name, mime, size, ...thumbnail } };
  }
  const snapshot = task.uploader.getSnapshot();
  if (snapshot.phase === "cancelled") return null;
  const base = { name: task.file.name, mime: task.uploader.mime, size: task.file.size };
  if (snapshot.phase === "done" && snapshot.blob) {
    const { id, name, mime, size, has_thumbnail } = snapshot.blob;
    return { ...base, blob: { id, name, mime, size, thumbnail: has_thumbnail } };
  }
  return task.data ? { ...base, data: task.data } : null;
}

function persistNow(key: string): void {
  const timer = persistTimers.get(key);
  if (timer !== undefined) clearTimeout(timer);
  persistTimers.delete(key);
  if (!isPersistentTrayKey(key)) return;
  const items: StoredAttachment[] = [];
  for (const task of draftsByThread.get(key) ?? []) {
    const item = storedItem(task);
    if (item) items.push(item);
  }
  store.write(key, items);
}

/**
 * Writes a tray soon. An emptied tray is removed at once, so a reload right
 * after a send cannot bring back what was sent.
 */
function schedulePersist(key: string | null): void {
  if (key === null) return;
  if ((draftsByThread.get(key) ?? []).length === 0) {
    persistNow(key);
    return;
  }
  const timer = persistTimers.get(key);
  if (timer !== undefined) clearTimeout(timer);
  persistTimers.set(
    key,
    setTimeout(() => persistNow(key), PERSIST_DELAY_MS),
  );
}

function flushPersist(): void {
  for (const key of [...persistTimers.keys()]) persistNow(key);
}

/** Stores the task's tray again whenever its upload settles. */
function watchUpload(task: DraftTask): void {
  let phase = task.uploader.getSnapshot().phase;
  task.uploader.subscribe(() => {
    const next = task.uploader.getSnapshot().phase;
    if (next === phase) return;
    phase = next;
    // The commit is the daemon's own word that it holds the file now.
    if (next === "done") task.checkedAt = Date.now();
    if (next === "done" || next === "failed" || next === "cancelled") {
      schedulePersist(trayOf(task));
    }
  });
}

/** Reads a small file's bytes for storage; a large one is never kept. */
function keepBytes(task: DraftTask): void {
  if (task.data !== undefined) return;
  if (task.invalid || task.file.size > MAX_STORED_FILE_BYTES) {
    task.data = null;
    return;
  }
  task.file
    .arrayBuffer()
    .then((buffer) => {
      task.data = bytesToBase64(new Uint8Array(buffer));
      schedulePersist(trayOf(task));
    })
    .catch(() => {
      task.data = null;
    });
}

function uploadTask(file: File, data?: string): DraftTask {
  taskCounter += 1;
  const task: DraftTask = {
    key: `att-${taskCounter}`,
    file,
    uploader: new AttachmentUploader(getClient(), file),
    previewUrl: file.type.startsWith("image/") ? URL.createObjectURL(file) : null,
    invalid: validateFile(file),
    ...(data !== undefined ? { data } : {}),
  };
  watchUpload(task);
  return task;
}

/**
 * A committed file with no upload to run. `checkedAt` is when the daemon last
 * vouched for it: now for a rewind (the thread holds the file), null for a
 * reference read back from storage.
 */
function restoredTask(
  attachment: Attachment,
  checkedAt: number | null,
  thumbnail?: boolean,
): DraftTask {
  taskCounter += 1;
  const file = new File([], attachment.name, { type: attachment.mime });
  return {
    key: `restored-${taskCounter}`,
    file,
    uploader: new AttachmentUploader(getClient(), file),
    previewUrl: null,
    invalid: null,
    restored: attachment,
    checkedAt,
    ...(thumbnail === undefined ? {} : { thumbnail }),
  };
}

/** The daemon id of a committed task, or null while it is not committed. */
function committedId(task: DraftTask): string | null {
  if (task.restored) return task.restored.id;
  const snapshot = task.uploader.getSnapshot();
  return snapshot.phase === "done" && snapshot.blob ? snapshot.blob.id : null;
}

/**
 * Whether a committed file must be confirmed before it is sent: it was never
 * checked (a reload brought it back), or not for `RECHECK_AFTER_MS`.
 */
function needsCheck(task: DraftTask, now: number): boolean {
  if (task.invalid || committedId(task) === null) return false;
  const checkedAt = task.checkedAt ?? null;
  return checkedAt === null || now - checkedAt > RECHECK_AFTER_MS;
}

/**
 * Asks the daemon whether it still holds a committed file. A file it swept
 * turns into a "not attached" chip; a check that cannot get an answer
 * (a timeout) lets the send go ahead, since the daemon refuses a missing
 * file then with its own message.
 */
function check(task: DraftTask): Promise<void> {
  const id = committedId(task);
  if (id === null) return Promise.resolve();
  if (task.checking) return task.checking;
  const name = task.restored?.name ?? task.file.name;
  task.checking = blobExists(getClient(), id)
    .then((exists) => {
      task.checkedAt = Date.now();
      if (exists) return;
      task.invalid = {
        kind: "error",
        message: i18n.t("composer:attachments.errors.gone", { name }),
        hint: i18n.t("composer:attachments.errors.goneHint"),
      };
      schedulePersist(trayOf(task));
    })
    .catch(() => {
      task.checkedAt = Date.now();
    })
    .finally(() => {
      task.checking = null;
      notifyTrays();
    });
  return task.checking;
}

/** The attachment a committed task sends. */
function attachmentOf(task: DraftTask): Attachment | null {
  if (task.restored) return task.restored;
  const snapshot = task.uploader.getSnapshot();
  return snapshot.phase === "done" && snapshot.blob ? toAttachment(snapshot.blob) : null;
}

/**
 * Captures what a tray would send right now and confirms it with the daemon
 * (awaited), so an idle composer that crossed the recheck window, which
 * renders nothing, still never submits a file the daemon has swept.
 */
async function prepareSubmission(key: string): Promise<Attachment[] | null> {
  const tasks = draftsByThread.get(key) ?? [];
  const captured: DraftTask[] = [];
  for (const task of tasks) {
    if (task.invalid) return null;
    if (committedId(task) !== null) {
      captured.push(task);
      continue;
    }
    // Uploading or failed: the tray is not ready. A removed one is gone.
    if (task.uploader.getSnapshot().phase !== "cancelled") return null;
  }
  const now = Date.now();
  await Promise.all(
    captured.filter((task) => task.checking || needsCheck(task, now)).map((task) => check(task)),
  );
  const attachments: Attachment[] = [];
  for (const task of captured) {
    const attachment = task.invalid ? null : attachmentOf(task);
    if (!attachment) return null;
    attachments.push(attachment);
  }
  return attachments;
}

/**
 * Removes the submitted files from one tray, by id, mounted or not and in
 * memory or only in storage (a saved start sent again after a reload).
 * Anything else in the tray, such as a file added while the send waited,
 * stays.
 */
export function discardAttachmentDrafts(key: string, ids: readonly string[]): void {
  if (ids.length === 0) return;
  hydrate(key);
  const sent = new Set(ids);
  const tasks = draftsByThread.get(key) ?? [];
  const kept: DraftTask[] = [];
  for (const task of tasks) {
    const id = committedId(task);
    if (id !== null && sent.has(id)) {
      if (task.previewUrl) URL.revokeObjectURL(task.previewUrl);
      continue;
    }
    kept.push(task);
  }
  if (kept.length === tasks.length) return;
  draftsByThread.set(key, kept);
  persistNow(key);
  notifyTrays();
}

/**
 * Loads a tray this session has not seen from storage. A committed file comes
 * back as a reference (checked against the daemon before it is trusted); one
 * that was still uploading comes back with its bytes and uploads again. The
 * daemon addresses blobs by content, so that upload never makes a duplicate.
 */
function hydrate(key: string): void {
  if (hydrated.has(key)) return;
  hydrated.add(key);
  if (draftsByThread.has(key) || !isPersistentTrayKey(key)) return;
  const stored = store.read(key);
  if (!stored) return;
  const tasks: DraftTask[] = [];
  for (const item of stored.items) {
    if (item.blob) {
      const { thumbnail, ...blob } = item.blob;
      tasks.push(restoredTask({ ...blob, local_path: "" }, null, thumbnail));
      continue;
    }
    if (!item.data) continue;
    const bytes = base64ToBytes(item.data);
    if (!bytes || bytes.byteLength !== item.size) continue;
    const buffer = new ArrayBuffer(bytes.byteLength);
    new Uint8Array(buffer).set(bytes);
    tasks.push(uploadTask(new File([buffer], item.name, { type: item.mime }), item.data));
  }
  if (tasks.length > 0) draftsByThread.set(key, tasks);
}

onThreadDraftMoved((host, fromThreadId, toThreadId) => {
  const from = threadTrayKey(host, fromThreadId);
  const to = threadTrayKey(host, toThreadId);
  const moving = draftsByThread.get(from);
  draftsByThread.delete(from);
  if (!moving || moving.length === 0) return;
  hydrate(to);
  draftsByThread.set(to, [...(draftsByThread.get(to) ?? []), ...moving]);
  persistNow(to);
  notifyTrays();
});

if (typeof window !== "undefined") {
  installDraftFlushHandlers(
    window,
    () => typeof document !== "undefined" && document.visibilityState === "hidden",
    flushPersist,
  );
}

// A thread that will never exist (a start that failed) takes its tray with
// it: its uploads stop, and nothing is left under its temporary id.
onThreadDraftDiscarded((host, threadId) => {
  const tray = threadTrayKey(host, threadId);
  clearAttachmentDrafts((key) => key === tray);
});

/**
 * Empties every tray whose key `match` accepts, mounted or not, stored or
 * only in memory: the tray of a start that failed, or one emptied on purpose.
 */
export function clearAttachmentDrafts(match: (key: string) => boolean): void {
  let changed = false;
  for (const [key, tasks] of draftsByThread) {
    if (!match(key)) continue;
    for (const task of tasks) {
      task.uploader.cancel();
      if (task.previewUrl) URL.revokeObjectURL(task.previewUrl);
    }
    draftsByThread.delete(key);
    changed = true;
  }
  for (const key of store.trayKeys()) {
    if (!match(key)) continue;
    const timer = persistTimers.get(key);
    if (timer !== undefined) clearTimeout(timer);
    persistTimers.delete(key);
    store.remove(key);
    hydrated.add(key);
  }
  if (changed) notifyTrays();
}

function isActive(snapshot: UploadSnapshot): boolean {
  return (
    snapshot.phase === "queued" ||
    snapshot.phase === "hashing" ||
    snapshot.phase === "uploading" ||
    snapshot.phase === "committing"
  );
}

/**
 * Attachment tray state for one composer.
 *
 * `enabled` mirrors the composer's writable state: when the host is offline
 * the tray refuses files with the same reason the textarea shows, instead of
 * letting an upload fail later.
 */
export function useAttachmentDrafts(
  threadId: string,
  options: { enabled: boolean; disabledReason: string | null },
): AttachmentDrafts {
  const [, setRevision] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);
  hydrate(threadId);
  const tasks = draftsByThread.get(threadId) ?? [];
  const refresh = useCallback(() => setRevision((value) => value + 1), []);
  useEffect(() => {
    trayListeners.add(refresh);
    return () => {
      trayListeners.delete(refresh);
    };
  }, [refresh]);
  // A native picker can answer after its tray is gone (the draft closed, or
  // moved to another host or project): its files then belong nowhere.
  const liveKey = useRef<string | null>(threadId);
  liveKey.current = threadId;
  useEffect(
    () => () => {
      liveKey.current = null;
    },
    [],
  );

  const setTasks = useCallback(
    (next: DraftTask[] | ((current: DraftTask[]) => DraftTask[])) => {
      const current = draftsByThread.get(threadId) ?? [];
      draftsByThread.set(threadId, typeof next === "function" ? next(current) : next);
      schedulePersist(threadId);
      refresh();
    },
    [threadId, refresh],
  );

  // Snapshots live on the uploader; a subscription turns them into renders.
  useEffect(() => {
    const offs = tasks.map((task) => task.uploader.subscribe(refresh));
    return () => {
      for (const off of offs) off();
    };
    // `tasks` is the per-thread array identity; snapshot changes call refresh.
  }, [tasks, refresh]);

  // Once the host can take it, a tray resumes: an upload a reload
  // interrupted starts again, and every committed file that has not been
  // confirmed lately is checked before it can be sent (a reference a reload
  // restored, or a draft reopened after the daemon's sweep window). This runs
  // after every render: whether a check is due is decided at render time, and
  // the render that blocks Send for it must also start it.
  useEffect(() => {
    if (!options.enabled) return;
    const now = Date.now();
    for (const task of draftsByThread.get(threadId) ?? []) {
      if (needsCheck(task, now)) {
        check(task);
        continue;
      }
      if (task.restored || task.invalid) continue;
      if (task.uploader.getSnapshot().phase === "queued") void task.uploader.start();
    }
  });

  const addFiles = useCallback(
    (files: Iterable<File>) => {
      if (!options.enabled) {
        return;
      }
      const additions: DraftTask[] = [];
      for (const file of files) additions.push(uploadTask(file));
      if (additions.length === 0) return;

      setTasks((current) => {
        const room = Math.max(0, MAX_ATTACHMENTS - current.length);
        const accepted = additions.slice(0, room);
        for (const task of additions.slice(room)) {
          if (task.previewUrl) URL.revokeObjectURL(task.previewUrl);
        }
        for (const task of accepted) {
          if (task.invalid) continue;
          void task.uploader.start();
          keepBytes(task);
        }
        return [...current, ...accepted];
      });
    },
    [options.enabled, setTasks],
  );

  const addPastedText = useCallback(
    (text: string): boolean => {
      if (text.length <= TEXT_ATTACHMENT_THRESHOLD) return false;
      const file = new File([text], pastedTextName(), { type: "text/plain" });
      addFiles([file]);
      return true;
    },
    [addFiles],
  );

  const openPicker = useCallback(() => {
    if (!options.enabled) return;
    const pickedFor = threadId;
    void pickWithDesktop()
      .then((files) => {
        if (liveKey.current !== pickedFor) return;
        if (files === null) inputRef.current?.click();
        else if (files.length > 0) addFiles(files);
      })
      .catch(() => {
        // A native dialog failure should not strand the composer; the input is
        // the dependable path in every webview.
        inputRef.current?.click();
      });
  }, [addFiles, options.enabled, threadId]);

  const onInputChange = useCallback(
    (files: FileList | null) => {
      if (files && files.length > 0) addFiles(Array.from(files));
      if (inputRef.current) inputRef.current.value = "";
    },
    [addFiles],
  );

  const remove = useCallback(
    (key: string) => {
      setTasks((current) => {
        const task = current.find((candidate) => candidate.key === key);
        task?.uploader.cancel();
        if (task?.previewUrl) URL.revokeObjectURL(task.previewUrl);
        return current.filter((candidate) => candidate.key !== key);
      });
    },
    [setTasks],
  );

  const retry = useCallback(
    (key: string) => {
      const task = draftsByThread.get(threadId)?.find((candidate) => candidate.key === key);
      if (!task) return;
      if (task.invalid) return;
      void task.uploader.retry();
      refresh();
    },
    [threadId, refresh],
  );

  const restore = useCallback(
    (attachments: Attachment[]) => {
      if (attachments.length === 0) return;
      setTasks((current) => {
        const known = new Set(
          current.flatMap((task) => {
            if (task.restored) return [task.restored.id];
            const blob = task.uploader.getSnapshot().blob;
            return blob ? [blob.id] : [];
          }),
        );
        const additions: DraftTask[] = [];
        for (const attachment of attachments) {
          if (known.has(attachment.id)) continue;
          known.add(attachment.id);
          // The rewound thread holds these files, so the daemon keeps them.
          additions.push(restoredTask(attachment, Date.now()));
        }
        if (additions.length === 0) return current;
        // A rewind must never silently drop part of the prompt's attachments.
        // Put every one back, even past the send limit: the person resolves
        // the limit before sending, and the composer says how many to remove.
        return [...current, ...additions];
      });
    },
    [setTasks],
  );

  const clear = useCallback(() => {
    setTasks((current) => {
      for (const task of current) {
        if (task.previewUrl) URL.revokeObjectURL(task.previewUrl);
      }
      return [];
    });
  }, [setTasks]);

  const prepareSubmit = useCallback(() => prepareSubmission(threadId), [threadId]);
  const discard = useCallback(
    (ids: readonly string[]) => discardAttachmentDrafts(threadId, ids),
    [threadId],
  );

  const drafts: AttachmentDraft[] = tasks.map((task) => {
    const snapshot = task.uploader.getSnapshot();
    if (task.restored) {
      return {
        ...task,
        snapshot: {
          ...snapshot,
          phase: "done",
          totalBytes: task.restored.size,
          sentBytes: task.restored.size,
          blob: {
            id: task.restored.id,
            name: task.restored.name,
            mime: task.restored.mime,
            size: task.restored.size,
            created_at: new Date().toISOString(),
            has_thumbnail: false,
          },
          failure: null,
        },
        failure: task.invalid,
      };
    }
    return {
      ...task,
      snapshot,
      failure: task.invalid ?? snapshot.failure,
    };
  });

  const uploading = drafts.some((task) => !task.invalid && isActive(task.snapshot));
  const failed = drafts.some(
    (task) => Boolean(task.failure) && (task.invalid || task.snapshot.phase === "failed"),
  );
  // A failure Retry can fix, or only one that has to be removed (a file the
  // daemon swept, or one that was never valid), which Retry is not offered for.
  const retryable = drafts.some((task) => !task.invalid && task.snapshot.phase === "failed");
  const now = Date.now();
  const checking = tasks.some((task) => task.checking || needsCheck(task, now));
  const attachments: Attachment[] = [];
  for (const task of drafts) {
    if (task.invalid) continue;
    if (task.snapshot.phase === "done" && task.snapshot.blob) {
      attachments.push(toAttachment(task.snapshot.blob));
    }
  }

  const blockedReason = !options.enabled
    ? options.disabledReason
    : uploading
      ? i18n.t("composer:attachments.blocked.uploading")
      : failed
        ? i18n.t(
            retryable
              ? "composer:attachments.blocked.failed"
              : "composer:attachments.blocked.removeFailed",
          )
        : checking
          ? i18n.t("composer:attachments.blocked.checking")
          : drafts.length > MAX_ATTACHMENTS
            ? i18n.t("composer:attachments.blocked.tooMany", {
                max: formatNumber(MAX_ATTACHMENTS),
                count: drafts.length - MAX_ATTACHMENTS,
              })
            : null;

  return {
    tasks: drafts,
    attachments,
    uploading,
    failed,
    blockedReason,
    inputRef,
    addFiles,
    addPastedText,
    openPicker,
    onInputChange,
    remove,
    retry,
    clear,
    prepareSubmit,
    discard,
    restore,
  };
}

/**
 * Opens this composer's file picker on the attach shortcut. Only the
 * composer that owns the screen listens: the New thread dialog while it is
 * open, otherwise the thread or start-a-thread composer underneath.
 */
export function useAttachShortcut(openPicker: () => void, active: boolean): void {
  useEffect(() => {
    if (!active) return;
    const handler = () => openPicker();
    window.addEventListener("rein:attach", handler);
    return () => window.removeEventListener("rein:attach", handler);
  }, [openPicker, active]);
}
