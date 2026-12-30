import { ChevronLeftIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { useIsPhone } from "@/hooks/use-media-query";
import { goUp, leavePage } from "@/lib/platform/goBack";

/**
 * A pushed phone screen's back control: a chevron and the name of the screen
 * it returns to ("‹ Pull requests"), the same as the thread's "‹ Inbox".
 */
export function PhoneBackButton({
  label,
  ariaLabel,
  onClick,
}: {
  /** The screen it returns to, shown beside the chevron. */
  label: string;
  /** A fuller accessible name, such as "Back to list". */
  ariaLabel?: string | undefined;
  onClick: () => void;
}) {
  return (
    <button type="button" className="navbtn" aria-label={ariaLabel} onClick={onClick}>
      <ChevronLeftIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
      <span>{label}</span>
    </button>
  );
}

/**
 * A nav bar with only a way back, for a phone screen that has not drawn its
 * own yet: its code or its contents are still arriving, or did not. Without a
 * tab bar under it there would be no way out. Draws nothing on a wider screen,
 * which has the sidebar.
 */
export function PhoneBackBar({
  label,
  ariaLabel,
  onBack = leavePage,
}: {
  /** The screen it returns to; "Back" when that depends on where it was opened. */
  label?: string;
  ariaLabel?: string;
  onBack?: () => void;
}) {
  const { t } = useTranslation("common");
  if (!useIsPhone()) return null;
  return (
    <div className="q-ph-nav">
      <PhoneBackButton label={label ?? t("back")} ariaLabel={ariaLabel} onClick={onBack} />
      <span className="ttl" />
      <span className="q-ph-nav-actions" />
    </div>
  );
}

/** The same bar on a thread that has no header yet: "‹ Inbox". */
export function PhoneThreadBar() {
  const { t } = useTranslation("threadShell");
  return (
    <PhoneBackBar
      label={t("header.inbox")}
      ariaLabel={t("header.back")}
      onBack={() => goUp({ kind: "inbox" })}
    />
  );
}
