import { useEffect, useSyncExternalStore } from "react";

import { onAccountTeardown } from "@/features/remote/accountTeardown";
import type { DictationSettings, ProtoError } from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { dismissToast, getClient, useApp } from "@/lib/store/appStore";
import { createFrontState } from "@/lib/store/frontState";
import { frontOwner } from "@/lib/store/pageOwner";
import type { ToastId } from "@/lib/toast";

/**
 * The host's dictation settings: which text generator transcribes a
 * recording. Read with `view`; saving needs `admin` (the daemon checks).
 */
export type HostDictationState = {
  settings: DictationSettings | null;
  loaded: boolean;
  loading: boolean;
  error: ProtoError | null;
  saving: boolean;
  saveError: ProtoError | null;
};

const initialState: HostDictationState = {
  settings: null,
  loaded: false,
  loading: false,
  error: null,
  saving: false,
  saveError: null,
};

const front = createFrontState(initialState);

export function useHostDictation<T>(selector: (value: HostDictationState) => T): T {
  const read = () => selector(front.read());
  return useSyncExternalStore(front.subscribe, read, read);
}

export function getHostDictationState(): HostDictationState {
  return front.read();
}

/** Exposed for tests; production never calls it. */
export function resetHostDictationForTests(next: Partial<HostDictationState> = {}): void {
  front.reset(next);
}

export async function loadHostDictation(): Promise<void> {
  const { update: patch } = front.here();
  patch({ loading: true, error: null });
  try {
    const response = await getClient().request({ type: "get_dictation_settings" });
    if (response.type !== "dictation_settings") {
      patch({ loading: false, loaded: true });
      return;
    }
    patch({ settings: response.settings, loaded: true, loading: false });
  } catch (error) {
    patch({ loaded: true, loading: false, error: toProtoError(error) });
  }
}

export async function saveHostDictation(settings: DictationSettings): Promise<boolean> {
  const { update: patch } = front.here();
  patch({ saving: true, saveError: null });
  try {
    const response = await getClient().request({ type: "set_dictation_settings", settings });
    if (response.type !== "dictation_settings") {
      patch({ saving: false });
      return false;
    }
    patch({ settings: response.settings, saving: false });
    return true;
  } catch (error) {
    patch({ saving: false, saveError: toProtoError(error) });
    return false;
  }
}

/**
 * Reads the host's settings once the connection is up, and again after it
 * comes back: another device may have changed them meanwhile. So for another
 * computer in front, which has its own.
 */
export function useHostDictationData(): void {
  const online = useApp((app) => app.connection.status === "online");
  const owner = useApp(() => frontOwner());
  // biome-ignore lint/correctness/useExhaustiveDependencies: another computer in front has its own
  useEffect(() => {
    if (!online) return;
    if (!front.read().loading) void loadHostDictation();
  }, [online, owner]);
}

/** Whether the host can transcribe: a generator and a model are picked. */
export function hostDictationReady(settings: DictationSettings | null): boolean {
  return Boolean(settings?.generator_id && settings.model);
}

/**
 * How long a recording whose transcription failed is kept for Try again. It
 * stays only on this device, in memory, and is dropped after this.
 */
export const FAILED_RECORDING_TTL_MS = 10 * 60 * 1000;

/**
 * The largest recording the host transcribes (the daemon's
 * `MAX_RECORDING_BYTES`): a larger one fails every time, so it is neither
 * uploaded nor kept for Try again.
 */
export const MAX_DICTATION_BYTES = 25 * 1024 * 1024;

type FailedRecording = {
  /** Only this handle goes into the composer. Keep the audio out of render snapshots. */
  controls: { id: number; conflict: boolean };
  recording: Blob;
  scope: string;
  /** Which text of that scope it was spoken for: a queued message's id, or null for its draft. */
  draft: string | null;
  keptAt: number;
  timer: ReturnType<typeof setTimeout>;
  /** The failure toast offering Try again, closed when the recording goes. */
  toast: ToastId | null;
  choosing?: boolean;
};

let failedRecording: FailedRecording | null = null;
let nextRecordingId = 1;
const keptListeners = new Set<() => void>();

function changed(): void {
  for (const listener of keptListeners) listener();
}

function expired(kept: FailedRecording): boolean {
  return Date.now() - kept.keptAt >= FAILED_RECORDING_TTL_MS;
}

/**
 * Keeps the last recording whose transcription failed, for the draft
 * `scope` it was made in, so Try again (or the next press of the mic for
 * that draft) can send it without recording it again. Replaces any earlier
 * one. Answers its id, or `null` when it is too large for the host to ever
 * transcribe (it is not kept).
 */
export function keepFailedRecording(
  recording: Blob,
  scope: string,
  draft: string | null = null,
  conflict = false,
): number | null {
  dropFailedRecording();
  if (recording.size > MAX_DICTATION_BYTES) return null;
  const id = nextRecordingId++;
  const kept: FailedRecording = {
    controls: { id, conflict },
    recording,
    scope,
    draft,
    keptAt: Date.now(),
    timer: setTimeout(() => {
      if (failedRecording === kept) dropFailedRecording();
    }, FAILED_RECORDING_TTL_MS),
    toast: null,
  };
  failedRecording = kept;
  changed();
  return id;
}

/** Names the toast that offers Try again for recording `id`. */
export function setFailedRecordingToast(id: number, toast: ToastId): void {
  if (failedRecording?.controls.id === id) failedRecording.toast = toast;
}

/**
 * Takes the kept recording for `scope` (it is no longer kept): `null` when
 * there is none, it expired, it belongs to another draft, or `id` names
 * another recording.
 */
export function takeFailedRecording(scope: string, id?: number): Blob | null {
  const kept = failedRecording;
  if (!kept || kept.scope !== scope || (id !== undefined && kept.controls.id !== id)) return null;
  dropFailedRecording();
  return expired(kept) ? null : kept.recording;
}

/**
 * Forgets the kept recording and closes its toast: a new recording, its
 * draft went away, or the account was left. With `scope`, only a recording
 * kept for that draft.
 */
export function dropFailedRecording(scope?: string): void {
  const kept = failedRecording;
  if (!kept || (scope !== undefined && kept.scope !== scope)) return;
  clearTimeout(kept.timer);
  failedRecording = null;
  if (kept.toast !== null) dismissToast(kept.toast);
  changed();
}

/** A conflict can take this recording's owner to Voice settings and back. */
export function chooseForRecording(id: number): boolean {
  if (failedRecording?.controls.id !== id || expired(failedRecording)) return false;
  failedRecording.choosing = true;
  return true;
}

/** Closing the composer normally gives up its audio, including its toast. */
export function leaveRecordingScope(scope: string): void {
  if (!failedRecording?.choosing) dropFailedRecording(scope);
}

/** Only returning to the original draft can keep that recording. */
export function enterRecordingScope(scope: string): void {
  if (!failedRecording?.choosing) return;
  if (failedRecording.scope !== scope) {
    dropFailedRecording();
    return;
  }
  // Strict Mode runs the returning composer's cleanup once during mount.
  // Resume normal cleanup after that pass, only for this recording.
  const id = failedRecording.controls.id;
  queueMicrotask(() => {
    if (failedRecording?.controls.id === id) failedRecording.choosing = false;
  });
}

/** Which text of its scope the kept recording was spoken for. */
export function failedRecordingDraft(): string | null {
  return failedRecording?.draft ?? null;
}

/** Whether a failed recording is kept, and for which draft. */
export function failedRecordingScope(): string | null {
  const kept = failedRecording;
  if (kept && expired(kept)) {
    dropFailedRecording();
    return null;
  }
  return kept?.scope ?? null;
}

/** Bind the composer's actions to the recording it is showing. */
export function useKeptRecording(scope: string): FailedRecording["controls"] | null {
  return useSyncExternalStore(
    (listener) => {
      keptListeners.add(listener);
      return () => keptListeners.delete(listener);
    },
    () => (failedRecording?.scope === scope ? failedRecording.controls : null),
    () => null,
  );
}

// Only a window that loaded this feature can have account data to forget.
onAccountTeardown(dropFailedRecording);
