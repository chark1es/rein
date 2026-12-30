import {
  CheckIcon,
  ChevronDownIcon,
  GitMergeIcon,
  GitPullRequestDraftIcon,
  GitPullRequestIcon,
  LayersIcon,
  ListRestartIcon,
} from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { Tip } from "@/components/ui/tooltip";
import type { ForgePrStack, ForgePrSummary } from "@/gen";
import type { Press } from "../reads";
import { isStack, needsRestack } from "./model";
import { StackDialog } from "./StackDialog";
import "./stack.css";
import { useStack } from "./useStack";

/**
 * The stack a pull request is part of: where it sits, a way to every other
 * layer, and the two changes that act on several of them. Nothing is drawn for
 * a pull request on its own.
 */
export function StackMenu({
  summary,
  accountId,
  about = "",
  held = false,
  partialReviews = false,
  press,
  onOpenPr,
  onChanged,
}: {
  summary: ForgePrSummary;
  /** The account the page reads this repository with. */
  accountId: string | null;
  /** The commit, base and round on screen: the stack was read for these. */
  about?: string;
  /** Nothing may be done now, so nothing is offered either. */
  held?: boolean;
  /** Not every review could be read: a merge waits, a restack does not. */
  partialReviews?: boolean;
  /** Asked when a change is sent: what it goes through, or null while it may not be done. */
  press: (action: "restack" | "merge") => Pick<Press, "api"> | null;
  onOpenPr: (number: number) => void;
  /** Layers were rebased or merged, this one perhaps among them. */
  onChanged: () => void;
}) {
  const { t } = useTranslation("pullRequests");
  const { repo, number, state } = summary;
  const { stack, current, error, reload } = useStack(
    repo,
    number,
    accountId,
    state === "open" || state === "draft",
    `${summary.updated_at} ${summary.head_sha ?? ""} ${summary.base_branch}`,
    about,
  );
  // The stack as it was when the dialog opened. The dialog confirms that one,
  // and outlives this pull request's own merge to say what happened.
  const [asked, setAsked] = useState<{ action: "restack" | "merge"; stack: ForgePrStack } | null>(
    null,
  );
  const [asking, setAsking] = useState(false);

  const ask = (action: "restack" | "merge", from: ForgePrStack) => {
    setAsked({ action, stack: from });
    setAsking(true);
  };

  return (
    <>
      {error !== null ? (
        <Tip label={error} type="description">
          <button type="button" className="q-btn ghost q-pr-stack" onClick={reload}>
            {t("stack.retry")}
          </button>
        </Tip>
      ) : stack && isStack(stack) ? (
        <Layers
          stack={stack}
          number={number}
          held={held || !current}
          partialReviews={partialReviews}
          onOpenPr={onOpenPr}
          onAsk={ask}
        />
      ) : null}
      {asked ? (
        <StackDialog
          open={asking}
          action={asked.action}
          stack={asked.stack}
          number={number}
          accountId={accountId}
          held={held}
          partialReviews={partialReviews}
          press={() => press(asked.action)}
          onOpenChange={setAsking}
          onSettled={() => {
            reload();
            onChanged();
          }}
        />
      ) : null}
    </>
  );
}

function Layers({
  stack,
  number,
  held,
  partialReviews,
  onOpenPr,
  onAsk,
}: {
  stack: ForgePrStack;
  number: number;
  held: boolean;
  partialReviews: boolean;
  onOpenPr: (number: number) => void;
  onAsk: (action: "restack" | "merge", stack: ForgePrStack) => void;
}) {
  const { t } = useTranslation("pullRequests");
  const position = stack.layers.findIndex((layer) => layer.number === number) + 1;
  const label = t("stack.position", { position, total: stack.layers.length });
  return (
    <Menu>
      <MenuTrigger className="q-btn secondary q-pr-stack" aria-label={t("stack.open", { label })}>
        <LayersIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        {label}
        <ChevronDownIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      </MenuTrigger>
      <MenuContent align="end" className="min-w-72">
        {stack.layers.map((layer) => (
          <MenuItem
            key={layer.number}
            icon={layer.draft ? <GitPullRequestDraftIcon /> : <GitPullRequestIcon />}
            aria-current={layer.number === number ? "page" : undefined}
            style={{ marginInlineStart: Math.min(layer.depth, 6) * 10 }}
            description={
              layer.behind === true
                ? t("stack.behind", { base: layer.base_branch })
                : t("stack.onto", { base: layer.base_branch })
            }
            trailing={layer.number === number ? <CheckIcon aria-hidden /> : null}
            onSelect={() => {
              if (layer.number !== number) onOpenPr(layer.number);
            }}
          >
            #{layer.number} {layer.title}
          </MenuItem>
        ))}
        <MenuSeparator />
        <MenuItem
          icon={<ListRestartIcon />}
          disabled={held || !stack.complete}
          description={
            !stack.complete
              ? t("stack.incomplete")
              : needsRestack(stack)
                ? t("stack.restackNeeded")
                : null
          }
          onSelect={() => onAsk("restack", stack)}
        >
          {t("stack.restack")}
        </MenuItem>
        <MenuItem
          icon={<GitMergeIcon />}
          disabled={held || partialReviews || !stack.complete || stack.merged_base !== null}
          description={
            stack.merged_base !== null
              ? t("stack.restackFirst", { number: stack.merged_base })
              : partialReviews
                ? t("reviewsPartial.held")
                : null
          }
          onSelect={() => onAsk("merge", stack)}
        >
          {t("stack.merge")}
        </MenuItem>
      </MenuContent>
    </Menu>
  );
}
