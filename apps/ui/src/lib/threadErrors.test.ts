import { describe, expect, it } from "vitest";

import { i18n } from "@/lib/i18n";
import { localizeThreadError } from "./threadErrors";

const t = i18n.getFixedT("en", "thread");

describe("localizeThreadError", () => {
  it("translates a routed thread with no model", () => {
    const localized = localizeThreadError(
      "This harness now routes through Team proxy; choose one of its models",
      "Pick a model from the thread's model picker, then send again",
      t,
    );
    expect(localized.message).toBe(
      "This harness now routes through Team proxy; choose one of its models.",
    );
    expect(localized.hint).toBe("Pick a model from the thread's model picker, then send again.");
  });

  it("uses the local guidance for both context refusals", () => {
    for (const message of [
      "Your message and attachments are too large. Shorten the message, remove attachments, or choose a model with a larger context window.",
      "The context is full. Let background work finish or stop it before trying again.",
    ]) {
      expect(localizeThreadError(message, "generic hint", t)).toEqual({ message, hint: null });
    }
  });

  it("passes any other row through", () => {
    expect(localizeThreadError("Claude Code transport failed: boom", null, t)).toEqual({
      message: "Claude Code transport failed: boom",
      hint: null,
    });
  });
});
