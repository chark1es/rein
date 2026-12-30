import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Button, buttonVariants } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Radio, RadioGroup } from "@/components/ui/radio-group";
import type {
  ForgeLifecycleMergeMethod,
  ForgePrLifecycle,
  ForgePrStack,
  ForgeStackLayer,
  ForgeStackOutcome,
} from "@/gen";
import { usePress } from "@/hooks/use-press";
import { joinSentences } from "@/lib/i18n/sentences";
import { pushToast } from "@/lib/store/appStore";
import type { Press } from "../reads";
import { usePrApi } from "../route/usePrRoute";
import { ActButton } from "../SwapLabel";
import { shortSha } from "../store";
import { wasRefused } from "../writeOnce";
import { mergePath, pinsOf, stackMethods } from "./model";

/**
 * Asks before a change to several pull requests, then says what became of each.
 *
 * It lists the exact commits it will act on and sends them along. Closing it
 * does not stop a change that is running; the result then comes as a toast.
 */
export function StackDialog({
  open,
  action,
  stack,
  number,
  accountId,
  held = false,
  partialReviews = false,
  press,
  onOpenChange,
  onSettled,
}: {
  open: boolean;
  action: "restack" | "merge";
  stack: ForgePrStack;
  number: number;
  accountId: string | null;
  /** The page has to read again what this changes before it may be sent. */
  held?: boolean;
  /** Not every review could be read, so a merge may not be sent. */
  partialReviews?: boolean;
  /** Asked when it is sent: what it goes through, or null while it may not be done. */
  press: () => Pick<Press, "api"> | null;
  onOpenChange: (open: boolean) => void;
  /** The change ended, well or not, so what the page shows may be old. */
  onSettled: () => void;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const api = usePrApi();
  const path = mergePath(stack, number);
  const [through, setThrough] = useState(number);
  const [picked, setPicked] = useState<ForgeLifecycleMergeMethod | null>(null);
  const [rules, setRules] = useState<ForgePrLifecycle | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** No answer came: what became of the layers is not known, and is not asked for again here. */
  const [isUnknown, setIsUnknown] = useState(false);
  const [outcome, setOutcome] = useState<ForgeStackOutcome | null>(null);
  const visible = useRef(open);
  visible.current = open;
  useEffect(
    () => () => {
      visible.current = false;
    },
    [],
  );
  const bottom = stack.layers[0]?.number;

  // Each opening asks a new question about the stack it was opened with.
  useEffect(() => {
    if (!open) return;
    void stack;
    setThrough(number);
    setError(null);
    setIsUnknown(false);
    setOutcome(null);
  }, [open, stack, number]);

  // Only the bottom layer merges into the branch whose rules count.
  useEffect(() => {
    if (!open || action !== "merge" || bottom === undefined) return;
    let cancelled = false;
    setRules(null);
    api()
      .prLifecycle(stack.repo, bottom, accountId)
      .then((next) => {
        if (!cancelled) setRules(next);
      })
      .catch((cause: unknown) => {
        if (!cancelled) setError(cause instanceof Error ? cause.message : String(cause));
      });
    return () => {
      cancelled = true;
    };
  }, [api, open, action, stack.repo, bottom, accountId]);

  const merging = action === "merge";
  const taken = merging
    ? path.slice(0, path.findIndex((layer) => layer.number === through) + 1)
    : stack.layers;
  const methods = stackMethods(rules?.merge_methods ?? [], taken.length);
  const wanted = picked ?? rules?.default_merge_method ?? null;
  const method = wanted && methods.includes(wanted) ? wanted : (methods[0] ?? null);
  const draft = merging ? taken.find((layer) => layer.draft) : undefined;
  const base = stack.base_branch;

  const blocked = !merging
    ? null
    : partialReviews
      ? t("reviewsPartial.held")
      : draft
        ? t("stack.ask.draft", { number: draft.number })
        : rules?.merge_queue
          ? t("stack.ask.queue", { base })
          : rules && methods.length === 0
            ? t("stack.ask.noMethod")
            : null;
  const ready = !merging || (rules !== null && method !== null && blocked === null);

  const hold = usePress();
  const run = async () => {
    const go = press();
    if (!go) {
      setError(t("notReadYet"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const pins = pinsOf(taken);
      let done: ForgeStackOutcome;
      if (merging) {
        if (!method) return;
        done = await go.api.mergePrStack(stack.repo, accountId, base, pins, method);
      } else {
        done = await go.api.restackPrs(stack.repo, number, accountId, base, pins);
      }
      setOutcome(done);
      if (!visible.current) {
        pushToast({
          title: resultTitle(done),
          ...(done.complete ? {} : { description: joinSentences(problems(done)) }),
          variant: done.complete ? "success" : "error",
        });
      }
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause);
      const isLost = !wasRefused(cause);
      setIsUnknown(isLost);
      setError(isLost ? joinSentences([t("stack.unknown"), message]) : message);
      if (!visible.current) {
        pushToast({
          title: t(isLost ? "stack.unknown" : "stack.failed"),
          description: message,
          variant: "error",
        });
      }
    } finally {
      setBusy(false);
      onSettled();
    }
  };

  const resultTitle = (done: ForgeStackOutcome) =>
    done.complete ? t(`stack.result.${done.action}`) : t(`stack.result.${done.action}Partly`);

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>
            {outcome
              ? resultTitle(outcome)
              : merging
                ? t("stack.ask.merge", { base })
                : t("stack.ask.restack", { base })}
          </DialogTitle>
          <DialogDescription>
            {outcome
              ? outcome.complete
                ? t("stack.result.completeBody")
                : t("stack.result.partlyBody")
              : merging
                ? t("stack.ask.mergeBody", { base })
                : t("stack.ask.restackBody")}
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          {outcome ? (
            <Result outcome={outcome} layers={stack.layers} />
          ) : merging ? (
            <>
              <RadioGroup
                aria-label={t("stack.ask.through")}
                value={String(through)}
                disabled={busy}
                onValueChange={(value) => {
                  if (value) setThrough(Number(value));
                }}
              >
                {path.map((layer) => (
                  // biome-ignore lint/a11y/noLabelWithoutControl: the radio is the control
                  <label key={layer.number} className="q-pr-layer">
                    <Radio
                      value={String(layer.number)}
                      aria-label={`#${layer.number} ${layer.title}`}
                    />
                    <LayerLine
                      layer={layer}
                      note={
                        taken.includes(layer) ? t("stack.ask.merges") : t("stack.ask.staysOpen")
                      }
                    />
                  </label>
                ))}
              </RadioGroup>
              {methods.length > 0 && method ? (
                <div className="q-pr-stack-method">
                  <ChipSelect
                    label={t("lifecycle.chooseMethod")}
                    value={method}
                    disabled={busy}
                    options={methods.map((item) => ({
                      value: item,
                      label: t(`lifecycle.method.${item}`),
                    }))}
                    onChange={setPicked}
                  />
                </div>
              ) : null}
              {blocked ? <p className="q-pr-stack-why">{blocked}</p> : null}
            </>
          ) : (
            <ul className="q-pr-layers">
              {taken.map((layer) => (
                <li key={layer.number} className="q-pr-layer">
                  <LayerLine layer={layer} />
                </li>
              ))}
            </ul>
          )}
          {error ? (
            <p className="q-pr-stack-why" role="alert">
              {error}
            </p>
          ) : null}
          {busy ? (
            <p className="q-muted q-pr-stack-wait" role="status">
              {t("stack.ask.running")}
            </p>
          ) : null}
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={() => onOpenChange(false)}>
            <SwapLabel
              labels={[t("common:cancel"), t("common:close")]}
              on={busy || outcome !== null || isUnknown}
            />
          </Button>
          {outcome || isUnknown ? null : (
            // After a refusal the pins are old, so the question starts over.
            <ActButton
              className={buttonVariants()}
              busy={busy}
              disabled={held || !ready || error !== null}
              {...hold.button(JSON.stringify([action, base, method, pinsOf(taken)]), {
                onClick: () => void run(),
              })}
            >
              <SwapLabel
                // As wide as for the whole stack, so picking a layer never moves Cancel.
                labels={
                  merging
                    ? [taken.length, path.length].map((count) =>
                        t("stack.ask.mergeConfirm", { count }),
                      )
                    : [t("stack.ask.restackConfirm")]
                }
              />
            </ActButton>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function LayerLine({ layer, note }: { layer: ForgeStackLayer; note?: string }) {
  return (
    <span className="q-pr-layer-text">
      <span>
        #{layer.number} {layer.title}
      </span>
      <span className="q-muted">
        <span className="mono">{layer.head_branch}</span>{" "}
        <span className="mono">{shortSha(layer.head_sha)}</span>
        {note ? <> · {note}</> : null}
      </span>
    </span>
  );
}

function Result({ outcome, layers }: { outcome: ForgeStackOutcome; layers: ForgeStackLayer[] }) {
  const { t } = useTranslation("pullRequests");
  return (
    <>
      <ul className="q-pr-layers">
        {outcome.steps.map((step) => (
          <li key={step.number} className="q-pr-layer" data-status={step.status}>
            <span className="q-pr-layer-text">
              <span>
                #{step.number} {layers.find((layer) => layer.number === step.number)?.title}
              </span>
              <span className="q-pr-layer-status">
                {step.status === "done"
                  ? t(`stack.status.${outcome.action}`)
                  : t(`stack.status.${step.status}`)}
                {step.commit ? <span className="mono"> {shortSha(step.commit)}</span> : null}
              </span>
              {step.message ? <span className="q-muted">{step.message}</span> : null}
            </span>
          </li>
        ))}
      </ul>
      {outcome.warnings.map((warning) => (
        <p key={warning} className="q-pr-stack-why">
          {warning}
        </p>
      ))}
    </>
  );
}

function problems(outcome: ForgeStackOutcome): string[] {
  const messages = outcome.steps.flatMap((step) => (step.message ? [step.message] : []));
  return [...new Set([...messages, ...outcome.warnings])];
}
