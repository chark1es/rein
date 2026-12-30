import { BlocksIcon, ChevronRightIcon, PlugIcon, WorkflowIcon } from "lucide-react";
import { useRef } from "react";
import { useTranslation } from "react-i18next";

import { PhoneLargeTitle } from "@/components/shell/PhoneNav";
import { useMemory } from "@/features/memory/store";
import { SettingsScopeBar } from "@/features/settingsScope/SettingsScopeBar";
import { useWorkflowsOn } from "@/features/workflows/store";
import { useKeptScroll } from "@/hooks/use-kept-scroll";
import type { Route } from "@/lib/router";
import { SETTINGS_SECTIONS, type SettingsGroup, settingsPath } from "@/lib/settings";
import { navigate } from "@/lib/store/appStore";

type Row = { key: string; label: string; icon: typeof PlugIcon; route: Route };
type Group = { key: string; heading: string | undefined; rows: Row[] };

function sectionRoute(key: string): Route {
  return { kind: "placeholder", surface: "settings", path: settingsPath(key) };
}

/**
 * The phone's Settings tab: every Settings page in the desktop sidebar's
 * order and groups, as a grouped list. Hosts & devices has its own tab, so it
 * is not repeated here. The computer picker sits above the list, as on every
 * computer-backed page (ADR-159): a pick here holds for the pages it opens.
 */
export function PhoneSettingsIndex() {
  const { t } = useTranslation(["sidebar", "settings"]);
  // Settings → Memory exists only on a daemon that has memory.
  const memorySupported = useMemory((state) => state.supported === true);
  // Workflows join Tools while Labs → Workflows is on (ADR-152).
  const workflowsOn = useWorkflowsOn();

  const list = useRef<HTMLDivElement | null>(null);
  useKeptScroll(list, "settings-index");

  const groups: Group[] = [];
  const groupFor = (group: SettingsGroup | undefined): Group => {
    const key = group ?? "main";
    const found = groups.find((candidate) => candidate.key === key);
    if (found) return found;
    const entry: Group = {
      key,
      heading: group ? t(`settingsNav.groups.${group}`) : undefined,
      rows: [],
    };
    groups.push(entry);
    return entry;
  };
  for (const item of SETTINGS_SECTIONS) {
    // Window capture is the desktop app's (ADR-154), never a phone's.
    if (
      item.key === "hosts" ||
      item.key === "capture" ||
      (item.key === "memory" && !memorySupported)
    )
      continue;
    groupFor(item.group).rows.push({
      key: item.key,
      label: t(`settingsNav.sections.${item.key}`),
      icon: item.icon,
      route: sectionRoute(item.key),
    });
    // The sidebar lists Tools right after Providers; here they follow Machines.
    if (item.key === "labs") {
      groups.push({
        key: "tools",
        heading: t("settingsNav.tools"),
        rows: [
          {
            key: "mcp",
            label: t("settingsNav.mcpServers"),
            icon: PlugIcon,
            route: { kind: "placeholder", surface: "library", path: "/library" },
          },
          {
            key: "skills",
            label: t("settingsNav.skills"),
            icon: BlocksIcon,
            route: { kind: "placeholder", surface: "library", path: "/library/skills" },
          },
          ...(workflowsOn
            ? [
                {
                  key: "workflows",
                  label: t("settingsNav.workflows"),
                  icon: WorkflowIcon,
                  route: {
                    kind: "placeholder",
                    surface: "library",
                    path: "/library/workflows",
                  } as Route,
                },
              ]
            : []),
        ],
      });
    }
  }

  return (
    <main className="q-main" aria-label={t("footer.settings")}>
      <PhoneLargeTitle title={t("footer.settings")} />
      <div ref={list} className="q-ph-body">
        <SettingsScopeBar />
        {groups.map((group) => (
          <section key={group.key} aria-label={group.heading}>
            {group.heading ? <h2 className="q-ph-gh">{group.heading}</h2> : null}
            <div className="q-ph-group">
              {group.rows.map((row) => (
                <button
                  key={row.key}
                  type="button"
                  className="q-ph-li"
                  onClick={() => navigate(row.route)}
                >
                  <row.icon className="q-icon s22 shrink-0" strokeWidth={1.5} aria-hidden />
                  <span className="min-w-0 grow">{row.label}</span>
                  <ChevronRightIcon
                    className="q-icon q-muted shrink-0"
                    strokeWidth={1.5}
                    aria-hidden
                  />
                </button>
              ))}
            </div>
          </section>
        ))}
      </div>
    </main>
  );
}
