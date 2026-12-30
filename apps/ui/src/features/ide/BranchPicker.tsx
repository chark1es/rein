import { CheckIcon, ChevronDownIcon } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  Command,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command";
import { Popover, PopoverContent, PopoverTitle, PopoverTrigger } from "@/components/ui/popover";
import { selectTriggerVariants } from "@/components/ui/select";
import { Skeleton } from "@/components/ui/skeleton";
import type { HostId } from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { getClient } from "@/lib/store/appStore";
import { frontOwner, ownedKey } from "@/lib/store/pageOwner";
import { cn } from "@/lib/utils";

/** Branches asked for at once. */
export const BRANCH_PAGE = 100;
/** How long typing rests before the daemon is asked. */
export const BRANCH_QUERY_MS = 120;

type Pages = {
  /** The text these branches are for; null before the first answer. */
  query: string | null;
  branches: string[];
  next: string | null;
  defaultBase: string | null;
  current: string | null;
  status: "idle" | "loading" | "more" | "error";
};

const NONE: Pages = {
  query: null,
  branches: [],
  next: null,
  defaultBase: null,
  current: null,
  status: "loading",
};

/**
 * The branches that contain `query`, page after page. An answer counts only
 * for the text and the opening it was asked for: anything typed since then,
 * also back to the same text, asks anew.
 */
function useBranchPages(target: { host: HostId; workspace: string }, query: string) {
  const { host, workspace } = target;
  const needle = query.trim();
  const [pages, setPages] = useState<Pages>(NONE);
  const turn = useRef(0);
  const first = useRef(true);

  const read = useCallback(
    async (cursor: string | null) => {
      const mine = turn.current;
      const live = () => turn.current === mine;
      const client = getClient();
      const page = async (from: string | null) => {
        const response = await client.request({
          type: "fs_branches",
          host,
          workspace,
          query: needle,
          limit: BRANCH_PAGE,
          ...(from === null ? {} : { cursor: from }),
        });
        return response.branches;
      };
      setPages((pages) => ({ ...pages, status: cursor === null ? "loading" : "more" }));
      try {
        let from = cursor;
        let answer = await page(from).catch((cause: unknown) => {
          // The branches changed since: these pages belong to no list any more.
          if (from === null || toProtoError(cause).code !== "conflict") throw cause;
          from = null;
          return null;
        });
        if (!live()) return;
        answer ??= await page(null);
        if (!live()) return;
        const { branches, default_base, current, next_cursor } = answer;
        setPages((before) =>
          // The list this page goes on from was read again meanwhile.
          from !== null && before.next !== from
            ? before
            : {
                query: needle,
                branches: from === null ? branches : [...before.branches, ...branches],
                next: next_cursor ?? null,
                defaultBase: default_base,
                current: current ?? null,
                status: "idle",
              },
        );
      } catch {
        if (live()) setPages((pages) => ({ ...pages, status: "error" }));
      }
    },
    [host, workspace, needle],
  );

  useEffect(() => {
    turn.current += 1;
    const timer = setTimeout(() => void read(null), first.current ? 0 : BRANCH_QUERY_MS);
    first.current = false;
    return () => {
      turn.current += 1;
      clearTimeout(timer);
    };
  }, [read]);

  const settled = pages.query === needle;
  const more = () => {
    if (settled && pages.next !== null && pages.status !== "more") void read(pages.next);
  };
  return {
    ...pages,
    settled,
    more,
    /** Asks again for what failed: the next page, or the first one. */
    retry: () => void read(settled ? pages.next : null),
  };
}

/**
 * The branch a review compares with, for a daemon that gives the list in pages
 * (ADR-314): a search over all of them. The base in use, the default and the
 * checked-out branch stay at the top whatever is typed.
 */
export function BranchPicker({
  host,
  workspace,
  base,
  placeholder,
  onChange,
}: {
  host: HostId;
  workspace: string;
  /** The branch compared with now. */
  base: string | null;
  placeholder: string;
  onChange: (branch: string) => void;
}) {
  const { t } = useTranslation("ide");
  const [open, setOpen] = useState(false);
  const label = t("bar.baseBranch");
  return (
    <Popover open={open} onOpenChange={(next) => setOpen(next)}>
      <PopoverTrigger
        className={cn(selectTriggerVariants({}), "w-auto max-w-full")}
        aria-label={`${label}: ${base ?? placeholder}`}
        data-placeholder={base === null ? "" : undefined}
      >
        <span className="min-w-0 flex-1 truncate">
          {base === null ? placeholder : <bdi>{base}</bdi>}
        </span>
        <ChevronDownIcon className="size-3.5 shrink-0 text-muted-foreground" aria-hidden />
      </PopoverTrigger>
      <PopoverContent
        align="start"
        sideOffset={4}
        className="flex w-72 flex-col overflow-hidden p-0 [scrollbar-gutter:auto]"
      >
        <PopoverTitle className="sr-only">{label}</PopoverTitle>
        {open ? (
          <BranchList
            key={ownedKey(frontOwner(), host, workspace)}
            host={host}
            workspace={workspace}
            base={base}
            onClose={() => setOpen(false)}
            onPick={(branch) => {
              setOpen(false);
              onChange(branch);
            }}
          />
        ) : null}
      </PopoverContent>
    </Popover>
  );
}

function BranchList({
  host,
  workspace,
  base,
  onPick,
  onClose,
}: {
  host: HostId;
  workspace: string;
  base: string | null;
  onPick: (branch: string) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation(["ide", "common"]);
  const [query, setQuery] = useState("");
  const pages = useBranchPages({ host, workspace }, query);
  const { current, defaultBase, settled, status } = pages;
  const fixed = [...new Set([base, defaultBase, current])].filter((name) => name !== null);
  // Branches of the text before stay until the new ones are there.
  const rows = pages.branches.filter((name) => !fixed.includes(name));
  const needle = query.trim().toLowerCase();
  const best = !settled
    ? null
    : needle === ""
      ? (fixed[0] ?? rows[0] ?? null)
      : (fixed.find((name) => name.toLowerCase().includes(needle)) ?? rows[0] ?? null);
  // Enter takes a branch of the text on screen, never one of the text before.
  const [chosen, setChosen] = useState<{ query: string; value: string | null } | null>(null);
  const highlighted = chosen?.query === query ? chosen.value : best;

  const hint = (name: string) =>
    name === defaultBase
      ? t("bar.defaultBranch")
      : name === current
        ? t("bar.checkedOut")
        : undefined;
  const row = (name: string) => (
    <CommandItem
      key={name}
      value={name}
      title={name}
      aria-checked={name === base}
      trailing={
        <span className="inline-flex items-center gap-1.5">
          {hint(name)}
          <CheckIcon className={cn("size-3.5", name !== base && "invisible")} aria-hidden />
        </span>
      }
      onSelect={() => onPick(name)}
    >
      <bdi className="font-mono text-xs">{name}</bdi>
    </CommandItem>
  );
  return (
    <Command
      filter={false}
      autoHighlight={false}
      loop={false}
      query={query}
      onQueryChange={(next, details) => {
        // One Escape closes the picker, also with text typed.
        if (details.reason === "escape-key") onClose();
        else setQuery(next);
      }}
      value={highlighted}
      onValueChange={(value) => setChosen({ query, value })}
      status={status === "error" ? "error" : settled && status === "idle" ? "idle" : "loading"}
      onLoadMore={pages.more}
      className="h-[min(var(--available-height),23rem)]"
    >
      <CommandInput
        compact
        aria-label={t("bar.searchBranches")}
        placeholder={t("bar.searchBranches")}
      />
      <CommandList aria-label={t("bar.baseBranch")} className="p-1">
        {fixed.length > 0 ? (
          <CommandGroup heading={t("bar.inUse")}>{fixed.map(row)}</CommandGroup>
        ) : null}
        {rows.length > 0 ? (
          <CommandGroup heading={t("bar.branches")}>{rows.map(row)}</CommandGroup>
        ) : null}
        {(pages.query === null && status === "loading") || status === "more" ? <Bars /> : null}
      </CommandList>
      {status === "error" ? (
        <div className="flex shrink-0 items-center gap-2 border-t border-border px-3 py-2 text-xs text-muted-foreground">
          <span role="alert" className="min-w-0 flex-1">
            {t("bar.branchesFailed")}
          </span>
          <button type="button" className="q-btn secondary" onClick={pages.retry}>
            {t("common:retry")}
          </button>
        </div>
      ) : settled && rows.length === 0 && needle !== "" && best === null ? (
        <p className="m-0 px-3 py-3 text-xs text-muted-foreground">{t("bar.noBranch")}</p>
      ) : null}
    </Command>
  );
}

/** Rows on their way; the list itself says that it is loading. */
function Bars() {
  return (
    <div className="q-skel-wait" aria-hidden>
      {["46%", "62%", "38%"].map((width) => (
        <div key={width} className="flex h-8 items-center px-2.5 phone:h-11">
          <Skeleton width={width} height={10} />
        </div>
      ))}
    </div>
  );
}
