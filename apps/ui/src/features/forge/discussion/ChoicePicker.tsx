import { type ReactNode, useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";

import { Checkbox } from "@/components/ui/checkbox";
import { Popover, PopoverContent, PopoverTitle, PopoverTrigger } from "@/components/ui/popover";
import type { ForgeReviewer } from "@/gen";
import { ActButton, SwapLabel } from "../SwapLabel";
import { errorText } from "./usePrDiscussion";
import "./discussion.css";

export type Choice = {
  key: string;
  label: string;
  detail?: string | null;
  mark?: ReactNode;
  /** Whom the choice stands for, in a list of reviewers. */
  reviewer?: ForgeReviewer;
};

/** How long typing rests before the forge is asked again. */
const SEARCH_REST_MS = 250;

/**
 * Picks several things from a list the forge has. Nothing is sent while boxes
 * are ticked: one Save sends what was added and removed, so a slip notifies
 * nobody, and what others changed meanwhile stays.
 */
export function ChoicePicker({
  title,
  trigger,
  current,
  searches,
  load,
  held,
  apply,
}: {
  title: string;
  trigger: ReactNode;
  current: Choice[];
  /** The forge searches; otherwise the first list has everything. */
  searches: boolean;
  load: (query: string) => Promise<{ choices: Choice[]; note: string | null }>;
  /** It may not be sent now; ticking goes on. */
  held: boolean;
  /** Sends the change; throws when it was refused. */
  apply: (add: Choice[], remove: Choice[]) => Promise<void>;
}) {
  const [open, setOpen] = useState(false);
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger className="q-btn ghost">{trigger}</PopoverTrigger>
      <PopoverContent align="end" className="q-dsc-pick">
        <PopoverTitle>{title}</PopoverTitle>
        {open ? (
          <PickerBody
            title={title}
            current={current}
            searches={searches}
            load={load}
            held={held}
            apply={apply}
            onClose={() => setOpen(false)}
          />
        ) : null}
      </PopoverContent>
    </Popover>
  );
}

function PickerBody({
  title,
  current,
  searches,
  load,
  held,
  apply,
  onClose,
}: {
  title: string;
  current: Choice[];
  searches: boolean;
  load: (query: string) => Promise<{ choices: Choice[]; note: string | null }>;
  held: boolean;
  apply: (add: Choice[], remove: Choice[]) => Promise<void>;
  onClose: () => void;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  // As it was when the picker opened: a refresh behind it must not turn a box
  // somebody left alone into a change.
  const [start] = useState(current);
  const [toggled, setToggled] = useState<Map<string, Choice>>(new Map());
  const [query, setQuery] = useState("");
  const [asked, setAsked] = useState("");
  const [nonce, setNonce] = useState(0);
  const [list, setList] = useState<{ choices: Choice[]; note: string | null } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [read] = useState(() => load);
  const errorId = useId();

  useEffect(() => {
    if (!searches) return;
    const timer = setTimeout(() => setAsked(query.trim()), SEARCH_REST_MS);
    return () => clearTimeout(timer);
  }, [searches, query]);

  useEffect(() => {
    void nonce;
    let cancelled = false;
    read(asked)
      .then((next) => {
        if (cancelled) return;
        setList(next);
        setError(null);
      })
      .catch((cause: unknown) => {
        if (!cancelled) setError(errorText(cause));
      });
    return () => {
      cancelled = true;
    };
  }, [read, asked, nonce]);

  const was = new Set(start.map((choice) => choice.key));
  const known = new Map(
    [...start, ...toggled.values(), ...(list?.choices ?? [])].map((choice) => [choice.key, choice]),
  );
  const wanted = query.trim().toLowerCase();
  const shown = [...known.values()].filter((choice) =>
    [choice.label, choice.detail ?? ""].some((text) => text.toLowerCase().includes(wanted)),
  );
  const toggle = (choice: Choice) =>
    setToggled((before) => {
      const next = new Map(before);
      if (!next.delete(choice.key)) next.set(choice.key, choice);
      return next;
    });

  const submit = async () => {
    if (busy || held || toggled.size === 0) return;
    setBusy(true);
    setError(null);
    const changes = [...toggled.values()];
    try {
      await apply(
        changes.filter((choice) => !was.has(choice.key)),
        changes.filter((choice) => was.has(choice.key)),
      );
      onClose();
    } catch (cause) {
      setError(errorText(cause));
      setBusy(false);
    }
  };

  return (
    <>
      <input
        className="q-input"
        type="search"
        autoCapitalize="none"
        autoCorrect="off"
        data-autofocus
        aria-label={t("discussion.search")}
        placeholder={t("discussion.search")}
        value={query}
        onChange={(event) => setQuery(event.target.value)}
      />
      <fieldset className="q-dsc-choices" aria-label={title} disabled={busy}>
        {shown.map((choice) => {
          const checked = was.has(choice.key) !== toggled.has(choice.key);
          return (
            <div key={choice.key} className="q-dsc-choice">
              <Checkbox
                id={`${errorId}-${choice.key}`}
                checked={checked}
                disabled={busy}
                onCheckedChange={() => toggle(choice)}
              />
              {choice.mark}
              <label htmlFor={`${errorId}-${choice.key}`} className="min-w-0 flex-1 truncate">
                {choice.label}
              </label>
              {choice.detail ? <span className="q-faint truncate">{choice.detail}</span> : null}
            </div>
          );
        })}
        {shown.length === 0 && !error ? (
          <p className="q-faint" role="status">
            {list ? t("discussion.noMatches") : t("common:loading")}
          </p>
        ) : null}
      </fieldset>
      {list?.note ? <p className="q-faint q-dsc-note">{list.note}</p> : null}
      {error ? (
        <p id={errorId} className="q-field-error q-danger" role="alert">
          {error}{" "}
          {list ? null : (
            <button type="button" className="q-link" onClick={() => setNonce((at) => at + 1)}>
              {t("common:retry")}
            </button>
          )}
        </p>
      ) : null}
      <div className="q-cmt-a">
        <ActButton
          className="q-btn primary"
          busy={busy}
          disabled={held || toggled.size === 0}
          aria-describedby={error ? errorId : undefined}
          onClick={() => void submit()}
        >
          <SwapLabel on={busy ? 1 : 0} labels={[t("common:save"), t("discussion.saving")]} />
        </ActButton>
        <ActButton className="q-btn ghost" disabled={busy} onClick={onClose}>
          {t("common:cancel")}
        </ActButton>
      </div>
    </>
  );
}
