/**
 * The browser's tabs (ADR-148): which tabs each thread has, which one is in
 * front, and what each shows. The tabs belong to this app: the pages live in
 * the desktop shell, so another device does not see them.
 *
 * A tab is the person's or an agent's. An agent's tab starts under the
 * agent's control; the person takes control before typing into it and hands
 * it back after, so the two never type at once.
 */

import { useSyncExternalStore } from "react";
import type { MachineKey } from "@/lib/store/machines";
import type { Forwarded } from "./address";
import type { Viewport } from "./viewport";

/** Tabs the app holds at once, over every thread (the shell's own limit). */
export const MAX_TABS = 12;

export type TabOwner = "person" | "agent";

/** Why a tab cannot show its page. */
export type TabProblem =
  /**
   * The address is not a web page a tab may load, or not from this thread:
   * `private` is this desktop's own network from a thread on another
   * computer, `private_storage` an agent's tab where nothing can be kept private.
   */
  | {
      kind: "refused";
      reason: "scheme" | "app_origin" | "invalid" | "private" | "private_storage";
    }
  /** The thread's computer cannot open its `localhost` here (ADR-158). */
  | {
      kind: "unreachable";
      reason:
        | "hosted"
        | "noShell"
        | "turnedOff"
        | "notPermitted"
        | "discoveryOff"
        | "unsupportedOs"
        | "notListed"
        | "noList"
        /** Another computer's `localhost` over HTTPS: forwards carry plain HTTP. */
        | "https"
        /** The thread's computer is no longer connected to this app. */
        | "computerGone";
      port: number;
    }
  /**
   * The page sent a form (or something the tab could not tell from one)
   * straight to the thread's `localhost:<port>`. A link is sent again through
   * the thread's forward; a form's body cannot be, so the page stays.
   */
  | { kind: "form"; port: number }
  /** Anything else, in the words the error came with. */
  | { kind: "failed"; message: string };

/** A dialog an agent's page has open: the page stands still until it is answered. */
export type PageDialog = {
  /** The shell's id for it, so an answer never reaches the next one. */
  id: number;
  kind: "alert" | "confirm" | "prompt" | "before_unload";
  /** The page's words. */
  message: string;
  defaultText: string | null;
};

/** The color scheme an agent's page is told about. */
export type Appearance = "system" | "light" | "dark";

/**
 * What became of the last file the tab's page sent (ADR-259): a person's tab
 * saves it to the Downloads folder, an agent's refuses it. `name` is the
 * page's own choice, made safe by the shell; `id` finds the saved file again.
 * `unclear`: the shell cannot tell whether it failed or still runs.
 */
export type TabDownload = {
  state: "saving" | "saved" | "failed" | "unclear" | "refused";
  name: string;
  id: number | null;
};

export type BrowserTab = {
  id: string;
  threadId: string;
  /** The thread's computer (null: the one in front, as in tests and demo mode). */
  machine: MachineKey | null;
  owner: TabOwner;
  /** The address the bar shows (a forwarded page reads as `localhost:<port>`). */
  url: string;
  title: string;
  loading: boolean;
  viewport: Viewport;
  /** Who may use an agent's tab now; the person's own tab is always theirs. */
  control: TabOwner;
  /**
   * The person took control of this agent's tab at some point, so it may
   * hold what they signed in to: no script runs in it again (ADR-275).
   */
  personUsed: boolean;
  appearance: Appearance;
  dialog: PageDialog | null;
  problem: TabProblem | null;
  /** The last file the page now shown sent, if any. */
  download: TabDownload | null;
  /** The forward a thread's `localhost` page loads through, if any. */
  forwarded: Forwarded | null;
  /** The shell holds this tab's page. */
  live: boolean;
};

export type TabsState = {
  tabs: readonly BrowserTab[];
  /** The tab in front, per thread. */
  active: Readonly<Record<string, string>>;
};

export const EMPTY: TabsState = { tabs: [], active: {} };

export function tabsOf(state: TabsState, threadId: string): BrowserTab[] {
  return state.tabs.filter((tab) => tab.threadId === threadId);
}

export function activeTab(state: TabsState, threadId: string): BrowserTab | null {
  const id = state.active[threadId];
  return state.tabs.find((tab) => tab.id === id && tab.threadId === threadId) ?? null;
}

export function findTab(state: TabsState, id: string): BrowserTab | null {
  return state.tabs.find((tab) => tab.id === id) ?? null;
}

/** A new tab for `threadId`, in front. Null when the app is at its limit. */
export function addTab(
  state: TabsState,
  tab: Pick<BrowserTab, "id" | "threadId" | "owner" | "url"> & Partial<BrowserTab>,
  { front = true }: { front?: boolean } = {},
): TabsState | null {
  if (state.tabs.length >= MAX_TABS || findTab(state, tab.id)) return null;
  const full: BrowserTab = {
    machine: null,
    title: "",
    loading: true,
    viewport: "fill",
    control: tab.owner,
    personUsed: false,
    appearance: "system",
    dialog: null,
    problem: null,
    download: null,
    forwarded: null,
    live: false,
    ...tab,
  };
  const active =
    front || !state.active[tab.threadId]
      ? { ...state.active, [tab.threadId]: tab.id }
      : state.active;
  return { tabs: [...state.tabs, full], active };
}

/**
 * Closes a tab. When it was in front, its neighbour (the next one, else the
 * one before) comes forward.
 */
export function removeTab(state: TabsState, id: string): TabsState {
  const tab = findTab(state, id);
  if (!tab) return state;
  const siblings = tabsOf(state, tab.threadId);
  const index = siblings.findIndex((sibling) => sibling.id === id);
  const tabs = state.tabs.filter((other) => other.id !== id);
  const active = { ...state.active };
  if (active[tab.threadId] === id) {
    const next = siblings[index + 1] ?? siblings[index - 1];
    if (next) active[tab.threadId] = next.id;
    else delete active[tab.threadId];
  }
  return { tabs, active };
}

export function patchTab(state: TabsState, id: string, patch: Partial<BrowserTab>): TabsState {
  if (!findTab(state, id)) return state;
  return {
    ...state,
    tabs: state.tabs.map((tab) =>
      tab.id === id
        ? { ...tab, ...patch, id, threadId: tab.threadId, machine: tab.machine, owner: tab.owner }
        : tab,
    ),
  };
}

export function frontTab(state: TabsState, id: string): TabsState {
  const tab = findTab(state, id);
  if (!tab || state.active[tab.threadId] === id) return state;
  return { ...state, active: { ...state.active, [tab.threadId]: id } };
}

/** A tab id the shell accepts: 10 lowercase letters and digits. */
export function newTabId(random: () => number = Math.random): string {
  const alphabet = "abcdefghijklmnopqrstuvwxyz0123456789";
  let id = "";
  for (let i = 0; i < 10; i += 1) id += alphabet[Math.floor(random() * alphabet.length)];
  return id;
}

// The live store.

let state: TabsState = EMPTY;
const listeners = new Set<() => void>();

export function getTabs(): TabsState {
  return state;
}

export function setTabs(next: TabsState | ((current: TabsState) => TabsState)): void {
  const value = typeof next === "function" ? next(state) : next;
  if (value === state) return;
  state = value;
  for (const listener of [...listeners]) listener();
}

export function subscribeTabs(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** The whole tab state; derive per-thread lists with `tabsOf` in a memo. */
export function useTabsState(): TabsState {
  return useSyncExternalStore(subscribeTabs, getTabs, getTabs);
}

/** Test seam. */
export function resetTabs(): void {
  state = EMPTY;
  for (const listener of [...listeners]) listener();
}
