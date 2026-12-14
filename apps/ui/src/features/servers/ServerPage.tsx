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
 * once no view uses it) and watches its thread, so Reload can open the page
 * again through a live forward: one that stopped while its server restarted
 * is started again, and the page moves to its new address.
 */

import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { type ServerPreview, updateServerPreview } from "@/lib/store/appStore";
import { demoServerPage } from "./demoPage";
import { planFor, serverPreview, showForwardedPage } from "./openServer";
import { useFrontClient, useThreadServers } from "./serversStore";

export const SERVER_FRAME_SANDBOX =
  "allow-scripts allow-same-origin allow-forms allow-popups allow-modals allow-downloads";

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
  // The Reload the frame last loaded for; it catches up once the forward is
  // live again.
  const [loaded, setLoaded] = useState(revision);
  const latest = useRef({ view, server });
  latest.current = { view, server };

  useEffect(() => {
    if (!forwarded || !threadId) return;
    return showForwardedPage(client, threadId, server.port);
  }, [client, forwarded, threadId, server.port]);

  useEffect(() => {
    if (revision === loaded) return;
    let current = true;
    const done = () => {
      if (current) setLoaded(revision);
    };
    const { view: known, server: shown } = latest.current;
    const plan = forwarded && threadId && known ? planFor(client, known) : null;
    if (!threadId || plan?.kind !== "tunnel") {
      done();
      return;
    }
    // Reuses a live forward, or starts one where the old one stopped.
    serverPreview(client, threadId, shown, plan)
      .then((next) => {
        if (current && next.url !== shown.url) updateServerPreview(threadId, label, next);
      })
      .catch(() => undefined)
      .finally(done);
    return () => {
      current = false;
    };
  }, [client, forwarded, threadId, label, revision, loaded]);

  const title = t("servers.frameTitle", { server: label });
  if (server.via === "demo") {
    return (
      <iframe
        key={loaded}
        className="q-pv-frame"
        title={title}
        sandbox="allow-scripts"
        srcDoc={demoServerPage(server.port)}
      />
    );
  }
  return (
    <iframe
      key={loaded}
      className="q-pv-frame"
      title={title}
      sandbox={SERVER_FRAME_SANDBOX}
      src={server.url}
    />
  );
}
