import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import { FileDiff } from "@/components/panel/FileDiff";
import { Tip } from "@/components/ui/tooltip";
import { recallTurnDiff, rememberTurnDiff, turnDiffKey } from "@/features/changes/diffCache";
import {
  againstFor,
  type ChangesThread,
  loadFileDiff,
  requestChangesTurn,
  shownAsNew,
  showsListed,
  totalLines,
} from "@/features/changes/store";
import type { FsDiff } from "@/gen";
import { frontMachine, getClient, getState, openInIde, useApp } from "@/lib/store/appStore";
import { pageOwner } from "@/lib/store/pageOwner";
import { latestRealTurn, type StreamTurn } from "@/lib/store/projection";

function splitPath(path: string): { directory: string; name: string } {
  const index = path.lastIndexOf("/");
  return index < 0
    ? { directory: "", name: path }
    : { directory: path.slice(0, index + 1), name: path.slice(index + 1) };
}

/** Files the card names before "Show all": a turn can touch hundreds. */
export const CARD_FILES = 20;

/**
 * The one bordered block in the stream.
 *
 * The daemon attaches the per-turn change set to `TurnCompleted`; this card
 * only fetches the first file's diff so the first hunk can sit inline without
 * loading every file's patch into the stream. The stream unmounts rows that
 * scroll away, so that diff comes from the shared cache when it was read before.
 */
export function ChangeSetCard({
  turn,
  summary,
}: {
  turn: StreamTurn;
  /** Only what the diff request names: a new summary object refetches nothing. */
  summary: ChangesThread;
}) {
  const { t } = useTranslation("thread");
  const changes = turn.changes;
  const first = changes?.files[0];
  const machine = useApp(frontMachine);
  const owner = useApp((state) => pageOwner(frontMachine(state)));
  const key = changes && first ? turnDiffKey(owner, summary, changes.turn_id, first) : null;
  // `diff: null` is a read that failed, which is not the same as none yet.
  const [read, setRead] = useState<{ key: string; diff: FsDiff | null } | null>(() => {
    const kept = key ? recallTurnDiff(key) : null;
    return key && kept ? { key, diff: kept.diff } : null;
  });
  const [allFiles, setAllFiles] = useState(false);

  // The key names everything the request does, so new objects saying the same
  // read nothing again.
  // biome-ignore lint/correctness/useExhaustiveDependencies: the key stands for the rest.
  useEffect(() => {
    if (!key || !first || !changes) return;
    const known = recallTurnDiff(key);
    if (known) {
      setRead((current) => (current?.key === key ? current : { key, diff: known.diff }));
      if (!known.passing) return;
    }
    let cancelled = false;
    const client = getClient();
    const etags = client.diffEtagsSupported === true;
    // A later turn may be changing the file right now, or has changed it: the
    // daemon makes the diff from the file as it is.
    const working = () =>
      latestRealTurn(getState().logs[summary.thread_id]?.turns)?.status === "running";
    const began = working();
    const against = againstFor("agent", summary, changes.turn_id);
    loadFileDiff((request) => client.request(request), summary, first.path, against)
      .catch(() => null)
      .then((diff) => {
        if (diff) {
          const isListed = showsListed(diff, first, { etags, asked: !began && !working() });
          rememberTurnDiff(key, diff, !isListed);
        }
        // A failed read takes nothing away that is on screen.
        if (!cancelled)
          setRead((current) => (!diff && current?.key === key ? current : { key, diff }));
      });
    return () => {
      cancelled = true;
    };
  }, [key]);
  const landed = read !== null && read.key === key;

  if (!changes || changes.files.length === 0) return null;
  const totals = totalLines(changes.files);
  const openChanges = () => {
    window.dispatchEvent(
      new CustomEvent("rein:open-panel", { detail: { tab: "changes", turnId: changes.turn_id } }),
    );
    requestChangesTurn(machine, summary.thread_id, changes.turn_id);
  };

  return (
    <div className="q-changes">
      <div className="q-ch-head">
        <span className="t">{t("changes.card.changed", { count: changes.files.length })}</span>
        <span className="q-num q-pm">
          <span className="q-add">+{totals.added}</span>{" "}
          <span className="q-del">−{totals.removed}</span>
        </span>
        <Tip label={t("changes.card.openPanel")} command="panel.changes">
          <button type="button" className="q-btn ghost q-inline-end" onClick={openChanges}>
            {t("changes.card.review")}
          </button>
        </Tip>
      </div>
      {(allFiles ? changes.files : changes.files.slice(0, CARD_FILES)).map((file) => {
        const { directory, name } = splitPath(file.path);
        return (
          <div className="q-ch-file" key={file.path}>
            <span className="p q-mono">
              <span>{directory}</span>
              {name}
            </span>
            <span className="q-num q-pm">
              <span className="q-add">+{file.added}</span>
              {file.removed > 0 ? <span className="q-del"> −{file.removed}</span> : null}
            </span>
          </div>
        );
      })}
      {changes.files.length > CARD_FILES ? (
        <div className="q-ch-file">
          <button
            type="button"
            className="q-btn ghost q-inline-start"
            aria-expanded={allFiles}
            onClick={() => setAllFiles((open) => !open)}
          >
            <SwapLabel
              labels={[
                t("changes.card.showAll", { count: changes.files.length }),
                t("changes.card.showLess"),
              ]}
              on={allFiles}
            />
          </button>
        </div>
      ) : null}
      {first ? (
        <div className="q-ch-diffhead q-mono" title={first.path}>
          {first.path}
        </div>
      ) : null}
      {first ? (
        <FileDiff
          path={first.path}
          diff={landed ? read.diff : null}
          added={first.added}
          removed={first.removed}
          created={shownAsNew(first)}
          loading={!landed}
          compact
          bare
          onOpen={openInIde}
        />
      ) : null}
      {changes.note ? (
        <p className="q-rp-note" style={{ margin: "8px 14px 10px" }}>
          {changes.note}
        </p>
      ) : null}
    </div>
  );
}
