import "i18next";

import type enBrowser from "./locales/en/browser.json";
import type enCommands from "./locales/en/commands.json";
import type enCommon from "./locales/en/common.json";
import type enComposer from "./locales/en/composer.json";
import type enDevices from "./locales/en/devices.json";
import type enDialogs from "./locales/en/dialogs.json";
import type enIde from "./locales/en/ide.json";
import type enInstructions from "./locales/en/instructions.json";
import type enIssues from "./locales/en/issues.json";
import type enLibrary from "./locales/en/library.json";
import type enMcpApps from "./locales/en/mcpApps.json";
import type enMemory from "./locales/en/memory.json";
import type enNavigation from "./locales/en/navigation.json";
import type enPairing from "./locales/en/pairing.json";
import type enPreview from "./locales/en/preview.json";
import type enPullRequests from "./locales/en/pullRequests.json";
import type enSecrets from "./locales/en/secrets.json";
import type enSettings from "./locales/en/settings.json";
import type enShell from "./locales/en/shell.json";
import type enSidebar from "./locales/en/sidebar.json";
import type enSsh from "./locales/en/ssh.json";
import type enSync from "./locales/en/sync.json";
import type enThread from "./locales/en/thread.json";
import type enThreadShell from "./locales/en/threadShell.json";
import type enUsage from "./locales/en/usage.json";
import type enWelcome from "./locales/en/welcome.json";
import type enWorkflows from "./locales/en/workflows.json";

// Message keys are checked against the English catalogue: a missing or
// misspelled key is a type error.
declare module "i18next" {
  interface CustomTypeOptions {
    defaultNS: "common";
    resources: {
      browser: typeof enBrowser;
      common: typeof enCommon;
      commands: typeof enCommands;
      composer: typeof enComposer;
      devices: typeof enDevices;
      dialogs: typeof enDialogs;
      ide: typeof enIde;
      instructions: typeof enInstructions;
      issues: typeof enIssues;
      library: typeof enLibrary;
      mcpApps: typeof enMcpApps;
      memory: typeof enMemory;
      navigation: typeof enNavigation;
      pairing: typeof enPairing;
      preview: typeof enPreview;
      pullRequests: typeof enPullRequests;
      secrets: typeof enSecrets;
      settings: typeof enSettings;
      shell: typeof enShell;
      sidebar: typeof enSidebar;
      ssh: typeof enSsh;
      sync: typeof enSync;
      thread: typeof enThread;
      threadShell: typeof enThreadShell;
      usage: typeof enUsage;
      welcome: typeof enWelcome;
      workflows: typeof enWorkflows;
    };
    returnNull: false;
  }
}
