import { type RefObject, useCallback, useEffect, useRef, useState } from "react";

import type { Attachment } from "@/gen";
import { createAsLoaded } from "@/lib/asLoaded";
import type { ReinClient } from "@/lib/client/client";
import {
  installDraftFlushHandlers,
  onThreadDraftDiscarded,
  onThreadDraftMoved,
} from "@/lib/drafts";
import { formatNumber, i18n } from "@/lib/i18n";
import { hasThread, mayGoTo } from "@/lib/keptHost";
import { holdBusy } from "@/lib/platform/otaSafeApply";
import { onSpareBytesForgotten } from "@/lib/spareBytes";
import { clientMachineKey, getClient, machineRef } from "@/lib/store/appStore";
import { pushToast } from "@/lib/toast";

import type { Mark } from "./annotation";
import { MAX_ATTACHMENTS, pastedTextName, TEXT_ATTACHMENT_THRESHOLD } from "./chunker";
import { blobExists } from "./download";
import { imagePreparation } from "./imageFit";
import {
  base64ToBytes,
  bytesToBase64,
  createAttachmentStore,
  isPersistentTrayKey,
  MAX_STORED_FILE_BYTES,
  provideLiveTrays,
  readBrowserStorage,
  type StoredAttachment,
  threadTrayKey,
  trayHost,
  trayThread,
} from "./persistence";
import { pickWithDesktop } from "./picker";
import {
  AttachmentUploader,
  describeUploadFailure,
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
  /**
   * An image drawn on before sending: the file as it was picked and the
   * marks over it. Reopening the editor starts from these, and Restore puts
   * the original back. Kept in memory only, until the send.
   */
  annotation?: { original: File; marks: Mark[] };
  /**
   * The client a file added out of reach, or read back after a reload, was
   * given; its upload has not started. Signing in or pairing again meanwhile
   * replaces that client, so the upload starts on the one that is there by
   * then (`startWaiting`).
   */
  waitsOn?: ReinClient;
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
  /** Why the tray cannot be sent as it is: every file must be up and confirmed. */
  blockedReason: string | null;
  /**
   * The same for a send that waits for its uploads (`prepareSubmit` with a
   * `signal`): a running upload does not block it, nor does being offline
   * with nothing attached.
   */
  sendBlockedReason: string | null;
  /** Files are being confirmed with the daemon: a moment, not something to act on. */
  checking: boolean;
  inputRef: RefObject<HTMLInputElement | null>;
  /**
   * Adds files; returns how many fit. Files past the limit are named in a
   * toast. Files that arrive while the host is out of reach (a phone back from
   * its photo picker) wait in the tray and upload once it is back.
   */
  addFiles: (files: Iterable<File>) => number;
  /**
   * Attaches a long paste as a text file. False when the box should take the
   * text instead: a short paste, a full tray, or attachments off.
   */
  addPastedText: (text: string) => boolean;
  /** Whether files can be added now, if only to wait in the tray. */
  accepts: boolean;
  /** Says why files cannot be added now: nothing pasted, dropped or picked vanishes unseen. */
  refuseFiles: () => void;
  openPicker: () => void;
  /** The file input's answer, for the tray `openPicker` was called on. */
  onInputChange: (files: FileList | null) => void;
  /**
   * The camera's answer, for this render's tray. Keep the function from when
   * the camera opened: another thread may be on screen once it answers.
   */
  onPhoto: (files: FileList | null) => void;
  remove: (key: string) => void;
  retry: (key: string) => void;
  /**
   * Snapshots the tray at the press (call it there: the snapshot is taken
   * before its first await), confirms the snapshot's files with the daemon,
   * and returns those still in the live tray with their item ids. Null when
   * the snapshot cannot be sent (an upload still running, a failure, or a
   * file the check found gone). With a `signal`, a running upload is waited
   * for instead, until it ends or the signal aborts.
   */
  prepareSubmit: (options?: { signal?: AbortSignal }) => Promise<AttachmentSubmission | null>;
  /**
   * Removes the submitted items (by item id) from this tray, wherever the
   * composer is now: a send that finished after the pane moved to another
   * thread still takes what it sent out of the tray it was sent from, and
   * every other chip stays, even one holding the same file.
   */
  discard: (keys: readonly string[], sent?: readonly Attachment[]) => void;
  /** Puts already-committed attachments back in the tray, without re-uploading. */
  restore: (attachments: Attachment[]) => void;
};

/**
 * Trays by key. In memory they survive navigation and reconnects with their
 * uploads still running; storage carries them across a reload (ADR-075).
 */
const draftsByThread = new Map<string, DraftTask[]>();
/** Keys this session already read from storage; memory is the truth after that. */
const hydrated = new Set<string>();

/**
 * Keys remembered as read. Past this, the oldest key with nothing in memory
 * and no write on its way is forgotten: storage holds nothing for it either,
 * so reading it again later finds the same nothing.
 */
export const HYDRATED_KEYS_MAX = 500;

/** No tray: one shared empty list, so an empty tray keeps its identity. */
const NO_TASKS: DraftTask[] = [];

function markHydrated(key: string): void {
  hydrated.delete(key);
  hydrated.add(key);
  loadedAs.note(key);
  if (hydrated.size <= HYDRATED_KEYS_MAX) return;
  for (const old of hydrated) {
    if (hydrated.size <= HYDRATED_KEYS_MAX) break;
    if (old === key || draftsByThread.has(old) || persistTimers.has(old)) continue;
    hydrated.delete(old);
    loadedAs.forget(old);
  }
}

/** Told by the stored items' ids, each with its upload or the bytes still to go up. */
const loadedAs = createAsLoaded((key) => {
  const items = store.read(key)?.items ?? [];
  return JSON.stringify(items.map((item) => [item.key, item.blob?.id ?? item.data]));
});
export const isTrayAsLoaded = loadedAs.isSame;

/**
 * Loads a tray again for a box that opens on it, when another tab changed it.
 * Only here: uploads go on from what is loaded, to the computer in front, and
 * that is the box's own now. A file that storage does not have yet stays.
 */
export function reopenTray(key: string): void {
  if (isTrayAsLoaded(key)) return;
  const had = loadedAs.last(key);
  const own = (draftsByThread.get(key) ?? NO_TASKS).filter((task) => !had.includes(task.key));
  draftsByThread.delete(key);
  hydrated.delete(key);
  hydrate(key);
  putTray(key, [...(draftsByThread.get(key) ?? NO_TASKS), ...own]);
  holdWaiting();
  notifyTrays();
}

/** A tray's tasks, or no entry at all once it is empty. */
function putTray(key: string, tasks: DraftTask[]): void {
  if (tasks.length === 0) draftsByThread.delete(key);
  else draftsByThread.set(key, tasks);
}

/** Trays held and keys remembered as read; for tests. */
export function trayMemorySizes(): { trays: number; hydrated: number } {
  return { trays: draftsByThread.size, hydrated: hydrated.size };
}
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
  settleKept();
}

/** Callers of {@link whenAttachmentKept} still waiting; each checks again when called. */
const keptWaits = new Set<() => void>();

function settleKept(): void {
  for (const wait of [...keptWaits]) wait();
}

/** Items out of every tray for now, by item id: with a draft that is under way. */
const moving = new Map<string, DraftTask>();

/** Files that left their tray with their draft (ADR-270). */
export type MovingFiles = {
  /** Puts them in this tray, as the items they were. */
  unpack: (trayKey: string) => void;
  /** They are safe elsewhere: sent, or stored by reference. */
  safe: () => void;
};

/**
 * Takes items out of a tray, mounted or not and in memory or only in storage
 * (a saved start sent again after a reload), by their item ids. Every other
 * chip stays, including one holding the same file. Whoever waits for them to
 * be kept waits until one of the two answers.
 */
export function takeFiles(
  trayKey: string,
  keys: readonly string[],
  sent?: readonly Attachment[],
): MovingFiles {
  if (keys.length > 0) hydrate(trayKey);
  // Saving an annotation replaces the upload but keeps the chip key. Once a
  // send is in flight only the version actually submitted may leave the tray.
  const wanted = new Map(keys.map((key, index) => [key, sent?.[index]?.id]));
  const tasks = draftsByThread.get(trayKey) ?? NO_TASKS;
  const taken = tasks.filter(
    (task) => wanted.has(task.key) && (!sent || committedId(task) === wanted.get(task.key)),
  );
  if (taken.length > 0) {
    const removed = new Set(taken);
    for (const task of taken) moving.set(task.key, task);
    putTray(
      trayKey,
      tasks.filter((task) => !removed.has(task)),
    );
    persistNow(trayKey);
    notifyTrays();
  }
  /** Each item lands once. */
  const land = () =>
    taken.filter((task) => moving.get(task.key) === task && moving.delete(task.key));
  return {
    unpack: (to) => {
      const landed = land();
      if (landed.length === 0) return;
      hydrate(to);
      putTray(to, [...(draftsByThread.get(to) ?? NO_TASKS), ...landed]);
      persistNow(to);
      notifyTrays();
    },
    safe: () => {
      for (const task of land()) if (task.previewUrl) URL.revokeObjectURL(task.previewUrl);
      settleKept();
    },
  };
}

/** Whether a reload could not lose this item: it is stored, or there is nothing to lose. */
function isKept(itemKey: string): boolean {
  if (moving.has(itemKey)) return false;
  for (const [trayKey, tasks] of draftsByThread) {
    const task = tasks.find((candidate) => candidate.key === itemKey);
    if (task) return task.invalid !== null || isStored(trayKey, task);
  }
  return true;
}

function isStored(trayKey: string, task: DraftTask): boolean {
  return store.read(trayKey)?.items.some((item) => item.key === task.key) ?? false;
}

/** Whether a reload would find every file of the tray, `expected` among them. Writes what waits first. */
export function isTrayStored(trayKey: string, expected: readonly Attachment[] = []): boolean {
  const all = () => {
    const blobs = new Set(store.read(trayKey)?.items.map((item) => item.blob?.id));
    return (
      expected.every((file) => blobs.has(file.id)) &&
      (draftsByThread.get(trayKey) ?? []).every(
        (task) => task.invalid !== null || isStored(trayKey, task),
      )
    );
  };
  if (all()) return true;
  persistNow(trayKey);
  return all();
}

provideLiveTrays({
  keys: () => draftsByThread.keys(),
  files: (trayKey) => {
    const had = loadedAs.last(trayKey);
    return (draftsByThread.get(trayKey) ?? NO_TASKS).map((task) => ({
      key: task.key,
      name: task.restored?.name ?? task.file.name,
      stored: had.includes(task.key),
    }));
  },
});

/** What a tray holds: the item ids of all its files, and the files that are uploaded. */
export function readTray(trayKey: string): AttachmentSubmission {
  hydrate(trayKey);
  const tasks = draftsByThread.get(trayKey) ?? NO_TASKS;
  return {
    keys: tasks.map((task) => task.key),
    attachments: tasks.flatMap((task) => (task.invalid ? [] : (attachmentOf(task) ?? []))),
  };
}

/**
 * Resolves once no tray needs the file's source: storage has the
 * item (its bytes while small, else its reference once it is uploaded), or it
 * was sent, stashed or removed. A file whose upload keeps failing never gets there, so
 * its source (a share's copy on the phone, ADR-270) stays for the next start.
 */
export function whenAttachmentKept(itemKey: string): Promise<void> {
  return new Promise((resolve) => {
    const check = () => {
      if (!isKept(itemKey)) return;
      keptWaits.delete(check);
      resolve();
    };
    keptWaits.add(check);
    check();
  });
}

/**
 * Whether a tray's files may go to the computer `client` is with. Asked right where
 * one leaves: which computer is in front can change before the box on screen does,
 * and two computers can share a name (ADR-323).
 */
function mayUpload(trayKey: string | null, client: ReinClient): boolean {
  const host = trayKey === null ? null : trayHost(trayKey);
  if (trayKey === null || host === null || mayGoTo(host, client)) return true;
  // A daemon that says nothing of itself gets a new name with each hello. A thread
  // that it listed since is its own all the same.
  const thread = trayThread(trayKey);
  return host.includes("@@once:") && thread !== null && hasThread(client, thread);
}

function trayOf(task: DraftTask): string | null {
  for (const [key, tasks] of draftsByThread) if (tasks.includes(task)) return key;
  return null;
}

/** What one task leaves in storage, or null when it cannot outlive the page. */
function storedItem(task: DraftTask): StoredAttachment | null {
  if (task.invalid) return null;
  // A committed file keeps its small bytes too, to upload again after the
  // daemon's sweep (`persistence.ts`).
  const bytes = task.data ? { data: task.data } : {};
  if (task.restored) {
    const { id, name, mime, size } = task.restored;
    const thumbnail = task.thumbnail === undefined ? {} : { thumbnail: task.thumbnail };
    return {
      key: task.key,
      name,
      mime,
      size,
      blob: { id, name, mime, size, ...thumbnail },
      ...bytes,
    };
  }
  const snapshot = task.uploader.getSnapshot();
  if (snapshot.phase === "cancelled") return null;
  const base = {
    key: task.key,
    name: task.file.name,
    mime: task.uploader.mime,
    size: task.file.size,
  };
  if (snapshot.phase === "done" && snapshot.blob) {
    const { id, name, mime, size, has_thumbnail } = snapshot.blob;
    return { ...base, blob: { id, name, mime, size, thumbnail: has_thumbnail }, ...bytes };
  }
  return task.data ? { ...base, data: task.data } : null;
}

export function persistNow(key: string): void {
  const timer = persistTimers.get(key);
  if (timer !== undefined) clearTimeout(timer);
  persistTimers.delete(key);
  if (!isPersistentTrayKey(key)) {
    holdWaiting();
    return;
  }
  const items: StoredAttachment[] = [];
  for (const task of draftsByThread.get(key) ?? []) {
    const item = storedItem(task);
    if (item) items.push(item);
  }
  // A refused write leaves what another window stored as unseen as it was.
  const known = isTrayAsLoaded(key);
  if (store.write(key, items) || known) loadedAs.note(key);
  holdWaiting();
  settleKept();
}

/** Keeps the page from reloading by itself; see `holdWaiting`. */
let releaseWaiting: (() => void) | null = null;

/** Whether a file is not on its computer yet, and nobody is bringing it there now. */
function isUnsent(task: DraftTask): boolean {
  if (task.invalid || task.restored) return false;
  const { phase } = task.uploader.getSnapshot();
  return task.waitsOn !== undefined || phase === "failed" || task.uploader.held;
}

/**
 * A file waiting for its upload, or whose upload failed, that storage does not hold (its
 * bytes are still being read, are too many, or the quota refused them) exists only in
 * memory. Hold off automatic reloads until it is stored or the uploader takes over.
 */
function holdWaiting(): void {
  const waiting = [...draftsByThread].some(([key, tasks]) => {
    const waits = tasks.filter(isUnsent);
    if (waits.length === 0) return false;
    if (waits.some((task) => !task.data)) return true;
    // A redraw reuses its key. A refused write can leave the old bytes there.
    const kept = new Map(store.read(key)?.items.map((item) => [item.key, item.data]));
    return waits.some((task) => kept.get(task.key) !== task.data);
  });
  if (waiting) {
    releaseWaiting ??= holdBusy();
  } else {
    releaseWaiting?.();
    releaseWaiting = null;
  }
}

/**
 * Writes a tray soon. An emptied tray is removed at once, so a reload right
 * after a send cannot bring back what was sent.
 */
function schedulePersist(key: string | null): void {
  holdWaiting();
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

/** Writes every tray that waits, or that storage refused before. */
function flushPersist(): void {
  for (const key of [...persistTimers.keys()]) persistNow(key);
  // Not one that another window changed: this one may be idle.
  for (const key of draftsByThread.keys()) {
    if (isPersistentTrayKey(key) && isTrayAsLoaded(key)) isTrayStored(key);
  }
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

// Signing out forgets committed files' spare copies; a later write of a tray
// must not put them back. Bytes of a file still uploading stay: the upload
// needs them to finish after a reload.
onSpareBytesForgotten(() => {
  for (const tasks of [...draftsByThread.values(), [...moving.values()]]) {
    for (const task of tasks) if (committedId(task) !== null) task.data = null;
  }
});

/** Reads a small file's bytes for storage; a large one is never kept. */
function keepBytes(task: DraftTask): void {
  if (task.data !== undefined) return;
  if (task.invalid || task.file.size > MAX_STORED_FILE_BYTES) {
    task.data = null;
    return;
  }
  const { file } = task;
  file
    .arrayBuffer()
    .then((buffer) => {
      if (task.file !== file) return;
      task.data = bytesToBase64(new Uint8Array(buffer));
      schedulePersist(trayOf(task));
    })
    .catch(() => {
      if (task.file === file) task.data = null;
    });
}

/**
 * Puts the file an image was readied into (`imageFit.ts`) in the picked one's
 * place: what uploads is also what the chip names and storage keeps.
 */
function takeReadied(task: DraftTask, file: File): void {
  // Removed while it was being made: nothing to show it on.
  const tray = trayOf(task);
  if (tray === null) return;
  task.file = file;
  delete task.data;
  keepBytes(task);
  if (task.previewUrl) URL.revokeObjectURL(task.previewUrl);
  task.previewUrl = URL.createObjectURL(file);
  schedulePersist(tray);
}

/**
 * A tray item's id: unique, and kept in storage, so a submission (and a start
 * saved before a reload) names exactly the chips it sent. Two chips with the
 * same content are still two items.
 */
function newItemKey(prefix: string): string {
  taskCounter += 1;
  try {
    if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
      return `${prefix}-${crypto.randomUUID()}`;
    }
  } catch {
    // Fall through: it only has to be unique.
  }
  return `${prefix}-${Date.now().toString(36)}-${taskCounter}-${Math.random().toString(36).slice(2)}`;
}

/** Uploads `file`, readied for a model first where it needs that; `onReadied` gets what it became. */
function uploaderFor(
  file: File,
  client: ReinClient,
  onReadied: (ready: File) => void,
  /** Whether the task's draft is for the computer behind a connection. */
  mayGo: (client: ReinClient) => boolean,
): AttachmentUploader {
  const prepare = imagePreparation(file);
  return new AttachmentUploader(
    client,
    file,
    prepare &&
      (async () => {
        const ready = await prepare();
        if (ready !== file) onReadied(ready);
        return ready;
      }),
    mayGo,
  );
}

/**
 * Starts an upload that waited in the tray. One added out of reach goes to
 * `client`, the one there is now; the one it was given may have been replaced.
 */
function startWaiting(task: DraftTask, client: ReinClient = getClient()): void {
  const given = task.waitsOn;
  // It goes on waiting: this computer is not the one its draft is for.
  if (!mayUpload(trayOf(task), client)) return;
  if (given || task.uploader.held) {
    delete task.waitsOn;
    if (client !== given) {
      task.uploader = uploaderFor(
        task.file,
        client,
        (ready) => takeReadied(task, ready),
        (to) => mayUpload(trayOf(task), to),
      );
      watchUpload(task);
      // A new array for the tray, so a mounted composer follows the new upload.
      const tray = trayOf(task);
      if (tray !== null) putTray(tray, [...(draftsByThread.get(tray) ?? NO_TASKS)]);
      notifyTrays();
    }
  }
  void task.uploader.start();
  if (given) holdWaiting();
}

function uploadTask(
  file: File,
  data?: string,
  key?: string,
  client: ReinClient = getClient(),
): DraftTask {
  const task: DraftTask = {
    key: key ?? newItemKey("att"),
    file,
    uploader: uploaderFor(
      file,
      client,
      (ready) => takeReadied(task, ready),
      (to) => mayUpload(trayOf(task), to),
    ),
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
  key?: string,
): DraftTask {
  const file = new File([], attachment.name, { type: attachment.mime });
  return {
    key: key ?? newItemKey("restored"),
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
 * goes up again when this device still has its bytes (the file itself this
 * session, or the small copy a reload kept); the check then waits for that
 * upload, so a send carries it. Without the bytes the chip turns into "not
 * attached". A check that cannot get an answer (a timeout) lets the send go
 * ahead, since the daemon refuses a missing file then with its own message.
 * `client` answers the check and takes the upload again: a computer brought to
 * the front meanwhile never gets this file's bytes.
 */
function check(task: DraftTask, client: ReinClient): Promise<void> {
  const id = committedId(task);
  if (id === null || !mayUpload(trayOf(task), client)) return Promise.resolve();
  if (task.checking) return task.checking;
  const name = task.restored?.name ?? task.file.name;
  task.checking = blobExists(client, id)
    .then(async (exists) => {
      task.checkedAt = Date.now();
      if (exists) return;
      if (await uploadAgain(task, client)) return;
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

/**
 * Uploads a swept file again from the bytes this device has, in place: the
 * same chip, the same item id. False when there are no bytes. Resolves once
 * the upload settled; a failed one shows on the chip with Retry.
 */
async function uploadAgain(task: DraftTask, client: ReinClient): Promise<boolean> {
  let file: File | null = null;
  if (!task.restored && task.file.size > 0) {
    file = task.file;
  } else if (task.data) {
    const bytes = base64ToBytes(task.data);
    const expected = task.restored?.size ?? task.file.size;
    if (bytes && bytes.byteLength === expected) {
      const buffer = new ArrayBuffer(bytes.byteLength);
      new Uint8Array(buffer).set(bytes);
      file = new File([buffer], task.restored?.name ?? task.file.name, {
        type: task.restored?.mime ?? task.file.type,
      });
    }
  }
  if (!file) return false;
  delete task.restored;
  task.file = file;
  task.uploader = new AttachmentUploader(client, file, null, (to) => mayUpload(trayOf(task), to));
  watchUpload(task);
  // A new array for the tray, so a mounted composer follows the new upload.
  const tray = trayOf(task);
  if (tray !== null) putTray(tray, [...(draftsByThread.get(tray) ?? [])]);
  notifyTrays();
  await task.uploader.start();
  return true;
}

/** The attachment a committed task sends. */
function attachmentOf(task: DraftTask): Attachment | null {
  if (task.restored) return task.restored;
  const snapshot = task.uploader.getSnapshot();
  return snapshot.phase === "done" && snapshot.blob ? toAttachment(snapshot.blob) : null;
}

/**
 * What one Send or Start submits: the tray items it carries, by their own
 * ids, and the attachments they send. Success discards exactly `keys`.
 */
export type AttachmentSubmission = { keys: string[]; attachments: Attachment[] };

/** Whether a task's upload is still on its way. */
function isUploading(task: DraftTask): boolean {
  return !task.invalid && committedId(task) === null && isActive(task.uploader.getSnapshot());
}

/** Resolves when one of the uploads ends (done, failed or removed), or `signal` aborts. */
function oneSettled(tasks: DraftTask[], signal: AbortSignal, isOwn: () => boolean): Promise<void> {
  return new Promise((resolve) => {
    const offs = tasks.map((task) =>
      task.uploader.subscribe(() => {
        if (!isUploading(task) || !isOwn()) settle();
      }),
    );
    const settle = () => {
      for (const off of offs) off();
      signal.removeEventListener("abort", settle);
      resolve();
    };
    signal.addEventListener("abort", settle);
    for (const task of tasks) void task.uploader.start();
    if (signal.aborted) settle();
  });
}

/**
 * Takes the tray's snapshot when Send or Start is pressed, confirms it with
 * the daemon (awaited: a composer idle past the recheck window has not
 * rendered since), then keeps only the items still in the live tray. A chip
 * removed while the check ran is not sent; a chip added meanwhile is not part
 * of this submission. Null when the snapshot cannot be sent: an upload still
 * running (without a `signal` to wait with), a failure, or a file the check
 * found gone.
 *
 * The snapshot is taken synchronously, before the first await, so the caller
 * captures it at the press by calling this there. It names items by their ids:
 * an image redrawn while its upload is waited for goes as it was redrawn.
 */
export async function prepareSubmission(
  trayKey: string,
  signal?: AbortSignal,
  // The tray's own computer: another may be in front once the uploads end.
  client: ReinClient = getClient(),
): Promise<AttachmentSubmission | null> {
  // Nor is a file named to a computer that its draft is not for.
  if (!mayUpload(trayKey, client)) return null;
  const ready = (task: DraftTask) => !task.invalid && committedId(task) !== null;
  const gone = (task: DraftTask) =>
    !task.invalid && !ready(task) && task.uploader.getSnapshot().phase === "cancelled";
  const keys = new Set(
    (draftsByThread.get(trayKey) ?? []).filter((task) => !gone(task)).map((task) => task.key),
  );
  /** The snapshot's items still in the tray. */
  const captured = () => (draftsByThread.get(trayKey) ?? []).filter((task) => keys.has(task.key));

  if (signal) {
    // Before anything listens to them: starting one can give it a new uploader.
    for (const task of captured()) {
      if (task.waitsOn && !task.invalid) startWaiting(task, client);
    }
    for (;;) {
      const tasks = captured();
      const uploading = tasks.filter(isUploading);
      // A failure ends the wait at once: the tray says what to do about it.
      if (uploading.length === 0 || !tasks.every((task) => ready(task) || isUploading(task))) break;
      await oneSettled(uploading, signal, () => mayUpload(trayKey, client));
      if (signal.aborted || !mayUpload(trayKey, client)) return null;
    }
  }
  if (!captured().every(ready)) return null;

  const now = Date.now();
  await Promise.all(
    captured()
      .filter((task) => task.checking || needsCheck(task, now))
      .map((task) => check(task, client)),
  );
  const submission: AttachmentSubmission = { keys: [], attachments: [] };
  for (const task of captured()) {
    const attachment = task.invalid ? null : attachmentOf(task);
    if (!attachment) return null;
    submission.keys.push(task.key);
    submission.attachments.push(attachment);
  }
  return submission;
}

/**
 * Replaces one chip's file in place (same item id, same position): the
 * drawn-on image after Save, or the original after Restore. The new bytes
 * upload like any file; the old upload stops. `annotation` is what the editor
 * reopens with, or null when the original is back.
 */
export function replaceAttachmentFile(
  itemKey: string,
  file: File,
  annotation: { original: File; marks: Mark[] } | null,
): boolean {
  for (const [trayKey, tasks] of draftsByThread) {
    const index = tasks.findIndex((task) => task.key === itemKey);
    if (index < 0) continue;
    const previous = tasks[index];
    if (!previous) return false;
    // A file that could never upload (too large, empty) would leave an
    // invalid chip and lose the one that works; the chip stays as it is.
    if (validateFile(file)) return false;
    previous.uploader.cancel();
    if (previous.previewUrl) URL.revokeObjectURL(previous.previewUrl);
    const client = getClient();
    const next = uploadTask(file, undefined, itemKey, client);
    if (annotation) next.annotation = annotation;
    // Drawn on while it waits for its computer: it goes on waiting.
    if (previous.waitsOn || !mayUpload(trayKey, client)) next.waitsOn = client;
    const replaced = [...tasks];
    replaced[index] = next;
    draftsByThread.set(trayKey, replaced);
    if (!next.invalid) {
      if (!next.waitsOn) void next.uploader.start();
      keepBytes(next);
    }
    schedulePersist(trayKey);
    notifyTrays();
    return true;
  }
  return false;
}

/**
 * Adds files to a tray from outside its composer (a window capture,
 * ADR-154, or the browser's picked element or screenshot, ADR-148), mounted
 * or not, as a pick or a paste would. `client` is the computer the files are
 * for, bound when the capture started, never whichever is in front once it
 * ends. Returns the new chips' item keys; files past the tray's limit are
 * left out, and a toast says how many.
 */
export function addAttachmentFiles(
  trayKey: string,
  files: readonly File[],
  client: ReinClient,
): string[] {
  if (files.length === 0) return [];
  hydrate(trayKey);
  const current = draftsByThread.get(trayKey) ?? NO_TASKS;
  const accepted = takeIn(files, current.length).map((file) =>
    uploadTask(file, undefined, undefined, client),
  );
  if (accepted.length === 0) return [];
  // In the tray first: that says which computer each may go to.
  putTray(trayKey, [...current, ...accepted]);
  const isOwn = mayUpload(trayKey, client);
  for (const task of accepted) {
    if (task.invalid) continue;
    if (isOwn) void task.uploader.start();
    else task.waitsOn = client;
    keepBytes(task);
  }
  schedulePersist(trayKey);
  notifyTrays();
  return accepted.map((task) => task.key);
}

/**
 * The files that get a place in a tray holding `held`, in their order. One that
 * could never be sent (empty, too large) takes no place from one that can: with
 * room left it shows on a chip why it cannot, else a notice says so. Everything
 * left out is named or counted.
 */
function takeIn(files: readonly File[], held: number): File[] {
  let room = Math.max(0, MAX_ATTACHMENTS - held);
  const taken = new Set<number>();
  const refused: { index: number; file: File; failure: UploadFailure }[] = [];
  let over = 0;
  files.forEach((file, index) => {
    const failure = validateFile(file);
    if (failure) {
      refused.push({ index, file, failure });
    } else if (room > 0) {
      taken.add(index);
      room -= 1;
    } else {
      over += 1;
    }
  });
  for (const { index, file, failure } of refused) {
    if (room > 0) {
      taken.add(index);
      room -= 1;
      continue;
    }
    const { message, hint } = describeUploadFailure(failure, file.name);
    pushToast({
      variant: "error",
      title: i18n.t("composer:attachments.notAttached", { name: file.name }),
      description: hint ? `${message} ${hint}` : message,
    });
  }
  tellLeftOut(over);
  return files.filter((_, index) => taken.has(index));
}

/**
 * Says that `count` files were not attached because the tray was full:
 * nothing the person picked, dropped, pasted or captured disappears unseen.
 */
function tellLeftOut(count: number): void {
  if (count <= 0) return;
  pushToast({
    variant: "error",
    title: i18n.t("threadShell:attachmentsLeftOut.title", { count }),
    description: i18n.t("threadShell:attachmentsLeftOut.description", {
      max: formatNumber(MAX_ATTACHMENTS),
    }),
  });
}

/** Chips asked to open the drawing editor when they next mount or render. */
const annotateAsked = new Set<string>();

/** Asks the chip `itemKey` to open its drawing editor (a screenshot to draw on). */
export function requestAnnotate(itemKey: string): void {
  annotateAsked.add(itemKey);
  notifyTrays();
}

/** Whether `itemKey` was asked to open its editor; the ask is used up. */
export function takeAnnotateRequest(itemKey: string): boolean {
  return annotateAsked.delete(itemKey);
}

/** Removes submitted items from one tray by their item ids: they were sent. */
export function discardAttachmentDrafts(
  trayKey: string,
  keys: readonly string[],
  sent?: readonly Attachment[],
): void {
  takeFiles(trayKey, keys, sent).safe();
}

/** Puts committed files back in a tray, mounted or not, without uploading them again. */
export function restoreAttachments(trayKey: string, attachments: readonly Attachment[]): void {
  hydrate(trayKey);
  const current = draftsByThread.get(trayKey) ?? NO_TASKS;
  const known = new Set(current.map(committedId));
  const additions: DraftTask[] = [];
  for (const attachment of attachments) {
    if (known.has(attachment.id)) continue;
    // The rewound thread holds these files, so the daemon keeps them.
    additions.push(restoredTask(attachment, Date.now()));
  }
  if (additions.length === 0) return;
  // A rewind must never silently drop part of the prompt's attachments.
  // Put every one back, even past the send limit: the person resolves
  // the limit before sending, and the composer says how many to remove.
  putTray(trayKey, [...current, ...additions]);
  persistNow(trayKey);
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
  markHydrated(key);
  if (draftsByThread.has(key) || !isPersistentTrayKey(key)) return;
  const stored = store.read(key);
  if (!stored) return;
  const tasks: DraftTask[] = [];
  for (const item of stored.items) {
    if (item.blob) {
      const { thumbnail, ...blob } = item.blob;
      const task = restoredTask({ ...blob, local_path: "" }, null, thumbnail, item.key);
      // Kept to upload again if the daemon swept the file meanwhile.
      if (item.data) task.data = item.data;
      tasks.push(task);
      continue;
    }
    if (!item.data) continue;
    const bytes = base64ToBytes(item.data);
    if (!bytes || bytes.byteLength !== item.size) continue;
    const buffer = new ArrayBuffer(bytes.byteLength);
    new Uint8Array(buffer).set(bytes);
    const client = getClient();
    const file = new File([buffer], item.name, { type: item.mime });
    const task = uploadTask(file, item.data, item.key, client);
    task.waitsOn = client;
    tasks.push(task);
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
    markHydrated(key);
  }
  if (!changed) return;
  holdWaiting();
  notifyTrays();
}

function isActive(snapshot: UploadSnapshot): boolean {
  return (
    snapshot.phase === "queued" ||
    snapshot.phase === "hashing" ||
    snapshot.phase === "uploading" ||
    snapshot.phase === "committing"
  );
}

/** Whether the tray `from` is the one on screen, under its own key or the one it was renamed to. */
function isShown(
  live: string | null,
  from: string,
  renamed: { from: string; to: string } | null,
): boolean {
  return live !== null && (live === from || (renamed?.from === from && renamed.to === live));
}

/**
 * Attachment tray state for one composer.
 *
 * `enabled` mirrors the composer's writable state: while the host is offline
 * nothing uploads, and files wait in the tray. `accepts` says whether files
 * can be added now (by default only while `enabled`): a thread's composer
 * takes them offline too, and takes none while a queued message has the box.
 */
export function useAttachmentDrafts(
  threadId: string,
  options: {
    enabled: boolean;
    /** Why the tray's files cannot be sent while not `enabled`. */
    disabledReason: string | null;
    accepts?: boolean;
    /** Why files cannot be added while not `accepts`; `disabledReason` unless given. */
    refusal?: string | null;
    /**
     * Files from a picker that was opened while they could be added arrived
     * after that ended. They are in the tray, which may not be on screen.
     */
    onLateFiles?: () => void;
  },
): AttachmentDrafts {
  const accepts = options.accepts ?? options.enabled;
  const refusal = options.refusal ?? options.disabledReason;
  const [, setRevision] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);
  hydrate(threadId);
  const tasks = draftsByThread.get(threadId) ?? NO_TASKS;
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
  /** What a picker finds when it answers, which may be long after it opened. */
  const arrival = useRef({ accepts, enabled: options.enabled, onLateFiles: options.onLateFiles });
  arrival.current = { accepts, enabled: options.enabled, onLateFiles: options.onLateFiles };
  /** The tray the file input was opened for; it outlives a switch of threads. */
  const pickedFor = useRef<string | null>(null);
  /** The last tray that got its thread's real id while it was on screen here. */
  const renamed = useRef<{ from: string; to: string } | null>(null);
  useEffect(
    () =>
      onThreadDraftMoved((host, fromThreadId, toThreadId) => {
        const from = threadTrayKey(host, fromThreadId);
        if (liveKey.current !== from) return;
        renamed.current = { from, to: threadTrayKey(host, toThreadId) };
      }),
    [],
  );
  useEffect(() => {
    // Again here: StrictMode runs the cleanup once without a new render.
    liveKey.current = threadId;
    return () => {
      liveKey.current = null;
    };
  }, [threadId]);

  const setTasks = useCallback(
    (next: DraftTask[] | ((current: DraftTask[]) => DraftTask[])) => {
      const current = draftsByThread.get(threadId) ?? NO_TASKS;
      putTray(threadId, typeof next === "function" ? next(current) : next);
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
        check(task, getClient());
        continue;
      }
      if (task.restored || task.invalid) continue;
      if (task.uploader.getSnapshot().phase === "queued") startWaiting(task);
    }
  });

  const addFiles = useCallback(
    (files: Iterable<File>): number => {
      const client = getClient();
      // As it is now, not when a picker that answers late was opened.
      const enabled = arrival.current.enabled && mayUpload(threadId, client);
      const held = (draftsByThread.get(threadId) ?? NO_TASKS).length;
      const accepted = takeIn([...files], held).map((file) => {
        const task = uploadTask(file, undefined, undefined, client);
        if (!enabled) task.waitsOn = client;
        return task;
      });
      if (accepted.length === 0) return 0;
      setTasks((current) => {
        for (const task of accepted) {
          if (task.invalid) continue;
          if (enabled) void task.uploader.start();
          keepBytes(task);
        }
        return [...current, ...accepted];
      });
      return accepted.length;
    },
    [setTasks, threadId],
  );

  /** Adds to the tray on screen, for a picker's answer to an earlier render. */
  const addToShown = useRef(addFiles);
  addToShown.current = addFiles;

  const addPastedText = useCallback(
    (text: string): boolean => {
      if (text.length <= TEXT_ATTACHMENT_THRESHOLD) return false;
      // With no room for the file (a full tray, or attachments off), the box
      // takes the text: a long paste is never dropped. Out of reach it stays
      // text too, since text can wait to be sent and a file cannot.
      if (!options.enabled || !accepts) return false;
      if ((draftsByThread.get(threadId) ?? NO_TASKS).length >= MAX_ATTACHMENTS) return false;
      const file = new File([text], pastedTextName(), { type: "text/plain" });
      return addFiles([file]) > 0;
    },
    [accepts, addFiles, options.enabled, threadId],
  );

  const refuseFiles = useCallback(() => {
    if (!refusal) return;
    pushToast({ variant: "info", title: refusal });
  }, [refusal]);

  /**
   * Adds what a picker or the camera, opened for the tray `from`, answered
   * with. Never to another tray: that would send them to another thread, or
   * another computer. A thread that got its real id meanwhile is the same one.
   */
  const addPicked = useCallback((files: File[], from: string) => {
    if (files.length === 0) return;
    if (!isShown(liveKey.current, from, renamed.current)) {
      pushToast({ variant: "info", title: i18n.t("composer:attach.late") });
      return;
    }
    if (addToShown.current(files) > 0 && !arrival.current.accepts) arrival.current.onLateFiles?.();
  }, []);

  const openPicker = useCallback(() => {
    if (!accepts) {
      refuseFiles();
      return;
    }
    const openInput = () => {
      if (!isShown(liveKey.current, threadId, renamed.current)) return;
      pickedFor.current = threadId;
      inputRef.current?.click();
    };
    void pickWithDesktop()
      .then((files) => {
        if (files === null) openInput();
        else addPicked(files, threadId);
      })
      // A native dialog failure should not strand the composer; the input is
      // the dependable path in every webview.
      .catch(openInput);
  }, [accepts, addPicked, refuseFiles, threadId]);

  const onInputChange = useCallback(
    (files: FileList | null) => {
      const from = pickedFor.current ?? threadId;
      pickedFor.current = null;
      if (files) addPicked(Array.from(files), from);
      if (inputRef.current) inputRef.current.value = "";
    },
    [addPicked, threadId],
  );

  const onPhoto = useCallback(
    (files: FileList | null) => {
      if (files) addPicked(Array.from(files), threadId);
    },
    [addPicked, threadId],
  );

  const remove = useCallback(
    (key: string) => {
      setTasks((current) => {
        const task = current.find((candidate) => candidate.key === key);
        task?.uploader.cancel();
        if (task?.previewUrl) URL.revokeObjectURL(task.previewUrl);
        return current.filter((candidate) => candidate.key !== key);
      });
      // Written at once, like a send: a reload right after removing a chip
      // must not bring it back.
      persistNow(threadId);
    },
    [setTasks, threadId],
  );

  const retry = useCallback(
    (key: string) => {
      const task = draftsByThread.get(threadId)?.find((candidate) => candidate.key === key);
      if (!task) return;
      if (task.invalid) return;
      // Pairing again can replace the transport. A different computer in
      // front must never receive this upload or its old upload id.
      void task.uploader.retry((original) => {
        const machine = clientMachineKey(original);
        return machine === null ? null : (machineRef(machine)?.client ?? null);
      });
      refresh();
    },
    [threadId, refresh],
  );

  const restore = useCallback(
    (attachments: Attachment[]) => restoreAttachments(threadId, attachments),
    [threadId],
  );

  const prepareSubmit = useCallback(
    (submit: { signal?: AbortSignal } = {}) => prepareSubmission(threadId, submit.signal),
    [threadId],
  );
  const discard = useCallback(
    (keys: readonly string[], sent?: readonly Attachment[]) =>
      discardAttachmentDrafts(threadId, keys, sent),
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

  const notReady = failed
    ? i18n.t(
        retryable
          ? "threadShell:attachmentsBlocked.failed"
          : "threadShell:attachmentsBlocked.removeFailed",
      )
    : checking
      ? i18n.t("threadShell:attachmentsBlocked.checking")
      : drafts.length > MAX_ATTACHMENTS
        ? i18n.t("threadShell:attachmentsBlocked.tooMany", {
            max: formatNumber(MAX_ATTACHMENTS),
            count: drafts.length - MAX_ATTACHMENTS,
          })
        : null;
  const blockedReason = !options.enabled
    ? options.disabledReason
    : uploading
      ? i18n.t("threadShell:attachmentsBlocked.uploading")
      : notReady;
  const sendBlockedReason = options.enabled
    ? notReady
    : drafts.length > 0
      ? options.disabledReason
      : null;

  return {
    tasks: drafts,
    attachments,
    uploading,
    failed,
    blockedReason,
    sendBlockedReason,
    checking,
    inputRef,
    addFiles,
    addPastedText,
    accepts,
    refuseFiles,
    openPicker,
    onInputChange,
    onPhoto,
    remove,
    retry,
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
