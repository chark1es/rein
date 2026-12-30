import { ChevronDownIcon, ChevronRightIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Checkbox } from "@/components/ui/checkbox";
import type { ForgeFileDiff } from "@/gen";
import { formatNumber } from "@/lib/i18n";
import type { ViewedFiles, ViewedState } from "./viewedFiles";
import "./review.css";

/** The end of a file's header: whether it was viewed, and folding it. */
export function FileViewed({
  file,
  state,
  folded,
  disabled = false,
  onSet,
  onOpen,
}: {
  file: ForgeFileDiff;
  state: ViewedState;
  folded: boolean;
  /** These lines are being replaced by a newer commit's. */
  disabled?: boolean;
  onSet: ViewedFiles["set"];
  onOpen: ViewedFiles["setOpen"];
}) {
  const { t } = useTranslation("pullRequests");
  const Fold = folded ? ChevronRightIcon : ChevronDownIcon;
  return (
    <span className="q-pr-viewed">
      {state === "changed" ? <span className="q-warn">{t("viewed.changed")}</span> : null}
      {state === "viewed" ? (
        <button
          type="button"
          className="q-ibtn"
          aria-expanded={!folded}
          aria-label={t(folded ? "viewed.show" : "viewed.hide", { path: file.path })}
          onClick={() => onOpen(file.path, folded)}
        >
          <Fold className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </button>
      ) : null}
      <Checkbox
        checked={state === "viewed"}
        disabled={disabled}
        aria-label={t("viewed.mark", { path: file.path })}
        onCheckedChange={(checked) => onSet(file, checked === true)}
      />
      <span aria-hidden>{t("viewed.label")}</span>
    </span>
  );
}

/** How far the review is. Only loaded files can be compared, so it says so. */
export function ViewedProgress({
  files,
  more,
  viewed,
}: {
  files: ForgeFileDiff[];
  more: boolean;
  viewed: ViewedFiles;
}) {
  const { t } = useTranslation("pullRequests");
  if (files.length === 0) return null;
  const states = files.map(viewed.state);
  const done = states.filter((state) => state === "viewed").length;
  const changed = states.filter((state) => state === "changed").length;
  return (
    <p className="q-muted q-pr-viewed-sum" role="status">
      {t(more ? "viewed.progressLoaded" : "viewed.progress", {
        done: formatNumber(done),
        count: files.length,
      })}
      {changed > 0 ? (
        <span className="q-warn"> · {t("viewed.changedCount", { count: changed })}</span>
      ) : null}
    </p>
  );
}
