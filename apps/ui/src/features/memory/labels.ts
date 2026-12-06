import type { TFunction } from "i18next";

import type { Memory, MemoryCategory, MemoryScopeKind, MemoryVerification } from "@/gen";
import { harnessLabel } from "@/lib/entities";

type T = TFunction<"memory">;

export const CATEGORIES: MemoryCategory[] = ["personal", "project", "experiential", "working"];
export const SCOPES: MemoryScopeKind[] = ["global", "project", "thread", "machine"];

export function categoryLabel(t: T, category: MemoryCategory): string {
  return t(`category.${category}`);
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

export function verificationLabel(t: T, verification: MemoryVerification): string {
  return t(`verification.${verification}`);
}

/** Who wrote it: the person, or the agent and harness that saved it. */
export function originLabel(t: T, memory: Memory): string {
  switch (memory.origin) {
    case "user_authored":
      return t("origin.user_authored");
    case "user_requested":
      return t("origin.user_requested");
    case "consolidated":
      return t("origin.consolidated");
    case "inferred":
      return memory.source_harness
        ? t("origin.inferredBy", { agent: harnessLabel(memory.source_harness) })
        : t("origin.inferred");
    case "agent_proposed":
      return memory.source_harness
        ? t("origin.savedBy", { agent: harnessLabel(memory.source_harness) })
        : t("origin.outside");
  }
}

/**
 * A reason the daemon gave for sending a memory, in the active language.
 *
 * The daemon writes a small fixed vocabulary (`pinned`, `written by you`,
 * `keyword: a, b`, `scope: project`); anything else is shown as sent.
 */
export function reasonLabel(t: T, reason: string): string {
  if (reason === "pinned") return t("reason.pinned");
  if (reason === "written by you") return t("reason.yours");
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
