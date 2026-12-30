import { memo, useMemo } from "react";
import { useTranslation } from "react-i18next";

import type { ForgeFileDiff } from "@/gen";
import { DiffLines } from "../discussion/DiffLines";
import type { DraftComment, DraftLines } from "../discussion/draftReview";
import type { KeptLine } from "../discussion/keptText";
import { parsePatch } from "../store";
import { diffFileId } from "./useDiffJump";
import { FileViewed } from "./ViewedControls";
import type { ViewedFiles, ViewedState } from "./viewedFiles";

function splitPath(path: string): { directory: string; name: string } {
  const index = path.lastIndexOf("/");
  return index < 0
    ? { directory: "", name: path }
    : { directory: path.slice(0, index + 1), name: path.slice(index + 1) };
}

type PrFileProps = {
  file: ForgeFileDiff;
  state: ViewedState;
  folded: boolean;
  /** A newer commit's changes are on their way: nothing is marked or commented meanwhile. */
  held: boolean;
  onSet: ViewedFiles["set"];
  onOpen: ViewedFiles["setOpen"];
  drafted: readonly DraftComment[];
  draft: DraftLines;
  scope: readonly string[];
  unfinished: readonly KeptLine[];
  /** The commit these lines are of. */
  head: string | null;
  /** The account can submit a review here. */
  writable: boolean;
};

function sameProps(a: PrFileProps, b: PrFileProps): boolean {
  return (Object.keys(b) as (keyof PrFileProps)[]).every((key) =>
    key === "drafted" || key === "unfinished"
      ? a[key].length === b[key].length && a[key].every((item, index) => item === b[key][index])
      : a[key] === b[key],
  );
}

/**
 * One changed file. It redraws for its own changes only, and its patch is read
 * once it is unfolded, so a big diff costs what is open of it.
 */
export const PrFile = memo(function PrFile({
  file,
  state,
  folded,
  held,
  onSet,
  onOpen,
  drafted,
  draft,
  scope,
  unfinished,
  head,
  writable,
}: PrFileProps) {
  const { t } = useTranslation("pullRequests");
  const { directory, name } = splitPath(file.path);
  const rows = useMemo(() => (folded ? null : parsePatch(file.patch)), [folded, file.patch]);
  return (
    <div id={diffFileId(file.path)} className="q-dfile" tabIndex={-1}>
      <div className="q-dfile-h">
        <span className="p q-mono">
          <span className="q-faint">{directory}</span>
          {name}
        </span>
        <span className="grow" />
        <span className="q-num q-pm">
          <span className="q-add">+{file.additions}</span>{" "}
          <span className="q-del">−{file.deletions}</span>
        </span>
        <FileViewed
          file={file}
          state={state}
          folded={folded}
          disabled={held}
          onSet={onSet}
          onOpen={onOpen}
        />
      </div>
      {rows === null ? null : rows.length > 0 ? (
        <DiffLines
          file={file}
          rows={rows}
          drafted={drafted}
          draft={draft}
          scope={scope}
          unfinished={unfinished}
          head={head}
          writable={writable}
          held={held}
        />
      ) : (
        <div className="q-hunk">
          <div className="hh">
            {file.binary
              ? t("files.binary")
              : file.truncated
                ? t("files.truncated")
                : t("files.noPatch")}
          </div>
        </div>
      )}
    </div>
  );
}, sameProps);
