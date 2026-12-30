import type { TFunction } from "i18next";

import { APP_VERSION } from "@/lib/client/client";
import type { ConnectionProblem, ConnectionReason } from "@/lib/client/connectionStatus";
import { errorWords } from "@/lib/client/errors";
import { absoluteTime } from "@/lib/format";

/**
 * The words for a connection problem (ADR-092): one plain headline per
 * reason, a short secondary line, the steps that fix it, and the facts worth
 * copying into a bug report. The banner and the phone inbox both read these,
 * so the desktop and the phone say the same thing.
 */

type Copy = TFunction<"shell">;

const HEADLINE_KEY: Record<ConnectionReason, string> = {
  network: "network",
  relay_unavailable: "relayUnavailable",
  relay_restarting: "relayRestarting",
  host_offline: "hostOffline",
  host_unreachable: "hostUnreachable",
  host_disabled: "hostDisabled",
  signed_out: "signedOut",
  auth_expired: "authExpired",
  approval_pending: "approvalPending",
  unsupported_version: "unsupportedVersion",
};

/** Reasons whose headline names no computer. */
const UNNAMED: ReadonlySet<ConnectionReason> = new Set(["network", "relay_unavailable"]);

const STEP_COUNT: Record<ConnectionReason, number> = {
  network: 1,
  relay_unavailable: 3,
  relay_restarting: 1,
  host_offline: 2,
  host_unreachable: 2,
  host_disabled: 1,
  signed_out: 1,
  auth_expired: 2,
  approval_pending: 1,
  unsupported_version: 1,
};

function clock(ms: number): string {
  return absoluteTime(new Date(ms).toISOString());
}

export function connectionHeadline(problem: ConnectionProblem, name: string | null, t: Copy) {
  const key = HEADLINE_KEY[problem.reason];
  if (UNNAMED.has(problem.reason)) return t(`connection.headline.${key}` as never);
  return name
    ? t(`connection.headline.${key}` as never, { name })
    : t(`connection.headline.${key}Unnamed` as never);
}

/**
 * The quiet line after the headline: when the computer went offline, that
 * the app keeps retrying, and which saved threads are on screen.
 */
export function connectionSecondary(
  problem: ConnectionProblem,
  lastSyncAt: number | null,
  t: Copy,
  /** When the cached threads on screen were saved (`AppState.savedData`, ADR-094). */
  savedAt: number | null = null,
  /** Whether threads are on screen here; pages without them say nothing about threads. */
  threadsOnScreen = true,
): string[] {
  const parts: string[] = [];
  if (problem.offlineSince !== null) {
    parts.push(t("connection.offlineSince", { time: clock(problem.offlineSince) }));
  }
  if (problem.retrying && problem.severity === "transient" && problem.reason !== "network") {
    parts.push(t("connection.retrying"));
  }
  // Threads from this device's cache say when they were saved, which is
  // more exact than the last sync and replaces it.
  if (!threadsOnScreen) return parts;
  if (problem.reason === "auth_expired") return [...parts, t("connection.threadsHidden")];
  if (savedAt !== null) {
    parts.push(savedThreadsPart(savedAt, t));
  } else if (problem.reason === "network") {
    parts.push(
      lastSyncAt !== null
        ? t("connection.savedThreadsAt", { time: clock(lastSyncAt) })
        : t("connection.savedThreads"),
    );
  }
  return parts;
}

export function connectionSteps(problem: ConnectionProblem, name: string | null, t: Copy) {
  const key = HEADLINE_KEY[problem.reason];
  const who = name ?? t("connection.yourComputer");
  return Array.from({ length: STEP_COUNT[problem.reason] }, (_, index) =>
    t(`connection.steps.${key}${index + 1}` as never, { name: who }),
  );
}

export function hopLabel(hop: ConnectionProblem["hop"], name: string | null, t: Copy): string {
  if (hop === "device") return t("connection.hops.device");
  if (hop === "relay") return t("connection.hops.relay");
  return name ?? t("connection.yourComputer");
}

/** Label/value pairs for the details and the copied report. */
export function connectionFacts(
  problem: ConnectionProblem,
  t: Copy,
): Array<{ key: string; label: string; value: string; code?: boolean }> {
  const facts: Array<{ key: string; label: string; value: string; code?: boolean }> = [];
  facts.push({
    key: "reason",
    label: t("connection.facts.reason"),
    value: problem.reason,
    code: true,
  });
  // With no network on this device, the last error is whatever failed on
  // the way down: stale, and it would point away from the real cause.
  if (problem.error && problem.reason !== "network") {
    const words = errorWords(problem.error);
    facts.push({ key: "lastError", label: t("connection.facts.lastError"), value: words.message });
  }
  if (problem.attempt > 0) {
    facts.push({
      key: "attempts",
      label: t("connection.facts.attempts"),
      value: String(problem.attempt),
    });
  }
  if (problem.nextRetryAt !== null && problem.retrying) {
    facts.push({
      key: "nextRetry",
      label: t("connection.facts.nextRetry"),
      value: clock(problem.nextRetryAt),
    });
  }
  if (problem.downSince !== null) {
    facts.push({
      key: "downSince",
      label: t("connection.facts.downSince"),
      value: clock(problem.downSince),
    });
  }
  facts.push({
    key: "route",
    label: t("connection.facts.route"),
    value:
      problem.route === "relay"
        ? t("connection.facts.routeRelay")
        : t("connection.facts.routeDirect"),
  });
  facts.push({
    key: "appVersion",
    label: t("connection.facts.appVersion"),
    value: APP_VERSION,
    code: true,
  });
  return facts;
}

/** One plain-text block for a bug report or a message to whoever runs the computer. */
export function connectionReport(problem: ConnectionProblem, name: string | null, t: Copy): string {
  const hopWord = (result: "ok" | "failed" | "unchecked") => t(`connection.hops.${result}`);
  return [
    connectionHeadline(problem, name, t),
    "",
    `${t("connection.hops.label")}: ${problem.hops
      .map((hop) => `${hopLabel(hop.hop, name, t)} (${hopWord(hop.result)})`)
      .join(" → ")}`,
    ...connectionFacts(problem, t).map((fact) => `${fact.label}: ${fact.value}`),
  ].join("\n");
}

/** "showing saved threads from 13:58", to follow another part after " · ". */
export function savedThreadsPart(savedAt: number, t: Copy): string {
  return t("connection.savedFrom", { time: clock(savedAt) });
}

/** The quiet line for saved threads on screen while nothing is wrong yet. */
export function savedThreadsLine(savedAt: number, t: Copy): string {
  return t("connection.savedFromLine", { time: clock(savedAt) });
}
