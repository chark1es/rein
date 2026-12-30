import { useState } from "react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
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
  Menu,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuRadioGroup,
  MenuRadioItem,
  MenuSeparator,
  MenuTrigger,
} from "@/components/ui/menu";
import {
  CHECKS,
  DRAFTS,
  deleteView,
  MAX_VIEW_NAME,
  NO_REFINE,
  type PrList,
  type PrRefine,
  REVIEWS,
  type SavedPrView,
  sameName,
  sameRefine,
  saveView,
  useSavedViews,
} from "./listView";
import "./list.css";

/** Search, filters and saved views above the pull request list. */
export function PrListTools({
  list,
  lists,
  refine,
  onRefine,
  onApply,
}: {
  list: PrList;
  /** The lists on offer now; "This branch" needs a thread with a branch. */
  lists: readonly PrList[];
  refine: PrRefine;
  onRefine: (refine: PrRefine) => void;
  onApply: (view: SavedPrView) => void;
}) {
  const { t } = useTranslation("pullRequests");
  const views = useSavedViews();
  const [naming, setNaming] = useState(false);
  const active = views.find((view) => view.list === list && sameRefine(view, refine));
  const filters =
    Number(refine.checks !== "any") +
    Number(refine.review !== "any") +
    Number(refine.drafts !== "any");

  return (
    <search className="q-pr-tools">
      <input
        type="search"
        autoCapitalize="none"
        autoCorrect="off"
        className="q-input"
        value={refine.query}
        placeholder={t("refine.search")}
        aria-label={t("refine.search")}
        onChange={(event) => onRefine({ ...refine, query: event.target.value })}
      />
      <Menu>
        <MenuTrigger className="q-btn ghost">
          <SwapLabel
            labels={[t("refine.label"), t("refine.active", { count: Math.max(filters, 1) })]}
            on={filters > 0}
          />
        </MenuTrigger>
        <MenuContent align="end" className="min-w-52">
          <Choices
            label={t("refine.checks")}
            value={refine.checks}
            options={CHECKS.map((value) => ({
              value,
              label: value === "any" ? t("refine.any") : t(`summaryChecks.${value}`),
            }))}
            onPick={(checks) => onRefine({ ...refine, checks })}
          />
          <MenuSeparator />
          <Choices
            label={t("refine.review")}
            value={refine.review}
            options={REVIEWS.map((value) => ({
              value,
              // A list cannot tell a requested review from one it knows nothing of.
              label:
                value === "any"
                  ? t("refine.any")
                  : value === "pending"
                    ? t("refine.undecided")
                    : t(`reviewChip.${value}`),
            }))}
            onPick={(review) => onRefine({ ...refine, review })}
          />
          <MenuSeparator />
          <Choices
            label={t("refine.drafts")}
            value={refine.drafts}
            options={DRAFTS.map((value) => ({
              value,
              label: value === "any" ? t("refine.any") : t(`refine.${value}`),
            }))}
            onPick={(drafts) => onRefine({ ...refine, drafts })}
          />
        </MenuContent>
      </Menu>
      <Menu>
        <MenuTrigger className="q-btn ghost">{active?.name ?? t("views.label")}</MenuTrigger>
        <MenuContent align="end" className="w-64">
          {views.length > 0 ? (
            <>
              <MenuRadioGroup
                aria-label={t("views.label")}
                value={active?.name ?? ""}
                onValueChange={(name: string) => {
                  const view = views.find((known) => known.name === name);
                  if (view) onApply(view);
                }}
              >
                {views.map((view) => (
                  <MenuRadioItem
                    key={view.name}
                    value={view.name}
                    closeOnSelect
                    disabled={!lists.includes(view.list)}
                  >
                    {view.name}
                  </MenuRadioItem>
                ))}
              </MenuRadioGroup>
              <MenuSeparator />
            </>
          ) : null}
          <MenuItem onSelect={() => setNaming(true)}>{t("views.save")}</MenuItem>
          {active ? (
            <MenuItem onSelect={() => deleteView(active.name)}>
              {t("views.delete", { name: active.name })}
            </MenuItem>
          ) : null}
        </MenuContent>
      </Menu>
      {sameRefine(refine, NO_REFINE) ? null : (
        <button type="button" className="q-btn ghost" onClick={() => onRefine(NO_REFINE)}>
          {t("refine.clear")}
        </button>
      )}
      <Dialog open={naming} onOpenChange={setNaming}>
        <DialogContent size="sm">
          <SaveView
            initial={active?.name ?? ""}
            views={views}
            view={{ ...refine, list }}
            onDone={() => setNaming(false)}
          />
        </DialogContent>
      </Dialog>
    </search>
  );
}

function Choices<T extends string>({
  label,
  value,
  options,
  onPick,
}: {
  label: string;
  value: T;
  options: { value: T; label: string }[];
  onPick: (value: T) => void;
}) {
  return (
    <MenuGroup>
      <MenuGroupLabel>{label}</MenuGroupLabel>
      <MenuRadioGroup aria-label={label} value={value} onValueChange={(next) => onPick(next as T)}>
        {options.map((option) => (
          <MenuRadioItem key={option.value} value={option.value}>
            {option.label}
          </MenuRadioItem>
        ))}
      </MenuRadioGroup>
    </MenuGroup>
  );
}

/** Mounted with the dialog, so each opening starts from the current view. */
function SaveView({
  initial,
  views,
  view,
  onDone,
}: {
  initial: string;
  views: SavedPrView[];
  view: Omit<SavedPrView, "name">;
  onDone: () => void;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const [name, setName] = useState(initial);
  const [full, setFull] = useState(false);
  const taken = views.some((known) => sameName(known.name, name));
  const save = () => {
    if (!name.trim()) return;
    if (saveView({ ...view, name })) onDone();
    else setFull(true);
  };
  return (
    <>
      <DialogHeader>
        <DialogTitle>{t("views.title")}</DialogTitle>
        <DialogDescription>{t("views.description")}</DialogDescription>
      </DialogHeader>
      <DialogBody>
        <form
          onSubmit={(event) => {
            event.preventDefault();
            save();
          }}
        >
          <label className="q-field" style={{ display: "block" }}>
            <span className="t">{t("views.name")}</span>
            <input
              className="q-input"
              value={name}
              maxLength={MAX_VIEW_NAME}
              autoComplete="off"
              onChange={(event) => setName(event.target.value)}
            />
          </label>
          {full ? (
            <p className="m-0 text-xs text-danger" role="alert">
              {t("views.full")}
            </p>
          ) : null}
        </form>
      </DialogBody>
      <DialogFooter>
        <Button variant="ghost" onClick={onDone}>
          {t("common:cancel")}
        </Button>
        <Button disabled={!name.trim()} onClick={save}>
          <SwapLabel labels={[t("common:save"), t("views.replace")]} on={taken} />
        </Button>
      </DialogFooter>
    </>
  );
}
