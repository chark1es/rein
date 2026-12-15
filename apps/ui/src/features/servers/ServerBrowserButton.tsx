/**
 * Open in browser on the Preview tab's toolbar while a dev server's page shows
 * (ADR-158).
 *
 * A forwarded page opens exactly as the Servers list's Open in browser does:
 * on the current plan, through `serverPreview(..., "browser")`, which reuses a
 * live forward or starts one where the old one stopped (its server was gone
 * past the grace period, or the page's view let it retire). Only the address
 * that call returns goes to the browser; the stored one may name a closed
 * port, or a port the shell has since given to another server. Either way
 * the browser opens the route the Preview shows, not the server's root. The button is
 * off while the page cannot open: the tunnel is off or not permitted, the
 * list has not answered or failed, or an open is under way. It stays
 * focusable while off (`aria-disabled`), so its tooltip still shows.
 */

import { ExternalLinkIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { type ServerPreview, updateServerPreview } from "@/lib/store/appStore";
import { pushToast } from "@/lib/toast";
import { planFor, serverPreview } from "./openServer";
import { serverFrameUrl } from "./ServerPage";
import { useFrontClient, useThreadServers } from "./serversStore";

export function ServerBrowserButton({
  threadId,
  server,
  label,
}: {
  /** The thread whose server this is, as the computer in front names it. */
  threadId: string | null;
  server: ServerPreview;
  label: string;
}) {
  const { t } = useTranslation("preview");
  const client = useFrontClient();
  const forwarded = server.via === "tunnel" && threadId !== null;
  const servers = useThreadServers(forwarded ? threadId : null);
  const view = servers?.view ?? null;
  const plan = forwarded && view ? planFor(client, view) : null;
  const [busy, setBusy] = useState(false);
  const disabled = busy || (forwarded && (!plan || plan.kind === "blocked"));

  const open = async () => {
    if (!forwarded || !threadId) {
      // The same computer: the page is the server's own address, at the
      // route the Preview shows.
      await openExternalUrl(serverFrameUrl(server));
      return;
    }
    if (!plan || plan.kind === "blocked") return;
    setBusy(true);
    try {
      const fresh = await serverPreview(client, threadId, server, plan, "browser");
      // The route the Preview shows, on the live forward's origin.
      const next = server.route ? { ...fresh, route: server.route } : fresh;
      // The page in the app moves to the live forward too, at the same route.
      if (next.url !== server.url) updateServerPreview(threadId, label, next);
      await openExternalUrl(serverFrameUrl(next));
    } catch (caught) {
      const words = errorWords(toProtoError(caught));
      pushToast({
        variant: "error",
        title: t("servers.browserFailed", { server: label }),
        description: words.hint ? `${words.message} ${words.hint}` : words.message,
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <Tip label={t("servers.openInBrowser")}>
      <button
        type="button"
        className="q-ibtn"
        aria-label={t("servers.openInBrowserLabel", { server: label })}
        // Reachable while off, so its tooltip still shows; presses are ignored.
        aria-disabled={disabled || undefined}
        onClick={() => {
          if (!disabled) void open();
        }}
      >
        <ExternalLinkIcon className="q-icon" strokeWidth={1.5} aria-hidden />
      </button>
    </Tip>
  );
}
