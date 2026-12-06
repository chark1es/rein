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
import { trimModelId } from "@/lib/model-id";
import { dismissToast, pushToast } from "@/lib/toast";
import {
  mergeInverse,
  onUsageClientReplaced,
  type SeenRows,
  setModelMerges,
  setModelsHidden,
} from "./usageStore";

/**
 * Hides or shows models and says so. Hiding offers Undo, since the row it was
 * chosen from leaves the list; a refused save says why.
 *
 * `generation` binds the change to one client (see `setModelsHidden`). The
 * Undo is bound to the client its hide was saved through, and its toast goes
 * away when that client is replaced, so it never changes another machine.
 * The Undo is conditional too: the daemon shows nothing once any of its
 * models was shown or hidden again since, by any device.
 */
export async function hideModels(
  models: readonly string[],
  hidden: boolean,
  options: {
    generation?: number;
    /** What the toast names: a merged row hides every member under its name. */
    label?: string;
    /** Hiding a merged row: the row as it was seen (see `setModelsHidden`). */
    seenRows?: SeenRows;
    /** This change is an Undo of the hide with this mark. */
    hiddenBy?: string;
  } = {},
): Promise<void> {
  if (models.length === 0) return;
  const changes = Object.fromEntries(models.map((model) => [model, hidden]));
  const result = await setModelsHidden(changes, {
    ...(options.generation === undefined ? {} : { generation: options.generation }),
    ...(options.seenRows === undefined ? {} : { seenRows: options.seenRows }),
    ...(options.hiddenBy === undefined ? {} : { hiddenBy: options.hiddenBy }),
  });
  if (!result.ok) {
    if (!result.error) return;
    const undoing = options.hiddenBy !== undefined;
    pushToast({
      title: i18n.t(
        undoing
          ? "usage:hidden.undoFailed"
          : hidden
            ? "usage:hidden.hideFailed"
            : "usage:hidden.showFailed",
      ),
      description: result.changedSince
        ? i18n.t(undoing ? "usage:hidden.changedSince" : "usage:merge.changedSince")
        : errorWords(result.error).message,
      variant: "error",
    });
    return;
  }
  if (!hidden) return;
  // Undo shows only what this hide hid, as the daemon said: a model another
  // device hid before stays hidden. An older daemon does not say.
  const undo = result.changed ?? models;
  if (undo.length === 0) return;
  const { label } = options;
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
        void hideModels(undo, false, {
          generation: result.generation,
          // An older daemon gives no mark, and its Undo stays plain.
          ...(result.mark === undefined ? {} : { hiddenBy: result.mark }),
        });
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
  options: {
    /** The client the rows it was chosen from were read through. */
    generation?: number;
    inline?: boolean;
    /** The rows the change was built from, as they were seen (see `setModelMerges`). */
    seenRows?: SeenRows;
    /** This change is an Undo: a refusal says nothing was undone. */
    undoing?: boolean;
  } = {},
): Promise<{ ok: true } | { ok: false; error: ProtoError | null; changedSince?: boolean }> {
  if (Object.keys(changes).length === 0) return { ok: true };
  const result = await setModelMerges(changes, {
    ...(options.generation === undefined ? {} : { generation: options.generation }),
    ...(options.seenRows === undefined ? {} : { seenRows: options.seenRows }),
  });
  if (!result.ok) {
    if (result.error && !options.inline) {
      pushToast(
        result.changedSince
          ? {
              title: i18n.t(options.undoing ? "usage:merge.undoFailed" : "usage:merge.failed"),
              description: i18n.t("usage:merge.changedSince"),
              variant: "error",
            }
          : {
              title: i18n.t(options.undoing ? "usage:merge.undoFailed" : "usage:merge.failed"),
              description: errorWords(result.error).message,
              variant: "error",
            },
      );
    }
    return result;
  }
  // Undo is exactly what this change did, as the daemon said, and only
  // while every row it touched still holds what it left there.
  const undo = mergeInverse(result.changed, result.merged);
  if (done === null || Object.keys(undo.changes).length === 0) return { ok: true };
  let stop = () => {};
  const id = pushToast({
    title: done,
    description: i18n.t("usage:merge.toastBody"),
    action: {
      label: i18n.t("usage:merge.undo"),
      onClick: () => {
        stop();
        void changeMerges(undo.changes, null, {
          generation: result.generation,
          seenRows: undo.seenRows,
          undoing: true,
        });
      },
    },
  });
  stop = onUsageClientReplaced(() => dismissToast(id));
  return { ok: true };
}

/** Takes the whole row apart: every member goes back to its own row. */
export function unmergeRow(row: string, members: readonly string[], generation?: number): void {
  void changeMerges(
    Object.fromEntries(members.map((model) => [model, null])),
    i18n.t("usage:merge.unmerged", { row }),
    {
      ...(generation === undefined ? {} : { generation }),
      seenRows: { [trimModelId(row)]: members.map((model) => trimModelId(model)).sort() },
    },
  );
}

/**
 * Takes one model out of a merged row. A row left with one model is taken
 * apart. A row named after the model that leaves is renamed after the first
 * model left, since the daemon would otherwise put it straight back (its
 * turns land in the row by name).
 */
export function removeFromRow(
  row: string,
  members: readonly string[],
  model: string,
  generation?: number,
): void {
  const left = members.filter((member) => member !== model);
  const changes: Array<[string, string | null]> = [[model, null]];
  // The row as it was seen, and the row it is renamed to (none yet). Pairs,
  // made into own entries at the end, so "__proto__" is a key like any other.
  const seen: Array<[string, string[]]> = [
    [trimModelId(row), members.map((member) => trimModelId(member)).sort()],
  ];
  if (left.length < 2) {
    for (const member of left) changes.push([member, null]);
  } else if (trimModelId(model) === trimModelId(row)) {
    const name = left[0] ?? row;
    for (const member of left) changes.push([member, name]);
    seen.push([trimModelId(name), []]);
  }
  void changeMerges(Object.fromEntries(changes), i18n.t("usage:merge.removed", { model, row }), {
    ...(generation === undefined ? {} : { generation }),
    seenRows: Object.fromEntries(seen) as SeenRows,
  });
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
  generation,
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
  /** The client the row was read through; its actions go nowhere else. */
  generation?: number;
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
            <MenuItem
              icon={<EyeOffIcon />}
              onSelect={() =>
                void hideModels([model], true, generation === undefined ? {} : { generation })
              }
            >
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
          onSelect={() => removeFromRow(model, list, id, generation)}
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
            <MenuItem icon={<UngroupIcon />} onSelect={() => unmergeRow(model, list, generation)}>
              {t("merge.unmerge")}
            </MenuItem>
          </>
        ) : null}
        {onMerge && canHide ? <MenuSeparator /> : null}
        {canHide ? (
          <MenuItem
            icon={<EyeOffIcon />}
            // Every member the row shows, even one this page thinks is hidden:
            // its hidden list may be stale (another device showed it), and the
            // row must leave. The row as it was seen goes along, so a member
            // added since makes the daemon hide nothing rather than leave it
            // showing. Undo shows only what the daemon says this hid.
            onSelect={() =>
              void hideModels(list, true, {
                ...(generation === undefined ? {} : { generation }),
                label: model,
                seenRows: { [trimModelId(model)]: list.map((id) => trimModelId(id)).sort() },
              })
            }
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
