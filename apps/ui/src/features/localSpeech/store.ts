import { useEffect, useSyncExternalStore } from "react";

import type { LocalSpeechModel, LocalSpeechRequest, LocalSpeechView, ProtoError } from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { getClient, useApp } from "@/lib/store/appStore";
import { frontOwner } from "@/lib/store/pageOwner";

/**
 * The speech models the computer in front downloads and runs itself
 * (docs/local-speech.md). Read with `view`; every change needs `admin`.
 */
export type LocalSpeechState = {
  /** `null` until it answers, and for a daemon without local speech. */
  view: LocalSpeechView | null;
  /** A change is on its way to the computer. */
  busy: boolean;
  error: ProtoError | null;
};

const initialState: LocalSpeechState = { view: null, busy: false, error: null };

let state = initialState;
/** Grows with each request, so an answer that was overtaken is dropped. */
let latest = 0;
/** The request that is reading now, so a slow answer is waited for. */
let reading = 0;
/** The computer `state` is about; `undefined` before the first read. */
let subject: string | undefined;
const listeners = new Set<() => void>();

function patch(next: Partial<LocalSpeechState>): void {
  state = { ...state, ...next };
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function getLocalSpeech(): LocalSpeechState {
  return state;
}

/** `selector` must return something it did not build: a part of the state. */
export function useLocalSpeech<T>(selector: (value: LocalSpeechState) => T): T {
  return useSyncExternalStore(
    subscribe,
    () => selector(state),
    () => selector(state),
  );
}

/** Exposed for tests; production never calls it. */
export function resetLocalSpeechForTests(next: Partial<LocalSpeechState> = {}): void {
  latest += 1;
  subject = undefined;
  state = { ...initialState, ...next };
  for (const listener of listeners) listener();
}

async function send(request: LocalSpeechRequest): Promise<void> {
  latest += 1;
  const mine = latest;
  try {
    const response = await getClient().request({ type: "local_speech", request });
    if (mine === latest) patch({ view: response.view, busy: false, error: null });
  } catch (error) {
    if (mine === latest) patch({ busy: false, error: toProtoError(error) });
  }
}

/** Reads the models and any download's progress. Never overtakes a change. */
export async function refreshLocalSpeech(): Promise<void> {
  if (state.busy || (reading !== 0 && reading === latest)) return;
  const read = send({ type: "status" });
  const mine = latest;
  reading = mine;
  await read;
  if (reading === mine) reading = 0;
}

async function change(request: LocalSpeechRequest): Promise<void> {
  if (state.busy) return;
  patch({ busy: true, error: null });
  await send(request);
}

export function downloadSpeechModel(modelId: string): Promise<void> {
  return change({ type: "download", model_id: modelId });
}

export function cancelSpeechDownload(): Promise<void> {
  return change({ type: "cancel_download" });
}

export function removeSpeechModel(model: LocalSpeechModel): Promise<void> {
  return change({
    type: model.state === "absent" ? "remove_partial" : "remove",
    model_id: model.id,
  });
}

/** Picks the model dictation uses on that computer; `null` stops using one. */
export function pickSpeechModel(modelId: string | null, language: string | null): Promise<void> {
  return change({ type: "configure", model_id: modelId, language });
}

/** Reads the models once the connection is up, and again for another computer. */
export function useLocalSpeechData(): void {
  const online = useApp((app) => app.connection.status === "online");
  // Another computer can take the place of the one paired directly, under one key.
  const focus = useApp((app) => `${app.focus ?? ""} ${frontOwner()}`);
  useEffect(() => {
    if (!online) return;
    if (subject !== focus) {
      // What another computer said must not decide where this one's audio goes.
      if (subject !== undefined) {
        latest += 1;
        patch(initialState);
      }
      subject = focus;
    }
    void refreshLocalSpeech();
  }, [online, focus]);
}

/** The picked model, when that computer still has it on its list. */
export function pickedSpeechModel(value: LocalSpeechState): LocalSpeechModel | null {
  const view = value.view;
  return view?.models.find((model) => model.id === view.selected) ?? null;
}

/**
 * Whether the host can transcribe. A picked model decides alone: while it
 * cannot run, the host does not fall back to a service (`serviceReady`).
 */
export function hostCanTranscribe(view: LocalSpeechView | null, serviceReady: boolean): boolean {
  if (view?.choice_required) return false;
  if (!view?.selected) return serviceReady;
  return view.models.some((model) => model.id === view.selected && model.state === "ready");
}
