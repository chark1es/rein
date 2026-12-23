import {
  ChartNoAxesColumnIcon,
  ChevronLeftIcon,
  GitPullRequestIcon,
  InboxIcon,
  ServerIcon,
  SettingsIcon,
} from "lucide-react";
import type * as React from "react";
import { useTranslation } from "react-i18next";

import { PhoneSelectBar } from "@/components/inbox/BulkThreadActions";
import { pendingMcpApprovals, useMcp } from "@/features/mcp/store";
import { useSelectMode } from "@/features/threads/selection";
import type { ThreadSummary } from "@/gen";
import { useNow } from "@/hooks/use-now";
import { formatNumber } from "@/lib/i18n";
import { isLegacySummary, isSettled, isSnoozed, needsAttention } from "@/lib/inbox";
import { type Route, SETTINGS_ROUTE } from "@/lib/router";
import { navigate, useApp } from "@/lib/store/appStore";
import { everyThreadScoped } from "@/lib/store/machines";

/**
 * The phone's tab bar. Each tab uses the name its destination has in the
 * sidebar, so a place is called the same everywhere; only pull requests get a
 * shorter name here, to fit five tabs on a phone. MCP servers, Skills and
 * Memory open from the Settings tab, with no tab of their own (ADR-166).
 */
const TABS = [
  { key: "inbox", labelKey: "inbox", icon: InboxIcon, route: { kind: "inbox" } as Route },
  {
    key: "pulls",
    labelKey: "phoneNav.pulls",
    icon: GitPullRequestIcon,
    route: { kind: "placeholder", surface: "pulls", path: "/pulls" } as Route,
  },
  {
    key: "usage",
    labelKey: "footer.usage",
    icon: ChartNoAxesColumnIcon,
    route: { kind: "placeholder", surface: "usage", path: "/usage" } as Route,
  },
  {
    key: "pairing",
    labelKey: "hosts.title",
    icon: ServerIcon,
    route: { kind: "placeholder", surface: "settings", path: "/settings/hosts" } as Route,
  },
  {
    key: "settings",
    labelKey: "footer.settings",
    icon: SettingsIcon,
    route: SETTINGS_ROUTE,
  },
] as const;

function active(route: Route, key: string): boolean {
  if (key === "inbox") return route.kind === "inbox" || route.kind === "thread";
  if (key === "pairing") {
    return (
      route.kind === "hosts" ||
      (route.kind === "placeholder" &&
        (route.path === "/settings/hosts" || route.path === "/settings/devices"))
    );
  }
  if (key === "settings") {
    return (
      route.kind === "placeholder" &&
      (route.surface === "library" ||
        route.surface === "memory" ||
        (route.surface === "settings" &&
          route.path !== "/settings/hosts" &&
          route.path !== "/settings/devices"))
    );
  }
  return route.kind === "placeholder" && route.surface === key;
}

export function PhoneNav() {
  // Select mode (ADR-146) puts its action bar in the tab bar's place.
  return useSelectMode() ? <PhoneSelectBar /> : <PhoneTabs />;
}

/** Unread completions keep their row marker. The tab counts only work for the person. */
function countsTowardInboxBadge(thread: ThreadSummary, now: number): boolean {
  if (thread.parent_thread_id || thread.side_chat_of || isSnoozed(thread, now)) return false;
  // A child can ask for approval through its parent after the parent was settled.
  if (thread.agent_state === "awaiting_approval") return true;
  if (isSettled(thread)) return false;
  if (thread.pending_guest_requests > 0) return true;
  if (thread.agent_state === "rate_limited" && thread.resume_at) return false;
  if (isLegacySummary(thread)) return needsAttention(thread, now);
  if (!thread.needs_attention) return false;

  if (thread.agent_state === "error" || thread.agent_state === "unreachable") {
    // Unrelated activity can follow a failed turn. Only fall back to activity
    // when the current turn hasn't ended or the summary lacks its completion.
    if (!thread.active_turn_id && thread.last_turn_completed_at) return thread.unread;
    return (
      !thread.last_visited_at ||
      Date.parse(thread.last_activity) > Date.parse(thread.last_visited_at)
    );
  }
  return thread.agent_state === "rate_limited";
}

function PhoneTabs() {
  const { t } = useTranslation("sidebar");
  const route = useApp((state) => state.ui.route);
  // Every connected computer's threads (ADR-115).
  const threads = useApp((state) => everyThreadScoped(state));
  const approvals = useMcp((state) => state.approvals);
  const now = useNow();
  const needsYou =
    Object.values(threads).filter((thread) => countsTowardInboxBadge(thread, now)).length +
    pendingMcpApprovals(approvals).length;

  return (
    <nav className="q-ph-tabbar" aria-label={t("phoneNav.label")}>
      {TABS.map((tab) => (
        <button
          key={tab.key}
          type="button"
          className="q-ph-tab"
          aria-current={active(route, tab.key) ? "page" : undefined}
          onClick={() => navigate(tab.route)}
        >
          <tab.icon className="q-icon s24" size={24} strokeWidth={1.5} aria-hidden />
          {tab.key === "inbox" && needsYou > 0 ? (
            <span className="bdg">{formatNumber(needsYou)}</span>
          ) : null}
          <span>{t(tab.labelKey)}</span>
        </button>
      ))}
    </nav>
  );
}

/**
 * The top of every phone tab screen: a 44 px nav bar holding up to two
 * actions, the large title, and an optional muted summary line, all on the
 * 16 px phone gutter. With `back` the screen is pushed (MCP servers, Skills)
 * and the title is the pushed size Settings pages use.
 */
export function PhoneLargeTitle({
  title,
  summary,
  children,
  actions,
  back,
  status,
}: {
  title: string;
  summary?: React.ReactNode;
  children?: React.ReactNode;
  actions?: React.ReactNode;
  /** A back control for the nav bar's leading slot, such as `PhoneSettingsBack`. */
  back?: React.ReactNode;
  /**
   * A passing status for the nav bar's middle ("Showing saved threads from 13:58"). The
   * bar's height is fixed, so the status coming and going moves nothing.
   */
  status?: React.ReactNode;
}) {
  return (
    <>
      <div className="q-ph-nav">
        {back ?? <span className="w-11" />}
        <span className="ttl">{status}</span>
        <span className="q-ph-nav-actions">{actions}</span>
      </div>
      {/* A screen with a back control is pushed: it takes the pushed title
          (20/600, as on a thread and every Settings page), not the large one. */}
      <h1 className={back ? "q-ph-lt q-ph-pushed-title" : "q-ph-lt"}>{title}</h1>
      {summary ? <p className="q-ph-sub">{summary}</p> : null}
      {children}
    </>
  );
}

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
  ariaLabel?: string;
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
 * The nav bar's back control on a screen opened from the phone's Settings
 * list: a chevron and "Settings", returning to that list.
 */
export function PhoneSettingsBack() {
  const { t } = useTranslation("sidebar");
  return (
    <button
      type="button"
      className="navbtn"
      aria-label={t("settingsNav.backToSettings")}
      onClick={() => navigate(SETTINGS_ROUTE)}
    >
      <ChevronLeftIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
      <span>{t("footer.settings")}</span>
    </button>
  );
}

/** An icon action in the phone nav bar: a 44 px target named by its label. */
export function PhoneNavButton({
  label,
  onClick,
  disabled,
  children,
}: {
  label: string;
  onClick: () => void;
  disabled?: boolean;
  children: React.ReactNode;
}) {
  return (
    <button
      type="button"
      className="navbtn"
      aria-label={label}
      disabled={disabled}
      onClick={onClick}
    >
      {children}
    </button>
  );
}

export function phoneActive(route: Route, key: string): boolean {
  return active(route, key);
}
