/**
 * One MCP App, inline under the tool call that rendered it (ADR-149).
 *
 * Its own chunk: `McpAppSlot` loads it only for a call that carries an app.
 * The daemon reads the app's document (in parts that fit the transport), the
 * frame runs it sandboxed with the app's declared policy, and the bridge
 * answers its JSON-RPC over a private port bound to that one document
 * (`documentLink.ts`). A tool call that is not read-only, a link and a
 * message to the thread each wait for the person's yes in a bar under the
 * app: the app controls everything inside its frame, so it never decides
 * those by itself. Every request names the thread and the tool call; the
 * computer finds the app's server and document in its own journal.
 *
 * A page the agent showed with `html_render` (ADR-277) runs here too, named by
 * its title: it has no server, so it has no tools and no network.
 */
import "@/styles/mcpApps.css";
import "./strings";
import {
  type ReactNode,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import {
  hasPreviewOrigin,
  MCP_APP_LOADER_PATH,
  preparePreviewFrame,
  previewCapabilities,
  releasePreviewFrame,
} from "@/features/preview/previewFrame";
import type { ToolCall } from "@/gen";
import { usePress } from "@/hooks/use-press";
import { APP_VERSION } from "@/lib/client/client";
import { isHostedWeb } from "@/lib/platform/hosted";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { isPhoneApp } from "@/lib/platform/phoneStart";
import { withBase } from "@/lib/router";
import { resolvedTheme, sendMessage, threadTarget, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

import {
  type AppDocument,
  AppRequestError,
  type AppTarget,
  appToolInfo,
  callAppTool,
  loadAppDocument,
  readAppResource,
} from "./api";
import {
  APP_MAX_HEIGHT,
  type AppBridge,
  type AppHostContext,
  AppRefusal,
  createAppBridge,
  runAppTool,
} from "./bridge";
import { APP_SANDBOX, appAllowAttribute, buildAppDocument, newDocumentProof } from "./document";
import { attachAppDocumentLink } from "./documentLink";
import { appHeight, appHeightAt, rememberAppHeight } from "./heights";
import { pageTitle } from "./page";

type AskRequest =
  | { kind: "tool"; tool: string; title: string | null; args: string }
  | { kind: "link"; host: string }
  | { kind: "message"; text: string };
type Ask = AskRequest & { resolve: (yes: boolean) => void };

type Ready = {
  kind: "ready";
  doc: AppDocument;
  srcdoc: string;
  url: string | null;
  proof: string;
};
type FrameState =
  | { kind: "loading" }
  | Ready
  | { kind: "failed"; error: AppRequestError | Error }
  | { kind: "stopped" }
  | { kind: "off" }
  | { kind: "gone" }
  | { kind: "blocked"; device: boolean };

/** How long the approval bar's buttons ignore clicks after it appears. */
export const ASK_ARM_MS = 500;

/** How long the app's scripts may take to start before the frame says so. */
function bootTimeoutMs(bytes: number): number {
  return Math.min(20_000, 4_000 + Math.round(bytes / 2048) * 10);
}

/** A few of rein's colours, under the names MCP Apps use for theming. */
function styleVariables(): Record<string, string> {
  if (typeof window === "undefined") return {};
  const style = getComputedStyle(document.documentElement);
  const read = (name: string) => style.getPropertyValue(name).trim();
  const pairs: [string, string][] = [
    ["--color-background-primary", read("--bg")],
    ["--color-background-secondary", read("--bg-sunk")],
    ["--color-text-primary", read("--fg")],
    ["--color-text-secondary", read("--fg-2")],
    ["--color-border-primary", read("--line")],
    ["--color-accent", read("--accent")],
  ];
  return Object.fromEntries(pairs.filter(([, value]) => value !== ""));
}

/** The exact arguments the person is asked about, all of them. */
export function formatArguments(args: Record<string, unknown>): string {
  return JSON.stringify(args, null, 2);
}

/** How long an app has to say its height before it is shown at the default one. */
const SIZE_WAIT_MS = 1500;

export default function McpAppFrame({
  threadId,
  toolCall,
}: {
  threadId: string;
  toolCall: ToolCall;
}) {
  const { t } = useTranslation(["mcpApps", "common"]);
  // biome-ignore lint/style/noNonNullAssertion: McpAppSlot renders this only for a call with an app
  const app = toolCall.mcp_app!;
  const toolCallId = toolCall.tool_call_id;
  const target = useMemo<AppTarget>(() => ({ threadId, toolCallId }), [threadId, toolCallId]);
  const theme = resolvedTheme(useApp((state) => state.ui.theme));
  const [state, setState] = useState<FrameState>({ kind: "loading" });
  const [height, setHeight] = useState(() => appHeight(threadId, toolCallId));
  // Whether that height is the app's own at this width. Until it is, or for
  // SIZE_WAIT_MS, a placeholder stands over the app: nobody sees it cut off, or
  // drawn once at a guessed height and again at its own.
  const [sized, setSized] = useState(false);
  const [ask, setAsk] = useState<Ask | null>(null);
  const [attempt, setAttempt] = useState(0);
  const frame = useRef<HTMLIFrameElement | null>(null);
  const box = useRef<HTMLDivElement | null>(null);
  const bridge = useRef<AppBridge | null>(null);
  // The load in progress: turning apps off aborts it, so a document that
  // arrives afterwards never mounts (a new load gets a new one).
  const loading = useRef<AbortController | null>(null);
  const live = useRef({
    theme,
    width: 0,
    ask: null as Ask | null,
    tool: null as Record<string, unknown> | null,
    /** Its document is there: the app itself is on screen, or about to be. */
    ready: false,
    /** This document said how tall it is, so a change of width is its to answer. */
    said: false,
  });
  live.current.ready = state.kind === "ready";
  live.current.theme = theme;
  live.current.ask = ask;

  // The app keeps the arguments and result it was rendered with.
  const toolInput = useRef(app.arguments);
  const toolResult = useRef(app.result);

  // Read the document once per app (a re-render must not reload it).
  // biome-ignore lint/correctness/useExhaustiveDependencies: the theme only seeds the first paint
  useEffect(() => {
    const controller = new AbortController();
    loading.current?.abort();
    loading.current = controller;
    const { signal } = controller;
    let prepared: string | null = null;
    live.current.said = false;
    setState({ kind: "loading" });
    void (async () => {
      const capabilities = await previewCapabilities();
      if (capabilities?.platform === "android" && capabilities.documentStartScripts === false) {
        if (!signal.aborted) setState({ kind: "blocked", device: true });
        return;
      }
      if (capabilities?.documentStartScripts === "unknown") {
        if (!signal.aborted) setState({ kind: "blocked", device: false });
        return;
      }
      const doc = await loadAppDocument(target, signal);
      if (signal.aborted) return;
      const proof = newDocumentProof();
      const srcdoc = buildAppDocument(doc.html, doc.csp, live.current.theme, proof);
      const shell = hasPreviewOrigin() ? await preparePreviewFrame(srcdoc, "mcp-app") : null;
      prepared = shell?.url ?? null;
      // Turned off or closed while the document was on its way: never mount.
      if (signal.aborted) {
        void releasePreviewFrame(prepared);
        return;
      }
      setState({ kind: "ready", doc, srcdoc, url: prepared, proof });
    })().catch((error: unknown) => {
      if (signal.aborted) return;
      if (error instanceof AppRequestError && (error.kind === "off" || error.kind === "gone")) {
        setState({ kind: error.kind });
        return;
      }
      setState({
        kind: "failed",
        error: error instanceof Error ? error : new Error(String(error)),
      });
    });
    return () => {
      controller.abort();
      if (loading.current === controller) loading.current = null;
      void releasePreviewFrame(prepared);
    };
  }, [target, attempt]);

  // The owning computer's apps switch reaches this app at once (ADR-149):
  // only that computer's events, so a same-named server elsewhere is not it.
  // The server is matched by its identity, which a rename keeps, so the
  // switch under a server's new name still reaches an app it showed under
  // the old one; an older daemon sends only the name.
  useEffect(() => {
    const client = threadTarget(threadId).client;
    if (!client) return;
    return client.onEvent(({ event }) => {
      if (event.type !== "mcp_apps_changed") return;
      const ours =
        event.server_id && app.server_id
          ? event.server_id === app.server_id
          : event.server === app.server;
      if (!ours) return;
      if (!event.enabled) {
        // Whatever is still on its way for this app is dropped.
        loading.current?.abort();
        setState({ kind: "off" });
      } else {
        setState((current) => (current.kind === "off" ? { kind: "loading" } : current));
        setAttempt((n) => n + 1);
      }
    });
  }, [threadId, app.server, app.server_id]);

  /** Waits for the person's answer in the bar above the app; one at a time. */
  const confirm = useCallback((next: AskRequest): Promise<boolean> => {
    if (live.current.ask) return Promise.reject(new AppRefusal("another request is waiting"));
    return new Promise<boolean>((resolve) => {
      const entry: Ask = {
        ...next,
        resolve: (yes: boolean) => {
          live.current.ask = null;
          setAsk(null);
          resolve(yes);
        },
      };
      live.current.ask = entry;
      setAsk(entry);
    });
  }, []);

  const hostContext = useCallback(
    (): AppHostContext => ({
      theme: live.current.theme,
      styles: { variables: styleVariables() },
      displayMode: "inline",
      availableDisplayModes: ["inline"],
      containerDimensions: { width: live.current.width, maxHeight: APP_MAX_HEIGHT },
      locale: navigator.language,
      timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
      platform: isPhoneApp() ? "mobile" : hasPreviewOrigin() ? "desktop" : "web",
      userAgent: `rein/${APP_VERSION}`,
      deviceCapabilities: {
        touch: window.matchMedia("(pointer: coarse)").matches,
        hover: window.matchMedia("(hover: hover)").matches,
      },
      safeAreaInsets: { top: 0, right: 0, bottom: 0, left: 0 },
      // Only a complete definition: the SDK refuses ui/initialize otherwise.
      ...(live.current.tool ? { toolInfo: { tool: live.current.tool } } : {}),
    }),
    [],
  );

  // The bridge lives as long as one document does, bound to it by a private
  // port. A layout effect, so the frame's first load is never missed.
  useLayoutEffect(() => {
    if (state.kind !== "ready") return;
    const element = frame.current;
    if (!element) return;
    const srcdoc = state.srcdoc;
    live.current.tool = state.doc.tool;
    let stopped = false;
    // Nothing is asked once this document is gone: an answer that arrives
    // after it was turned off or closed never raises an approval.
    const ask = (next: AskRequest) =>
      stopped ? Promise.reject(new AppRefusal("the app has stopped")) : confirm(next);
    const appBridge = createAppBridge({
      post: (message) => link.post(message),
      hostContext,
      hostVersion: APP_VERSION,
      toolInput: toolInput.current,
      toolResult: toolResult.current,
      callTool: (name, args) =>
        runAppTool(
          {
            info: (tool) => appToolInfo(target, tool),
            confirm: (tool, title, input) =>
              ask({ kind: "tool", tool, title, args: formatArguments(input) }),
            live: () => !stopped,
            call: (tool, input) => {
              // The person may have answered after the app went away.
              if (stopped) return Promise.reject(new AppRefusal("the app has stopped"));
              return callAppTool(target, tool, input);
            },
          },
          name,
          args,
        ),
      readResource: async (uri) => {
        const contents = await readAppResource(target, uri);
        if (stopped) throw new AppRefusal("the app has stopped");
        return contents;
      },
      openLink: async (url) => {
        const host = new URL(url).host;
        if (!(await ask({ kind: "link", host })) || stopped) {
          throw new AppRefusal("declined by the person");
        }
        await openExternalUrl(url);
      },
      sendMessage: async (text) => {
        if (!(await ask({ kind: "message", text })) || stopped) {
          throw new AppRefusal("declined by the person");
        }
        const sent = await sendMessage(threadId, text);
        if (sent === "failed") throw new AppRefusal("the message was not sent");
      },
      onSize: (next) => {
        live.current.said = true;
        rememberAppHeight(target.threadId, target.toolCallId, next, live.current.width);
        setHeight(next);
        setSized(true);
      },
    });
    bridge.current = appBridge;
    const halt = () => {
      stopped = true;
      appBridge.teardown("closed");
      live.current.ask?.resolve(false);
    };
    const link = attachAppDocumentLink(element, {
      proof: state.proof,
      loads: !state.url && isHostedWeb() ? 2 : 1,
      timeoutMs: bootTimeoutMs(srcdoc.length),
      deliver: (data) => appBridge.receive(data),
      onReady: () => undefined,
      onLoaderRequest: (source) => {
        // The hosted loader writes the app over itself; nothing ran yet.
        source.postMessage({ type: "rein:preview-document", html: srcdoc }, "*");
      },
      onStop: (reason) => {
        // A page the app navigated to, or wrote, never inherits the bridge.
        halt();
        setState(reason === "navigated" ? { kind: "stopped" } : { kind: "blocked", device: false });
      },
    });
    return () => {
      halt();
      link.dispose();
      bridge.current = null;
    };
  }, [state, threadId, target, hostContext, confirm]);

  /** Lays the place out for `width`, as long as the app has not said its height itself. */
  const placeAt = useCallback(
    (width: number) => {
      live.current.width = width;
      if (live.current.said) return;
      const kept = appHeightAt(threadId, toolCallId, width);
      if (kept !== null) {
        setHeight(kept);
        setSized(true);
      } else if (!live.current.ready) {
        // The height there is belongs to another width. An app already in view stays so.
        setSized(false);
      }
    },
    [threadId, toolCallId],
  );
  // The place's width is known once it is laid out, still before the first paint.
  useLayoutEffect(() => {
    placeAt(Math.round(box.current?.getBoundingClientRect().width ?? 0));
  }, [placeAt]);
  // An app need not say how tall it is.
  const waiting = state.kind === "ready" && !sized;
  useEffect(() => {
    if (!waiting) return;
    const timer = setTimeout(() => setSized(true), SIZE_WAIT_MS);
    return () => clearTimeout(timer);
  }, [waiting]);

  // Theme and width changes reach the app as host-context changes.
  // biome-ignore lint/correctness/useExhaustiveDependencies: a theme change is what the app must hear about
  useEffect(() => {
    bridge.current?.contextChanged();
  }, [theme]);
  useEffect(() => {
    const element = box.current;
    if (!element || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(([entry]) => {
      const width = Math.round(entry?.contentRect.width ?? 0);
      if (width === live.current.width) return;
      placeAt(width);
      bridge.current?.contextChanged();
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, [placeAt]);

  const page = pageTitle(app);
  const title = page === null ? null : page || t("page.untitled");
  // What the person knows it by: a page's title, or an app's server.
  const server = title ?? app.server;
  const loader = useMemo(
    () =>
      state.kind === "ready" && !state.url && isHostedWeb() ? withBase(MCP_APP_LOADER_PATH) : null,
    [state],
  );

  let body: ReactNode;
  if (state.kind === "loading") {
    body = (
      <LoadingState
        label={title === null ? t("mcpApp.loading", { server }) : t("page.loading", { title })}
      >
        <Skeleton shape="block" width="100%" height={height} style={{ borderRadius: 10 }} />
      </LoadingState>
    );
  } else if (state.kind === "failed") {
    const error = state.error;
    const text =
      error instanceof AppRequestError && error.kind === "outdated"
        ? title === null
          ? t("mcpApp.outdated", { server })
          : t("page.outdated", { title })
        : error instanceof AppRequestError && error.kind === "offline"
          ? title === null
            ? t("mcpApp.offline", { server })
            : t("page.offline", { title })
          : title === null
            ? t("mcpApp.failed", { server })
            : t("page.failed", { title });
    body = (
      // Retry goes back through loading: its place stays as tall throughout.
      <div className="q-mcp-app-note" role="alert" style={{ minHeight: height }}>
        <span>{text}</span>
        {error instanceof AppRequestError && error.kind === "refused" ? (
          <span className="q-mcp-app-detail">{error.message}</span>
        ) : null}
        <button type="button" className="q-btn ghost" onClick={() => setAttempt((n) => n + 1)}>
          {t("mcpApp.retry")}
        </button>
      </div>
    );
  } else if (state.kind === "stopped") {
    body = (
      <div className="q-mcp-app-note" style={{ minHeight: height }}>
        <span>
          {title === null ? t("mcpApp.stopped", { server }) : t("page.stopped", { title })}
        </span>
        <button type="button" className="q-btn ghost" onClick={() => setAttempt((n) => n + 1)}>
          {title === null ? t("mcpApp.show") : t("page.show")}
        </button>
      </div>
    );
  } else if (state.kind === "off") {
    // Turned off on the thread's computer: a quiet line, nothing to retry.
    body = <p className="q-mcp-app-note">{t("mcpApp.off", { server })}</p>;
  } else if (state.kind === "gone") {
    // The server that showed it was removed or replaced, or the computer no
    // longer keeps the page: nothing to retry.
    body = (
      <p className="q-mcp-app-note">
        {title === null ? t("mcpApp.gone", { server }) : t("page.gone", { title })}
      </p>
    );
  } else if (state.kind === "blocked") {
    body = (
      <div className="q-mcp-app-note" role="alert">
        <span>
          {state.device
            ? t("mcpApp.deviceWebView")
            : title === null
              ? t("mcpApp.scriptsBlocked", { server })
              : t("page.scriptsBlocked", { title })}
        </span>
        <button type="button" className="q-btn ghost" onClick={() => setAttempt((n) => n + 1)}>
          {t("mcpApp.retry")}
        </button>
      </div>
    );
  } else {
    body = (
      <div className="q-mcp-app-stage">
        {waiting ? <Skeleton shape="block" className="q-mcp-app-wait" /> : null}
        <iframe
          key={loader ? `loader-${attempt}` : `frame-${attempt}`}
          ref={frame}
          className="q-mcp-app-frame"
          data-waiting={waiting || undefined}
          // Not there for the keyboard and a screen reader either.
          inert={waiting}
          title={title === null ? t("mcpApp.title", { server }) : t("page.title", { title })}
          sandbox={APP_SANDBOX}
          allow={appAllowAttribute(state.doc.permissions) || undefined}
          referrerPolicy="no-referrer"
          style={{ height, colorScheme: theme }}
          {...(state.url
            ? { src: state.url }
            : loader
              ? { src: loader }
              : { srcDoc: state.srcdoc })}
        />
      </div>
    );
  }

  return (
    <div
      ref={box}
      className={cn("q-mcp-app", state.kind === "ready" && state.doc.prefersBorder && "bordered")}
      data-mcp-app={app.server}
    >
      {body}
      {/* Under the app, so asking never moves the frame under the cursor. */}
      {ask ? <AskBar ask={ask} server={server} /> : null}
    </div>
  );
}

/**
 * The person's question. It names the real tool and shows the exact
 * arguments or message, all of it (wrapping, and scrolling past a few lines,
 * with "Show all" on a small screen). Its buttons wait {@link ASK_ARM_MS}
 * before they take a click, so a click the app timed cannot land on Allow.
 */
export function AskBar({ ask, server }: { ask: Ask; server: string }) {
  const { t } = useTranslation(["mcpApps", "common"]);
  const [armed, setArmed] = useState(false);
  const [expanded, setExpanded] = useState(false);
  useEffect(() => {
    const timer = setTimeout(() => setArmed(true), ASK_ARM_MS);
    return () => clearTimeout(timer);
  }, []);
  const toolLabel =
    ask.kind === "tool"
      ? ask.title && ask.title !== ask.tool
        ? `${ask.title} (${ask.tool})`
        : ask.tool
      : "";
  const question =
    ask.kind === "tool"
      ? t("mcpApp.askTool", { server, tool: toolLabel })
      : ask.kind === "link"
        ? t("mcpApp.askLink", { server, host: ask.host })
        : t("mcpApp.askMessage", { server });
  const detail = ask.kind === "tool" ? ask.args : ask.kind === "message" ? ask.text : null;
  const press = usePress();
  const long = detail !== null && (detail.length > 240 || detail.split("\n").length > 6);
  return (
    <div className="q-mcp-app-ask" aria-live="polite" data-armed={armed || undefined}>
      <div className="q-mcp-app-ask-t">
        <span>{question}</span>
        {detail !== null ? (
          // A scrolling region the keyboard can reach and read.
          <section
            className={cn("q-mcp-app-ask-d", expanded && "expanded")}
            // biome-ignore lint/a11y/noNoninteractiveTabindex: a scrolled region must be reachable by keyboard
            tabIndex={0}
            aria-label={ask.kind === "tool" ? t("mcpApp.arguments") : t("mcpApp.message")}
          >
            {detail}
          </section>
        ) : null}
        {long ? (
          <button
            type="button"
            className="q-mcp-app-ask-more"
            onClick={() => setExpanded((v) => !v)}
          >
            <SwapLabel labels={[t("mcpApp.showAll"), t("mcpApp.showLess")]} on={expanded} />
          </button>
        ) : null}
      </div>
      <div className="q-mcp-app-ask-b">
        <button
          type="button"
          className="q-btn secondary"
          disabled={!armed}
          onClick={() => ask.resolve(false)}
        >
          {t("common:cancel")}
        </button>
        <button
          type="button"
          className="q-btn primary"
          disabled={!armed}
          {...press.button(JSON.stringify([question, detail]), {
            onClick: () => ask.resolve(true),
          })}
        >
          {ask.kind === "link"
            ? t("mcpApp.open")
            : ask.kind === "message"
              ? t("mcpApp.send")
              : t("mcpApp.allow")}
        </button>
      </div>
    </div>
  );
}
