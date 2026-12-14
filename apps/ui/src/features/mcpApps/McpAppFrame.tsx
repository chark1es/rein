/**
 * One MCP App, inline under the tool call that rendered it (ADR-149).
 *
 * Its own chunk: `McpAppSlot` loads it only for a call that carries an app.
 * The daemon reads the app's document (in parts that fit the transport), the
 * frame runs it sandboxed with the app's declared policy, and the bridge
 * answers its JSON-RPC. A tool call that is not read-only, a link and a
 * message to the thread each wait for the person's yes in a bar above the
 * app: the app controls everything inside its frame, so it never decides
 * those by itself.
 */
import "@/styles/mcpApps.css";
import { type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import {
  hasPreviewOrigin,
  PREVIEW_LOADER_PATH,
  preparePreviewFrame,
  previewCapabilities,
  releasePreviewFrame,
} from "@/features/preview/previewFrame";
import type { ToolCall } from "@/gen";
import { APP_VERSION } from "@/lib/client/client";
import { isHostedWeb } from "@/lib/platform/hosted";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { isPhoneApp } from "@/lib/platform/phoneStart";
import { withBase } from "@/lib/router";
import { resolvedTheme, sendMessage, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

import {
  type AppDocument,
  AppRequestError,
  appToolInfo,
  callAppTool,
  loadAppDocument,
  readAppResource,
} from "./api";
import {
  APP_DEFAULT_HEIGHT,
  APP_MAX_HEIGHT,
  type AppBridge,
  type AppHostContext,
  AppRefusal,
  createAppBridge,
  runAppTool,
} from "./bridge";
import {
  APP_BOOTED,
  APP_LEAVING,
  APP_SANDBOX,
  appAllowAttribute,
  buildAppDocument,
} from "./document";

type AskRequest =
  | { kind: "tool"; tool: string; args: string }
  | { kind: "link"; host: string }
  | { kind: "message"; text: string };
type Ask = AskRequest & { resolve: (yes: boolean) => void };

type Ready = { kind: "ready"; doc: AppDocument; srcdoc: string; url: string | null };
type FrameState =
  | { kind: "loading" }
  | Ready
  | { kind: "failed"; error: AppRequestError | Error }
  | { kind: "stopped" }
  | { kind: "blocked"; device: boolean };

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

function argumentsPreview(args: Record<string, unknown>): string {
  const text = JSON.stringify(args);
  return text.length > 160 ? `${text.slice(0, 159)}…` : text;
}

export default function McpAppFrame({
  threadId,
  toolCall,
}: {
  threadId: string;
  toolCall: ToolCall;
}) {
  const { t } = useTranslation(["thread", "common"]);
  // biome-ignore lint/style/noNonNullAssertion: McpAppSlot renders this only for a call with an app
  const app = toolCall.mcp_app!;
  const theme = resolvedTheme(useApp((state) => state.ui.theme));
  const [state, setState] = useState<FrameState>({ kind: "loading" });
  const [height, setHeight] = useState(APP_DEFAULT_HEIGHT);
  const [ask, setAsk] = useState<Ask | null>(null);
  const [attempt, setAttempt] = useState(0);
  const frame = useRef<HTMLIFrameElement | null>(null);
  const box = useRef<HTMLDivElement | null>(null);
  const bridge = useRef<AppBridge | null>(null);
  const live = useRef({ theme, width: 0, ask: null as Ask | null });
  live.current.theme = theme;
  live.current.ask = ask;

  // The app keeps the arguments and result it was rendered with.
  const toolInput = useRef(app.arguments);
  const toolResult = useRef(app.result);

  // Read the document once per app (a re-render must not reload it).
  // biome-ignore lint/correctness/useExhaustiveDependencies: the theme only seeds the first paint
  useEffect(() => {
    let cancelled = false;
    let prepared: string | null = null;
    setState({ kind: "loading" });
    void (async () => {
      const capabilities = await previewCapabilities();
      if (capabilities?.platform === "android" && capabilities.documentStartScripts === false) {
        if (!cancelled) setState({ kind: "blocked", device: true });
        return;
      }
      if (capabilities?.documentStartScripts === "unknown") {
        if (!cancelled) setState({ kind: "blocked", device: false });
        return;
      }
      const doc = await loadAppDocument(threadId, app);
      const srcdoc = buildAppDocument(doc.html, doc.csp, live.current.theme);
      const shell = hasPreviewOrigin() ? await preparePreviewFrame(srcdoc) : null;
      prepared = shell?.url ?? null;
      if (cancelled) {
        void releasePreviewFrame(prepared);
        return;
      }
      setState({ kind: "ready", doc, srcdoc, url: prepared });
    })().catch((error: unknown) => {
      if (!cancelled) {
        setState({
          kind: "failed",
          error: error instanceof Error ? error : new Error(String(error)),
        });
      }
    });
    return () => {
      cancelled = true;
      void releasePreviewFrame(prepared);
    };
  }, [threadId, app.server, app.resource_uri, attempt]);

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
      toolInfo: { tool: { name: app.tool } },
    }),
    [app.tool],
  );

  // The bridge lives as long as one document does.
  useEffect(() => {
    if (state.kind !== "ready") return;
    const srcdoc = state.srcdoc;
    let booted = false;
    const appBridge = createAppBridge({
      post: (message) => frame.current?.contentWindow?.postMessage(message, "*"),
      hostContext,
      hostVersion: APP_VERSION,
      toolInput: toolInput.current,
      toolResult: toolResult.current,
      callTool: (name, args) =>
        runAppTool(
          {
            info: (tool) => appToolInfo(threadId, app.server, tool),
            confirm: (tool, input) =>
              confirm({ kind: "tool", tool, args: argumentsPreview(input) }),
            call: (tool, input) => callAppTool(threadId, app.server, tool, input),
          },
          name,
          args,
        ),
      readResource: (uri) => readAppResource(threadId, app.server, uri),
      openLink: async (url) => {
        const host = new URL(url).host;
        if (!(await confirm({ kind: "link", host }))) {
          throw new AppRefusal("declined by the person");
        }
        await openExternalUrl(url);
      },
      sendMessage: async (text) => {
        if (!(await confirm({ kind: "message", text }))) {
          throw new AppRefusal("declined by the person");
        }
        const sent = await sendMessage(threadId, text);
        if (sent === "failed") throw new AppRefusal("the message was not sent");
      },
      onSize: setHeight,
    });
    bridge.current = appBridge;
    const onMessage = (event: MessageEvent) => {
      const source = frame.current?.contentWindow;
      if (!source || event.source !== source) return;
      const data = event.data as { type?: unknown } | null;
      if (data?.type === "rein:preview-loader") {
        // The hosted app's loader asks for the document it writes.
        if (isHostedWeb()) source.postMessage({ type: "rein:preview-document", html: srcdoc }, "*");
        return;
      }
      if (data?.type === APP_BOOTED) {
        booted = true;
        return;
      }
      if (data?.type === APP_LEAVING) {
        // A page the app navigated to must not inherit the bridge.
        appBridge.teardown("navigated");
        live.current.ask?.resolve(false);
        setState({ kind: "stopped" });
        return;
      }
      appBridge.receive(event.data);
    };
    window.addEventListener("message", onMessage);
    const timer = setTimeout(() => {
      if (!booted) setState({ kind: "blocked", device: false });
    }, bootTimeoutMs(srcdoc.length));
    return () => {
      clearTimeout(timer);
      window.removeEventListener("message", onMessage);
      appBridge.teardown("closed");
      live.current.ask?.resolve(false);
      bridge.current = null;
    };
  }, [state, threadId, app.server, hostContext, confirm]);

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
      live.current.width = width;
      bridge.current?.contextChanged();
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  const server = app.server;
  const loader = useMemo(
    () =>
      state.kind === "ready" && !state.url && isHostedWeb() ? withBase(PREVIEW_LOADER_PATH) : null,
    [state],
  );

  let body: ReactNode;
  if (state.kind === "loading") {
    body = <p className="q-app-note">{t("mcpApp.loading", { server })}</p>;
  } else if (state.kind === "failed") {
    const error = state.error;
    const text =
      error instanceof AppRequestError && error.kind === "outdated"
        ? t("mcpApp.outdated", { server })
        : error instanceof AppRequestError && error.kind === "offline"
          ? t("mcpApp.offline", { server })
          : t("mcpApp.failed", { server });
    body = (
      <div className="q-app-note" role="alert">
        <span>{text}</span>
        {error instanceof AppRequestError && error.kind === "refused" ? (
          <span className="q-app-detail">{error.message}</span>
        ) : null}
        <button type="button" className="q-btn ghost" onClick={() => setAttempt((n) => n + 1)}>
          {t("mcpApp.retry")}
        </button>
      </div>
    );
  } else if (state.kind === "stopped") {
    body = (
      <div className="q-app-note">
        <span>{t("mcpApp.stopped", { server })}</span>
        <button type="button" className="q-btn ghost" onClick={() => setAttempt((n) => n + 1)}>
          {t("mcpApp.show")}
        </button>
      </div>
    );
  } else if (state.kind === "blocked") {
    body = (
      <div className="q-app-note" role="alert">
        <span>
          {state.device ? t("mcpApp.deviceWebView") : t("mcpApp.scriptsBlocked", { server })}
        </span>
        <button type="button" className="q-btn ghost" onClick={() => setAttempt((n) => n + 1)}>
          {t("mcpApp.retry")}
        </button>
      </div>
    );
  } else {
    body = (
      <iframe
        key={loader ? `loader-${attempt}` : `frame-${attempt}`}
        ref={frame}
        className="q-app-frame"
        title={t("mcpApp.title", { server })}
        sandbox={APP_SANDBOX}
        allow={appAllowAttribute(state.doc.permissions) || undefined}
        referrerPolicy="no-referrer"
        style={{ height, colorScheme: theme }}
        {...(state.url ? { src: state.url } : loader ? { src: loader } : { srcDoc: state.srcdoc })}
      />
    );
  }

  return (
    <div
      ref={box}
      className={cn("q-app", state.kind === "ready" && state.doc.prefersBorder && "bordered")}
      data-mcp-app={server}
    >
      {ask ? <AskBar ask={ask} server={server} /> : null}
      {body}
    </div>
  );
}

function AskBar({ ask, server }: { ask: Ask; server: string }) {
  const { t } = useTranslation(["thread", "common"]);
  const question =
    ask.kind === "tool"
      ? t("mcpApp.askTool", { server, tool: ask.tool })
      : ask.kind === "link"
        ? t("mcpApp.askLink", { server, host: ask.host })
        : t("mcpApp.askMessage", { server });
  const detail = ask.kind === "tool" ? ask.args : ask.kind === "message" ? ask.text : null;
  return (
    <div className="q-app-ask" aria-live="polite">
      <div className="q-app-ask-t">
        <span>{question}</span>
        {detail ? <span className="q-app-ask-d">{detail}</span> : null}
      </div>
      <button type="button" className="q-btn secondary" onClick={() => ask.resolve(false)}>
        {t("common:cancel")}
      </button>
      <button type="button" className="q-btn primary" onClick={() => ask.resolve(true)}>
        {ask.kind === "link"
          ? t("mcpApp.open")
          : ask.kind === "message"
            ? t("mcpApp.send")
            : t("mcpApp.allow")}
      </button>
    </div>
  );
}
