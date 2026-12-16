import {
  type CommandActionDetails,
  CommandGroupLabel,
  CommandGroup as CommandGroupPrimitive,
  CommandInput as CommandInputPrimitive,
  Command as CommandPrimitive,
  createCommandController,
} from "@ui-sdk/react/command";
import { CheckIcon, SearchIcon, TextCursorInputIcon } from "lucide-react";
import {
  type ReactNode,
  type Ref,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";

import { CommandEmpty, CommandItem, CommandList, CommandSeparator } from "@/components/ui/command";
import type { HarnessModel } from "@/gen";
import { isModelPlaceholder } from "@/lib/models";
import { cn } from "@/lib/utils";

/** One choice in a {@link ModelPickerList}: an id and the name its harness gave it. */
export type ModelPickerOption = {
  id: string;
  label?: string | null;
  /** A quiet word after the name: the provider, in the Favorites tab. */
  hint?: string | null;
  /** Shown before the name: the provider's logo, in the Favorites tab. */
  icon?: ReactNode;
  /** Listed but not choosable here (a harness that cannot run this thread). */
  disabled?: boolean;
};

/** The models one provider offers, under its name. */
export type ModelPickerGroup = {
  /** Identifies the provider; passed back with a pick. */
  key: string;
  /** The provider as people know it: "Claude Code", "Codex", a proxy profile. */
  label: string;
  options: readonly ModelPickerOption[];
};

/** Item values carry the group so two providers may list the same id. */
const SEP = "\u001f";
const CUSTOM = "\u001ecustom";

function itemValue(group: string, id: string): string {
  return `${group}${SEP}${id}`;
}

function optionRow(target: EventTarget | null | undefined) {
  return target instanceof Element ? target.closest<HTMLElement>('[role="option"]') : null;
}

/**
 * The picker's groups for one model list: each id with the name the harness
 * gave it, in the order the list has them.
 */
export function modelOptions(
  ids: readonly string[],
  models: readonly HarnessModel[],
): ModelPickerOption[] {
  // A placeholder (an older daemon's `default` alias) is no model to offer.
  return ids
    .filter((id) => !isModelPlaceholder(id))
    .map((id) => ({
      id,
      label: models.find((candidate) => candidate.id === id)?.display_name ?? null,
    }));
}

/**
 * The searchable, grouped model list, for the composer's model panel (see
 * `ModelSelector`) or the harness switch. The search also takes a model id the list does not have (a
 * custom alias, or a model the CLI does not advertise): "Use “…”" picks
 * exactly what was typed, so no separate text field is needed.
 *
 * A pick that returns a Promise marks its row busy until it settles.
 */
export function ModelPickerList({
  groups,
  value,
  selectedGroup,
  onPick,
  label,
  allowCustom = true,
  className,
  extra,
  hideIds = false,
  inputRef,
  onEscape,
}: {
  groups: readonly ModelPickerGroup[];
  /** The chosen model id; "" when none. */
  value: string;
  /** Which group the chosen id belongs to, when ids repeat across groups. */
  selectedGroup?: string | undefined;
  /** A model was picked, from `group` (the key) or typed into the search. */
  onPick: (model: string, group: string) => unknown;
  /** Accessible name of the search field and the list. */
  label: string;
  /** Offer what was typed as a model id when nothing matches it exactly. */
  allowCustom?: boolean;
  className?: string;
  /** Controls at the end of a row, before its check: a star, a shortcut. */
  extra?: (option: ModelPickerOption, group: ModelPickerGroup) => ReactNode;
  /** Leave out the raw id next to a named model. */
  hideIds?: boolean;
  inputRef?: Ref<HTMLInputElement>;
  onEscape?: () => void;
}) {
  const { t } = useTranslation("common");
  const [command] = useState(createCommandController);
  const [query, setQuery] = useState("");
  const selectedOwner = groups.find(
    (group) =>
      (selectedGroup === undefined || group.key === selectedGroup) &&
      group.options.some((option) => option.id === value),
  );
  const selectedItem = selectedOwner ? itemValue(selectedOwner.key, value) : null;

  // A favorite shortcut can pick without pressing a row. Follow that choice
  // unless a filter is in charge of the highlight.
  useEffect(() => {
    if (selectedItem && !command.getQuery()) command.setValue(selectedItem);
  }, [command, selectedItem]);

  const typed = query.trim();
  const exact = groups.some((group) => group.options.some((option) => option.id === typed));
  // A placeholder (`default`) is no model id, so it is never offered as one.
  const customs =
    allowCustom && typed && !exact && !isModelPlaceholder(typed)
      ? groups.length > 0
        ? groups
        : [{ key: "", label: "" }]
      : [];
  const total = groups.reduce((count, group) => count + group.options.length, 0);

  const touched = useRef<HTMLElement | null>(null);
  const selectedRow = useRef<HTMLDivElement>(null);
  const followCustom = useRef(false);
  // A confirmed alias moves from "Use …" into the catalogue. Only transfer
  // real focus if it was still on the disappearing row at unmount.
  const trackCustomRow = useCallback((row: HTMLDivElement | null) => {
    if (!row) return;
    return () => {
      if (document.activeElement === row) followCustom.current = true;
    };
  }, []);
  useLayoutEffect(() => {
    if (!followCustom.current) return;
    followCustom.current = false;
    if (selectedItem && typed === value) {
      command.setValue(selectedItem);
      // Command initially hides a new row until it has applied the filter.
      const row = selectedRow.current;
      queueMicrotask(() => {
        if (row?.isConnected && document.activeElement === document.body) {
          row.focus({ preventScroll: true });
        }
      });
    }
  }, [command, selectedItem, typed, value]);

  const pick = (item: string, { event }: CommandActionDetails) => {
    // A tap (or assistive click) need not hover first. Keep the chosen row
    // active through aria-activedescendant so arrows and typing still work.
    command.setValue(item);
    // WebKit can send a plain MouseEvent for the click after a tap.
    const row = optionRow(event?.target);
    if (row && touched.current === row) row.focus({ preventScroll: true });
    else command.focus();
    touched.current = null;
    if (item.startsWith(CUSTOM)) return onPick(typed, item.slice(CUSTOM.length + SEP.length));
    const at = item.indexOf(SEP);
    return onPick(item.slice(at + SEP.length), item.slice(0, at));
  };

  return (
    <CommandPrimitive
      className={cn("flex min-h-0 flex-col", className)}
      query={query}
      controller={command}
      onQueryChange={(next, details) => {
        // Command consumes Escape to clear a filter. In a picker one Escape
        // should dismiss the whole panel even with a search in progress.
        if (details.reason === "escape-key" && onEscape) onEscape();
        else setQuery(next);
      }}
      defaultValue={selectedItem}
      onAction={pick}
    >
      <div className="flex h-9 shrink-0 items-center gap-2 border-b border-border px-2.5 phone:h-11">
        <SearchIcon className="size-3.5 shrink-0 text-muted-foreground" aria-hidden />
        <CommandInputPrimitive
          ref={inputRef}
          aria-label={label}
          placeholder={allowCustom ? t("models.searchOrType") : t("models.search")}
          className="h-full min-w-0 flex-1 border-0 bg-transparent text-sm text-foreground outline-none placeholder:text-fg-3 phone:text-base"
          spellCheck={false}
          autoComplete="off"
        />
      </div>
      <CommandList
        className="max-h-72 p-1 phone:max-h-[50dvh]"
        onPointerDown={(event) => {
          touched.current = event.pointerType === "touch" ? optionRow(event.target) : null;
        }}
        onPointerCancel={() => {
          touched.current = null;
        }}
        onKeyDown={(event) => {
          // An attached keyboard can take over after touch moved real focus
          // into the list. Let Command handle navigation in its search field.
          if (!(event.target instanceof HTMLElement) || event.target.role !== "option") return;
          if (event.key === "Enter") {
            event.preventDefault();
            event.target.click();
          } else if (event.key.length === 1 && !event.metaKey && !event.ctrlKey && !event.altKey) {
            // Let the browser insert this very keystroke in the search.
            command.focus();
          } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
            event.preventDefault();
            command.focus();
            if (document.activeElement instanceof HTMLInputElement)
              document.activeElement.dispatchEvent(
                new KeyboardEvent("keydown", { key: event.key, bubbles: true, cancelable: true }),
              );
          }
        }}
      >
        {groups.map((group, index) =>
          group.options.length > 0 ? (
            <CommandGroupPrimitive
              key={group.key}
              className={cn(index > 0 && "-mx-1 mt-1 border-t border-border px-1 pt-1")}
            >
              {group.label ? (
                <CommandGroupLabel className="flex h-6 items-center truncate px-2 text-xs font-medium text-muted-foreground phone:h-8">
                  {group.label}
                </CommandGroupLabel>
              ) : null}
              {group.options.map((option) => {
                const selected =
                  option.id === value &&
                  (selectedGroup === undefined || selectedGroup === group.key);
                // Two models with one name are told apart by their ids.
                const twin =
                  option.label != null &&
                  group.options.some(
                    (other) => other.id !== option.id && other.label === option.label,
                  );
                const named = (!hideIds || twin) && option.label && option.label !== option.id;
                return (
                  <CommandItem
                    key={option.id}
                    ref={selected ? selectedRow : undefined}
                    tabIndex={-1}
                    value={itemValue(group.key, option.id)}
                    label={twin ? `${option.label} (${option.id})` : (option.label ?? option.id)}
                    keywords={[option.id, group.label]}
                    data-current={selected ? "" : undefined}
                    aria-checked={selected}
                    disabled={option.disabled === true}
                    className="group/row h-7 gap-2 rounded-sm px-2"
                    icon={option.icon}
                    trailing={
                      <span className="inline-flex items-center gap-1.5">
                        {extra?.(option, group)}
                        {named ? (
                          <span className="max-w-28 truncate font-mono text-[11px]">
                            {option.id}
                          </span>
                        ) : null}
                        <CheckIcon
                          className={cn("size-3.5", !selected && "invisible")}
                          aria-hidden
                        />
                      </span>
                    }
                  >
                    <span className={cn(!option.label && "font-mono text-[13px]")}>
                      {option.label ?? option.id}
                    </span>
                    {option.hint ? (
                      <span className="ms-2 text-xs text-muted-foreground">{option.hint}</span>
                    ) : null}
                    {selected ? <span className="sr-only">{t("models.current")}</span> : null}
                  </CommandItem>
                );
              })}
            </CommandGroupPrimitive>
          ) : null,
        )}
        {customs.length > 0 ? (
          <>
            {total > 0 ? <CommandSeparator /> : null}
            {customs.map((group) => {
              const selected = typed === value && group.key === (selectedGroup ?? customs[0]?.key);
              return (
                <CommandItem
                  key={`custom-${group.key}`}
                  ref={trackCustomRow}
                  tabIndex={-1}
                  value={`${CUSTOM}${SEP}${group.key}`}
                  label={typed}
                  data-current={selected ? "" : undefined}
                  aria-checked={selected}
                  icon={<TextCursorInputIcon />}
                  className="h-7 gap-2 rounded-sm px-2"
                  trailing={
                    <span className="inline-flex items-center gap-1.5">
                      {customs.length > 1 ? group.label : null}
                      {selected ? <CheckIcon className="size-3.5" aria-hidden /> : null}
                    </span>
                  }
                >
                  {t("models.useTyped", { model: typed })}
                </CommandItem>
              );
            })}
          </>
        ) : null}
      </CommandList>
      <CommandEmpty className="py-5 text-xs">{t("models.noMatch")}</CommandEmpty>
    </CommandPrimitive>
  );
}
