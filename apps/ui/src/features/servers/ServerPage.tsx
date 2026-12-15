/**
 * A dev server's page in the Preview tab (ADR-158).
 *
 * The frame loads the server on its own origin (`localhost:<port>` or the
 * shell's forward on `127.0.0.1`), which is never the app's: it cannot read
 * rein, its storage or its cookies. It may keep its own storage and run its
 * own scripts, as a dev server's page needs to, but it cannot navigate the
 * app's window.
 *
 * A forwarded page holds its forward while it shows (so the forward retires
 * once no view uses it) and watches its thread. Before it loads, and again on
 * Reload, it opens the page through a live forward: the stored address may
 * name a forward that retired while no view showed it (the phone sheet was
 * closed, another tab or thread was in front), and the shell may since have
 * given that local port to another server's forward. One that stopped is
 * started again, and the page moves to its new address.
 */

import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { LoadingState } from "@/components/ui/skeleton";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { type ServerPreview, updateServerPreview } from "@/lib/store/appStore";
import { demoServerPage } from "./demoPage";
import { planFor, serverPreview, showForwardedPage } from "./openServer";
import { BLOCKED } from "./ServersList";
import { useFrontClient, useThreadServers } from "./serversStore";

export const SERVER_FRAME_SANDBOX =
  "allow-scripts allow-same-origin allow-forms allow-popups allow-modals allow-downloads";

/**
 * Where the frame loads: the server's address, at the page a link named.
 * The route is a path on the server, never an address of its own: one that
 * starts `//` or `/\` would otherwise name another site, so it is put after
 * the server's origin, and anything that still lands elsewhere loads the
 * server's own page.
 */
export function serverFrameUrl(server: ServerPreview): string {
  if (!server.route) return server.url;
  try {
    const origin = new URL(server.url).origin;
    const route = /^[/?#]/.test(server.route) ? server.route : `/${server.route}`;
    const url = new URL(`${origin}${route}`);
    return url.origin === origin ? url.href : server.url;
  } catch {
    return server.url;
  }
}

/** The page and Reload a forwarded frame last opened a live forward for. */
type Resolved = { page: string; revision: number; error: string | null };

export function ServerPage({
  threadId,
  server,
  label,
  revision,
}: {
  /** The thread whose server this is, as the computer in front names it. */
  threadId: string | null;
  server: ServerPreview;
  label: string;
  /** The panel's Reload count. */
  revision: number;
}) {
  const { t } = useTranslation("preview");
  const client = useFrontClient();
  const forwarded = server.via === "tunnel" && threadId !== null;
  const servers = useThreadServers(forwarded ? threadId : null);
  const view = servers?.view ?? null;
  const plan = forwarded && view ? planFor(client, view) : null;
  // The page can open here (through a forward, or directly once this is the
  // same computer); `blocked` says why it cannot.
  const opens = plan !== null && plan.kind !== "blocked";
  const blocked = plan?.kind === "blocked" ? plan.reason : null;
  const page = `${threadId ?? ""}|${server.port}`;
  const [resolved, setResolved] = useState<Resolved | null>(null);
  const shown = resolved?.page === page ? resolved : null;
  const latest = useRef({ view, server });
  latest.current = { view, server };

  useEffect(() => {
    if (!forwarded || !threadId) return;
    return showForwardedPage(client, threadId, server.port);
  }, [client, forwarded, threadId, server.port]);

  // A turned-off tunnel stopped the forward: the page opens one again once
  // the tunnel is back, never its old address.
  useEffect(() => {
    if (blocked) setResolved(null);
  }, [blocked]);

  const shownRevision = shown?.revision ?? null;
  useEffect(() => {
    if (!forwarded || !threadId || !opens || shownRevision === revision) return;
    const { view: known, server: stored } = latest.current;
    const plan = known ? planFor(client, known) : null;
    if (!plan || plan.kind === "blocked") return;
    let current = true;
    // Reuses a live forward, or starts one where the old one stopped.
    serverPreview(client, threadId, stored, plan)
      .then((next) => {
        if (!current) return;
        if (next.url !== stored.url) {
          updateServerPreview(
            threadId,
            label,
            stored.route ? { ...next, route: stored.route } : next,
          );
        }
        setResolved({ page, revision, error: null });
      })
      .catch((caught) => {
        if (!current) return;
        const words = errorWords(toProtoError(caught));
        const error = words.hint ? `${words.message} ${words.hint}` : words.message;
        setResolved({ page, revision, error });
      });
    return () => {
      current = false;
    };
  }, [client, forwarded, threadId, opens, label, page, revision, shownRevision]);

  const title = t("servers.frameTitle", { server: label });
  if (server.via === "demo") {
    return (
      <iframe
        key={revision}
        className="q-pv-frame"
        title={title}
        sandbox="allow-scripts"
        srcDoc={demoServerPage(server.port)}
      />
    );
  }
  if (!forwarded) {
    return (
      <iframe
        key={revision}
        className="q-pv-frame"
        title={title}
        sandbox={SERVER_FRAME_SANDBOX}
        src={serverFrameUrl(server)}
      />
    );
  }
  const note = blocked
    ? t(BLOCKED[blocked])
    : !view && servers?.status === "unsupported"
      ? t("servers.unsupported")
      : !view && servers?.status === "error"
        ? servers.error
          ? errorWords(servers.error).message
          : t("servers.failed")
        : (shown?.error ?? null);
  if (note) {
    return (
      <div className="q-sub-empty q-pv-state" role="alert">
        <p className="q-pv-state-t">{label}</p>
        <p>{note}</p>
      </div>
    );
  }
  // Nothing loads until a live forward is known; a Reload keeps the page it
  // replaces until then.
  if (!shown) {
    return (
      <LoadingState label={t("loading")} bodyClassName="q-pv-state">
        <div className="q-skel" style={{ height: 10, width: "44%" }} />
        <div className="q-skel" style={{ height: 10, width: "66%", marginTop: 8 }} />
        <div className="q-skel" style={{ height: 180, marginTop: 16, borderRadius: 8 }} />
      </LoadingState>
    );
  }
  return (
    <iframe
      key={shown.revision}
      className="q-pv-frame"
      title={title}
      sandbox={SERVER_FRAME_SANDBOX}
      src={serverFrameUrl(server)}
    />
  );
}
