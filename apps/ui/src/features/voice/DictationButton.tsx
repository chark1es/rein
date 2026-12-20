import { Loader2Icon, MicIcon, SquareIcon } from "lucide-react";
import { type RefObject, useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";
import { formatNumber, i18n } from "@/lib/i18n";
import { titleWithShortcut } from "@/lib/keybindings";
import { navigate, pushToast } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

import {
  dropFailedRecording,
  failedRecordingScope,
  hostDictationReady,
  keepFailedRecording,
  takeFailedRecording,
  useHostDictation,
  useHostDictationData,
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
import {
  type DictationFailure,
  type DictationPhase,
  type DictationSession,
  retryTranscription,
  startDictation,
} from "./session";

/** The window event the dictation shortcut raises; the active composer listens. */
export const DICTATE_EVENT = "rein:dictate";

/** The engine dictation would use on this device for the connected host. */
export function useDictationChoice(): DictationChoice {
  useHostDictationData();
  const preference = useDictationPreference();
  const broken = useBrowserSpeechBroken();
  const hostSettings = useHostDictation((state) => state.settings);
  return chooseDictationEngine(preference, {
    browserSpeech: !broken && speechRecognitionCtor() !== null,
    recorder: canRecord(),
    hostReady: hostDictationReady(hostSettings),
  });
}

function openVoiceSettings(): void {
  navigate({ kind: "placeholder", surface: "settings", path: "/settings/voice" });
}

/**
 * Says why dictation failed. A host failure with its recording kept offers
 * Try again (`retry`), which sends the same recording again; otherwise it
 * points at Voice settings.
 */
function reportFailure(failure: DictationFailure, retry?: () => void): void {
  const t = i18n.getFixedT(null, "composer", "dictation");
  if (failure.kind === "permission") {
    pushToast({ variant: "error", title: t("failed"), description: t("micDenied") });
    return;
  }
  if (failure.kind === "noMicrophone") {
    pushToast({ variant: "error", title: t("failed"), description: t("noMicrophone") });
    return;
  }
  if (failure.kind === "interrupted") {
    pushToast({ variant: "error", title: t("failed"), description: t("interrupted") });
    return;
  }
  if (failure.kind === "service") {
    pushToast({ variant: "error", title: t("failed"), description: t("serviceDown") });
    return;
  }
  const description = [failure.message, failure.hint].filter(Boolean).join(" ");
  pushToast({
    variant: "error",
    title: t("failed"),
    ...(description ? { description } : {}),
    action: retry
      ? { label: t("tryAgain"), onClick: retry }
      : { label: t("openSettings"), onClick: openVoiceSettings },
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
 * Switching threads (a new `scope`), or the host going offline, discards a
 * recording in progress: the microphone is released, the host deletes any
 * upload, and a transcript never lands in a draft the person is not looking
 * at.
 *
 * A recording the host failed to transcribe (a relay blip, a provider
 * error, a timeout) is kept on this device for a while, and the failure
 * offers Try again, which sends it again rather than losing what was said.
 * Starting a new recording or moving to another draft drops it.
 */
export function DictationButton({
  scope,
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
  const [phase, setPhase] = useState<DictationPhase | null>(null);
  const [startedAt, setStartedAt] = useState(0);
  const [now, setNow] = useState(0);
  const session = useRef<DictationSession | null>(null);
  /** The scope the running session was started for. */
  const sessionScope = useRef<string | null>(null);
  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;
  // Read during render: a callback arriving between a scope change and the
  // effect that discards it still sees the new scope and drops its text.
  const scopeRef = useRef(scope);
  scopeRef.current = scope;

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
      const sameDraft = sessionScope.current === scopeRef.current;
      end();
      if (!sameDraft) return;
      const box = target.current;
      if (!box || !text.trim()) return;
      const next = insertTranscript(box.value, box.selectionStart, box.selectionEnd, text);
      onChangeRef.current(next.value);
      requestAnimationFrame(() => {
        box.focus();
        box.setSelectionRange(next.caret, next.caret);
      });
    },
    [end, target],
  );

  /** The callbacks every session of this button reports to. */
  const sessionCallbacks = useCallback(
    (startedScope: string) => ({
      onPhase: setPhase,
      onText: insert,
      onFailure: (failure: DictationFailure) => {
        end();
        if (failure.kind === "host" && failure.recording) {
          keepFailedRecording(failure.recording, startedScope);
          reportFailure(failure, () => retryRef.current(startedScope));
          return;
        }
        reportFailure(failure);
      },
    }),
    [end, insert],
  );

  /** Sends the kept recording for `retryScope` again, if this draft still shows. */
  const retry = useCallback(
    (retryScope: string) => {
      // Gone (the composer closed), busy, or showing another draft: nothing
      // to put the text in.
      if (!mounted.current || session.current || retryScope !== scopeRef.current) return;
      const recording = takeFailedRecording(retryScope);
      if (!recording) return;
      sessionScope.current = retryScope;
      setPhase("transcribing");
      session.current = retryTranscription(recording, sessionCallbacks(retryScope));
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
    const started = Date.now();
    setStartedAt(started);
    setNow(started);
    setPhase("starting");
    const language =
      (typeof navigator !== "undefined" && navigator.language) || i18n.language || "en";
    sessionScope.current = scope;
    // A new recording replaces one kept for Try again.
    dropFailedRecording();
    session.current = startDictation(choice.engine, language, sessionCallbacks(scope));
  }, [choice.engine, choice.reason, disabled, hostPending, phase, scope, sessionCallbacks, t]);

  // The shortcut reaches only the composer that owns the screen.
  useEffect(() => {
    if (!active) return;
    const handler = () => toggle();
    window.addEventListener(DICTATE_EVENT, handler);
    return () => window.removeEventListener(DICTATE_EVENT, handler);
  }, [active, toggle]);

  // Esc discards before anything else sees it (a sheet, the edit bar).
  useEffect(() => {
    if (!phase) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing) return;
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

  // Offline or another thread: stop cleanly, keep nothing.
  useEffect(() => {
    if (disabled && session.current) discard();
  }, [disabled, discard]);
  const shownScope = useRef(scope);
  useEffect(() => {
    if (session.current && sessionScope.current !== scope) discard();
    // Moving away from a draft drops the recording kept for it.
    if (shownScope.current !== scope && failedRecordingScope() === shownScope.current) {
      dropFailedRecording();
    }
    shownScope.current = scope;
  }, [scope, discard]);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      session.current?.discard();
    };
  }, []);

  if (!choice.engine && !phase) return null;

  const listening = phase === "listening" || phase === "starting";
  const transcribing = phase === "transcribing";
  const label = listening
    ? t("dictation.stop")
    : transcribing
      ? t("dictation.transcribing")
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
          type="button"
          className={cn("q-ibtn", listening && "text-accent-tx", className)}
          disabled={(disabled && !phase) || transcribing}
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
      {listening ? (
        <span className="q-num q-faint text-small" aria-live="off">
          {elapsedLabel(Math.max(0, now - startedAt))}
        </span>
      ) : null}
      <span className="sr-only" aria-live="polite">
        {listening ? t("dictation.listening") : transcribing ? t("dictation.transcribing") : ""}
      </span>
    </span>
  );
}
