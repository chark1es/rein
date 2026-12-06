import {
  ChevronDownIcon,
  CircleMinusIcon,
  CombineIcon,
  EyeIcon,
  EyeOffIcon,
  MoreHorizontalIcon,
  PencilIcon,
  TagIcon,
  UngroupIcon,
} from "lucide-react";
import { Fragment } from "react";
import { useTranslation } from "react-i18next";

import {
  Menu,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuSeparator,
  MenuSub,
  MenuSubContent,
  MenuSubTrigger,
  MenuTrigger,
} from "@/components/ui/menu";
import type { ModelPriceOverride, ProtoError } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { errorWords } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { dismissToast, pushToast } from "@/lib/toast";

import { mergeUndo, onUsageClientReplaced, setModelMerges, setModelsHidden } from "./usageStore";

/**
 * Hides or shows models and says so. Hiding offers Undo, since the row it was
 * chosen from leaves the list; a refused save says why.
 *
 * `generation` binds the change to one client (see `setModelsHidden`). The
 * Undo is bound to the client its hide was saved through, and its toast goes
 * away when that client is replaced, so it never changes another machine.
 */
export async function hideModels(
  models: string[],
  hidden: boolean,
  generation?: number,
  /** What the toast names: a merged row hides every member under its name. */
  label?: string,
): Promise<void> {
  if (models.length === 0) return;
  const changes = Object.fromEntries(models.map((model) => [model, hidden]));
  const result = await setModelsHidden(changes, generation === undefined ? {} : { generation });
  if (!result.ok) {
    if (!result.error) return;
    pushToast({
      title: i18n.t(hidden ? "usage:hidden.hideFailed" : "usage:hidden.showFailed"),
      description: errorWords(result.error).message,
      variant: "error",
    });
    return;
  }
  if (!hidden) return;
  let stop = () => {};
  const id = pushToast({
    title:
      label !== undefined || models.length === 1
        ? i18n.t("usage:hidden.hidden", { model: label ?? models[0] })
        : i18n.t("usage:hidden.hiddenMany", { count: models.length }),
    description: i18n.t("usage:hidden.toastBody"),
    action: {
      label: i18n.t("usage:hidden.undo"),
      onClick: () => {
        stop();
        void hideModels(models, false, result.generation);
      },
    },
  });
  stop = onUsageClientReplaced(() => dismissToast(id));
}

/**
 * Changes which models are merged into one "By model" row (`model → row`, or
 * `null` to take a model out) and, when `done` names the change, says so with
 * an Undo bound to the machine it was made on (like `hideModels`). A refused
 * change is toasted unless `inline` asks for the error back instead.
 */
export async function changeMerges(
  changes: Record<string, string | null>,
  done: string | null,
  options: { generation?: number; inline?: boolean } = {},
): Promise<{ ok: true } | { ok: false; error: ProtoError | null }> {
  if (Object.keys(changes).length === 0) return { ok: true };
  const result = await setModelMerges(
    changes,
    options.generation === undefined ? {} : { generation: options.generation },
  );
  if (!result.ok) {
    if (result.error && !options.inline) {
      pushToast({
        title: i18n.t("usage:merge.failed"),
        description: errorWords(result.error).message,
        variant: "error",
      });
    }
    return result;
  }
  const undo = mergeUndo(result.before, result.after);
  if (done === null || Object.keys(undo).length === 0) return { ok: true };
  let stop = () => {};
  const id = pushToast({
    title: done,
    description: i18n.t("usage:merge.toastBody"),
    action: {
      label: i18n.t("usage:merge.undo"),
      onClick: () => {
        stop();
        void changeMerges(undo, null, { generation: result.generation });
      },
    },
  });
  stop = onUsageClientReplaced(() => dismissToast(id));
  return { ok: true };
}

/** Takes the whole row apart: every member goes back to its own row. */
export function unmergeRow(row: string, members: readonly string[]): void {
  void changeMerges(
    Object.fromEntries(members.map((model) => [model, null])),
    i18n.t("usage:merge.unmerged", { row }),
  );
}

/**
 * Takes one model out of a merged row. A row left with one model is taken
 * apart. A row named after the model that leaves is renamed after the first
 * model left, since the daemon would otherwise put it straight back (its
 * turns land in the row by name).
 */
export function removeFromRow(row: string, members: readonly string[], model: string): void {
  const left = members.filter((member) => member !== model);
  const changes: Array<[string, string | null]> = [[model, null]];
  if (left.length < 2) {
    for (const member of left) changes.push([member, null]);
  } else if (model.trim() === row.trim()) {
    const name = left[0] ?? row;
    for (const member of left) changes.push([member, name]);
  }
  void changeMerges(Object.fromEntries(changes), i18n.t("usage:merge.removed", { model, row }));
}

/**
 * A "By model" row's actions: its custom price, whether it is listed, and
 * its merging. A merged row (`members`) lists its models, each with its own
 * price and a way out of the row. Any action may be missing (an older daemon,
 * a view-only device).
 */
export function ModelRowMenu({
  model,
  members = null,
  overrides,
  onEditPrice,
  canHide,
  onMerge = null,
  onRename = null,
}: {
  model: string;
  /** The models merged into this row, when it is a merged row. */
  members?: readonly string[] | null;
  overrides: Readonly<Partial<Record<string, ModelPriceOverride>>> | undefined;
  onEditPrice: ((model: string) => void) | null;
  canHide: boolean;
  /** Opens the merge dialog from this row; `null` when merging is not offered. */
  onMerge?: ((row: string) => void) | null;
  /** Opens the rename dialog for this merged row. */
  onRename?: ((row: string) => void) | null;
}) {
  const { t } = useTranslation("usage");
  const phone = useIsPhone();
  const merged = members !== null && members.length > 1;
  const custom = (id: string) => overrides !== undefined && Object.hasOwn(overrides, id);
  const priceLabel = (id: string) => (custom(id) ? t("rowMenu.editPrice") : t("rowMenu.setPrice"));
  if (!onEditPrice && !canHide && !onMerge) return null;
  if (!merged) {
    return (
      <Menu>
        <MenuTrigger className="q-ibtn q-usage-menu" aria-label={t("rowMenu.label", { model })}>
          <MoreHorizontalIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </MenuTrigger>
        <MenuContent align="end" className="w-52 text-start">
          {onEditPrice ? (
            <MenuItem icon={<TagIcon />} onSelect={() => onEditPrice(model)}>
              {priceLabel(model)}
            </MenuItem>
          ) : null}
          {onMerge ? (
            <MenuItem icon={<CombineIcon />} onSelect={() => onMerge(model)}>
              {t("merge.mergeWith")}
            </MenuItem>
          ) : null}
          {(onEditPrice || onMerge) && canHide ? <MenuSeparator /> : null}
          {canHide ? (
            <MenuItem icon={<EyeOffIcon />} onSelect={() => void hideModels([model], true)}>
              {t("rowMenu.hide")}
            </MenuItem>
          ) : null}
        </MenuContent>
      </Menu>
    );
  }
  const list = members;
  // Each member's own actions: its price (prices stay per exact id) and a
  // way out of the row.
  const memberItems = (id: string) => (
    <>
      {onEditPrice ? (
        <MenuItem icon={<TagIcon />} onSelect={() => onEditPrice(id)}>
          {priceLabel(id)}
        </MenuItem>
      ) : null}
      {onMerge ? (
        <MenuItem
          icon={<CircleMinusIcon />}
          aria-label={t("merge.removeFor", { model: id })}
          onSelect={() => removeFromRow(model, list, id)}
        >
          {t("merge.remove")}
        </MenuItem>
      ) : null}
    </>
  );
  const memberActions = onEditPrice !== null || onMerge !== null;
  return (
    <Menu>
      <MenuTrigger className="q-ibtn q-usage-menu" aria-label={t("rowMenu.label", { model })}>
        <MoreHorizontalIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      </MenuTrigger>
      <MenuContent align="end" className="w-56 text-start">
        {onMerge ? (
          <>
            {onRename ? (
              <MenuItem icon={<PencilIcon />} onSelect={() => onRename(model)}>
                {t("merge.rename")}
              </MenuItem>
            ) : null}
            <MenuItem icon={<CombineIcon />} onSelect={() => onMerge(model)}>
              {t("merge.mergeWith")}
            </MenuItem>
            <MenuItem icon={<UngroupIcon />} onSelect={() => unmergeRow(model, list)}>
              {t("merge.unmerge")}
            </MenuItem>
          </>
        ) : null}
        {onMerge && canHide ? <MenuSeparator /> : null}
        {canHide ? (
          <MenuItem
            icon={<EyeOffIcon />}
            onSelect={() => void hideModels([...list], true, undefined, model)}
          >
            {t("rowMenu.hide")}
          </MenuItem>
        ) : null}
        {memberActions ? (
          <>
            <MenuSeparator />
            {phone ? (
              // A phone has no room beside the menu for a submenu, so each
              // model's actions sit in the menu under its id.
              list.map((id) => (
                <Fragment key={id}>
                  <MenuGroup>
                    <MenuGroupLabel className="q-mono" title={id}>
                      {id}
                    </MenuGroupLabel>
                    {memberItems(id)}
                  </MenuGroup>
                </Fragment>
              ))
            ) : (
              <MenuGroup>
                <MenuGroupLabel>{t("merge.models")}</MenuGroupLabel>
                {list.map((id) => (
                  <MenuSub key={id}>
                    <MenuSubTrigger aria-label={t("merge.memberActions", { model: id })}>
                      <span className="q-mono text-xs" title={id}>
                        {id}
                      </span>
                    </MenuSubTrigger>
                    <MenuSubContent className="min-w-48">{memberItems(id)}</MenuSubContent>
                  </MenuSub>
                ))}
              </MenuGroup>
            )}
          </>
        ) : null}
      </MenuContent>
    </Menu>
  );
}

/**
 * Under the "By model" table: how many models are hidden, that they still
 * count in the totals, and a menu to show any of them again. Lists every
 * hidden model, including ones with no turns in this range.
 */
export function HiddenModelsNote({ hidden, canShow }: { hidden: string[]; canShow: boolean }) {
  const { t } = useTranslation("usage");
  if (hidden.length === 0) return null;
  const count = t("hidden.count", { count: hidden.length });
  return (
    <div className="q-usage-hidden q-faint">
      <EyeOffIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      {canShow ? (
        <Menu>
          <MenuTrigger className="q-usage-hidden-trigger">
            {count}
            <ChevronDownIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
          </MenuTrigger>
          <MenuContent align="start" className="w-64 text-start">
            <MenuGroup>
              <MenuGroupLabel>{t("hidden.menuTitle")}</MenuGroupLabel>
              {hidden.map((model) => (
                <MenuItem
                  key={model}
                  icon={<EyeIcon />}
                  aria-label={t("hidden.showOne", { model })}
                  onSelect={() => void hideModels([model], false)}
                >
                  <span className="q-mono truncate text-xs" title={model}>
                    {model}
                  </span>
                </MenuItem>
              ))}
            </MenuGroup>
            {hidden.length > 1 ? (
              <>
                <MenuSeparator />
                <MenuItem onSelect={() => void hideModels(hidden, false)}>
                  {t("hidden.showAll")}
                </MenuItem>
              </>
            ) : null}
          </MenuContent>
        </Menu>
      ) : (
        <span>{count}</span>
      )}
      <span aria-hidden>·</span>
      <span>{t("hidden.counted")}</span>
    </div>
  );
}
