import { BookmarkIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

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
import {
  Menu,
  MenuContent,
  MenuItem,
  MenuRadioGroup,
  MenuRadioItem,
  MenuSeparator,
  MenuTrigger,
} from "@/components/ui/menu";
import { ActButton, SwapLabel } from "@/features/forge/SwapLabel";
import type { ForgeIssueFilter, SavedIssueFilter } from "@/gen";
import { pushToast } from "@/lib/store/appStore";

import { type IssueApi, issueError } from "./store";

/** The most characters the daemon takes in a filter's name. */
const NAME_MAX = 60;

/**
 * The person's named filters. The daemon keeps them, without a project or an
 * account, so one filter works in every project and on every device.
 */
export function SavedFilters({
  phone,
  filters,
  filter,
  query,
  api,
  onChange,
  onApply,
}: {
  phone: boolean;
  filters: SavedIssueFilter[];
  /** What the page lists now, which is what Save keeps. */
  filter: ForgeIssueFilter;
  query: string;
  api: () => IssueApi;
  onChange: (filters: SavedIssueFilter[]) => void;
  onApply: (saved: SavedIssueFilter) => void;
}) {
  const { t } = useTranslation(["issues", "common"]);
  const [naming, setNaming] = useState(false);
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const active = filters.find((saved) => saved.filter === filter && (saved.query ?? "") === query);
  const wanted = name.trim();
  // Saving under a name that is taken changes that filter, and says so.
  const taken = filters.find((saved) => saved.name.toLowerCase() === wanted.toLowerCase());
  const filterName = t(`filters.${filter}`);

  const save = async () => {
    if (!wanted || busy) return;
    setBusy(true);
    setError(null);
    try {
      onChange(await api().saveIssueFilter(taken?.id ?? null, wanted, filter, query || null));
      setNaming(false);
    } catch (cause) {
      setError(issueError(cause));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (saved: SavedIssueFilter) => {
    try {
      onChange(await api().deleteIssueFilter(saved.id));
    } catch (cause) {
      pushToast({
        title: t("saved.deleteFailed"),
        description: issueError(cause),
        variant: "error",
      });
    }
  };

  return (
    <>
      <Menu>
        <MenuTrigger className={phone ? "navbtn" : "q-btn ghost"} aria-label={t("saved.label")}>
          {phone ? (
            <BookmarkIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
          ) : (
            t("saved.label")
          )}
        </MenuTrigger>
        <MenuContent align="end" className="w-64">
          {filters.length > 0 ? (
            <>
              <MenuRadioGroup
                aria-label={t("saved.label")}
                value={active?.id ?? ""}
                onValueChange={(id: string) => {
                  const chosen = filters.find((saved) => saved.id === id);
                  if (chosen) onApply(chosen);
                }}
              >
                {filters.map((saved) => (
                  <MenuRadioItem key={saved.id} value={saved.id}>
                    {saved.name}
                  </MenuRadioItem>
                ))}
              </MenuRadioGroup>
              <MenuSeparator />
            </>
          ) : null}
          <MenuItem
            onSelect={() => {
              setName(active?.name ?? "");
              setError(null);
              setNaming(true);
            }}
          >
            {t("saved.save")}
          </MenuItem>
          {active ? (
            <MenuItem onSelect={() => void remove(active)}>
              {t("saved.delete", { name: active.name })}
            </MenuItem>
          ) : null}
        </MenuContent>
      </Menu>
      <Dialog open={naming} onOpenChange={setNaming}>
        <DialogContent size="sm">
          <DialogHeader>
            <DialogTitle>{t("saved.title")}</DialogTitle>
            <DialogDescription>
              {query
                ? t("saved.keepsSearch", { filter: filterName, query })
                : t("saved.keeps", { filter: filterName })}
            </DialogDescription>
          </DialogHeader>
          <DialogBody>
            <form
              className="flex flex-col gap-1.5"
              onSubmit={(event) => {
                event.preventDefault();
                void save();
              }}
            >
              <label className="q-field" style={{ display: "block" }}>
                <span className="t">{t("saved.name")}</span>
                <input
                  className="q-input"
                  value={name}
                  maxLength={NAME_MAX}
                  autoComplete="off"
                  onChange={(event) => setName(event.target.value)}
                />
              </label>
              {error ? (
                <p className="m-0 text-xs text-danger" role="alert">
                  {error}
                </p>
              ) : null}
            </form>
          </DialogBody>
          <DialogFooter>
            <Button variant="ghost" onClick={() => setNaming(false)}>
              {t("common:cancel")}
            </Button>
            <ActButton
              className={buttonVariants()}
              busy={busy}
              disabled={!wanted}
              onClick={() => void save()}
            >
              {/* The word changes while the name is typed. */}
              <SwapLabel on={taken ? 1 : 0} labels={[t("common:save"), t("saved.replace")]} />
            </ActButton>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  );
}
