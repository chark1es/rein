import { ChevronDownIcon, EyeIcon, EyeOffIcon, MoreHorizontalIcon, TagIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import {
  Menu,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuSeparator,
  MenuTrigger,
} from "@/components/ui/menu";
import { errorWords } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { dismissToast, pushToast } from "@/lib/toast";

import { onUsageClientReplaced, setModelsHidden } from "./usageStore";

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
      models.length === 1
        ? i18n.t("usage:hidden.hidden", { model: models[0] })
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
 * A "By model" row's actions: its custom price and whether it is listed.
 * Either may be missing (an older daemon, a view-only device).
 */
export function ModelRowMenu({
  model,
  custom,
  onEditPrice,
  canHide,
}: {
  model: string;
  custom: boolean;
  onEditPrice: ((model: string) => void) | null;
  canHide: boolean;
}) {
  const { t } = useTranslation("usage");
  if (!onEditPrice && !canHide) return null;
  return (
    <Menu>
      <MenuTrigger className="q-ibtn q-usage-menu" aria-label={t("rowMenu.label", { model })}>
        <MoreHorizontalIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      </MenuTrigger>
      <MenuContent align="end" className="w-52 text-start">
        {onEditPrice ? (
          <MenuItem icon={<TagIcon />} onSelect={() => onEditPrice(model)}>
            {custom ? t("rowMenu.editPrice") : t("rowMenu.setPrice")}
          </MenuItem>
        ) : null}
        {onEditPrice && canHide ? <MenuSeparator /> : null}
        {canHide ? (
          <MenuItem icon={<EyeOffIcon />} onSelect={() => void hideModels([model], true)}>
            {t("rowMenu.hide")}
          </MenuItem>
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
