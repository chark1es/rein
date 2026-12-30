import "@/styles/viewParts.css";

import { useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  type SidebarProject,
  startNewThreadIn,
  useProjectGroups,
  useProjectListsLoading,
} from "@/features/projects/store";
import type { ThreadSummary } from "@/gen";
import { harnessLabel } from "@/lib/entities";
import { getState, openNewChat, pushToast } from "@/lib/store/appStore";
import { projectFor } from "./match";
import { closePromptLink, handToDraft, type PromptLinkOffer, usePromptLinkOffer } from "./offers";
import { MAX_PROMPT, type PromptLink } from "./promptLink";

const NO_THREADS: ThreadSummary[] = [];
/** The picker's row for a thread with no project. No project key looks like it. */
const NO_PROJECT = "::none";

/**
 * Shows a prompt link before anything is done with it: its whole prompt, the
 * repository and the model it names, and where the draft would open. Opening
 * the draft fills it in and stops there. The person still presses Start.
 */
export function PromptLinkReview() {
  const offer = usePromptLinkOffer();
  // The last offer stays drawn while the dialog closes.
  const [shown, setShown] = useState<PromptLinkOffer | null>(offer);
  if (offer !== null && offer !== shown) setShown(offer);
  if (shown === null) return null;
  return (
    <Dialog
      open={offer !== null}
      onOpenChange={(open) => {
        if (!open) closePromptLink(shown);
      }}
    >
      <DialogContent size="md">
        {shown.reading.ok ? (
          // Per offer, not per prompt: the project picked for one link never
          // carries over to the next one with the same words.
          <Review key={shown.id} offer={shown} link={shown.reading.link} />
        ) : (
          <Unusable offer={shown} problem={shown.reading.problem} />
        )}
      </DialogContent>
    </Dialog>
  );
}

function Unusable({
  offer,
  problem,
}: {
  offer: PromptLinkOffer;
  problem: "damaged" | "empty" | "tooLong";
}) {
  const { t } = useTranslation(["navigation", "common"]);
  return (
    <>
      <DialogHeader>
        <DialogTitle>{t("promptLink.badTitle")}</DialogTitle>
        <DialogDescription>{t(`promptLink.bad.${problem}`, { max: MAX_PROMPT })}</DialogDescription>
      </DialogHeader>
      <DialogFooter>
        <Button type="button" onClick={() => closePromptLink(offer)}>
          {t("common:close")}
        </Button>
      </DialogFooter>
    </>
  );
}

function Review({ offer, link }: { offer: PromptLinkOffer; link: PromptLink }) {
  const { t } = useTranslation(["navigation", "common"]);
  const groups = useProjectGroups(NO_THREADS, NO_THREADS, true);
  const loading = useProjectListsLoading();
  const projects = groups.filter((group) => !group.chat);
  const match = link.repo === null ? null : projectFor(projects, link.repo);
  // Until the person picks, the choice follows the lists as they load.
  const [picked, setPicked] = useState<string | null>(null);
  const suggested = match?.key ?? (link.repo === null ? NO_PROJECT : "");
  const value =
    picked !== null && (picked === NO_PROJECT || projects.some((group) => group.key === picked))
      ? picked
      : suggested;

  const openDraft = () => {
    const group = projects.find((candidate) => candidate.key === value);
    const target = openFor(value === NO_PROJECT ? null : (group ?? null), value);
    if (target === null) {
      pushToast({ variant: "error", title: t("promptLink.noDraft") });
      return;
    }
    handToDraft({ target, link });
    closePromptLink(offer);
  };

  const model =
    link.model === null
      ? link.harness === null
        ? null
        : harnessLabel(link.harness)
      : link.harness === null
        ? link.model
        : t("promptLink.modelOn", { model: link.model, harness: harnessLabel(link.harness) });

  return (
    <>
      <DialogHeader>
        <DialogTitle>{t("promptLink.title")}</DialogTitle>
        <DialogDescription>{t("promptLink.description")}</DialogDescription>
      </DialogHeader>
      <DialogBody className="gap-4">
        {/* Focusable, so a long prompt can be scrolled and read with the keyboard. */}
        <section
          aria-label={t("promptLink.prompt")}
          // biome-ignore lint/a11y/noNoninteractiveTabindex: a scrolling region must be reachable by keyboard
          tabIndex={0}
          className="max-h-72 overflow-auto rounded-lg border border-line bg-card px-3 py-2 text-sm whitespace-pre-wrap wrap-anywhere"
        >
          {link.prompt}
        </section>
        {link.cleaned ? (
          <p className="q-field-note m-0" role="note">
            {t("promptLink.cleaned")}
          </p>
        ) : null}
        <dl className="q-kv m-0">
          {link.repo !== null ? (
            <>
              <dt>{t("promptLink.repo")}</dt>
              <dd className="q-mono wrap-anywhere">{link.repo}</dd>
            </>
          ) : null}
          {model !== null ? (
            <>
              <dt>{t("promptLink.model")}</dt>
              <dd className="wrap-anywhere">{model}</dd>
            </>
          ) : null}
        </dl>
        <div className="grid gap-1.5">
          <ChipSelect<string>
            block
            label={t("promptLink.openIn")}
            placeholder={t("promptLink.pickProject")}
            value={value}
            options={[
              ...projects.map((group) => ({
                value: group.key,
                label: group.name,
                hint: group.members[0]?.path ?? "",
              })),
              { value: NO_PROJECT, label: t("promptLink.noProject") },
            ]}
            onChange={setPicked}
          />
          {link.repo !== null && match === null ? (
            <p className="q-field-note m-0" role="status">
              {loading ? t("promptLink.looking") : t("promptLink.noMatch", { repo: link.repo })}
            </p>
          ) : null}
        </div>
      </DialogBody>
      <DialogFooter>
        <Button type="button" variant="ghost" onClick={() => closePromptLink(offer)}>
          {t("common:cancel")}
        </Button>
        <Button type="button" disabled={value === ""} onClick={openDraft}>
          {t("promptLink.open")}
        </Button>
      </DialogFooter>
    </>
  );
}

/**
 * Opens the draft the person chose and returns what it was opened for, or
 * null when none opened (its computer went away, or nothing is connected).
 */
function openFor(group: SidebarProject | null, value: string) {
  const before = getState().ui.newThreadPreset;
  if (group) startNewThreadIn(group);
  else if (value !== NO_PROJECT || !openNewChat()) return null;
  const { newThreadOpen, newThreadPreset } = getState().ui;
  return newThreadOpen && newThreadPreset !== before ? newThreadPreset : null;
}
