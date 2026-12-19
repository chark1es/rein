import { describe, expect, it } from "vitest";

import { ensureNamespaces, i18n, localePreference, setLocalePreference } from "@/lib/i18n";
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

  it("translates each context refusal into Spanish and hides the generic hint", async () => {
    const previous = localePreference();
    try {
      await setLocalePreference("es");
      await ensureNamespaces(["thread"]);
      const es = i18n.getFixedT("es", "thread");
      for (const [message, key] of [
        [
          "Your message and attachments are too large. Shorten the message, remove attachments, or choose a model with a larger context window.",
          "turn.errors.contextTooLarge",
        ],
        [
          "The context is full. Let background work finish or stop it before trying again.",
          "turn.errors.contextBusy",
        ],
        [
          "The context is full. Answer or dismiss the pending request before trying again.",
          "turn.errors.contextApproval",
        ],
      ] as const) {
        const translated = es(key);
        expect(translated).toMatch(/^El /);
        expect(localizeThreadError(message, "generic hint", es)).toEqual({
          message: translated,
          hint: null,
        });
      }
    } finally {
      await setLocalePreference(previous);
    }
  });

  it("translates the notice that scheduled jobs ended with their session", async () => {
    const hint =
      "They lived only in that session. Ask the agent to schedule them again if you still need them.";
    expect(
      localizeThreadError(
        "The agent's session ended, and the 1 scheduled job (CronCreate or /loop) it kept stopped with it",
        hint,
        t,
      ),
    ).toEqual({
      message:
        "The agent's session ended, and the scheduled job (CronCreate or /loop) it kept stopped with it.",
      hint,
    });
    expect(
      localizeThreadError(
        "The agent's idle session was ended after 24 hours, and the 3 scheduled jobs (CronCreate or /loop) it kept stopped with it",
        hint,
        t,
      ).message,
    ).toBe(
      "The agent's idle session was ended after 24 hours, and the 3 scheduled jobs (CronCreate or /loop) it kept stopped with it.",
    );
    const previous = localePreference();
    try {
      await setLocalePreference("ja");
      await ensureNamespaces(["thread"]);
      const ja = i18n.getFixedT("ja", "thread");
      const localized = localizeThreadError(
        "The agent's session ended, and the 2 scheduled jobs (CronCreate or /loop) it kept stopped with it",
        hint,
        ja,
      );
      expect(localized.message).toContain("2 件");
      expect(localized.hint).toBe(ja("turn.errors.cronsEndedHint"));
    } finally {
      await setLocalePreference(previous);
    }
  });

  it("passes any other row through", () => {
    expect(localizeThreadError("Claude Code transport failed: boom", null, t)).toEqual({
      message: "Claude Code transport failed: boom",
      hint: null,
    });
  });
});
