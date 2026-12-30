import { useTranslation } from "react-i18next";

import type { GitThreadStatus } from "@/gen";

import { destinationGap } from "./logic";

/** What settles it, or at least shows what there is. */
const COMMAND = {
  several: "git config remote.pushDefault <remote>",
  unconfirmed: "git remote -v",
} as const;

/** That a push from here has nowhere to go, and how to say where. */
export function NoDestination({ status }: { status: GitThreadStatus }) {
  const { t } = useTranslation("dialogs");
  const gap = destinationGap(status);
  return (
    <>
      {t(`git.noDestination.${gap}`)}
      {gap === "none" ? null : (
        <>
          {" "}
          <code className="q-mono">{COMMAND[gap]}</code>
        </>
      )}
    </>
  );
}
