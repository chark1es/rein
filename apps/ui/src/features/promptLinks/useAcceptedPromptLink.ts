/**
 * Fills the new-thread draft from a prompt link the person accepted.
 *
 * The draft was opened for that link (`handToDraft` names its target), so
 * another draft never takes it. The prompt goes in first, below any text the
 * draft already holds. Then the harness, and once that harness's own list is
 * read, the model: a link can only pick a model the list offers, never type
 * one in. A list still being read is waited for, but not forever. Whatever is
 * not available here is said, and the draft keeps its own choice. The person
 * reads it over and presses Start; nothing here can.
 */
import { useEffect, useReducer, useRef } from "react";

import type { HarnessKind, HarnessModel } from "@/gen";
import { harnessLabel } from "@/lib/entities";
import { translateNamespace } from "@/lib/i18n";
import { type NewThreadTarget, pushToast } from "@/lib/store/appStore";
import {
  type AcceptedPromptLink,
  acceptedPromptLink,
  handToDraft,
  useAcceptedLink,
} from "./offers";

/**
 * How long a link's model may wait for the harness's list: past the daemon's
 * slowest detection (45 s) and the model store's one re-read of a list that got
 * stuck (`STUCK_REREAD_MS`). After it, the draft keeps its own model.
 */
export const MODEL_WAIT_MS = 55_000;

/** A redraw across the phone breakpoint must keep the person's choices,
 * the original deadline and the fact that the text was already inserted. */
type Progress = {
  deadline: number;
  waitingOn: HarnessKind | null;
  previousPick: { harness: HarnessKind; model: string } | null;
};
const progress = new WeakMap<AcceptedPromptLink, Progress>();

/** The draft's text with a link's prompt added; its own text always stays. */
export function withLinkPrompt(text: string, prompt: string): string {
  return text.trim() === "" ? prompt : `${text.trimEnd()}\n\n${prompt}`;
}

function say(key: "noHarness" | "noModel", values: Record<string, string>): void {
  void translateNamespace("navigation", `promptLink.${key}`, values)
    .then((title) => pushToast({ variant: "info", title }))
    .catch(() => undefined);
}

export type DraftForLink = {
  /** What the draft on screen was opened for. */
  target: NewThreadTarget | null;
  /** It shows that target's own text and nothing in it is being sent. */
  ready: boolean;
  text: string;
  setText: (text: string) => void;
  harness: HarnessKind;
  /** The harnesses that can be chosen, once they are known. */
  harnesses: readonly HarnessKind[];
  harnessesKnown: boolean;
  /** The selection is installed and usable for this draft. */
  harnessReady: boolean;
  setHarness: (harness: HarnessKind) => void;
  /** The chosen harness's own models, as far as this computer has listed them. */
  models: readonly HarnessModel[];
  /** That list is final: no detection may still add to it. */
  modelsKnown: boolean;
  /** The model the person chose themselves, or null while the draft follows the list. */
  pickedModel: string | null;
  setModel: (model: string) => void;
};

export function useAcceptedPromptLink(draft: DraftForLink): void {
  const accepted = useAcceptedLink();
  // The draft resets its harness to the first detected one on a new mount.
  // Only a subsequent switch on this mount counts as leaving the link.
  const applied = useRef<AcceptedPromptLink | null>(null);
  const [, lookAgain] = useReducer((count: number) => count + 1, 0);

  // The steps run as the draft's own state settles, so this looks after every
  // render; with no accepted link it does nothing.
  useEffect(() => {
    if (accepted === null || accepted.target !== draft.target || !draft.ready) return;
    if (acceptedPromptLink() !== accepted) return;
    const { link } = accepted;
    let step = progress.get(accepted);
    if (!step) {
      step = {
        deadline: performance.now() + MODEL_WAIT_MS,
        waitingOn: null,
        previousPick:
          draft.pickedModel === null ? null : { harness: draft.harness, model: draft.pickedModel },
      };
      progress.set(accepted, step);
      draft.setText(withLinkPrompt(draft.text, link.prompt));
    }
    const done = () => handToDraft(null);

    if (!link.harness && !link.model) return done();
    // An open draft may still have a pick from before this link. Only a
    // new choice wins over it. Once reset, even reselecting the old id counts.
    if (draft.pickedModel === null) {
      step.previousPick = null;
    } else if (
      draft.pickedModel !== step.previousPick?.model ||
      draft.harness !== step.previousPick?.harness
    ) {
      return done();
    }
    const wanted = link.harness ?? step.waitingOn;
    if (wanted && wanted !== draft.harness && applied.current === accepted) {
      return done();
    }
    const remaining = step.deadline - performance.now();
    const retry = () => {
      const timer = setTimeout(lookAgain, Math.ceil(remaining));
      return () => clearTimeout(timer);
    };
    if (remaining <= 0) {
      if (link.model) say("noModel", { model: link.model });
      else if (link.harness) say("noHarness", { harness: harnessLabel(link.harness) });
      return done();
    }
    // Never bind a model-only link to the temporary harness shown while
    // installation detection is still choosing the initial harness.
    if (!draft.harnessesKnown) return retry();
    if (wanted && !draft.harnesses.includes(wanted) && wanted !== "acp") {
      say("noHarness", { harness: harnessLabel(wanted) });
      return done();
    }
    if (wanted && draft.harness !== wanted) {
      // A configured agent also needs its own instance id. A link cannot
      // choose one, so leave that choice to the person.
      if (wanted === "acp") return done();
      draft.setHarness(wanted);
      return retry();
    }
    if (link.model === null) return done();
    if (!draft.harnessReady) return retry();
    applied.current = accepted;
    step.waitingOn ??= draft.harness;
    if (draft.models.some((model) => model.id === link.model)) {
      draft.setModel(link.model);
      return done();
    }
    if (!draft.modelsKnown) return retry();
    say("noModel", { model: link.model });
    done();
  });
}
