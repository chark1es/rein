import {
  ChevronDownIcon,
  EllipsisIcon,
  Layers2Icon,
  PencilIcon,
  PinIcon,
  PinOffIcon,
  SquarePenIcon,
  UngroupIcon,
} from "lucide-react";
import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import {
  Menu,
  MenuContent,
  MenuContextTrigger,
  MenuItem,
  MenuSeparator,
  MenuTrigger,
} from "@/components/ui/menu";
import { Tip } from "@/components/ui/tooltip";
import { openGroupRename } from "@/features/threads/groupDialogs";
import {
  pinThreadGroup,
  requestUnpinGroup,
  startThreadInGroup,
  toggleGroup,
  ungroupThreadGroup,
} from "@/features/threads/groups";
import type { ThreadSummary } from "@/gen";
import { useFormat } from "@/lib/format";
import { groupUrgency, type MergedGroup } from "@/lib/threadGroups";
import { moveClosed } from "@/lib/threadMenu";
import { cn } from "@/lib/utils";

/**
 * One thread group in Pinned or Active (ADR-145): its heading, then its
 * rows. The heading folds the group away; a closed group says its most
 * urgent status in place of its count (T3 #55201). The ⋯ button and a right
 * click (a long press on the phone) open the group's menu.
 */
export function ThreadGroupBlock({
  group,
  rows,
  section,
  closed,
  selectedId,
  now,
  variant,
  dropTarget,
  children,
}: {
  group: MergedGroup;
  /** The group's rows in this section, shown or not. */
  rows: readonly ThreadSummary[];
  section: "pinned" | "active";
  closed: boolean;
  selectedId: string | null;
  now: number;
  variant: "side" | "phone";
  /** A dragged thread would join this group here; the heading takes the accent. */
  dropTarget: boolean;
  /** The rows the block shows. */
  children: ReactNode;
}) {
  "use memo";
  const format = useFormat();
  const { t } = useTranslation("sidebar");
  const urgency = closed ? groupUrgency(rows, now) : null;
  const active = rows.some((thread) => thread.thread_id === selectedId);
  const pinned = section === "pinned";
  const menu = (
    <MenuContent align="end" className="w-56">
      <MenuItem icon={<SquarePenIcon />} onSelect={() => startThreadInGroup(group)}>
        {t("groups.newThread")}
      </MenuItem>
      <MenuItem icon={<PencilIcon />} onSelect={() => openGroupRename(group.id)}>
        {t("groups.rename")}
      </MenuItem>
      <MenuItem
        disabled={rows.every(moveClosed)}
        icon={pinned ? <PinOffIcon /> : <PinIcon />}
        onSelect={() =>
          pinned ? requestUnpinGroup(group) : void pinThreadGroup(group, rows, true)
        }
      >
        {pinned ? t("groups.unpin") : t("groups.pin")}
      </MenuItem>
      <MenuSeparator />
      <MenuItem icon={<UngroupIcon />} onSelect={() => void ungroupThreadGroup(group)}>
        {t("groups.ungroup")}
      </MenuItem>
    </MenuContent>
  );
  const phone = variant === "phone";
  return (
    <section
      className={cn("q-tg", phone && "q-tg-ph")}
      aria-label={t("groups.label", { name: group.name })}
      data-group-drop={group.id}
      data-drag-slide=""
    >
      <div
        className={cn("q-tg-h", active && "act")}
        {...(dropTarget ? { "data-drop-target": "" } : {})}
      >
        <Menu>
          <MenuContextTrigger
            role="button"
            tabIndex={0}
            className="q-tg-tog"
            aria-expanded={!closed}
            aria-label={t("groups.toggle", { name: group.name })}
            onClick={() => toggleGroup(group.id)}
            onKeyDown={(event) => {
              if (event.key === "Enter" || event.key === " ") {
                event.preventDefault();
                toggleGroup(group.id);
              }
            }}
          >
            <Layers2Icon
              className={phone ? "q-icon s16 q-tg-ic" : "q-icon s14 q-tg-ic"}
              strokeWidth={1.5}
              aria-hidden
            />
            <span className="q-tg-nm" title={group.name}>
              {group.name}
            </span>
            <span className="q-tg-grow" />
            {urgency ? (
              <span className={cn("q-tg-urg", urgency)}>
                {urgency === "needsYou" ? <span className="q-dot you" aria-hidden /> : null}
                {t(`groups.urgency.${urgency}`)}
              </span>
            ) : closed ? (
              <span className="q-tg-ct q-num" title={t("groups.count", { count: rows.length })}>
                {format.number(rows.length)}
              </span>
            ) : null}
            <ChevronDownIcon className="q-icon s14 q-tg-chev" strokeWidth={1.5} aria-hidden />
          </MenuContextTrigger>
          {menu}
        </Menu>
        <Menu>
          <Tip label={t("groups.actionsTitle")}>
            <MenuTrigger
              className="q-ibtn q-tg-more"
              aria-label={t("groups.actionsLabel", { name: group.name })}
            >
              <EllipsisIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            </MenuTrigger>
          </Tip>
          {menu}
        </Menu>
      </div>
      {children}
    </section>
  );
}
