import {
  AppWindowIcon,
  BellIcon,
  BookMarkedIcon,
  CalendarClockIcon,
  CommandIcon,
  FlaskConicalIcon,
  FolderCogIcon,
  GitBranchIcon,
  GitCommitHorizontalIcon,
  GitPullRequestIcon,
  InboxIcon,
  KeyRoundIcon,
  LayersIcon,
  MessageSquareIcon,
  MicIcon,
  RefreshCwIcon,
  ScrollTextIcon,
  ServerIcon,
  SettingsIcon,
  Share2Icon,
  SunIcon,
  TerminalIcon,
  TimerIcon,
  UserIcon,
} from "lucide-react";

/** A Settings page. Its label comes from the `settings` catalogue: `nav.sections.<key>`. */
export type SettingsSection = {
  key: SettingsSectionKey;
  icon: typeof SettingsIcon;
  group?: SettingsGroup;
};

export type SettingsSectionKey =
  | "general"
  | "appearance"
  | "notifications"
  | "chat"
  | "voice"
  | "capture"
  | "shortcuts"
  | "threads"
  | "schedules"
  | "source-control"
  | "hosts"
  | "harnesses"
  | "worktrees"
  | "projects"
  | "providers"
  | "resume"
  | "forges"
  | "instructions"
  | "memory"
  | "sync"
  | "secrets"
  | "labs"
  | "account"
  | "access";

/** A nav group heading; its label is `nav.groups.<group>`. */
export type SettingsGroup = "Machines" | "Account";

export const SETTINGS_SECTIONS: SettingsSection[] = [
  { key: "general", icon: SettingsIcon },
  { key: "appearance", icon: SunIcon },
  { key: "notifications", icon: BellIcon },
  { key: "chat", icon: MessageSquareIcon },
  { key: "voice", icon: MicIcon },
  // Desktop only (ADR-154); the sidebar lists it only in the desktop app.
  { key: "capture", icon: AppWindowIcon },
  { key: "shortcuts", icon: CommandIcon },
  { key: "threads", icon: InboxIcon },
  { key: "schedules", icon: CalendarClockIcon },
  { key: "source-control", icon: GitCommitHorizontalIcon },
  { key: "hosts", icon: ServerIcon, group: "Machines" },
  { key: "harnesses", icon: TerminalIcon, group: "Machines" },
  { key: "worktrees", icon: GitBranchIcon, group: "Machines" },
  { key: "projects", icon: FolderCogIcon, group: "Machines" },
  { key: "providers", icon: LayersIcon, group: "Machines" },
  { key: "resume", icon: TimerIcon, group: "Machines" },
  { key: "forges", icon: GitPullRequestIcon, group: "Machines" },
  { key: "instructions", icon: ScrollTextIcon, group: "Machines" },
  { key: "memory", icon: BookMarkedIcon, group: "Machines" },
  { key: "sync", icon: RefreshCwIcon, group: "Machines" },
  { key: "secrets", icon: KeyRoundIcon, group: "Machines" },
  { key: "labs", icon: FlaskConicalIcon, group: "Machines" },
  { key: "account", icon: UserIcon, group: "Account" },
  { key: "access", icon: Share2Icon, group: "Account" },
];

export function settingsPath(section: string): string {
  return `/settings/${section}`;
}
