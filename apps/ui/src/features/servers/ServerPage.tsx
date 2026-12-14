/**
 * A dev server's page in the Preview tab (ADR-139).
 *
 * The frame loads the server on its own origin (`localhost:<port>` or the
 * shell's forward on `127.0.0.1`), which is never the app's: it cannot read
 * rein, its storage or its cookies. It may keep its own storage and run its
 * own scripts, as a dev server's page needs to, but it cannot navigate the
 * app's window.
 */

import { useTranslation } from "react-i18next";
import type { ServerPreview } from "@/lib/store/appStore";
import { demoServerPage } from "./demoPage";

export const SERVER_FRAME_SANDBOX =
  "allow-scripts allow-same-origin allow-forms allow-popups allow-modals allow-downloads";

export function ServerPage({
  server,
  label,
  revision,
}: {
  server: ServerPreview;
  label: string;
  revision: number;
}) {
  const { t } = useTranslation("preview");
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
  return (
    <iframe
      key={revision}
      className="q-pv-frame"
      title={title}
      sandbox={SERVER_FRAME_SANDBOX}
      src={server.url}
    />
  );
}
