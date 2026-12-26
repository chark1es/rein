/**
 * Agents reading and changing how this app looks.
 *
 * The theme and the sidebar's switches are this device's own, so a computer's
 * agents ask the app. After every hello, and again when this window comes to
 * the front, the app offers itself to each connected computer that knows the
 * request; that computer's `appearance_read` and `appearance_update` tools
 * then arrive as `app_appearance_call` frames and are answered here.
 *
 * A change goes through the same setters as Settings → Appearance and
 * Settings → Threads, so it shows, saves and paints at the next start like
 * the person's own, and the settings pages and their previews follow it at
 * once. Only the choices below can be changed: custom CSS is reported as on
 * or off, never sent or set. Every change raises a toast with Undo.
 */

import {
  getThreadSettings,
  setGroupByProject,
  setWorkingSection,
} from "@/features/threads/settings";
import type {
  AppAppearanceChange,
  AppAppearanceOp,
  AppAppearanceResult,
  AppAppearanceView,
  AppSidebar,
} from "@/gen";
import type { AppAppearanceCall, ReinClient } from "@/lib/client/client";
import { i18n } from "@/lib/i18n";
import {
  clientFor,
  connectedMachines,
  getState,
  onMachineReady,
  pushToast,
  setTheme,
  type Theme,
} from "@/lib/store/appStore";
import { LOCAL_MACHINE } from "@/lib/store/machines";
import {
  customThemeFrom,
  getAppearance,
  loadPalette,
  restoreTheme,
  setTitlebarTint,
} from "@/lib/theme/appearance";
import type { CustomTheme, Mode, PaletteId } from "@/lib/theme/themeIds";
import { getThreadRowLayout, setThreadRowItem, type ThreadRowItem } from "@/lib/threadRowLayout";

/** The daemon's `APP_APPEARANCE_VERSION` this app was made for. */
const VERSION = 1;
/** How long Undo stays on screen. */
const UNDO_MS = 20_000;

const THEMES: readonly PaletteId[] = ["quiet", "paper", "contrast", "graphite", "custom"];
const SCHEMES: readonly Theme[] = ["system", "light", "dark"];

const ROW_ITEMS = {
  project: "project",
  branch: "branch",
  pull_request: "pullRequest",
  provider: "provider",
} as const satisfies Partial<Record<keyof AppSidebar, ThreadRowItem>>;

/** Everything an agent can change, as one value. */
type Look = {
  scheme: Theme;
  theme: PaletteId;
  custom: CustomTheme | null;
  tint: boolean;
  sidebar: AppSidebar;
};

function currentLook(): Look {
  const appearance = getAppearance();
  const rows = getThreadRowLayout();
  const threads = getThreadSettings();
  return {
    scheme: getState().ui.theme,
    theme: appearance.palette,
    custom: appearance.custom,
    tint: appearance.titlebarTint,
    sidebar: {
      project: rows.project,
      branch: rows.branch,
      pull_request: rows.pullRequest,
      provider: rows.provider,
      working_section: threads.workingSection,
      group_by_project: threads.groupByProject,
    },
  };
}

/**
 * `look` with `change` on it, or why it cannot be. Checked here as well as on
 * the computer: a colour ends up in a style sheet, so only what this app's
 * own check of a theme passes gets that far.
 */
function changed(look: Look, change: AppAppearanceChange): Look | { problem: string } {
  const next: Look = { ...look, sidebar: { ...look.sidebar } };
  if (change.scheme !== undefined) {
    if (!SCHEMES.includes(change.scheme))
      return { problem: i18n.t("shell:agentAppearance.unknownScheme") };
    next.scheme = change.scheme;
  }
  if (change.theme !== undefined) {
    if (!THEMES.includes(change.theme))
      return { problem: i18n.t("shell:agentAppearance.unknownTheme") };
    next.theme = change.theme;
  }
  if (change.custom_theme !== undefined) {
    const custom = customThemeFrom(change.custom_theme);
    if (!custom) return { problem: i18n.t("shell:agentAppearance.invalidColor") };
    next.custom = custom;
    next.theme = "custom";
  }
  if (next.theme === "custom" && !next.custom) {
    return { problem: i18n.t("shell:agentAppearance.missingTheme") };
  }
  if (change.titlebar_tint !== undefined) next.tint = change.titlebar_tint === true;
  for (const key of Object.keys(next.sidebar) as (keyof AppSidebar)[]) {
    const shown = change.sidebar?.[key];
    if (typeof shown === "boolean") next.sidebar[key] = shown;
  }
  return next;
}

/** Whether two values hold the same, for the plain values a look is made of. */
function same(a: unknown, b: unknown): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/** Saves and shows what differs between `from` and `to`; false when nothing does. */
function apply(from: Look, to: Look): boolean {
  if (same(from, to)) return false;
  if (from.scheme !== to.scheme) setTheme(to.scheme);
  if (from.theme !== to.theme || !same(from.custom, to.custom)) restoreTheme(to.theme, to.custom);
  if (from.tint !== to.tint) setTitlebarTint(to.tint);
  for (const key of Object.keys(ROW_ITEMS) as (keyof typeof ROW_ITEMS)[]) {
    if (from.sidebar[key] !== to.sidebar[key]) setThreadRowItem(ROW_ITEMS[key], to.sidebar[key]);
  }
  if (from.sidebar.working_section !== to.sidebar.working_section) {
    setWorkingSection(to.sidebar.working_section);
  }
  if (from.sidebar.group_by_project !== to.sidebar.group_by_project) {
    setGroupByProject(to.sidebar.group_by_project);
  }
  return true;
}

/** What Undo puts back while its toast is up: the look before the agent's first change. */
let undoable: { before: Look; after: Look; until: number } | null = null;

/**
 * `now` with `before` wherever it is still as the agent left it (`after`);
 * what the person changed since stays.
 */
function undone(before: Look, after: Look, now: Look): Look {
  const back = <T>(was: T, set: T, is: T): T => (same(is, set) ? was : is);
  const theme = back(
    { theme: before.theme, custom: before.custom },
    { theme: after.theme, custom: after.custom },
    { theme: now.theme, custom: now.custom },
  );
  const sidebar = { ...now.sidebar };
  for (const key of Object.keys(sidebar) as (keyof AppSidebar)[]) {
    sidebar[key] = back(before.sidebar[key], after.sidebar[key], now.sidebar[key]);
  }
  return {
    ...theme,
    scheme: back(before.scheme, after.scheme, now.scheme),
    tint: back(before.tint, after.tint, now.tint),
    sidebar,
  };
}

function offerUndo(before: Look, after: Look): void {
  // Changes made one after another share the toast, so Undo goes back to
  // before the first of them, but never past a change the person made between.
  const first =
    undoable && Date.now() < undoable.until
      ? undone(undoable.before, undoable.after, before)
      : before;
  undoable = { before: first, after, until: Date.now() + UNDO_MS };
  pushToast({
    title: i18n.t("shell:agentAppearance.title"),
    ttlMs: UNDO_MS,
    action: {
      label: i18n.t("shell:agentAppearance.undo"),
      onClick: () => {
        const held = undoable;
        undoable = null;
        if (held) apply(currentLook(), undone(held.before, held.after, currentLook()));
      },
    },
    onDismiss: () => {
      undoable = null;
    },
  });
}

type Derive = typeof import("@/lib/theme/palette")["deriveTheme"];

function viewOf(look: Look, derive: Derive): AppAppearanceView {
  const appearance = getAppearance();
  const { custom } = look;
  const modes: readonly Mode[] = ["light", "dark"];
  return {
    scheme: look.scheme,
    theme: look.theme,
    custom_theme: custom,
    titlebar_tint: look.tint,
    custom_css_on: appearance.customCssOn,
    safe_mode: appearance.safeMode,
    sidebar: look.sidebar,
    low_contrast: custom ? modes.filter((mode) => derive(custom[mode]).unreadable.length > 0) : [],
  };
}

/** Answers one call. Everything after the colour maths has loaded is one step. */
export async function answerAppearance(op: AppAppearanceOp): Promise<AppAppearanceResult> {
  try {
    const { deriveTheme } = await loadPalette();
    const before = currentLook();
    if (op.op === "read") return { result: "ok", view: viewOf(before, deriveTheme) };
    if (op.op !== "update")
      return { result: "err", message: i18n.t("shell:agentAppearance.unsupportedChange") };
    const next = changed(before, op.change);
    if ("problem" in next) return { result: "err", message: next.problem };
    // Worked out before anything is saved, so a failure leaves all as it was.
    const answer: AppAppearanceResult = {
      result: "ok",
      view: viewOf(next, deriveTheme),
      previous: viewOf(before, deriveTheme),
    };
    if (!op.preview && apply(before, next)) offerUndo(before, next);
    return answer;
  } catch {
    return { result: "err", message: i18n.t("shell:agentAppearance.colorError") };
  }
}

/** Clients whose calls are answered, each until it is stopped, with its detach. */
const attached = new Map<ReinClient, () => void>();
let stop: (() => void) | null = null;

function inFront(): boolean {
  return document.visibilityState === "visible" && document.hasFocus();
}

function offer(client: ReinClient): void {
  if (!client.appAppearance) return;
  void client
    .request({
      type: "app_appearance",
      request: { type: "host", active: inFront(), version: VERSION },
    })
    // Offline, or a device that may not message agents: the next hello tries again.
    .catch(() => undefined);
}

function attach(client: ReinClient): void {
  const offCall = client.onAppAppearanceCall((call: AppAppearanceCall) => {
    void answerAppearance(call.op).then((result) =>
      client
        .request({
          type: "app_appearance",
          request: { type: "reply", call_id: call.callId, result },
        })
        // The agent stopped waiting: it was told to read again.
        .catch(() => undefined),
    );
  });
  const offStop = client.onStop(() => attached.get(client)?.());
  attached.set(client, () => {
    offCall();
    offStop();
    attached.delete(client);
  });
}

/** Offers this app to every connected computer's agents; returns the stop. */
export function startAgentAppearance(): () => void {
  if (stop) return stop;
  const meet = (client: ReinClient | null) => {
    if (!client) return;
    if (!attached.has(client)) attach(client);
    offer(client);
  };
  // While no computer is in front, `clientFor` knows the app's own client only
  // by a null key; its hello is still announced as this device's own.
  const meetFront = () => {
    if (getState().focus === null) meet(clientFor(null));
  };
  const offReady = onMachineReady((key) => {
    meet(clientFor(key));
    if (key === LOCAL_MACHINE) meetFront();
  });
  // The window the person looks at is the one an agent means.
  const onFocus = () => {
    for (const client of attached.keys()) offer(client);
  };
  window.addEventListener("focus", onFocus);
  // Computers that said hello before this module loaded.
  // One not online yet is met on its hello; one that is stopped never is.
  if (getState().connection.status === "online") meetFront();
  for (const key of connectedMachines()) meet(clientFor(key));
  stop = () => {
    stop = null;
    offReady();
    window.removeEventListener("focus", onFocus);
    for (const detach of [...attached.values()]) detach();
  };
  return stop;
}
