import type { LucideIcon } from "lucide-react";
import type { ReactNode } from "react";
import { Trans, useTranslation } from "react-i18next";
import { Kbd } from "@/components/ui/kbd";
import { cn } from "@/lib/utils";
import "./EmptyState.css";

/**
 * What a place shows when it has nothing to show (ADR-299): it is empty, or
 * what belongs there could not be read. One block for both, with one icon size
 * and one title size, so the same news looks the same on every screen. An empty
 * state says what would appear here and offers one next action; an error says
 * what is known and offers Retry.
 */
export function EmptyState({
  icon: Icon,
  tone = "empty",
  title,
  description,
  action,
  shortcut,
  children,
  fill = false,
  role,
  className,
}: {
  icon?: LucideIcon;
  tone?: "empty" | "error";
  title: string;
  description?: ReactNode;
  /** The buttons, the main one first. */
  action?: ReactNode;
  shortcut?: string;
  /** Anything under the buttons, such as the error's details. */
  children?: ReactNode;
  /** Centred in the whole pane, for a screen with nothing else on it. */
  fill?: boolean;
  role?: "alert" | "status";
  className?: string;
}) {
  const { t } = useTranslation("common");
  const block = (
    <div className={cn("q-empty q-state", className)} role={role}>
      {Icon ? (
        <span className={tone === "error" ? "q-danger" : "q-faint"}>
          <Icon className="q-icon s22" strokeWidth={1.5} aria-hidden />
        </span>
      ) : null}
      <h3>{title}</h3>
      {description ? <p>{description}</p> : null}
      {action ? <div className="q-state-actions">{action}</div> : null}
      {shortcut ? (
        <p className="q-state-keys">
          <Trans t={t} i18nKey="orPress" components={{ kbd: <Kbd>{shortcut}</Kbd> }} />
        </p>
      ) : null}
      {children}
    </div>
  );
  return fill ? <div className="q-center-empty">{block}</div> : block;
}
