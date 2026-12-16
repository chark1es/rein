import { Fragment } from "react";
import { useTranslation } from "react-i18next";

import { bringMachineToFront, useApp } from "@/lib/store/appStore";

import { ChooseComputer } from "./SettingsScopeBar";
import { useResolvedSettingsScope } from "./scope";

/**
 * How a Settings page relates to the Settings scope (ADR-159):
 * - `together`: settings every computer has, edited on all of them at once
 *   under All computers, or on the one chosen.
 * - `each`: what each computer keeps for itself (its harnesses, schedules,
 *   secrets…). Under All computers the page asks which one to show.
 */
export type ScopedPageKind = "together" | "each";

/**
 * A computer-backed page under the Settings scope. Nothing is drawn for a
 * chosen computer that cannot be reached (the scope bar says so): no control
 * is left that could write somewhere else. A per-computer page that still
 * reads the computer in front (`front` only) says so for any other computer
 * instead of showing the front's contents under that computer's name.
 */
export function ScopedPage({
  kind,
  frontOnly = false,
  children,
}: {
  kind: ScopedPageKind;
  /** The page reads and writes only the computer in front. */
  frontOnly?: boolean;
  children: React.ReactNode;
}) {
  const scope = useResolvedSettingsScope();
  if (scope.unreachable) return null;
  if (kind === "together") return <>{children}</>;
  if (scope.scope.kind === "all" && scope.computers.length > 1) return <ChooseComputer />;
  const target = scope.targets[0] ?? null;
  if (frontOnly && target && !target.front) return <FrontOnly computer={target} />;
  // A page of its own per computer: nothing it holds carries to another one.
  return <Fragment key={target?.key ?? ""}>{children}</Fragment>;
}

/** A per-computer part inside a page edited together (the worktree list, CLIProxyAPI). */
export function PerComputerPart({
  frontOnly = false,
  children,
}: {
  frontOnly?: boolean;
  children: React.ReactNode;
}) {
  const scope = useResolvedSettingsScope();
  if (scope.unreachable) return null;
  if (scope.scope.kind === "all" && scope.computers.length > 1) {
    return <ChooseComputer inline />;
  }
  const target = scope.targets[0] ?? null;
  if (frontOnly && target && !target.front) return <FrontOnly computer={target} inline />;
  return <>{children}</>;
}

function FrontOnly({
  computer,
  inline = false,
}: {
  computer: { key: string; name: string };
  inline?: boolean;
}) {
  const { t } = useTranslation("settings");
  const front = useApp((state) =>
    state.focus === null ? "" : (state.machines[state.focus]?.name ?? state.focus),
  );
  const body = (
    <div className="q-scope-choose">
      <p className="m-0">{t("scope.frontOnly", { front, computer: computer.name })}</p>
      <div className="list">
        <button
          type="button"
          className="q-btn secondary"
          onClick={() => bringMachineToFront(computer.key)}
        >
          {t("scope.useComputer", { computer: computer.name })}
        </button>
      </div>
    </div>
  );
  return inline ? body : <div className="q-form">{body}</div>;
}
