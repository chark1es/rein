import type { TFunction } from "i18next";

import type { Memory, MemoryAuthor, MemoryKind, MemoryScopeKind } from "@/gen";
import { harnessLabel } from "@/lib/entities";

type T = TFunction<"memory">;

/** The four kinds (ADR-240), in display order. */
export const KINDS: MemoryKind[] = ["preference", "convention", "fact", "lesson"];
/** The scopes a note can be written to; thread notes are legacy. */
export const SCOPES: MemoryScopeKind[] = ["global", "project"];
export const AUTHORS: MemoryAuthor[] = ["person", "agent", "outside"];

/** A kind as words; a legacy thread note has none. */
export function kindLabel(t: T, kind: MemoryKind | null | undefined): string {
  return kind ? t(`kind.${kind}`) : t("kind.legacy");
}

export function authorLabel(t: T, author: MemoryAuthor): string {
  return t(`author.${author}`);
}

export function scopeKindLabel(t: T, scope: MemoryScopeKind): string {
  return t(`scope.${scope}`);
}

/** Where a memory is visible, named the way the person knows it. */
export function scopeLabel(t: T, memory: Pick<Memory, "scope">): string {
  const { kind, label } = memory.scope;
  if (kind === "global") return t("scope.global");
  if (!label) return t(`scope.${kind}`);
  if (kind === "thread") return t("scope.threadNamed", { title: label });
  return label;
}

/** Who wrote it: the person, the agent and harness that saved it, or an outside agent. */
export function originLabel(t: T, memory: Memory): string {
  if (memory.author === "person") {
    return memory.origin === "user_requested"
      ? t("origin.user_requested")
      : t("origin.user_authored");
  }
  if (memory.author === "outside") return t("origin.outside");
  return memory.source_harness
    ? t("origin.savedBy", { agent: harnessLabel(memory.source_harness) })
    : t("origin.agent");
}

/** An agent's note the person has not accepted yet. */
export function awaitsAcceptance(memory: Memory): boolean {
  return memory.status === "active" && memory.author !== "person" && !memory.accepted;
}

/**
 * A reason the daemon gave for sending a memory, in the active language.
 *
 * The daemon writes a small fixed vocabulary (`pinned`, `written by you`,
 * `accepted by you`, `anchor: path a.rs`, `keyword: a, b`, `scope: project`);
 * anything else is shown as sent.
 */
export function reasonLabel(t: T, reason: string): string {
  if (reason === "pinned") return t("reason.pinned");
  if (reason === "written by you") return t("reason.yours");
  if (reason === "accepted by you") return t("reason.accepted");
  if (reason.startsWith("anchor: ")) {
    // `anchor: <kind> <value>`: the value is what matched.
    const anchor = reason.slice("anchor: ".length);
    const space = anchor.indexOf(" ");
    return t("reason.anchor", { value: space >= 0 ? anchor.slice(space + 1) : anchor });
  }
  if (reason.startsWith("keyword: ")) {
    return t("reason.keyword", { terms: reason.slice("keyword: ".length) });
  }
  if (reason.startsWith("scope: ")) {
    const scope = reason.slice("scope: ".length);
    if (scope === "personal") return t("reason.scope.global");
    if (scope === "project" || scope === "thread" || scope === "machine") {
      return t(`reason.scope.${scope}`);
    }
  }
  return reason;
}

/** A size with one decimal; the unit stays B, KB or MB in every language. */
export function storageSize(
  count: number,
  format: (value: number, options?: Intl.NumberFormatOptions) => string,
): string {
  const tenth = { minimumFractionDigits: 1, maximumFractionDigits: 1 };
  if (count >= 1_048_576) return `${format(count / 1_048_576, tenth)} MB`;
  if (count >= 1024) return `${format(count / 1024, tenth)} KB`;
  return `${format(count)} B`;
}
