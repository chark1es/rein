import { useTranslation } from "react-i18next";

import type { GitThreadStatus } from "@/gen";

/** That a push from here has nowhere to go, and how to say where. */
export function NoDestination({ status }: { status: GitThreadStatus }) {
  const { t } = useTranslation("dialogs");
  if ((status.remote_count ?? 0) < 2) return t("git.noDestination.none");
  return (
    <>
      {t("git.noDestination.several")} {/* i18n-ignore-next-line: a command */}
      <code className="q-mono">git config remote.pushDefault &lt;remote&gt;</code>
    </>
  );
}
