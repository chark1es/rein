/**
 * The right panel's Browser tab (ADR-148): tabs, an address bar, back,
 * forward and reload, viewport presets, the element picker and drawing on a
 * screenshot, and the hand-over of an agent's tab.
 *
 * The page itself is not in this DOM: it is the desktop shell's own webview,
 * placed over `.q-bw-page` (`controller.setStage`). It hides while one of
 * rein's dialogs or menus is open, since a native page would draw on top.
 * Demo mode draws its demo page into that same box instead.
 */

import {
  ArrowLeftIcon,
  ArrowRightIcon,
  BotIcon,
  CrosshairIcon,
  MonitorIcon,
  PencilLineIcon,
  PlusIcon,
  RotateCwIcon,
  SearchIcon,
  SmartphoneIcon,
  SquareIcon,
  TabletIcon,
  XIcon,
} from "lucide-react";
import {
  type FormEvent,
  type KeyboardEvent,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";

import {
  Menu,
  MenuContent,
  MenuGroupLabel,
  MenuRadioGroup,
  MenuRadioItem,
  MenuTrigger,
} from "@/components/ui/menu";
import { Tip } from "@/components/ui/tooltip";
import { BLOCKED } from "@/features/servers/ServersList";
import { useFrontClient, useThreadServers } from "@/features/servers/serversStore";
import type { ThreadSummary } from "@/gen";
import { useRootFlag } from "@/hooks/use-root-flag";
import { onLocalLink, takeLocalLink } from "@/lib/browserLinks";
import { harnessLabel } from "@/lib/entities";
import { chordKeys } from "@/lib/keybindings";
import { isImeKey } from "@/lib/softwareKeyboard";
import { setPanelTab, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { hostLabel, loopbackPort } from "./address";
import { startAgentHost } from "./agentHost";
import { type PaneKey, useBrowserKeys } from "./browserKeys";
import {
  annotatePage,
  attachPicked,
  browserBridge,
  ComputerChanged,
  closeTab,
  dismissDownload,
  goBack,
  goForward,
  navigateTab,
  openTab,
  pickElement,
  releaseControl,
  reloadTab,
  selectTab,
  setLockLabel,
  setStage,
  setViewport,
  showDownload,
  takeControl,
} from "./controller";
import { DialogLine } from "./DialogLine";
import { attachDemoHost, demoDocument, demoTabUrl, onDemoPages, shadowParts } from "./demoBridge";
import { PageFindBar, type PageFindHandle } from "./PageFindBar";
import { ServerBrowserPane } from "./ServerBrowserPane";
import { useServerBrowser } from "./serverBrowser";
import { activeTab, type BrowserTab, type TabProblem, tabsOf, useTabsState } from "./tabs";
import { type Preset, placePage, presetOf, presetSize, VIEWPORTS } from "./viewport";
import "./browser.css";

/** Overlays of rein's own that a native page would otherwise cover. */
const OVERLAYS = '[role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"]';

/** Whether one of rein's dialogs or menus is open (they render outside `#root`). */
function overlayOpen(): boolean {
  for (const node of document.querySelectorAll(OVERLAYS)) {
    if (!node.closest("#root")) return true;
  }
  return false;
}

/**
 * Calls `changed` when one of rein's overlays may have opened or closed: a
 * portal added to or removed from `<body>`, or an overlay's role or open
 * state changing. It does not watch the thread's own DOM, which changes with
 * every streamed token and would force a layout each frame.
 */
export function watchOverlays(body: HTMLElement, changed: () => void): () => void {
  const portals = new MutationObserver(changed);
  portals.observe(body, { childList: true });
  const states = new MutationObserver(changed);
  states.observe(body, {
    subtree: true,
    attributes: true,
    attributeFilter: ["role", "data-open", "data-closed"],
  });
  return () => {
    portals.disconnect();
    states.disconnect();
  };
}

const VIEWPORT_ICONS = {
  fill: SquareIcon,
  phone: SmartphoneIcon,
  tablet: TabletIcon,
  desktop: MonitorIcon,
} as const;

type Support = "loading" | "native" | "demo" | "linux" | "web";

/** What this app's browser is, and whether it can find text in a page. */
function useSupport(): { support: Support; canFind: boolean } {
  const [support, setSupport] = useState<Support>("loading");
  const [canFind, setCanFind] = useState(false);
  useEffect(() => {
    const bridge = browserBridge();
    if (!bridge) {
      setSupport("web");
      return;
    }
    if (bridge.kind === "demo") {
      setSupport("demo");
      return;
    }
    let live = true;
    void bridge.capabilities().then((caps) => {
      if (!live) return;
      setSupport(caps.supported ? "native" : "linux");
      setCanFind(caps.find === true);
    });
    return () => {
      live = false;
    };
  }, []);
  return { support, canFind };
}

/** Reports where the page box is, so the shell can place the page over it. */
function useStage(threadId: string, box: HTMLElement | null, enabled: boolean): void {
  useLayoutEffect(() => {
    if (!enabled || !box) {
      setStage(null);
      return;
    }
    let frame = 0;
    const measure = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        const rect = box.getBoundingClientRect();
        if (rect.width < 2 || rect.height < 2) {
          setStage(null);
          return;
        }
        setStage({
          threadId,
          rect: { x: rect.left, y: rect.top, width: rect.width, height: rect.height },
          covered: overlayOpen(),
        });
      });
    };
    measure();
    // A plain observer: the native page is placed by the shell, a message later in
    // any case, and the overlays below are waited for with the same frame.
    const resize = new ResizeObserver(measure);
    resize.observe(box);
    // A notice card showing, growing or going away resizes its float; the
    // page is placed again around it (`noticeOverPage`).
    for (const float of document.querySelectorAll(".q-notice-float")) resize.observe(float);
    const stopOverlays = watchOverlays(document.body, measure);
    window.addEventListener("resize", measure);
    return () => {
      cancelAnimationFrame(frame);
      resize.disconnect();
      stopOverlays();
      window.removeEventListener("resize", measure);
      setStage(null);
    };
  }, [threadId, box, enabled]);
}

function problemWords(
  t: ReturnType<typeof useTranslation<["browser", "preview"]>>["t"],
  problem: TabProblem,
  computer: string,
): { title: string; body: string } {
  switch (problem.kind) {
    case "refused":
      return {
        title: t(`browser:problem.${problem.reason}.title`),
        body: t(`browser:problem.${problem.reason}.body`, { computer }),
      };
    case "unreachable": {
      const title = t("browser:problem.unreachable.title", { port: problem.port });
      if (
        problem.reason === "notListed" ||
        problem.reason === "noList" ||
        problem.reason === "https" ||
        problem.reason === "computerGone"
      ) {
        return {
          title,
          body: t(`browser:problem.unreachable.${problem.reason}`, {
            port: problem.port,
            computer,
          }),
        };
      }
      return { title, body: t(`preview:${BLOCKED[problem.reason]}`) };
    }
    case "form":
      return {
        title: t("browser:problem.form.title", { port: problem.port }),
        body: t("browser:problem.form.body", { port: problem.port }),
      };
    case "failed":
      return { title: t("browser:problem.failed.title"), body: problem.message };
  }
}

/** A demo tab's page, drawn into the page box (demo mode only). */
function DemoPage({ tab }: { tab: BrowserTab }) {
  const host = useRef<HTMLDivElement | null>(null);
  const [, setRevision] = useState(0);
  const [room, setRoom] = useState<{ width: number; height: number } | null>(null);
  useEffect(() => onDemoPages(() => setRevision((value) => value + 1)), []);
  // The page box's size, for the viewport preset (the shell does this natively).
  useLayoutEffect(() => {
    const parent = host.current?.parentElement;
    if (!parent) return;
    const measure = () => setRoom({ width: parent.clientWidth, height: parent.clientHeight });
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(parent);
    return () => observer.disconnect();
  }, []);
  const place = room ? placePage({ x: 0, y: 0, ...room }, tab.viewport) : null;
  const url = demoTabUrl(tab.id);
  useLayoutEffect(() => {
    const element = host.current;
    if (!element || !url) return;
    const root = element.shadowRoot ?? element.attachShadow({ mode: "open" });
    const parts = shadowParts(demoDocument(url));
    root.innerHTML = `<style>${parts.css}\n.page{min-height:100%}</style><div class="page">${parts.body}</div>`;
    element.setAttribute("data-url", url);
    element.setAttribute("data-title", parts.title);
    attachDemoHost(tab.id, element, root);
    return () => attachDemoHost(tab.id, null, null);
  }, [tab.id, url]);
  return (
    <div
      ref={host}
      className="q-bw-demo"
      style={
        place && tab.viewport !== "fill"
          ? {
              left: place.x,
              width: place.width / place.zoom,
              height: place.height / place.zoom,
              zoom: place.zoom,
            }
          : undefined
      }
    />
  );
}

export function BrowserPane({ thread }: { thread: ThreadSummary }) {
  const { t } = useTranslation(["browser", "preview", "common"]);
  const { support, canFind } = useSupport();
  const state = useTabsState();
  const tabs = useMemo(() => tabsOf(state, thread.thread_id), [state, thread.thread_id]);
  const tab = useMemo(() => activeTab(state, thread.thread_id), [state, thread.thread_id]);
  const computer = useApp((app) => app.hosts[thread.host]?.name ?? thread.host);
  const sameComputer = useFrontClient().sameComputer;
  const harness = harnessLabel(thread.harness);
  const [root, setRoot] = useState<HTMLElement | null>(null);
  const [box, setBox] = useState<HTMLElement | null>(null);
  const [address, setAddress] = useState("");
  const [editing, setEditing] = useState(false);
  const [addressError, setAddressError] = useState<string | null>(null);
  const [picking, setPicking] = useState<AbortController | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  // "New tab": the empty page shows until the address bar opens one.
  const [blank, setBlank] = useState(false);
  const addressRef = useRef<HTMLInputElement | null>(null);
  // The browser on the thread's computer (ADR-283): what this app shows where
  // it has none of its own, and on request where it has.
  const server = useServerBrowser();
  const serverReady = server.view?.state === "ready" ? server.view : null;
  const [onServer, setOnServer] = useState(false);
  const elsewhere = onServer && !!serverReady;
  // The tab whose page is being searched (ADR-271).
  const [findIn, setFindIn] = useState<string | null>(null);
  const findRef = useRef<PageFindHandle | null>(null);
  const usable = (support === "native" || support === "demo") && !elsewhere;
  const showingTab = blank ? null : tab;
  const blocking =
    !!showingTab?.problem && (!showingTab.live || showingTab.problem.kind === "unreachable");
  useStage(thread.thread_id, box, support === "native" && !elsewhere && !!showingTab && !blocking);
  const servers = useThreadServers(usable && !showingTab ? thread.thread_id : null);

  // A localhost link clicked in the thread opens here (ADR-148).
  useEffect(() => {
    if (!usable) return;
    const take = () => {
      const url = takeLocalLink(thread.thread_id);
      if (!url) return;
      setBlank(false);
      openTab(thread.thread_id, url);
    };
    take();
    return onLocalLink(take);
  }, [usable, thread.thread_id]);

  // Agents may use this app's tabs once the browser is open (ADR-148).
  useEffect(() => {
    if (support === "native") startAgentHost();
  }, [support]);

  useEffect(() => {
    setLockLabel(harness ? t("browser:agent.lock", { harness }) : t("browser:agent.lockUnnamed"));
  }, [harness, t]);

  // The bar follows the page unless the person is typing in it.
  const shownUrl = showingTab?.url ?? "";
  useEffect(() => {
    if (!editing) setAddress(shownUrl === "about:blank" ? "" : shownUrl);
  }, [shownUrl, editing]);

  // A pick in progress ends with its tab (or the pane).
  const tabId = showingTab?.id ?? null;
  const pickingRef = useRef<AbortController | null>(null);
  pickingRef.current = picking;
  useEffect(() => {
    if (!tabId) return;
    return () => pickingRef.current?.abort();
  }, [tabId]);

  // A page an agent is using is left alone: a search moves its selection.
  const findable =
    canFind &&
    !elsewhere &&
    !!showingTab?.live &&
    !blocking &&
    !(showingTab.owner === "agent" && showingTab.control === "agent");
  const finding = findable && findIn === tabId;
  // The bar goes with its page: it never opens again by itself.
  // biome-ignore lint/correctness/useExhaustiveDependencies: closes when either changes
  useEffect(() => () => setFindIn(null), [tabId, findable]);

  // The new-device card sits under the tab strip and status lines below
  // (`.q-bw-line`) while the panel is maximized: attributes, not a :has()
  // over the pane that holds the stream (streamRestyle.sweep.test.ts).
  const drawn = support !== "loading" && support !== "linux" && support !== "web" && !elsewhere;
  const download = showingTab?.download ?? null;
  const lines =
    (download ? 1 : 0) +
    (addressError ? 1 : 0) +
    (picking || showingTab?.owner === "agent" || notice ? 1 : 0) +
    (showingTab?.dialog ? 1 : 0) +
    (showingTab?.problem && !blocking ? 1 : 0) +
    (finding ? 1 : 0);
  useRootFlag("bw-tabs", drawn && tabs.length > 0);
  useRootFlag("bw-line", drawn && lines > 0);
  useRootFlag("bw-lines", drawn && lines > 1);

  const newTab = () => {
    setBlank(true);
    setAddress("");
    setAddressError(null);
    queueMicrotask(() => addressRef.current?.focus());
  };

  const openFind = () => {
    if (finding) findRef.current?.focus();
    else if (findable) setFindIn(tabId);
  };
  const closeFind = () => {
    setFindIn(null);
    // As in any browser, the page gets the keyboard back.
    if (tabId) {
      void browserBridge()
        ?.focus(tabId)
        .catch(() => undefined);
    }
  };

  const onPaneKey = (key: PaneKey) => {
    if (key === "newTab") newTab();
    else if (key === "find") openFind();
    else if (key === "findNext") findRef.current?.step(false);
    else if (key === "findPrevious") findRef.current?.step(true);
    else if (key === "address") addressRef.current?.focus();
    else if (showingTab && key === "reload") void reloadTab(showingTab.id);
    else if (showingTab && key === "closeTab") closeTab(showingTab.id);
  };
  useBrowserKeys(
    support === "native" && !elsewhere,
    root,
    onPaneKey,
    finding ? "open" : findable ? "ready" : "off",
  );

  if (support === "loading") return <div className="q-bw" />;
  const own = support === "native" || support === "demo";
  if (serverReady && (elsewhere || !own)) {
    return (
      <ServerBrowserPane
        key={thread.thread_id}
        thread={thread}
        computer={computer}
        view={serverReady}
        browser={server}
        onLeave={own ? () => setOnServer(false) : undefined}
      />
    );
  }
  if (support === "linux" || support === "web") {
    const linux = support === "linux";
    return (
      <div className="q-bw">
        <div className="q-sub-empty q-bw-state" role="status">
          <p className="q-bw-state-t">
            {linux ? t("browser:unsupported.linuxTitle") : t("browser:unsupported.webTitle")}
          </p>
          <p>{linux ? t("browser:unsupported.linuxBody") : t("browser:unsupported.webBody")}</p>
          {server.view?.state === "off" ? <p>{t("browser:server.offer")}</p> : null}
          {server.view?.state === "missing" ? <p>{t("browser:server.settings.missing")}</p> : null}
          <button type="button" className="q-btn secondary" onClick={() => setPanelTab("preview")}>
            {t("browser:unsupported.openPreview")}
          </button>
        </div>
      </div>
    );
  }

  const submit = (event: FormEvent) => {
    event.preventDefault();
    setAddressError(null);
    const typed = address.trim();
    if (!typed) return;
    const result = showingTab
      ? navigateTab(showingTab.id, typed)
        ? { ok: true as const }
        : { ok: false as const, reason: "address" as const }
      : openTab(thread.thread_id, typed);
    if (!result.ok) {
      const scheme = /^[a-z][a-z0-9+.-]*:(?!\d)/i.test(typed) && !/^https?:/i.test(typed);
      setAddressError(
        result.reason === "full"
          ? t("browser:addressError.full")
          : scheme
            ? t("browser:addressError.scheme")
            : t("browser:addressError.notAddress"),
      );
      return;
    }
    setBlank(false);
    setEditing(false);
    addressRef.current?.blur();
  };

  const onAddressKey = (event: KeyboardEvent<HTMLInputElement>) => {
    if (isImeKey(event)) {
      // The Enter that confirms a word would send the form in WebKit.
      if (event.key === "Enter") event.preventDefault();
      return;
    }
    if (event.key === "Escape") {
      setEditing(false);
      setAddressError(null);
      setAddress(shownUrl);
      event.currentTarget.blur();
    }
  };

  const startPick = async () => {
    const tab = showingTab;
    if (!tab) return;
    if (picking) {
      picking.abort();
      setPicking(null);
      return;
    }
    const controller = new AbortController();
    setPicking(controller);
    setNotice(null);
    try {
      const element = await pickElement(tab.id, controller.signal);
      if (element) {
        await attachPicked(tab.id, element);
        setNotice(t("browser:pick.added"));
      }
    } catch (caught) {
      setNotice(
        caught instanceof ComputerChanged ? t("browser:computerChanged") : t("browser:pick.failed"),
      );
    } finally {
      setPicking((current) => (current === controller ? null : current));
    }
  };

  const annotate = async () => {
    const tab = showingTab;
    if (!tab) return;
    setNotice(null);
    try {
      await annotatePage(tab.id);
    } catch (caught) {
      setNotice(
        caught instanceof ComputerChanged
          ? t("browser:computerChanged")
          : t("browser:annotate.failed"),
      );
    }
  };

  const tabLabel = (item: BrowserTab) => item.title || hostLabel(item.url) || t("browser:untitled");
  const agentTab = showingTab?.owner === "agent";
  const controlBlocked = agentTab && showingTab?.control === "agent";
  const viewport = showingTab?.viewport ?? "fill";
  // A size an agent asked for is no preset: it goes by its measure.
  const preset = presetOf(viewport);
  const ViewportIcon = VIEWPORT_ICONS[preset ?? "fill"];
  const presetName = (value: Preset) => t(`browser:viewport.${value}`);
  const viewportName = preset
    ? presetName(preset)
    : t("browser:viewport.size", presetSize(viewport) ?? { width: 0, height: 0 });
  const problem = showingTab?.problem ?? null;
  const problemText = problem ? problemWords(t, problem, computer) : null;
  const findBridge = finding ? browserBridge() : null;

  return (
    <div className="q-bw" ref={setRoot}>
      {serverReady ? (
        <div className="q-bw-line" role="note">
          <span className="grow">{t("browser:server.also", { computer })}</span>
          <button type="button" className="q-btn ghost" onClick={() => setOnServer(true)}>
            {t("browser:server.show")}
          </button>
        </div>
      ) : null}
      {tabs.length > 0 ? (
        <div className="q-bw-tabs" role="tablist" aria-label={t("browser:tabs")}>
          {tabs.map((item) => {
            const selected = !blank && item.id === tab?.id;
            return (
              <div key={item.id} className={cn("q-bw-tab", selected && "on")}>
                <Tip lazy side="top" label={item.url}>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={selected}
                    className="q-bw-tab-b"
                    onClick={() => {
                      setBlank(false);
                      setEditing(false);
                      setAddressError(null);
                      selectTab(item.id);
                    }}
                  >
                    {item.owner === "agent" ? (
                      <BotIcon
                        className="q-icon s12 q-faint"
                        strokeWidth={1.5}
                        aria-label={t("browser:agentTab")}
                      />
                    ) : null}
                    <span className="q-bw-tab-t">{tabLabel(item)}</span>
                  </button>
                </Tip>
                <button
                  type="button"
                  className="q-bw-tab-x"
                  aria-label={t("browser:closeTab", { title: tabLabel(item) })}
                  onClick={() => closeTab(item.id)}
                >
                  <XIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
                </button>
              </div>
            );
          })}
          <Tip label={t("browser:newTab")}>
            <button
              type="button"
              className="q-ibtn q-bw-new"
              aria-label={t("browser:newTab")}
              onClick={newTab}
            >
              <PlusIcon className="q-icon" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
        </div>
      ) : null}

      <div className="q-rp-bar q-bw-bar">
        <Tip label={t("browser:back")}>
          <button
            type="button"
            className="q-ibtn"
            aria-label={t("browser:back")}
            disabled={!showingTab?.live}
            onClick={() => showingTab && void goBack(showingTab.id)}
          >
            <ArrowLeftIcon className="q-icon" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
        <Tip label={t("browser:forward")}>
          <button
            type="button"
            className="q-ibtn"
            aria-label={t("browser:forward")}
            disabled={!showingTab?.live}
            onClick={() => showingTab && void goForward(showingTab.id)}
          >
            <ArrowRightIcon className="q-icon" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
        <Tip label={t("browser:reload")}>
          <button
            type="button"
            className="q-ibtn"
            aria-label={t("browser:reload")}
            disabled={!showingTab}
            onClick={() => showingTab && void reloadTab(showingTab.id)}
          >
            <RotateCwIcon
              className={cn("q-icon", showingTab?.loading && "q-bw-loading")}
              strokeWidth={1.5}
              aria-hidden
            />
          </button>
        </Tip>
        <form className="q-bw-addr" onSubmit={submit}>
          <input
            ref={addressRef}
            className={cn("q-bw-addr-in q-mono", addressError && "bad")}
            aria-label={t("browser:address")}
            aria-invalid={addressError ? true : undefined}
            aria-describedby={addressError ? "q-bw-addr-err" : undefined}
            placeholder={t("browser:addressPlaceholder")}
            spellCheck={false}
            autoCapitalize="off"
            autoCorrect="off"
            value={address}
            onFocus={(event) => {
              setEditing(true);
              event.currentTarget.select();
            }}
            onBlur={() => setEditing(false)}
            onKeyDown={onAddressKey}
            onChange={(event) => {
              setAddress(event.target.value);
              setAddressError(null);
            }}
          />
        </form>
        <Menu>
          <Tip label={t("browser:viewport.label", { name: viewportName })}>
            <MenuTrigger
              className="q-ibtn"
              aria-label={t("browser:viewport.label", { name: viewportName })}
              disabled={!showingTab}
            >
              <ViewportIcon className="q-icon" strokeWidth={1.5} aria-hidden />
            </MenuTrigger>
          </Tip>
          <MenuContent align="end" className="w-52">
            <MenuRadioGroup
              value={preset ?? ""}
              onValueChange={(value: string) => {
                if (showingTab && (VIEWPORTS as readonly string[]).includes(value)) {
                  setViewport(showingTab.id, value as Preset);
                }
              }}
            >
              <MenuGroupLabel>{t("browser:viewport.title")}</MenuGroupLabel>
              {VIEWPORTS.map((value) => {
                const size = presetSize(value);
                return (
                  <MenuRadioItem key={value} value={value} closeOnSelect>
                    <span className="q-bw-vp">
                      <span>{presetName(value)}</span>
                      {size ? (
                        <span className="q-bw-vp-s">{t("browser:viewport.size", size)}</span>
                      ) : null}
                    </span>
                  </MenuRadioItem>
                );
              })}
            </MenuRadioGroup>
          </MenuContent>
        </Menu>
        {canFind ? (
          <Tip label={t("browser:find")} keys={chordKeys("mod+f").join(" ")}>
            <button
              type="button"
              className={cn("q-ibtn", finding && "on")}
              aria-label={t("browser:find")}
              aria-pressed={finding}
              disabled={!findable}
              onClick={finding ? closeFind : openFind}
            >
              <SearchIcon className="q-icon" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
        ) : null}
        <Tip label={t("browser:pick.start")}>
          <button
            type="button"
            className={cn("q-ibtn", picking && "on")}
            aria-label={t("browser:pick.start")}
            aria-pressed={!!picking}
            disabled={!showingTab?.live || blocking || controlBlocked}
            onClick={() => void startPick()}
          >
            <CrosshairIcon className="q-icon" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
        <Tip label={t("browser:annotate.start")}>
          <button
            type="button"
            className="q-ibtn"
            aria-label={t("browser:annotate.start")}
            disabled={!showingTab?.live || blocking || !!picking}
            onClick={() => void annotate()}
          >
            <PencilLineIcon className="q-icon" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
      </div>

      {findBridge && tabId ? (
        <PageFindBar
          key={tabId}
          bridge={findBridge}
          tabId={tabId}
          handle={findRef}
          onClose={closeFind}
        />
      ) : null}
      {addressError ? (
        <p id="q-bw-addr-err" className="q-bw-line bad" role="alert">
          {addressError}
        </p>
      ) : null}
      {picking ? (
        <div className="q-bw-line" role="status">
          <span className="grow">{t("browser:pick.picking")}</span>
          <button type="button" className="q-btn ghost" onClick={() => picking.abort()}>
            {t("browser:pick.cancel")}
          </button>
        </div>
      ) : agentTab && showingTab ? (
        <div className="q-bw-line" role="status">
          <span className="grow">
            {showingTab.control === "agent"
              ? harness
                ? t("browser:agent.using", { harness })
                : t("browser:agent.usingUnnamed")
              : harness
                ? t("browser:agent.yours", { harness })
                : t("browser:agent.yoursUnnamed")}
          </span>
          {showingTab.control === "agent" ? (
            <button
              type="button"
              className="q-btn secondary"
              onClick={() => void takeControl(showingTab.id)}
            >
              {t("browser:agent.take")}
            </button>
          ) : (
            <button
              type="button"
              className="q-btn secondary"
              onClick={() => void releaseControl(showingTab.id)}
            >
              {t("browser:agent.give")}
            </button>
          )}
        </div>
      ) : notice ? (
        <p className="q-bw-line" role="status">
          {notice}
        </p>
      ) : null}
      {showingTab?.dialog ? (
        <DialogLine key={showingTab.dialog.id} tab={showingTab} dialog={showingTab.dialog} />
      ) : null}
      {problemText && !blocking ? (
        <p className="q-bw-line bad" role="alert">
          {problemText.title}. {problemText.body}
        </p>
      ) : null}
      {download && showingTab ? (
        <div className="q-bw-line" role="status">
          <span className="grow">
            {t(`browser:download.${agentTab ? "refusedAgent" : download.state}`, {
              name: download.name,
            })}
          </span>
          {download.id !== null ? (
            <button
              type="button"
              className="q-btn secondary"
              onClick={() => download.id !== null && void showDownload(download.id)}
            >
              {t("browser:download.show")}
            </button>
          ) : null}
          <button
            type="button"
            className="q-ibtn"
            aria-label={t("common:close")}
            onClick={() => dismissDownload(showingTab.id)}
          >
            <XIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
          </button>
        </div>
      ) : null}

      <div className="q-bw-body">
        {!showingTab ? (
          <div className="q-sub-empty q-bw-state">
            <p className="q-bw-state-t">{t("browser:empty.title")}</p>
            <p>
              {sameComputer ? t("browser:empty.bodyLocal") : t("browser:empty.body", { computer })}
            </p>
            {servers?.view && servers.view.servers.length > 0 ? (
              <div className="q-bw-servers">
                <p className="q-bw-servers-h">{t("browser:empty.servers")}</p>
                {servers.view.servers.map((server) => (
                  <button
                    key={server.port}
                    type="button"
                    className="q-btn secondary q-mono"
                    onClick={() => {
                      setBlank(false);
                      openTab(thread.thread_id, `http://localhost:${server.port}/`);
                    }}
                  >
                    localhost:{server.port}
                  </button>
                ))}
              </div>
            ) : null}
          </div>
        ) : blocking && problemText ? (
          <div className="q-sub-empty q-bw-state" role="alert">
            <p className="q-bw-state-t">{problemText.title}</p>
            <p>{problemText.body}</p>
            <button
              type="button"
              className="q-btn secondary"
              onClick={() => void reloadTab(showingTab.id)}
            >
              {t("browser:problem.retry")}
            </button>
          </div>
        ) : (
          <section
            ref={setBox}
            className={cn("q-bw-page", viewport !== "fill" && "preset")}
            aria-label={t("browser:frame", { title: tabLabel(showingTab) })}
            data-port={loopbackPort(showingTab.url) ?? undefined}
          >
            {support === "demo" ? <DemoPage tab={showingTab} /> : null}
          </section>
        )}
      </div>
    </div>
  );
}
