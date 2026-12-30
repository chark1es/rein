import { CheckIcon, ChevronDownIcon, StarIcon, ZapIcon } from "lucide-react";
import { type KeyboardEvent, type ReactNode, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { HarnessIcon } from "@/components/thread/HarnessIcon";
import { Button } from "@/components/ui/button";
import { Kbd, shortcut } from "@/components/ui/kbd";
import { sheetSurface } from "@/components/ui/menu";
import {
  Popover,
  PopoverClose,
  PopoverContent,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import type { HarnessKind } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { useComposerPicker } from "@/lib/composerPickers";
import { sheetSurfaceRef } from "@/lib/sheet-motion";
import { effortLabel } from "@/lib/threadControls";
import { cn } from "@/lib/utils";
import type { EffortLevel } from "./effortChoice";
import { isFavorite, toggleFavorite, useModelFavorites } from "./favorites";
import { type ModelPickerGroup, ModelPickerList, type ModelPickerOption } from "./ModelPicker";

/** What the speed row needs: whether to show it, its state and what it says. */
export type FastControl = {
  /** The model has a fast tier. A chosen Fast also shows without one, so it can be turned off. */
  offered: boolean;
  value: boolean;
  onChange: (fast: boolean) => void;
  /** One quiet line beside the row: what Fast costs, or why the model has none. */
  note?: string | null;
};

/** One harness (or configured agent) in the picker's rail, with its models. */
export type ModelProvider = {
  /** A harness kind, or `acp:<agent id>`; passed back with a pick. */
  key: string;
  /** Which logo the rail shows. */
  harness: HarnessKind;
  /** "Claude Code", "Codex", an agent's own name. */
  label: string;
  /** Its models, grouped by where they come from (its own list, a proxy). */
  groups: readonly ModelPickerGroup[];
  /** It cannot be chosen here; `disabledHint` says why. */
  disabled?: boolean;
  disabledHint?: string;
  /** Its first list is still being read: placeholder rows stand in for it. */
  loading?: boolean;
  /**
   * It names no models and picks its own (a configured agent that lists
   * none): this sentence stands where the list would, and the provider is
   * chosen as it is, with no model (`onPick` gets `""`).
   */
  picksOwnModel?: string;
  /** Under the list while this provider is shown: detection status, Refresh. */
  status?: ReactNode;
};

const FAVORITES = "\u001efavorites";
/** Favourite rows carry their provider, since two providers may list one id. */
const FAV_SEP = "\u001d";

/** The first nine favourites answer Ctrl/Cmd+1…9 while the picker is open. */
const SHORTCUTS = 9;

/**
 * The composer's model control, after T3 Code's picker: one trigger with the
 * harness's logo, the model and its reasoning level, opening a panel with
 * the harnesses down the side (and a Favorites tab), a searchable model list,
 * the reasoning levels of the chosen model, and the speed tier.
 *
 * Browsing another harness's tab changes nothing; picking one of its models
 * chooses that harness and model together (on a new-thread draft), or moves
 * the thread there (in a thread, after a confirmation). The panel stays
 * open so the model, level and speed can be chosen together (ADR-175).
 *
 * There is no "Default" row or level: the caller starts on the model and the
 * level the harness itself reports as its defaults.
 */
export function ModelSelector({
  providers,
  provider,
  value,
  selectedGroup,
  onPick,
  onBrowse,
  defaultActions,
  efforts,
  effort,
  onEffort,
  fast,
  label,
  placeholder,
  loading = false,
  allowCustom = true,
  disabled = false,
  side = "top",
  align = "end",
  chordActive = false,
  trigger = "full",
}: {
  providers: readonly ModelProvider[];
  /** The chosen provider's key. */
  provider: string;
  /** The chosen model id; "" when none. */
  value: string;
  /** Which of the chosen provider's groups `value` came from, when ids repeat. */
  selectedGroup?: string;
  onPick: (provider: string, model: string, group: string) => unknown;
  /** A provider's tab was opened (a configured agent may need probing). */
  onBrowse?: (provider: string) => void;
  defaultActions?: ReactNode;
  /** The levels the chosen model offers. */
  efforts: readonly string[];
  /** The chosen level; `null` while none is (nothing is checked). */
  effort: EffortLevel;
  onEffort: (level: string) => void;
  fast?: FastControl;
  /** Accessible name of the trigger and the panel. */
  label: string;
  /** The trigger's text while no model is chosen. */
  placeholder?: string;
  /** Nothing is chosen yet because the harnesses are still being read. */
  loading?: boolean;
  allowCustom?: boolean;
  disabled?: boolean;
  side?: "top" | "bottom";
  align?: "start" | "end";
  /**
   * Opens on the model and effort picker chords while true: the composer
   * that holds this picker is the one on screen (ADR-119).
   */
  chordActive?: boolean;
  /**
   * What the trigger shows: the logo, model, level and Fast (`full`); the
   * logo and model (`name`); or the logo alone (`icon`), as the phone
   * composer's rows do (ADR-165). The model's name is always its
   * accessible name.
   */
  trigger?: "full" | "name" | "icon";
}) {
  const { t } = useTranslation(["composer", "common"]);
  const isPhone = useIsPhone();
  const favorites = useModelFavorites();
  const [open, setOpen] = useState(false);
  const [browsing, setBrowsing] = useState(provider);
  const searchRef = useRef<HTMLInputElement>(null);

  const current = providers.find((entry) => entry.key === provider);
  // The chosen harness may have no tab (none installed but an agent is):
  // open on the first one there is, so the panel is never empty.
  const homeTab = current ? provider : (providers[0]?.key ?? provider);
  const chosen = current?.groups
    .filter((group) => selectedGroup === undefined || group.key === selectedGroup)
    .flatMap((group) => group.options)
    .find((option) => option.id === value);
  // A model for a harness that is not on offer (none installed) is no choice.
  const modelName = value && current ? (chosen?.label ?? value) : (placeholder ?? "");
  const shownTab =
    browsing === FAVORITES || providers.some((entry) => entry.key === browsing)
      ? browsing
      : homeTab;
  const shown = providers.find((entry) => entry.key === shownTab);

  // Favourites whose provider is here, in the order they were starred. The
  // shortcuts go to those that can be picked here, in that order.
  const starred = favorites.filter((entry) => providers.some((p) => p.key === entry.provider));
  const pickable = starred.filter(
    (entry) => !providers.find((p) => p.key === entry.provider)?.disabled,
  );
  const shortcutOf = (owner: string, model: string): number =>
    pickable.findIndex((entry) => entry.provider === owner && entry.model === model);
  const favoriteOptions: ModelPickerOption[] = starred.map((entry) => {
    const owner = providers.find((p) => p.key === entry.provider);
    const option = owner?.groups
      .flatMap((group) => group.options)
      .find((candidate) => candidate.id === entry.model);
    return {
      id: `${entry.provider}${FAV_SEP}${entry.model}`,
      label: option?.label ?? entry.model,
      hint: owner?.label ?? null,
      icon: owner ? <HarnessIcon harness={owner.harness} className="size-3.5" /> : null,
      // A favourite under a harness that cannot be chosen here is shown, not picked.
      ...(owner?.disabled ? { disabled: true } : {}),
    };
  });

  const browse = (key: string) => {
    setBrowsing(key);
    if (key !== FAVORITES) onBrowse?.(key);
  };

  // A new tab mounts a new list: put the cursor in its search, as T3 does.
  // biome-ignore lint/correctness/useExhaustiveDependencies: runs when the tab shown changes.
  useEffect(() => {
    if (open) searchRef.current?.focus();
  }, [shownTab]);

  // The rail is one stop in the tab order; the arrow keys move along it.
  const railRef = useRef<HTMLDivElement>(null);
  const onRailKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const buttons = Array.from(railRef.current?.querySelectorAll("button") ?? []);
    const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
    if (at < 0) return;
    const next =
      event.key === "ArrowDown"
        ? (at + 1) % buttons.length
        : event.key === "ArrowUp"
          ? (at - 1 + buttons.length) % buttons.length
          : event.key === "Home"
            ? 0
            : event.key === "End"
              ? buttons.length - 1
              : -1;
    if (next < 0) return;
    event.preventDefault();
    buttons[next]?.focus();
  };

  const setOpenState = (next: boolean) => {
    setOpen(next);
    // Each open starts on the chosen harness, like T3 Code.
    if (next) {
      setBrowsing(homeTab);
      onBrowse?.(homeTab);
    }
  };

  const effortsRef = useRef<HTMLFieldSetElement>(null);
  useComposerPicker(["model", "effort"], chordActive && !disabled, (picker) => {
    setOpenState(true);
    if (picker === "effort") {
      // After the panel mounts: the chosen level, else the first one.
      requestAnimationFrame(() => {
        const levels = effortsRef.current;
        const target =
          levels?.querySelector<HTMLElement>("[aria-checked='true'], [aria-pressed='true']") ??
          levels?.querySelector<HTMLElement>("button");
        target?.focus();
      });
    }
    return true;
  });

  const pick = (providerKey: string, model: string, group: string) => {
    const owner = providers.find((entry) => entry.key === providerKey);
    if (!owner || owner.disabled) return;
    return onPick(providerKey, model, group);
  };

  const pickFavorite = (encoded: string) => {
    const at = encoded.indexOf(FAV_SEP);
    const providerKey = encoded.slice(0, at);
    const model = encoded.slice(at + FAV_SEP.length);
    const owner = providers.find((entry) => entry.key === providerKey);
    const group =
      owner?.groups.find((candidate) => candidate.options.some((option) => option.id === model))
        ?.key ??
      owner?.groups[0]?.key ??
      "";
    return pick(providerKey, model, group);
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    // Shift is allowed: some layouts (AZERTY) need it for digits. The key's
    // position decides, so the digit printed on it works everywhere.
    if (!(event.ctrlKey || event.metaKey) || event.altKey) return;
    const digit = Number.parseInt(
      // A keypad key is a digit only with NumLock on; off, it is an arrow.
      // Shift can flip a keypad digit to its arrow while NumLock stays on.
      (/^Digit([1-9])$/.exec(event.code) ??
        (event.getModifierState("NumLock") || /^[1-9]$/.test(event.key)
          ? /^Numpad([1-9])$/.exec(event.code)
          : null))?.[1] ?? event.key,
      10,
    );
    if (!(digit >= 1 && digit <= SHORTCUTS)) return;
    const entry = pickable[digit - 1];
    if (!entry) return;
    event.preventDefault();
    event.stopPropagation();
    if (shownTab !== FAVORITES && entry.provider !== shownTab) setBrowsing(FAVORITES);
    void pickFavorite(`${entry.provider}${FAV_SEP}${entry.model}`);
  };

  const levels =
    effort !== null && !efforts.some((level) => level.toLowerCase() === effort.toLowerCase())
      ? [...efforts, effort]
      : efforts;
  /** The defaults footer speaks of the chosen model, so only where it is listed. */
  const defaultsApply =
    shownTab === provider || (shownTab === FAVORITES && isFavorite(starred, provider, value));
  const showFast = fast !== undefined && (fast.offered || fast.value);
  const summary = [
    current?.label,
    modelName,
    effort !== null ? effortLabel(effort) : null,
    fast?.value ? t("common:fast") : null,
  ]
    .filter(Boolean)
    .join(" · ");

  const star = (providerKey: string, model: string, name: string) => {
    const on = isFavorite(favorites, providerKey, model);
    return (
      <button
        type="button"
        tabIndex={-1}
        aria-pressed={on}
        aria-label={
          on
            ? t("composer:picker.unstar", { model: name })
            : t("composer:picker.star", { model: name })
        }
        title={on ? t("composer:picker.unstarShort") : t("composer:picker.starShort")}
        className={cn(
          "inline-flex size-5 items-center justify-center rounded-sm text-muted-foreground hover:text-foreground",
          on
            ? "text-foreground"
            : // Always in sight on a phone, which has no hover.
              "opacity-0 group-hover/row:opacity-100 in-data-highlighted:opacity-100 phone:opacity-60",
        )}
        onPointerDown={(event) => event.stopPropagation()}
        onPointerUp={(event) => event.stopPropagation()}
        onMouseDown={(event) => event.stopPropagation()}
        onClick={(event) => {
          event.preventDefault();
          event.stopPropagation();
          toggleFavorite(providerKey, model);
        }}
      >
        <StarIcon className={cn("size-3.5", on && "fill-current")} aria-hidden />
      </button>
    );
  };

  return (
    <Popover
      open={open}
      onOpenChange={setOpenState}
      presentation={isPhone ? "sheet" : "popover"}
      modal={isPhone ? true : "trap-focus"}
    >
      <Tip lazy label={summary}>
        <PopoverTrigger
          className="q-model min-w-0"
          disabled={disabled}
          data-model-picker-trigger=""
          data-value={value}
        >
          <span className="sr-only">
            {trigger === "icon" ? `${label}: ${modelName}` : `${label}: `}
          </span>
          {current ? <HarnessIcon harness={current.harness} className="size-3.5" /> : null}
          {trigger === "icon" ? null : loading && !(value && current) ? (
            // A bar in the label's place, after the same 180 ms wait as every
            // placeholder; the wait sits on a wrapper so the bar keeps its pulse.
            <span className="q-skel-wait block" data-model-selector-loading="">
              <Skeleton className="h-3 w-24" />
            </span>
          ) : (
            <span
              className={cn("min-w-0 truncate", !(value && current) && "text-muted-foreground")}
            >
              {modelName}
            </span>
          )}
          {effort !== null && trigger === "full" ? (
            <span className="shrink-0 font-normal text-fg-3">{effortLabel(effort)}</span>
          ) : null}
          {fast?.value && trigger === "full" ? (
            <ZapIcon
              className="q-icon s14 shrink-0 fill-current"
              strokeWidth={1.5}
              aria-label={t("common:fast")}
            />
          ) : null}
          <ChevronDownIcon
            className={cn("q-icon s14 shrink-0", open && "q-rot180")}
            strokeWidth={1.5}
            aria-hidden
          />
        </PopoverTrigger>
      </Tip>
      <PopoverContent
        side={side}
        align={align}
        ref={sheetSurfaceRef}
        className={cn(
          "flex w-[38rem] flex-col overflow-hidden p-0 [scrollbar-gutter:auto] whitespace-normal",
          sheetSurface,
          // Override the SDK’s inline containment so a header swipe can scroll its snap viewport.
          "data-[driver=scroll-snap]:overscroll-auto! data-[presentation=sheet]:px-0 data-[presentation=sheet]:pt-0",
        )}
        onKeyDown={onKeyDown}
        // Straight into the search, as T3 Code opens its picker.
        initialFocus={() => searchRef.current}
        data-model-selector=""
      >
        <div className="sr-only phone:not-sr-only phone:flex phone:h-11 phone:shrink-0 phone:items-center phone:justify-between phone:border-b phone:border-border phone:ps-3">
          <PopoverTitle>{label}</PopoverTitle>
          {isPhone ? (
            <PopoverClose className="h-11 px-3 text-base text-accent-tx">
              {t("common:done")}
            </PopoverClose>
          ) : null}
        </div>
        {/* At most 20rem tall, less in a short window: every column scrolls on its own. */}
        <div className="flex h-80 max-h-full min-h-0 shrink phone:h-auto phone:flex-col phone:overflow-y-auto">
          <div className="flex min-h-0 min-w-0 flex-1 phone:h-[min(50dvh,22rem)] phone:min-h-40 phone:flex-none">
            {/* The harnesses, T3 Code's rail: Favorites first, then each provider. */}
            <div
              ref={railRef}
              role="toolbar"
              aria-orientation="vertical"
              onKeyDown={onRailKeyDown}
              aria-label={t("composer:picker.providers")}
              className="flex w-11 shrink-0 flex-col gap-1 overflow-y-auto border-e border-border bg-muted/40 p-1 [scrollbar-width:none]"
            >
              <RailButton
                active={shownTab === FAVORITES}
                focusable={shownTab === FAVORITES}
                label={t("composer:picker.favorites")}
                onClick={() => browse(FAVORITES)}
              >
                <StarIcon className="size-4 fill-current" aria-hidden />
              </RailButton>
              <div className="mx-1 border-b border-border" aria-hidden />
              {providers.map((entry) => (
                <RailButton
                  key={entry.key}
                  active={shownTab === entry.key}
                  focusable={shownTab === entry.key}
                  label={entry.disabled && entry.disabledHint ? entry.disabledHint : entry.label}
                  name={entry.label}
                  dimmed={entry.disabled === true}
                  onClick={() => browse(entry.key)}
                >
                  <HarnessIcon harness={entry.harness} className="size-[18px]" />
                </RailButton>
              ))}
            </div>

            <div className="flex min-h-0 min-w-0 flex-1 flex-col">
              {shownTab === FAVORITES ? (
                favoriteOptions.length > 0 ? (
                  <ModelPickerList
                    key={FAVORITES}
                    className="min-h-0 flex-1"
                    inputRef={searchRef}
                    onEscape={() => setOpen(false)}
                    groups={[{ key: FAVORITES, label: "", options: favoriteOptions }]}
                    value={`${provider}${FAV_SEP}${value}`}
                    onPick={(encoded) => pickFavorite(encoded)}
                    label={t("composer:picker.searchFavorites")}
                    allowCustom={false}
                    hideIds
                    extra={(option) => {
                      const at = option.id.indexOf(FAV_SEP);
                      const index = shortcutOf(
                        option.id.slice(0, at),
                        option.id.slice(at + FAV_SEP.length),
                      );
                      return (
                        <>
                          {star(
                            option.id.slice(0, at),
                            option.id.slice(at + FAV_SEP.length),
                            option.label ?? option.id,
                          )}
                          {index >= 0 && index < SHORTCUTS ? (
                            <Kbd className="phone:hidden">{shortcut(String(index + 1))}</Kbd>
                          ) : null}
                        </>
                      );
                    }}
                  />
                ) : (
                  <p className="m-auto max-w-56 px-4 text-center text-xs text-muted-foreground">
                    {favorites.length > 0
                      ? t("composer:picker.noFavoritesHere")
                      : t("composer:picker.noFavorites")}
                  </p>
                )
              ) : shown?.loading && shown.groups.every((group) => group.options.length === 0) ? (
                <ListSkeleton label={t("composer:picker.loadingModels", { provider: shown.label })}>
                  {shown.status ? (
                    <div className="mt-auto shrink-0 border-t border-border px-2.5 py-1.5">
                      {shown.status}
                    </div>
                  ) : null}
                </ListSkeleton>
              ) : shown?.picksOwnModel &&
                shown.groups.every((group) => group.options.length === 0) ? (
                <div className="m-auto flex max-w-64 flex-col items-center gap-2 px-4 text-center">
                  <p className="m-0 text-xs text-muted-foreground">{shown.picksOwnModel}</p>
                  {shown.key === provider ? null : (
                    <Button
                      type="button"
                      size="sm"
                      variant="secondary"
                      disabled={shown.disabled === true}
                      onClick={() => void pick(shown.key, "", "harness")}
                    >
                      {t("composer:picker.useProvider", { provider: shown.label })}
                    </Button>
                  )}
                </div>
              ) : shown ? (
                <>
                  <ModelPickerList
                    key={shown.key}
                    className="min-h-0 flex-1"
                    inputRef={searchRef}
                    onEscape={() => setOpen(false)}
                    // A harness that cannot be chosen here lists its models
                    // as unavailable, so they read as such, not as choices.
                    groups={
                      shown.disabled
                        ? shown.groups.map((group) => ({
                            ...group,
                            options: group.options.map((option) => ({
                              ...option,
                              disabled: true,
                            })),
                          }))
                        : shown.groups
                    }
                    value={shown.key === provider ? value : ""}
                    selectedGroup={shown.key === provider ? selectedGroup : undefined}
                    onPick={(model, group) => pick(shown.key, model, group)}
                    label={t("composer:picker.searchProvider", { provider: shown.label })}
                    allowCustom={allowCustom && !shown.disabled}
                    // Names only, as T3 Code shows them; the id is still searched.
                    hideIds
                    extra={(option) => star(shown.key, option.id, option.label ?? option.id)}
                  />
                  {shown.disabled && shown.disabledHint ? (
                    <p className="m-0 shrink-0 border-t border-border px-2.5 py-1.5 text-xs text-muted-foreground">
                      {shown.disabledHint}
                    </p>
                  ) : shown.status ? (
                    <div className="shrink-0 border-t border-border px-2.5 py-1.5">
                      {shown.status}
                    </div>
                  ) : null}
                </>
              ) : null}
            </div>
          </div>

          {/* The chosen model's reasoning levels, as its harness names them. */}
          <div className="flex min-h-0 w-48 shrink-0 flex-col border-s border-border phone:w-auto phone:border-s-0 phone:border-t">
            <div className="flex h-9 shrink-0 items-center gap-2 border-b border-border px-3">
              <span className="text-xs font-medium text-muted-foreground">
                {t("composer:picker.reasoning")}
              </span>
              <span className="ms-auto min-w-0 truncate text-xs text-fg-3">{modelName}</span>
            </div>
            {levels.length > 0 ? (
              <fieldset
                ref={effortsRef}
                aria-label={t("composer:controls.effort")}
                className="m-0 flex min-h-0 min-w-0 flex-col gap-px overflow-y-auto border-0 p-1 phone:flex-row phone:flex-wrap"
              >
                {levels.map((level) => (
                  <LevelButton
                    key={level}
                    checked={effort !== null && effort.toLowerCase() === level.toLowerCase()}
                    onClick={() => onEffort(level)}
                  >
                    {effortLabel(level)}
                  </LevelButton>
                ))}
              </fieldset>
            ) : (
              <p className="m-0 px-3 py-3 text-xs text-muted-foreground">
                {t("composer:picker.noReasoning")}
              </p>
            )}
          </div>
        </div>

        {/* Its room is kept on the other tabs, or the panel, which grows from its
            foot, would move the rail under the pointer that is on it. */}
        {defaultActions ? (
          <div className={cn(!defaultsApply && "invisible")} inert={!defaultsApply}>
            {defaultActions}
          </div>
        ) : null}
        {showFast ? (
          <div className="flex shrink-0 items-center gap-2 border-t border-border px-2 py-1.5">
            <SegmentedControl
              aria-label={t("composer:controls.speed")}
              value={fast.value ? "fast" : "standard"}
              onValueChange={(next) => fast.onChange(next === "fast")}
              size="sm"
            >
              <SegmentedControlItem value="standard">
                {t("composer:picker.standard")}
              </SegmentedControlItem>
              <SegmentedControlItem value="fast" disabled={!fast.offered && !fast.value}>
                <ZapIcon className="size-3" aria-hidden />
                {t("common:fast")}
              </SegmentedControlItem>
            </SegmentedControl>
            {fast.note ? (
              <span className="min-w-0 truncate text-xs text-muted-foreground">{fast.note}</span>
            ) : null}
          </div>
        ) : null}
      </PopoverContent>
    </Popover>
  );
}

function RailButton({
  active,
  focusable,
  label,
  name,
  dimmed = false,
  onClick,
  children,
}: {
  active: boolean;
  /** The rail's one tab stop: the tab shown. */
  focusable: boolean;
  /** The tooltip: the name, or why it cannot be chosen. */
  label: string;
  /** The accessible name, when it differs from the tooltip. */
  name?: string;
  dimmed?: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <Tip label={label} side="left">
      <button
        type="button"
        aria-pressed={active}
        aria-label={name ?? label}
        tabIndex={focusable ? 0 : -1}
        onClick={onClick}
        className={cn(
          "relative flex aspect-square w-full shrink-0 items-center justify-center rounded-md text-fg-2 transition-colors hover:bg-hover focus-visible:outline-2 focus-visible:outline-solid focus-visible:-outline-offset-2 focus-visible:outline-ring",
          active &&
            "bg-background text-fg after:absolute after:-end-1 after:top-1/2 after:h-5 after:w-0.75 after:-translate-y-1/2 after:rounded-full after:bg-primary",
          dimmed && "opacity-50",
        )}
      >
        {children}
      </button>
    </Tip>
  );
}

/**
 * Placeholder rows while a provider's first list is read, in the list's own
 * shape, so the panel does not jump when the models arrive.
 */
function ListSkeleton({ label, children }: { label: string; children?: ReactNode }) {
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <LoadingState label={label}>
        <div className="flex h-9 shrink-0 items-center gap-2 border-b border-border px-3">
          <Skeleton className="h-3 w-32" />
        </div>
        <div className="flex flex-col gap-px p-1">
          {["w-36", "w-28", "w-40", "w-24"].map((width) => (
            <div key={width} className="flex h-8 items-center px-2.5">
              <Skeleton className={cn("h-3", width)} />
            </div>
          ))}
        </div>
      </LoadingState>
      {/* The list's status line (its Refresh) stays live and visible. */}
      {children}
    </div>
  );
}

function LevelButton({
  checked,
  onClick,
  children,
}: {
  checked: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      aria-pressed={checked}
      onClick={onClick}
      className="flex h-8 items-center gap-2 rounded-md px-2.5 text-start text-sm text-fg hover:bg-hover focus-visible:outline-2 focus-visible:outline-solid focus-visible:-outline-offset-2 focus-visible:outline-ring phone:h-9"
    >
      <span className="min-w-0 flex-1 truncate">{children}</span>
      <CheckIcon className={cn("size-3.5 shrink-0", !checked && "invisible")} aria-hidden />
    </button>
  );
}
