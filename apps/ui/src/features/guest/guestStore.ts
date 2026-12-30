/**
 * Guest links on the owner's side (ADR-044).
 *
 * The daemon owns the token, the 24-hour expiry, the browser binding and the
 * waiting messages. This store only mirrors those answers so the share dialog,
 * the Request card and Settings → Labs show the truth.
 */

import { useSyncExternalStore } from "react";

import type { GuestLink, GuestSharing, ProtoError, ThreadId } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { getClient, getState, openThread, pushToast } from "@/lib/store/appStore";
import { createFrontState } from "@/lib/store/frontState";
import { splitThreadId } from "@/lib/store/machines";

export type GuestState = {
  /** Whether Settings → Labs → Guest links is on; `null` until loaded. */
  settingsEnabled: boolean | null;
  settingsLoading: boolean;
  settingsSaving: boolean;
  /** Per-thread sharing answers, keyed by thread id. */
  sharing: Record<string, GuestSharing>;
  sharingLoading: Record<string, boolean>;
  /** The thread whose share dialog is open. */
  dialogThreadId: ThreadId | null;
  creating: Record<string, boolean>;
  stopping: Record<string, boolean>;
  /** Request ids whose Send or Dismiss is in flight. */
  answering: Record<string, boolean>;
  /**
   * The last failure, kept as the error itself so a client-written kind
   * (not connected, timed out) is worded again on a language switch; show it
   * with {@link guestErrorText}.
   */
  error: ProtoError | null;
};

const initialState: GuestState = {
  settingsEnabled: null,
  settingsLoading: false,
  settingsSaving: false,
  sharing: {},
  sharingLoading: {},
  dialogThreadId: null,
  creating: {},
  stopping: {},
  answering: {},
  error: null,
};

const front = createFrontState(initialState);

/** The words for a toast, fixed when it is raised. */
function describe(error: unknown): string {
  return errorWords(toProtoError(error)).message;
}

/** The words for the error the store holds, in the active language. */
export function guestErrorText(error: ProtoError): string {
  return errorWords(error).message;
}

export function getGuestState(): GuestState {
  return front.read();
}

export function subscribeGuest(listener: () => void): () => void {
  return front.subscribe(listener);
}

/** Re-renders the caller when any part of the guest state changes. */
export function useGuest(): GuestState {
  return useSyncExternalStore(subscribeGuest, getGuestState, getGuestState);
}

/** Clears the store between tests. */
export function resetGuestStoreForTests(): void {
  front.reset();
}

/** Reads the machine-wide setting once per mount. */
export async function loadGuestSettings(): Promise<void> {
  const { read, update } = front.here();
  if (read().settingsLoading) return;
  update({ settingsLoading: true });
  try {
    const response = await getClient().request({ type: "get_guest_settings" });
    if (response.type === "guest_settings") {
      update({ settingsLoading: false, settingsEnabled: response.settings.enabled });
    } else {
      update({ settingsLoading: false });
    }
  } catch (error) {
    update({ settingsLoading: false, error: toProtoError(error) });
  }
}

/** Turns guest links on or off for this machine. */
export async function setGuestLinksEnabled(enabled: boolean): Promise<boolean> {
  const { update } = front.here();
  update({ settingsSaving: true, error: null });
  try {
    const response = await getClient().request({ type: "set_guest_settings", enabled });
    if (response.type === "guest_settings") {
      update({ settingsSaving: false, settingsEnabled: response.settings.enabled });
      return response.settings.enabled === enabled;
    }
    update({ settingsSaving: false });
    return false;
  } catch (error) {
    update({ settingsSaving: false, error: toProtoError(error) });
    pushToast({
      variant: "error",
      title: i18n.t("shell:guest.settingsFailed"),
      description: describe(error),
    });
    return false;
  }
}

/** An error for the dialog, while it still shows the thread that failed. */
function errorFor(
  { dialogThreadId }: GuestState,
  threadId: ThreadId,
  error: unknown,
): { error: ProtoError } | object {
  return dialogThreadId === threadId ? { error: toProtoError(error) } : {};
}

/** Reads whether one thread already has a link. */
export async function loadGuestSharing(threadId: ThreadId): Promise<void> {
  const { read, update } = front.here();
  if (read().sharingLoading[threadId]) return;
  update({ sharingLoading: { ...read().sharingLoading, [threadId]: true } });
  try {
    const response = await getClient().request({
      type: "get_guest_sharing",
      thread_id: threadId,
    });
    if (response.type === "guest_sharing") {
      update({
        sharingLoading: { ...read().sharingLoading, [threadId]: false },
        sharing: { ...read().sharing, [threadId]: response.sharing },
      });
    } else {
      update({ sharingLoading: { ...read().sharingLoading, [threadId]: false } });
    }
  } catch (error) {
    update({
      sharingLoading: { ...read().sharingLoading, [threadId]: false },
      ...errorFor(read(), threadId, error),
    });
  }
}

/** Opens the share dialog for one thread and reads its current link. */
export function openGuestShare(threadId: ThreadId): void {
  // A link is shared by the thread's own computer, through the computer in
  // front's connection (ADR-115): a row of another computer opens there first.
  const { machine, threadId: own } = splitThreadId(threadId);
  if (machine !== null && machine !== getState().focus) {
    openThread(threadId);
    if (getState().focus !== machine) return;
  }
  threadId = own;
  front.here().update({ dialogThreadId: threadId, error: null });
  void loadGuestSettings();
  void loadGuestSharing(threadId);
}

export function closeGuestShare(): void {
  front.here().update({ dialogThreadId: null });
}

/** Creates a new link, ending the thread's previous one. */
export async function shareThreadWithGuest(threadId: ThreadId): Promise<GuestLink | null> {
  const { read, update } = front.here();
  update({ creating: { ...read().creating, [threadId]: true }, error: null });
  try {
    const response = await getClient().request({
      type: "share_thread_with_guest",
      thread_id: threadId,
    });
    if (response.type === "guest_sharing") {
      const { sharing } = response;
      update({
        sharing: { ...read().sharing, [sharing.thread_id]: sharing },
        creating: { ...read().creating, [sharing.thread_id]: false },
      });
      return response.sharing.link;
    }
    update({ creating: { ...read().creating, [threadId]: false } });
    return null;
  } catch (error) {
    update({
      creating: { ...read().creating, [threadId]: false },
      ...errorFor(read(), threadId, error),
    });
    return null;
  }
}

/** Ends the thread's link and deletes its waiting files. */
export async function stopGuestSharing(threadId: ThreadId): Promise<boolean> {
  const { read, update } = front.here();
  update({ stopping: { ...read().stopping, [threadId]: true }, error: null });
  try {
    await getClient().request({ type: "stop_guest_sharing", thread_id: threadId });
    update({
      stopping: { ...read().stopping, [threadId]: false },
      sharing: {
        ...read().sharing,
        [threadId]: {
          thread_id: threadId,
          links_enabled: read().settingsEnabled ?? true,
          link: null,
        },
      },
    });
    return true;
  } catch (error) {
    update({
      stopping: { ...read().stopping, [threadId]: false },
      ...errorFor(read(), threadId, error),
    });
    return false;
  }
}

/** Runs one waiting guest message as a normal turn. */
export async function sendGuestRequest(threadId: ThreadId, requestId: string): Promise<boolean> {
  const { read, update } = front.here();
  update({ answering: { ...read().answering, [requestId]: true } });
  try {
    await getClient().request({
      type: "send_guest_request",
      thread_id: threadId,
      request_id: requestId,
    });
    update({ answering: { ...read().answering, [requestId]: false } });
    return true;
  } catch (error) {
    update({ answering: { ...read().answering, [requestId]: false } });
    pushToast({
      variant: "error",
      title: i18n.t("shell:guest.sendFailed"),
      description: describe(error),
    });
    return false;
  }
}

/** Discards one waiting guest message and its files. */
export async function dismissGuestRequest(threadId: ThreadId, requestId: string): Promise<boolean> {
  const { read, update } = front.here();
  update({ answering: { ...read().answering, [requestId]: true } });
  try {
    await getClient().request({
      type: "dismiss_guest_request",
      thread_id: threadId,
      request_id: requestId,
    });
    update({ answering: { ...read().answering, [requestId]: false } });
    return true;
  } catch (error) {
    update({ answering: { ...read().answering, [requestId]: false } });
    pushToast({
      variant: "error",
      title: i18n.t("shell:guest.dismissFailed"),
      description: describe(error),
    });
    return false;
  }
}

/** Copies the link when this daemon still holds its token. */
export async function copyGuestLink(link: GuestLink): Promise<boolean> {
  if (!link.url) return false;
  try {
    await navigator.clipboard.writeText(link.url);
    return true;
  } catch {
    return false;
  }
}
