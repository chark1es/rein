import "@/styles/panels.css";
import "@/styles/viewParts.css";
import "@xterm/xterm/css/xterm.css";
import "./terminal.css";

import {
  ChevronDownIcon,
  ChevronLeftIcon,
  CircleAlertIcon,
  PlusIcon,
  SearchIcon,
  TerminalIcon,
  XIcon,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { Kbd } from "@/components/ui/kbd";
import { Menu, MenuContent, MenuItem, MenuTrigger } from "@/components/ui/menu";
import { Tabs, TabsList, TabsTab } from "@/components/ui/tabs";
import { Tip } from "@/components/ui/tooltip";
import type { TerminalInfo, TerminalShell } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { machineSeed } from "@/lib/entities";
import {
  ariaKeyShortcut,
  bindingFor,
  chordKeys,
  chordText,
  isApplePlatform,
  useKeybindingsVersion,
} from "@/lib/keybindings";
import { getClient, useApp } from "@/lib/store/appStore";
import { dropWithOwner, threadKey } from "@/lib/store/pageOwner";
import { pushToast } from "@/lib/toast";
import { cn } from "@/lib/utils";
import { takeTerminalAttaches, useQueuedTerminalCount } from "./attachQueue";
import { focusControlsHint, registerTerminalControls } from "./focus-controls";
import { shellName, shortPath } from "./names";
import { TerminalOffline, TerminalOpening, TerminalView } from "./TerminalView";
import {
  closeTerminal,
  type TerminalController,
  type TerminalFindResults,
  type TerminalShellChoice,
} from "./terminal-controller";
import { TERMINAL_FIND_KEYS } from "./terminal-keys";
import { useTerminalShells } from "./use-terminal-shells";

type Tab = {
  key: string;
  /** The picked shell's name; `null` for the host default. */
  name: string | null;
  /** Shell to open; `null` opens the host default. */
  shell: TerminalShellChoice | null;
  /** The executable the daemon spawned, once open. */
  spawned: string | null;
  /** The program's own title (OSC), shown only as the tab's tooltip. */
  osc: string | null;
  ended?: boolean;
  failure: "closed" | "error" | null;
  /** The daemon's id for the terminal, once known. */
  terminal?: string;
  /** The terminal was already running (left open, or a project action). */
  attach?: boolean;
  /**
   * Found running and not looked at yet, so this device does not view it: a
   * view of a hidden tab would size it for every other device.
   */
  unseen?: boolean;
};

const NEW_TAB = { name: null, shell: null, spawned: null, osc: null, failure: null } as const;

/** The terminal each thread's panel showed last, to come back to; by {@link threadKey}. */
const lastShown = new Map<string, string>();
dropWithOwner(lastShown);

/** How long the daemon may take to say which terminals a thread has. */
const LIST_TIMEOUT_MS = 5_000;

/**
 * A tab's label is a shell's short name, never a path or the program's
 * title: the picked shell's name, else the host default's, else the
 * spawned executable's file name. A terminal that was already running goes
 * by its own executable instead. A tab that failed to open with none of
 * those known reads `generic` ("Terminal"); one still opening reads "".
 */
function tabLabel(tab: Tab, shells: TerminalShell[] | null, generic: string): string {
  if (tab.name) return tab.name;
  if (tab.attach && tab.spawned) {
    // Which shell was picked is not recorded; its executable tells, unless
    // two entries share one (WSL's distributions).
    const same = shells?.filter((shell) => shell.path === tab.spawned) ?? [];
    return same.length === 1 && same[0] ? same[0].name : shellName(tab.spawned);
  }
  const fallback = shells?.find((shell) => shell.default);
  if (fallback) return fallback.name;
  if (tab.spawned) return shellName(tab.spawned);
  return tab.failure ? generic : "";
}

const findKeys = isApplePlatform ? TERMINAL_FIND_KEYS.apple : TERMINAL_FIND_KEYS.other;

export function TerminalPanel({
  threadId,
  host,
  cwd,
  hidden = false,
  onClose,
}: {
  threadId: string;
  host: string;
  cwd: string;
  /** Keeps the mounted sessions alive while the panel is tucked away. */
  hidden?: boolean;
  onClose: () => void;
}) {
  const { t } = useTranslation(["thread", "threadShell"]);
  const client = getClient();
  const isPhone = useIsPhone();
  const online = useApp((state) => state.connection.status === "online");
  const hostName = useApp((state) => state.hosts[host]?.name ?? host);
  // Filled from the terminals the thread already has, then, when there are
  // none, with a new shell. A panel opened to show an action's output takes
  // that terminal at once.
  const [tabs, setTabs] = useState<Tab[]>([]);
  const tabsRef = useRef(tabs);
  tabsRef.current = tabs;
  // Keys are assigned before the view mounts and never reused. A queued
  // action gets a new key, even when its tab has the same label.
  const [closing, setClosing] = useState<Pick<Tab, "key" | "terminal"> | null>(null);
  const [listed, setListed] = useState(false);
  const [activeKey, setActiveKey] = useState<string>("");
  const [searchOpen, setSearchOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [found, setFound] = useState<TerminalFindResults | null>(null);
  const [dimensions, setDimensions] = useState({ cols: 0, rows: 0 });
  const nextKey = useRef(0);
  const controllers = useRef(new Map<string, TerminalController>());
  const sectionRef = useRef<HTMLElement>(null);
  useKeybindingsVersion();
  const controlsBinding = bindingFor("terminal.focusControls");
  /** Focus is in a terminal's output (xterm); the header hint shows then. */
  const [outputFocused, setOutputFocused] = useState(false);
  const outputRef = useRef<HTMLDivElement>(null);
  const hasTabs = tabs.length > 0;
  const activeFailure = tabs.find((tab) => tab.key === activeKey)?.failure;
  /** Each tab's row in the right-hand list, so the active one can be shown. */
  const rows = useRef(new Map<string, HTMLDivElement>());
  const searchRef = useRef<HTMLInputElement>(null);
  const { shells, refresh: refreshShells } = useTerminalShells(client, host);
  const defaultShell = shells?.find((shell) => shell.default);
  const labelOf = (tab: Tab) => tabLabel(tab, shells, t("terminal.title"));
  const others = shells?.filter((shell) => !shell.default) ?? [];
  const queued = useQueuedTerminalCount(threadId);

  // Terminals the daemon opened for this thread (a project action) join as
  // tabs of their own, labelled with the action, and the newest is shown.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `queued` is the trigger
  useEffect(() => {
    const attaches = takeTerminalAttaches(threadId);
    if (attaches.length === 0) return;
    const added: Tab[] = attaches.map((attach) => {
      nextKey.current += 1;
      return {
        ...NEW_TAB,
        key: `tab-${nextKey.current}`,
        name: attach.label,
        terminal: attach.terminalId,
        attach: true,
      };
    });
    setTabs((current) => [
      ...current.filter((tab) => !attaches.some((attach) => attach.terminalId === tab.terminal)),
      ...added,
    ]);
    const last = added.at(-1);
    if (last) setActiveKey(last.key);
  }, [threadId, queued]);

  // The thread's terminals outlive this panel (ADR-258): what still runs
  // comes back as tabs, on this device or another. Asked once per mount, and
  // again only when the connection failed before the daemon answered. Not
  // while hidden: with none running, the answer starts a shell.
  useEffect(() => {
    if (listed || hidden) return;
    let stale = false;
    let asking = false;
    const restore = (terminals: TerminalInfo[]) => {
      const open = tabsRef.current;
      const added = terminals
        .filter((info) => info.alive && !open.some((tab) => tab.terminal === info.terminal_id))
        .map((info): Tab => {
          nextKey.current += 1;
          return {
            ...NEW_TAB,
            key: `tab-${nextKey.current}`,
            spawned: info.shell,
            terminal: info.terminal_id,
            attach: true,
            unseen: true,
          };
        });
      if (added.length === 0 && open.length === 0) {
        nextKey.current += 1;
        added.push({ ...NEW_TAB, key: `tab-${nextKey.current}` });
      }
      setTabs((current) => [...added, ...current]);
      const shown = lastShown.get(threadKey(threadId));
      const active = added.find((tab) => tab.terminal === shown) ?? added.at(-1);
      if (open.length === 0 && active) setActiveKey(active.key);
      setListed(true);
      if (added.some((tab) => tab.attach)) nameActions().catch(() => undefined);
    };
    // A project action's terminal goes by the action's name (ADR-147). A
    // daemon without actions refuses, and has none to name.
    const nameActions = async () => {
      const { runs } = await client.request({
        type: "list_project_action_runs",
        host,
        thread_id: threadId,
      });
      const names = new Map(runs.map((run) => [run.terminal_id, run.action]));
      setTabs((current) =>
        current.map((tab) => {
          // A skipped run has no terminal, and a tab still opening no id yet.
          const name = tab.terminal ? names.get(tab.terminal) : undefined;
          return name && !tab.name ? { ...tab, name } : tab;
        }),
      );
    };
    const ask = () => {
      if (stale || asking || client.getSnapshot().status !== "online") return;
      asking = true;
      client
        .request({ type: "terminal_list", thread_id: threadId }, { timeoutMs: LIST_TIMEOUT_MS })
        .then(
          ({ terminals }) => {
            if (!stale) restore(terminals);
          },
          () => {
            asking = false;
            // Refused rather than cut off: a new shell says what is wrong.
            if (!stale && client.getSnapshot().status === "online") restore([]);
          },
        );
    };
    ask();
    const off = client.onStatus(ask);
    return () => {
      stale = true;
      off();
    };
  }, [client, threadId, host, listed, hidden]);

  // Showing a tab starts viewing it, and is what the next visit opens on.
  const activeTab = tabs.find((tab) => tab.key === activeKey);
  const activeTerminal = activeTab?.terminal;
  const activeUnseen = activeTab?.unseen ?? false;
  useEffect(() => {
    if (activeTerminal) lastShown.set(threadKey(threadId), activeTerminal);
    if (!activeUnseen) return;
    setTabs((current) =>
      current.map((tab) => (tab.terminal === activeTerminal ? { ...tab, unseen: false } : tab)),
    );
  }, [threadId, activeTerminal, activeUnseen]);

  // Another terminal's matches are not this one's.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `activeKey` is the trigger
  useEffect(() => setFound(null), [activeKey]);

  useEffect(() => {
    if (searchOpen && !hidden) searchRef.current?.focus();
  }, [searchOpen, hidden]);

  // A new or newly active terminal's row scrolls into the list's view, and
  // so does the active row when the list appears (desktop layout, or the
  // panel shown again); focus stays where it is. (jsdom and old engines lack
  // scrollIntoView.)
  useEffect(() => {
    if (isPhone || hidden) return;
    rows.current.get(activeKey)?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [activeKey, isPhone, hidden]);

  // Tracks focus entering and leaving the output, which exists while any
  // terminal is open.
  useEffect(() => {
    const output = outputRef.current;
    if (!hasTabs || !output) return;
    // xterm itself, not the output's other controls (Retry, Reconnect).
    const inXterm = (target: EventTarget | null) =>
      target instanceof Element && output.contains(target) && !!target.closest(".terminal-surface");
    const onIn = (event: FocusEvent) => setOutputFocused(inXterm(event.target));
    const onOut = (event: FocusEvent) => {
      if (!inXterm(event.relatedTarget)) setOutputFocused(false);
    };
    output.addEventListener("focusin", onIn);
    output.addEventListener("focusout", onOut);
    return () => {
      output.removeEventListener("focusin", onIn);
      output.removeEventListener("focusout", onOut);
      setOutputFocused(false);
    };
  }, [hasTabs]);

  // "Focus terminal controls" leaves xterm (which keeps Tab for the shell)
  // for the active terminal's row, or for "+" when the list is empty or on
  // a phone, where there is no list.
  useEffect(() => {
    const root = sectionRef.current;
    if (hidden || !root) return;
    return registerTerminalControls({
      root,
      focus: () => {
        const target =
          root.querySelector<HTMLElement>('.q-ttab-row.sel [role="tab"]') ??
          root.querySelector<HTMLElement>("[data-term-new]");
        if (!target) return false;
        target.focus();
        // True only when focus really moved there.
        return document.activeElement === target;
      },
    });
  }, [hidden]);

  // A daemon that was offline when the panel opened is asked again once the
  // connection comes back (only on that transition, so an older daemon that
  // refuses the request is not asked in a loop).
  const wasOnline = useRef(online);
  useEffect(() => {
    if (online && !wasOnline.current) refreshShells();
    wasOnline.current = online;
  }, [online, refreshShells]);

  /** Opens a tab in `shell`, or in the host default when it is `null`. */
  const addTab = (shell: TerminalShell | null = null) => {
    nextKey.current += 1;
    const key = `tab-${nextKey.current}`;
    const tab: Tab =
      shell && !shell.default
        ? { ...NEW_TAB, key, name: shell.name, shell: { path: shell.path, args: shell.args } }
        : { ...NEW_TAB, key };
    setTabs((current) => [...current, tab]);
    setActiveKey(key);
  };

  const updateTab = (key: string, patch: Partial<Tab>) =>
    setTabs((current) => current.map((tab) => (tab.key === key ? { ...tab, ...patch } : tab)));

  /**
   * The shell list, default first; just a generic "Default shell" until the
   * daemon answers (it carries no "Default" hint, which would repeat it).
   */
  const shellItems = (
    <>
      <MenuItem
        onSelect={() => addTab(null)}
        trailing={defaultShell ? <span>{t("terminal.defaultHint")}</span> : undefined}
      >
        {defaultShell?.name ?? t("terminal.defaultShell")}
      </MenuItem>
      {others.map((shell) => (
        <MenuItem key={shell.id} onSelect={() => addTab(shell)}>
          {shell.name}
        </MenuItem>
      ))}
    </>
  );

  const closeTab = ({ key, terminal, ended }: Tab) => {
    const controller = controllers.current.get(key);
    if (!ended) {
      if (controller) controller.close();
      else if (terminal) closeTerminal(client, terminal);
    }
    const index = tabs.findIndex((tab) => tab.key === key);
    const next = tabs.filter((tab) => tab.key !== key);
    if (activeKey === key) {
      const fallback = next[Math.max(0, index - 1)] ?? next[0];
      setActiveKey(fallback?.key ?? "");
    }
    setTabs((current) => current.filter((tab) => tab.key !== key));
    controllers.current.delete(key);
  };

  const target = tabs.find((tab) => tab.key === closing?.key);
  useEffect(() => {
    if (hidden || !target) setClosing(null);
  }, [hidden, target]);

  const activeController = () => controllers.current.get(activeKey);

  const runSearch = (backwards: boolean) => {
    const controller = activeController();
    if (!controller || !query) return;
    if (backwards) controller.findPrevious(query);
    else controller.findNext(query);
  };

  const openFind = () => {
    setSearchOpen(true);
    // Already open: the chord selects what is there, as the thread's find does.
    searchRef.current?.focus();
    searchRef.current?.select();
  };

  const closeFind = () => {
    setSearchOpen(false);
    setFound(null);
    activeController()?.endFind();
    activeController()?.focus();
  };

  /** "+" opens the host default; the chevron lists the other shells. */
  const newControl = (
    <span className="q-term-new">
      <Tip label={t("terminal.new")}>
        <button
          type="button"
          aria-label={t("terminal.new")}
          className="q-ibtn"
          data-term-new=""
          onClick={() => addTab(null)}
        >
          <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </button>
      </Tip>
      <Menu
        onOpenChange={(open) => {
          if (open) refreshShells();
        }}
      >
        <Tip label={t("terminal.chooseShell")}>
          <MenuTrigger className="q-ibtn q-term-new-more" aria-label={t("terminal.chooseShell")}>
            <ChevronDownIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
          </MenuTrigger>
        </Tip>
        <MenuContent align="end" className="w-56">
          {shellItems}
        </MenuContent>
      </Menu>
    </span>
  );

  // The body keeps the same place in the tree on a phone and on a desktop,
  // so crossing the breakpoint never remounts (and reopens) a session. On a
  // desktop the terminal list sits between the header and the body in the
  // DOM, so Tab reaches "+", the chooser and the list before xterm (which
  // keeps Tab for itself); CSS still draws the list as a column at the end.
  return (
    <section
      ref={sectionRef}
      aria-label={t("threadShell:terminal.panel")}
      className={cn("q-term", hidden && "hidden")}
    >
      <div className={cn("q-term-main", !isPhone && "with-side")}>
        {isPhone ? (
          <>
            <div className="q-ph-nav">
              <button
                type="button"
                className="navbtn"
                aria-label={t("threadShell:terminal.back")}
                onClick={onClose}
              >
                <ChevronLeftIcon className="q-icon s22 -ms-1" strokeWidth={1.5} aria-hidden />
                {t("threadShell:terminal.thread")}
              </button>
              <span className="ttl">{t("terminal.title")}</span>
              {/* With other shells, "+" lists them; with only the default it
                  opens it directly and asks for the list again, so a shell
                  installed since shows a menu on the next press. */}
              {others.length > 0 ? (
                <Menu
                  onOpenChange={(open) => {
                    if (open) refreshShells();
                  }}
                >
                  <MenuTrigger
                    className="navbtn"
                    aria-label={t("terminal.chooseShell")}
                    data-term-new=""
                  >
                    <PlusIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
                  </MenuTrigger>
                  <MenuContent align="end" className="w-56">
                    {shellItems}
                  </MenuContent>
                </Menu>
              ) : (
                <button
                  type="button"
                  className="navbtn"
                  aria-label={t("terminal.new")}
                  data-term-new=""
                  onClick={() => {
                    addTab(null);
                    refreshShells();
                  }}
                >
                  <PlusIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
                </button>
              )}
            </div>
            <div className="q-ph-term-meta">
              <EntityAvatar seed={machineSeed(host)} kind="machine" label={hostName} size={14} />
              <span>{hostName}</span>
              <span className="q-sep">·</span>
              <span className="q-mono">{shortPath(cwd)}</span>
              <span className="grow" />
              <span className="q-num">
                {dimensions.cols || "—"} × {dimensions.rows || "—"}
              </span>
            </div>
          </>
        ) : (
          <div className="q-term-head">
            <span className="q-term-meta q-faint q-mono">
              {shortPath(cwd)} ·{" "}
              <span className="q-num">
                {dimensions.cols || "—"} × {dimensions.rows || "—"}
              </span>
            </span>
            {!activeFailure ? (
              <span
                className={cn("q-health", online ? "q-ok" : "q-danger")}
                title={online ? t("terminal.connected") : t("terminal.disconnected")}
                style={{ flex: "none", fontSize: 12 }}
              >
                <span className={cn("q-dot", online ? "on" : "off")} aria-hidden />
                {online ? t("terminal.live") : t("terminal.offline")}
              </span>
            ) : null}
            <span className="grow" />
            {/* While xterm (which keeps Tab) has focus: how to get to the
                list. The phone's note row under the output is hidden on
                desktops; screen readers get this from xterm's input. */}
            {outputFocused ? (
              <span className="q-term-hint q-faint" aria-hidden>
                {controlsBinding ? (
                  <Trans
                    t={t}
                    i18nKey="terminal.reachControls"
                    components={{ kbd: <Kbd>{chordText(controlsBinding)}</Kbd> }}
                  />
                ) : (
                  focusControlsHint().text
                )}
              </span>
            ) : null}

            {searchOpen ? (
              <input
                ref={searchRef}
                value={query}
                onChange={(event) => {
                  setQuery(event.target.value);
                  activeController()?.findNext(event.target.value, true);
                }}
                onKeyDown={(event) => {
                  if (event.key === "Enter") {
                    event.preventDefault();
                    runSearch(event.shiftKey);
                  } else if (event.key === "Escape") {
                    event.preventDefault();
                    closeFind();
                  }
                }}
                placeholder={t("terminal.find")}
                aria-label={t("terminal.find")}
                className="q-input"
                style={{ width: 144, height: 24, flex: "none" }}
              />
            ) : null}
            {searchOpen ? (
              <span role="status" className="q-num q-faint" style={{ flex: "none", fontSize: 12 }}>
                {!query || !found
                  ? null
                  : found.total === 0
                    ? t("find.none")
                    : t("find.count", {
                        // Past the matches xterm counts, only the total is known.
                        current: found.index < 0 ? "–" : found.index + 1,
                        total: found.total,
                      })}
              </span>
            ) : null}
            <Tip label={t("terminal.find")} keys={chordKeys(findKeys).join(" ")}>
              <button
                type="button"
                aria-label={t("terminal.find")}
                aria-pressed={searchOpen}
                aria-keyshortcuts={ariaKeyShortcut(findKeys)}
                className={cn("q-ibtn", searchOpen && "on")}
                onClick={() => (searchOpen ? closeFind() : openFind())}
              >
                <SearchIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              </button>
            </Tip>
            <Tip label={t("terminal.closePanel")} command="terminal.toggle">
              <button
                type="button"
                aria-label={t("terminal.closePanel")}
                className="q-ibtn"
                onClick={onClose}
              >
                <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              </button>
            </Tip>
          </div>
        )}

        {isPhone ? null : (
          <div className="q-term-side">
            <div className="q-term-side-head">{newControl}</div>
            <Tabs
              orientation="vertical"
              className="q-term-list"
              value={activeKey}
              onValueChange={(value) => {
                if (value) setActiveKey(value);
              }}
            >
              <TabsList
                variant="bare"
                aria-label={t("terminal.tabs")}
                aria-keyshortcuts={controlsBinding ? ariaKeyShortcut(controlsBinding) : undefined}
                aria-description={
                  controlsBinding
                    ? t("terminal.controlsHint", { shortcut: chordText(controlsBinding) })
                    : undefined
                }
                className="q-ttabs-v"
              >
                {tabs.map((tab) => {
                  const label = labelOf(tab);
                  const tabTip = t("terminal.tabTip", {
                    title: tab.osc ?? (label || t("terminal.title")),
                    host: hostName,
                  });
                  return (
                    <div
                      key={tab.key}
                      ref={(row) => {
                        if (row) rows.current.set(tab.key, row);
                        else rows.current.delete(tab.key);
                      }}
                      className={cn("q-ttab-wrap q-ttab-row", tab.key === activeKey && "sel")}
                    >
                      <Tip
                        lazy
                        label={tabTip}
                        command={tab.key === activeKey ? "terminal.focusControls" : undefined}
                      >
                        <TabsTab
                          value={tab.key}
                          className="q-ttab-v"
                          aria-description={
                            tab.failure === "closed"
                              ? t("terminal.closedAway")
                              : tab.failure
                                ? t("terminal.failed")
                                : undefined
                          }
                        >
                          {tab.failure ? (
                            <CircleAlertIcon
                              className="q-icon s14 q-danger"
                              strokeWidth={1.5}
                              aria-hidden
                            />
                          ) : (
                            <TerminalIcon
                              className="q-icon s14 q-faint"
                              strokeWidth={1.5}
                              aria-hidden
                            />
                          )}
                          <span className="q-ttab-label">{label || "…"}</span>
                        </TabsTab>
                      </Tip>
                      <button
                        type="button"
                        aria-label={t("terminal.close", { name: label || t("terminal.title") })}
                        className="q-ttab-x"
                        onClick={() => {
                          if (tab.ended) closeTab(tab);
                          else setClosing(tab);
                        }}
                      >
                        <XIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
                      </button>
                    </div>
                  );
                })}
              </TabsList>
            </Tabs>
          </div>
        )}

        {tabs.length === 0 && !listed ? (
          <div className="q-term-out" style={{ position: "relative", flex: 1, minHeight: 0 }}>
            {online ? (
              <TerminalOpening />
            ) : (
              <TerminalOffline onReconnect={() => client.reconnectNow()} />
            )}
          </div>
        ) : tabs.length === 0 ? (
          <div
            className="q-term-out"
            style={{
              display: "flex",
              flex: 1,
              minHeight: 0,
              flexDirection: "column",
              alignItems: "center",
              justifyContent: "center",
              gap: 8,
              textAlign: "center",
              padding: "0 24px",
            }}
          >
            <TerminalIcon className="q-icon s20 q-faint" strokeWidth={1.5} aria-hidden />
            <p style={{ margin: 0, fontWeight: 500 }}>{t("terminal.noneOpen")}</p>
            <p className="q-faint" style={{ margin: 0, maxWidth: "48ch", fontSize: 12 }}>
              <Trans
                t={t}
                i18nKey="terminal.startIn"
                values={{ cwd, host: hostName }}
                components={{ path: <span className="q-mono" /> }}
              />
            </p>
            <button type="button" className="q-btn secondary" onClick={() => addTab(null)}>
              <PlusIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
              {t("terminal.new")}
            </button>
          </div>
        ) : (
          <div
            ref={outputRef}
            className="q-term-out"
            style={{
              position: "relative",
              display: "flex",
              flex: 1,
              minHeight: 0,
              flexDirection: "column",
            }}
          >
            {tabs.map((tab) => {
              const active = tab.key === activeKey;
              if (tab.unseen && !active) return null;
              return (
                <div
                  key={tab.key}
                  style={{
                    minHeight: 0,
                    flex: 1,
                    display: active ? "flex" : "none",
                    flexDirection: "column",
                  }}
                >
                  <TerminalView
                    client={client}
                    threadId={threadId}
                    host={host}
                    cwd={cwd}
                    shell={tab.shell}
                    attachTo={(tab.attach && tab.terminal) || null}
                    name={labelOf(tab)}
                    active={active && !hidden}
                    onDimensions={(next) => {
                      if (active) setDimensions(next);
                    }}
                    onShell={(spawned) => updateTab(tab.key, { spawned })}
                    onPhase={(phase) =>
                      updateTab(tab.key, {
                        ended:
                          phase === "exited" ||
                          phase === "closed" ||
                          ((phase === "error" || phase === "offline") && !tab.terminal),
                        failure: phase === "error" || phase === "closed" ? phase : null,
                      })
                    }
                    onTitle={(osc) => updateTab(tab.key, { osc })}
                    onTerminal={(terminal) => {
                      updateTab(tab.key, { terminal, ended: false });
                      // Remember the first id if the question preceded the open reply.
                      setClosing((asked) =>
                        asked?.key === tab.key && !asked.terminal ? { ...asked, terminal } : asked,
                      );
                    }}
                    onFind={isPhone ? undefined : openFind}
                    onFindResults={(results) => {
                      if (active) setFound(results);
                    }}
                    onController={(controller) => {
                      if (controller) controllers.current.set(tab.key, controller);
                      else controllers.current.delete(tab.key);
                    }}
                  />
                </div>
              );
            })}
          </div>
        )}
      </div>
      <ConfirmDialog
        open={!!target && !hidden}
        about={closing?.key ?? ""}
        title={t("terminal.endTitle", { name: (target && labelOf(target)) || t("terminal.title") })}
        description={t("terminal.endHint")}
        confirmLabel={t("terminal.end")}
        onOpenChange={(open) => {
          if (!open) setClosing(null);
        }}
        onConfirm={() => {
          if (
            !closing ||
            !target ||
            hidden ||
            (closing.terminal && closing.terminal !== target.terminal)
          ) {
            pushToast({ title: t("terminal.endChanged") });
            return;
          }
          closeTab(target);
        }}
      />
    </section>
  );
}
