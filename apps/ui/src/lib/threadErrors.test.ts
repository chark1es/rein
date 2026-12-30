import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { ensureNamespaces, i18n, localePreference, setLocalePreference } from "@/lib/i18n";
import { harnessUpdateWait } from "./threadErrors";
import { localizeThreadError } from "./threadErrorText";

await ensureNamespaces(["thread"]);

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

describe("a turn waiting for its CLI's update (ADR-227)", () => {
  const waiting =
    "Claude Code is being updated on this computer. This turn starts once the update finishes.";
  const tooLong =
    "The Claude Code update on this computer is still running, so this turn did not start.";

  it("tells the wait notice apart from failures", () => {
    expect(harnessUpdateWait(waiting)).toBe("Claude Code");
    expect(harnessUpdateWait(tooLong)).toBeNull();
    expect(harnessUpdateWait("the transport closed")).toBeNull();
  });

  it("matches the daemon's own wording", () => {
    const source = readFileSync(
      new URL("../../../../crates/rein-daemon/src/harness_versions.rs", import.meta.url),
      "utf8",
    );
    expect(source).toContain(
      '" is being updated on this computer. This turn starts once the update finishes."',
    );
    expect(source).toContain(
      '"The {} update on this computer is still running, so this turn did not start."',
    );
    expect(source).toContain('"Send the message again once the update finishes."');
  });

  it("is shown in the person's language", async () => {
    expect(localizeThreadError(waiting, null, t)).toEqual({ message: waiting, hint: null });
    expect(
      localizeThreadError(tooLong, "Send the message again once the update finishes.", t),
    ).toEqual({ message: tooLong, hint: "Send the message again once the update finishes." });
    const previous = localePreference();
    try {
      for (const locale of ["ja", "es", "zh-CN"] as const) {
        await setLocalePreference(locale);
        await ensureNamespaces(["thread"]);
        const local = i18n.getFixedT(locale, "thread");
        const shown = localizeThreadError(waiting, null, local);
        expect(shown.message).toBe(
          local("turn.errors.harnessUpdating", { harness: "Claude Code" }),
        );
        expect(shown.message).not.toBe(waiting);
        expect(shown.message).toContain("Claude Code");
        const failed = localizeThreadError(
          tooLong,
          "Send the message again once the update finishes.",
          local,
        );
        expect(failed.message).toBe(
          local("turn.errors.harnessUpdateTooLong", { harness: "Claude Code" }),
        );
        expect(failed.hint).toBe(local("turn.errors.harnessUpdateTooLongHint"));
        expect(failed.message).not.toBe(tooLong);
      }
    } finally {
      await setLocalePreference(previous);
    }
  });
});
