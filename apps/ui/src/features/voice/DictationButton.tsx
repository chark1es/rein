import { Loader2Icon, MicIcon, SquareIcon, Trash2Icon } from "lucide-react";
import { type RefObject, useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import { Tip } from "@/components/ui/tooltip";
import {
  getLocalSpeech,
  hostCanTranscribe,
  useLocalSpeech,
  useLocalSpeechData,
} from "@/features/localSpeech/store";
import { insertionPoint } from "@/lib/caret";
import { formatNumber, i18n } from "@/lib/i18n";
import { titleWithShortcut } from "@/lib/keybindings";
import { OPEN_LAYER } from "@/lib/openLayer";
import { isImeKey } from "@/lib/softwareKeyboard";
import { navigate, pushToast } from "@/lib/store/appStore";
import type { ToastId } from "@/lib/toast";
import { cn } from "@/lib/utils";

import {
  chooseForRecording,
  dropFailedRecording,
  enterRecordingScope,
  failedRecordingDraft,
  failedRecordingScope,
  getHostDictationState,
  hostDictationReady,
  keepFailedRecording,
  leaveRecordingScope,
  setFailedRecordingToast,
  takeFailedRecording,
  useHostDictation,
  useHostDictationData,
  useKeptRecording,
} from "./dictationStore";
import {
  canRecord,
  chooseDictationEngine,
  type DictationChoice,
  speechRecognitionCtor,
  useBrowserSpeechBroken,
  useDictationPreference,
} from "./engine";
import { insertTranscript } from "./insert";
import { type PolishCallbacks, polishDictation } from "./polish";
import { stopReadAloud } from "./readAloud";
import {
  type DictationCut,
  type DictationFailure,
  type DictationPhase,
  type DictationSession,
  prepareHostDictation,
  retryTranscription,
  startDictation,
} from "./session";
import type { DictationProject } from "./voiceWords";
import { keepScreenAwake } from "./wakeLock";

/** The window event the dictation shortcut raises; the active composer listens. */
export const DICTATE_EVENT = "rein:dictate";

/** The engine dictation would use on this device for the connected host. */
export function useDictationChoice(): DictationChoice {
  useHostDictationData();
  useLocalSpeechData();
  const localSpeech = useLocalSpeech((state) => state.view);
  const preference = useDictationPreference();
  const broken = useBrowserSpeechBroken();
  const hostSettings = useHostDictation((state) => state.settings);
  return chooseDictationEngine(preference, {
    browserSpeech: !broken && speechRecognitionCtor() !== null,
    recorder: canRecord(),
    hostReady: hostCanTranscribe(localSpeech, hostDictationReady(hostSettings)),
  });
}

/** The language the host was told is spoken; `null` while its model detects it. */
function hostLanguage(): string | null {
  const local = getLocalSpeech().view;
  if (local?.selected) return local.language;
  return getHostDictationState().settings?.language ?? null;
}

function openVoiceSettings(): void {
  navigate({ kind: "placeholder", surface: "settings", path: "/settings/voice" });
}

/**
 * Says why dictation failed. A failure whose recording is kept (one that may
 * pass: a timeout, a lost connection, a server error) offers Try again
 * (`retry`), which sends that same recording again, and says the mic does
 * the same while it is kept. A settings conflict offers Voice settings
 * and keeps the recording for the mic on return. Answers the toast's id.
 */
function reportFailure(
  failure: DictationFailure,
  retry?: () => void,
  recordingId?: number,
): ToastId | null {
  const t = i18n.getFixedT(null, "composer", "dictation");
  if (failure.kind === "permission") {
    return pushToast({ variant: "error", title: t("failed"), description: t("micDenied") });
  }
  if (failure.kind === "noMicrophone") {
    return pushToast({ variant: "error", title: t("failed"), description: t("noMicrophone") });
  }
  if (failure.kind === "muted") {
    return pushToast({ variant: "error", title: t("failed"), description: t("muted") });
  }
  if (failure.kind === "service") {
    return pushToast({ variant: "error", title: t("failed"), description: t("serviceDown") });
  }
  if (failure.kind === "tooLarge" || failure.kind === "unreadable") {
    return pushToast({ variant: "error", title: t("failed"), description: t(failure.kind) });
  }
  if (failure.kind === "interrupted") {
    return pushToast({
      variant: "error",
      title: t("failed"),
      description: t(retry ? "interruptedKept" : "interrupted"),
      ...(retry ? { action: { label: t("tryAgain"), onClick: retry } } : {}),
    });
  }
  const conflict = failure.kind === "host" && failure.conflict;
  const description =
    failure.kind === "disconnected"
      ? t("connectionLost")
      : [failure.message, failure.hint, retry ? t(conflict ? "keptConflict" : "kept") : null]
          .filter(Boolean)
          .join(" ");
  return pushToast({
    variant: "error",
    title: t("failed"),
    ...(description ? { description } : {}),
    action:
      conflict && recordingId !== undefined
        ? {
            label: t("openSettings"),
            onClick: () => {
              if (chooseForRecording(recordingId)) openVoiceSettings();
            },
          }
        : retry
          ? { label: t("tryAgain"), onClick: retry }
          : { label: t("openSettings"), onClick: openVoiceSettings },
  });
}

/** The transcript went in as heard: the cleanup model did not answer. */
function reportCleanupFailure(message: string | null): void {
  const t = i18n.getFixedT(null, "composer", "dictation");
  pushToast({
    variant: "info",
    title: t("notCleaned"),
    description: message ?? t("notCleanedOffline"),
    action: { label: t("openSettings"), onClick: openVoiceSettings },
  });
}

function elapsedLabel(ms: number): string {
  const seconds = Math.floor(ms / 1000);
  const minutes = Math.floor(seconds / 60);
  return `${formatNumber(minutes)}:${String(seconds % 60).padStart(2, "0")}`;
}

/**
 * The composer's microphone. Press it (or the dictation shortcut) to start,
 * again to stop; Esc discards. The transcript goes in at the cursor and is
 * never sent by itself. Hidden when this device has no engine; Settings →
 * Voice says why.
 *
 * Switching threads (a new `scope`) discards a recording in progress: the
 * microphone is released, the host deletes any upload, and a transcript never
 * lands in a draft the person is not looking at. The host going offline does
 * not: the recording is made here and needs the host only once it is stopped;
 * stopped while the host is still away, it is kept as below. The screen stays
 * on while it listens.
 *
 * A recording the host failed to transcribe for a reason that may pass (a
 * relay blip, a provider error, a timeout, the connection dropping while it
 * was on its way) is kept on this device for ten minutes. The failure
 * offers Try again, and while it is kept the mic sends that recording
 * again instead of starting a new one (as T3 Code does), so it can be
 * retried after the toast has gone. A settings conflict offers Voice settings
 * and keeps the recording while the person restores the choice and returns
 * to this draft. Otherwise closing the composer drops it. Moving to another
 * draft or leaving the account also drops it.
 *
 * Opening or closing a queued message (`draft`) puts another text in the same
 * box: a recording goes on, and its words go to `onElsewhere` rather than into
 * a message they were not spoken for (ADR-310).
 */
export function DictationButton({
  scope,
  draft = null,
  onElsewhere,
  project = null,
  target,
  onChange,
  disabled,
  active,
  className,
  size,
}: {
  /**
   * Whose draft the box shows now (a thread, or a new-thread slot). The box
   * is reused when the draft behind it changes; a new value discards a
   * recording started for the old one.
   */
  scope: string;
  /** Which text of that scope has the box: a queued message's id, or null for its draft. */
  draft?: string | null;
  /** Takes words spoken for a `draft` that no longer has the box. */
  onElsewhere?: (words: string) => void;
  /** Where the words are for: its host's and project's spellings apply (ADR-282). */
  project?: DictationProject | null;
  /** The text box the transcript goes into. */
  target: RefObject<HTMLTextAreaElement | null>;
  /** Saves the new draft text; the button puts the cursor back after it. */
  onChange: (value: string) => void;
  disabled: boolean;
  /** Whether this composer owns the dictation shortcut right now. */
  active: boolean;
  className?: string;
  size?: number;
}) {
  const { t } = useTranslation("composer");
  const choice = useDictationChoice();
  const hostPending = useHostDictation((state) => !state.loaded && !state.error);
  const kept = useKeptRecording(scope);
  const [phase, setPhase] = useState<DictationPhase | null>(null);
  const [startedAt, setStartedAt] = useState(0);
  const [now, setNow] = useState(0);
  const session = useRef<DictationSession | null>(null);
  /** The scope the running session was started for. */
  const sessionScope = useRef<string | null>(null);
  /** The `draft` it was started for. */
  const sessionDraft = useRef<string | null>(null);
  const button = useRef<HTMLButtonElement | null>(null);
  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;
  // Read during render: a callback arriving between a scope change and the
  // effect that discards it still sees the new scope and drops its text.
  const scopeRef = useRef(scope);
  scopeRef.current = scope;
  const draftRef = useRef(draft);
  draftRef.current = draft;
  const onElsewhereRef = useRef(onElsewhere);
  onElsewhereRef.current = onElsewhere;
  const projectRef = useRef(project);
  projectRef.current = project;

  const end = useCallback(() => {
    session.current = null;
    sessionScope.current = null;
    setPhase(null);
  }, []);

  const discard = useCallback(() => {
    session.current?.discard();
    end();
  }, [end]);

  const insert = useCallback(
    (text: string) => {
      const sameScope = sessionScope.current === scopeRef.current;
      const sameDraft = sessionDraft.current === draftRef.current;
      end();
      if (!sameScope) return;
      const box = target.current;
      // The focus is the mic's, the box's or nobody's: the button gave it up
      // when it was disabled to transcribe. Anywhere else, the person moved on.
      const focusFree = () => {
        const active = document.activeElement;
        return active === null || active === document.body || active === button.current;
      };
      if (!text.trim()) {
        // Silence, or the wrong microphone: say so instead of just stopping.
        pushToast({
          variant: "info",
          title: i18n.t("composer:dictation.nothingHeard"),
          description: i18n.t("composer:dictation.nothingHeardHint"),
        });
        if (document.activeElement === button.current) box?.focus();
        return;
      }
      if (!sameDraft && onElsewhereRef.current) {
        onElsewhereRef.current(text.trim());
        return;
      }
      if (!box) return;
      const at = insertionPoint(box);
      const next = insertTranscript(box.value, at.start, at.end, text);
      onChangeRef.current(next.value);
      requestAnimationFrame(() => {
        // The words may have been typed over by now, or another field is in use.
        if (box.value !== next.value) return;
        if (document.activeElement !== box) {
          if (!focusFree()) return;
          box.focus();
        }
        box.setSelectionRange(next.caret, next.caret);
      });
    },
    [end, target],
  );

  /** The callbacks every session of this button reports to. */
  const sessionCallbacks = useCallback(
    (startedScope: string): PolishCallbacks => ({
      onPhase: (next) => {
        if (next === "listening") {
          const started = Date.now();
          setStartedAt(started);
          setNow(started);
        }
        setPhase(next);
      },
      onText: insert,
      onCleanupFailed: reportCleanupFailure,
      onCut: (why: DictationCut) =>
        pushToast({
          variant: "info",
          title: i18n.t(`composer:dictation.cut.${why}`),
          description: i18n.t("composer:dictation.cut.hint"),
        }),
      onFailure: (failure: DictationFailure) => {
        const failedDraft = sessionDraft.current;
        end();
        const recording = "recording" in failure ? failure.recording : null;
        const conflict = failure.kind === "host" && failure.conflict;
        const id = recording
          ? keepFailedRecording(recording, startedScope, failedDraft, conflict)
          : null;
        if (id === null) {
          reportFailure(failure);
          return;
        }
        // The action is bound to this recording: a later one never goes
        // out in its place.
        const toast = reportFailure(failure, () => retryRef.current(startedScope, id), id);
        if (toast !== null) setFailedRecordingToast(id, toast);
      },
    }),
    [end, insert],
  );

  /**
   * Sends the kept recording for `retryScope` (recording `id`, when the
   * press came from its toast) again, if this scope still shows. Its words are for
   * the text it was spoken for, whatever has the box by now.
   */
  const retry = useCallback(
    (retryScope: string, id?: number) => {
      // Gone (the composer closed), busy, or showing another draft: nothing
      // to put the text in.
      if (!mounted.current || session.current || retryScope !== scopeRef.current) return;
      const spokenFor = failedRecordingDraft();
      const recording = takeFailedRecording(retryScope, id);
      if (!recording) return;
      sessionScope.current = retryScope;
      sessionDraft.current = spokenFor;
      setPhase("transcribing");
      const words = projectRef.current;
      const startedSession = polishDictation(
        (callbacks) => retryTranscription(recording, callbacks, words?.path),
        { language: hostLanguage(), project: words },
        sessionCallbacks(retryScope),
      );
      // The retry may have failed synchronously and already called end().
      if (sessionScope.current === retryScope) session.current = startedSession;
    },
    [sessionCallbacks],
  );
  const retryRef = useRef(retry);
  retryRef.current = retry;

  const toggle = useCallback(() => {
    if (session.current) {
      if (phase === "listening" || phase === "starting") session.current.finish();
      return;
    }
    if (!choice.engine) {
      // The host's dictation settings have not answered yet: "not set up"
      // would be a guess, so the press waits for them instead.
      if (hostPending && choice.reason === "hostNotSetUp") return;
      pushToast({
        variant: "info",
        title: t("dictation.unavailable"),
        action: { label: t("dictation.openSettings"), onClick: openVoiceSettings },
      });
      return;
    }
    if (disabled) return;
    // A recording kept for this draft goes again before a new one starts.
    if (failedRecordingScope() === scope) {
      retry(scope);
      return;
    }
    setPhase("starting");
    const language =
      (typeof navigator !== "undefined" && navigator.language) || i18n.language || "en";
    sessionScope.current = scope;
    sessionDraft.current = draftRef.current;
    // A new recording replaces one kept for another draft.
    dropFailedRecording();
    // The microphone would hear a reply being read aloud.
    stopReadAloud();
    const engine = choice.engine;
    const words = projectRef.current;
    const startedSession = polishDictation(
      (callbacks) => startDictation(engine, language, callbacks, words?.path),
      { language: engine === "browser" ? language : hostLanguage(), project: words },
      sessionCallbacks(scope),
    );
    if (sessionScope.current === scope) session.current = startedSession;
  }, [
    choice.engine,
    choice.reason,
    disabled,
    hostPending,
    phase,
    retry,
    scope,
    sessionCallbacks,
    t,
  ]);

  // The shortcut reaches only the composer that owns the screen.
  useEffect(() => {
    if (!active) return;
    const handler = () => toggle();
    window.addEventListener(DICTATE_EVENT, handler);
    return () => window.removeEventListener(DICTATE_EVENT, handler);
  }, [active, toggle]);

  // Esc discards before anything else sees it (a sheet, the edit bar), but not
  // the Esc of an input method, or of a dialog or menu open over the box.
  useEffect(() => {
    if (!phase) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || isImeKey(event)) return;
      const layers = document.querySelectorAll(OPEN_LAYER);
      if ([...layers].some((layer) => !layer.contains(button.current))) return;
      event.preventDefault();
      event.stopPropagation();
      discard();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [phase, discard]);

  // The timer beside the stop button; one tick a second, only while listening.
  useEffect(() => {
    if (phase !== "listening") return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [phase]);

  // Offline: a finished recording, on its way to the host or stopped while
  // it is away, is kept for Try again (`suspend` fails it as `disconnected`).
  // One still being made goes on.
  useEffect(() => {
    if (disabled && phase === "transcribing") session.current?.suspend();
  }, [disabled, phase]);
  const awake = phase === "starting" || phase === "listening";
  useEffect(() => {
    if (!awake) return;
    return keepScreenAwake();
  }, [awake]);
  const shownScope = useRef(scope);
  useEffect(() => {
    if (session.current && sessionScope.current !== scope) discard();
    if (shownScope.current !== scope) leaveRecordingScope(shownScope.current);
    if (active && scope) enterRecordingScope(scope);
    shownScope.current = scope;
  }, [active, scope, discard]);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      session.current?.discard();
      // A conflict's Voice settings action keeps the recording for this draft.
      leaveRecordingScope(scopeRef.current);
    };
  }, []);

  if (!choice.engine && !phase) return null;

  const prepare = () => {
    if (!disabled && !phase && !kept && choice.engine === "host") prepareHostDictation();
  };
  const listening = phase === "listening" || phase === "starting";
  const transcribing = phase === "transcribing";
  const label = listening
    ? t("dictation.stop")
    : transcribing
      ? t("dictation.transcribing")
      : kept
        ? t("dictation.sendAgain")
        : t("dictation.start");
  const iconSize = size ?? 16;

  return (
    <span className="flex items-center gap-1">
      <Tip
        label={
          listening
            ? `${label} · ${t("dictation.escDiscards")}`
            : titleWithShortcut(label, "composer.dictate")
        }
      >
        <button
          ref={button}
          type="button"
          className={cn("q-ibtn", listening && "text-accent-tx", className)}
          disabled={(disabled && !phase) || transcribing}
          onPointerEnter={prepare}
          onFocus={prepare}
          onClick={toggle}
          aria-label={label}
          aria-pressed={listening}
        >
          {transcribing ? (
            <Loader2Icon
              className="q-icon motion-safe:animate-spin"
              strokeWidth={1.5}
              style={{ width: iconSize, height: iconSize }}
              aria-hidden
            />
          ) : listening ? (
            <SquareIcon
              className="q-icon"
              strokeWidth={2}
              fill="currentColor"
              style={{ width: iconSize - 4, height: iconSize - 4 }}
              aria-hidden
            />
          ) : (
            <MicIcon
              className="q-icon"
              strokeWidth={1.5}
              style={{ width: iconSize, height: iconSize }}
              aria-hidden
            />
          )}
        </button>
      </Tip>
      {!phase && kept?.conflict ? (
        <Tip label={t("dictation.recordAgain")}>
          <button
            type="button"
            className={cn("q-ibtn", className)}
            disabled={disabled}
            aria-label={t("dictation.recordAgain")}
            onClick={() => {
              if (session.current || !takeFailedRecording(scope, kept.id)) return;
              button.current?.focus();
              toggle();
            }}
          >
            <Trash2Icon
              className="q-icon"
              strokeWidth={1.5}
              style={{ width: iconSize, height: iconSize }}
              aria-hidden
            />
          </button>
        </Tip>
      ) : null}
      <span className={listening ? "q-faint text-small" : "sr-only"} aria-live="polite">
        {listening ? (
          <SwapLabel
            labels={[t("dictation.starting"), t("dictation.listening")]}
            on={phase === "listening"}
          />
        ) : transcribing ? (
          t("dictation.transcribing")
        ) : null}
      </span>
      {listening ? (
        <span className="q-num q-faint text-small" aria-live="off">
          {elapsedLabel(phase === "starting" ? 0 : Math.max(0, now - startedAt))}
        </span>
      ) : null}
    </span>
  );
}
