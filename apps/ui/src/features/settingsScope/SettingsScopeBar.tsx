import { CloudOffIcon, MonitorIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { CompactPicker } from "@/components/thread/CompactPicker";
import { machineSeed } from "@/lib/entities";
import { formatList } from "@/lib/i18n";

import {
  type ResolvedSettingsScope,
  type ScopeComputer,
  setSettingsScope,
  useResolvedSettingsScope,
} from "./scope";

const ALL = "\u0000all";

function Face({
  computer,
  size = 16,
}: {
  computer: Pick<ScopeComputer, "seed" | "name">;
  size?: number;
}) {
  return (
    <EntityAvatar
      seed={machineSeed(computer.seed)}
      kind="machine"
      label={computer.name}
      size={size}
    />
  );
}

/**
 * "Settings for [All computers ▾]" at the top of a computer-backed Settings
 * page (ADR-159), as T3 Code's "Applying settings for …": All computers (the
 * default) or one connected computer. It shows while more than one computer
 * is connected, or while a chosen computer is out of reach, and says which
 * computers a change will not reach.
 */
export function SettingsScopeBar() {
  const { t } = useTranslation("settings");
  const scope = useResolvedSettingsScope();
  if (scope.computers.length < 2 && scope.scope.kind === "all") return null;
  const choice = scope.scope;
  const chosen =
    choice.kind === "computer"
      ? (scope.computers.find((computer) => computer.key === choice.key) ?? null)
      : null;
  const computers = scope.computers.map((computer) => ({
    value: computer.key,
    label: computer.name,
    icon: <Face computer={computer} />,
    ...(computer.online
      ? computer.front
        ? { hint: t("scope.inUse") }
        : {}
      : { disabled: true, hint: t("scope.offline") }),
  }));
  // A chosen computer that is no longer connected still names itself.
  if (scope.scope.kind === "computer" && !chosen) {
    computers.push({
      value: scope.scope.key,
      label: scope.scope.name,
      icon: <Face computer={{ seed: scope.scope.key, name: scope.scope.name }} />,
      disabled: true,
      hint: t("scope.offline"),
    });
  }
  return (
    <div className="q-scope-bar" data-scope={scope.scope.kind}>
      <div className="row">
        <span className="lbl">{t("scope.label")}</span>
        <CompactPicker
          kind="settings-scope"
          label={t("scope.label")}
          placeholder={t("scope.all")}
          value={scope.scope.kind === "all" ? ALL : scope.scope.key}
          side="bottom"
          align="start"
          triggerClassName="q-model q-scope-pick"
          leading={
            scope.scope.kind === "all" ? (
              <MonitorIcon className="q-icon s14 shrink-0" strokeWidth={1.5} aria-hidden />
            ) : (
              <Face
                computer={chosen ?? { seed: scope.scope.key, name: scope.scope.name }}
                size={16}
              />
            )
          }
          groups={[
            {
              key: "all",
              label: t("scope.together"),
              options: [{ value: ALL, label: t("scope.all") }],
            },
            { key: "computers", label: t("scope.oneComputer"), options: computers },
          ]}
          onChange={(value) => {
            if (value === ALL) {
              setSettingsScope({ kind: "all" });
              return;
            }
            const computer = scope.computers.find((candidate) => candidate.key === value);
            if (computer)
              setSettingsScope({ kind: "computer", key: computer.key, name: computer.name });
          }}
        />
      </div>
      <ScopeNotice scope={scope} />
    </div>
  );
}

/** What a change on this page will not reach, in one quiet line. */
function ScopeNotice({ scope }: { scope: ResolvedSettingsScope }) {
  const { t } = useTranslation("settings");
  if (scope.unreachable) {
    return (
      <p className="q-scope-note" role="status">
        <CloudOffIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        {t("scope.unreachable", { computer: scope.unreachable.name })}
      </p>
    );
  }
  if (scope.scope.kind === "all" && scope.skipped.length > 0) {
    return (
      <p className="q-scope-note" role="status">
        <CloudOffIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        {t("scope.skipped", {
          computers: formatList(scope.skipped.map((computer) => computer.name)),
          count: scope.skipped.length,
        })}
      </p>
    );
  }
  return null;
}

/**
 * For a page whose contents each computer keeps on its own (its harnesses,
 * schedules, secrets…): under All computers there is nothing to edit
 * together, so the page asks which computer to show instead.
 */
export function ChooseComputer({ inline = false }: { inline?: boolean }) {
  const { t } = useTranslation("settings");
  const scope = useResolvedSettingsScope();
  const body = (
    <div className="q-scope-choose">
      <p className="m-0">{t("scope.perComputer")}</p>
      <div className="list">
        {scope.targets.map((computer) => (
          <button
            key={computer.key}
            type="button"
            className="q-btn secondary"
            onClick={() =>
              setSettingsScope({ kind: "computer", key: computer.key, name: computer.name })
            }
          >
            <Face computer={computer} />
            <span className="truncate">{computer.name}</span>
          </button>
        ))}
      </div>
    </div>
  );
  return inline ? body : <div className="q-form">{body}</div>;
}
