import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import { formatSize } from "@/features/hostLoad/hostLoadStore";
import { useResolvedSettingsScope } from "@/features/settingsScope/scope";
import type { ClientRequest, JournalSpace } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { clientFor } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";

/** How often a computer that is rebuilding its history is asked whether it is done. */
const POLL_MS = 2_000;

/** What this page knows of one computer's history file. */
type Known = {
  space: JournalSpace | null;
  /** A rebuild asked for here was seen to end well. */
  done: boolean;
  /** Why the last request was refused, in the daemon's words. */
  refused: string | null;
};

const UNKNOWN: Known = { space: null, done: false, refused: null };

/**
 * Settings → Threads → Storage (ADR-263): gives back the space deleted rows
 * left in a computer's thread history. The daemon rebuilds the file, which
 * holds every write up, so it only happens when asked for here. A computer is
 * listed only while there is much to give back, so the group is usually not
 * there at all; one that predates it is never asked.
 */
export function HistorySpaceSettings() {
  const { t } = useTranslation(["settings", "common"]);
  const { targets } = useResolvedSettingsScope();
  const [known, setKnown] = useState<Record<MachineKey, Known>>({});
  const asked = targets.filter((computer) => clientFor(computer.key)?.journalSpace === true);
  const keys = asked.map((computer) => computer.key).join("\n");
  const busy = asked
    .filter((computer) => known[computer.key]?.space?.reclaiming)
    .map((computer) => computer.key)
    .join("\n");

  const ask = async (key: MachineKey, type: "get_journal_space" | "reclaim_journal_space") => {
    const request: Extract<ClientRequest, { type: typeof type }> = { type };
    try {
      const response = await clientFor(key)?.request(request);
      if (response?.type !== "journal_space") return;
      const { space } = response;
      setKnown((all) => {
        const before = all[key] ?? UNKNOWN;
        const ended = before.space?.reclaiming === true && !space.reclaiming;
        return {
          ...all,
          [key]: {
            space,
            done: before.done || (ended && space.failed === undefined),
            refused: type === "reclaim_journal_space" ? null : before.refused,
          },
        };
      });
    } catch (error) {
      // A read that fails says nothing: the group stays as it was.
      if (type === "get_journal_space") return;
      const { message, hint } = errorWords(toProtoError(error));
      const refused = hint ? `${message} ${hint}.` : message;
      setKnown((all) => ({ ...all, [key]: { ...(all[key] ?? UNKNOWN), refused } }));
    }
  };

  // biome-ignore lint/correctness/useExhaustiveDependencies: read once per set of computers.
  useEffect(() => {
    for (const key of keys.split("\n").filter(Boolean)) void ask(key, "get_journal_space");
  }, [keys]);
  // biome-ignore lint/correctness/useExhaustiveDependencies: one timer per set of busy computers.
  useEffect(() => {
    if (busy === "") return;
    const timer = setInterval(() => {
      for (const key of busy.split("\n")) void ask(key, "get_journal_space");
    }, POLL_MS);
    return () => clearInterval(timer);
  }, [busy]);

  const shown = asked.flatMap((computer) => {
    const state = known[computer.key];
    const space = state?.space;
    if (!state || !space) return [];
    const offered = space.worth_reclaiming || space.reclaiming || state.done;
    return offered ? [{ computer, space, state }] : [];
  });
  if (shown.length === 0) return null;
  return (
    <div className="q-group">
      <h2>{t("threads.storage.title")}</h2>
      {shown.map(({ computer, space, state }) => {
        const failure =
          state.refused ??
          (space.failed === undefined
            ? null
            : t("threads.storage.failed", { reason: space.failed }));
        return (
          <div className="q-field" key={computer.key}>
            <div className="lab">
              <div className="t">
                {targets.length > 1
                  ? t("threads.storage.historyOn", { computer: computer.name })
                  : t("threads.storage.history")}
              </div>
              <div className="s" role="status">
                {state.done && !space.reclaiming && !space.worth_reclaiming
                  ? t("threads.storage.done", { size: formatSize(space.file_bytes) })
                  : t("threads.storage.hint", {
                      size: formatSize(space.file_bytes),
                      free: formatSize(space.free_bytes),
                    })}
              </div>
              {failure && !space.reclaiming ? (
                <div className="s" role="alert">
                  {failure}
                </div>
              ) : null}
            </div>
            {space.reclaiming || space.worth_reclaiming ? (
              <div className="ctl">
                <button
                  type="button"
                  className="q-btn secondary"
                  disabled={space.reclaiming}
                  onClick={() => void ask(computer.key, "reclaim_journal_space")}
                >
                  <SwapLabel
                    labels={[t("threads.storage.reclaim"), t("threads.storage.reclaiming")]}
                    on={space.reclaiming}
                  />
                </button>
              </div>
            ) : null}
          </div>
        );
      })}
    </div>
  );
}
