import { Link2Icon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";
import type { HarnessKind } from "@/gen";
import { isHostedWeb } from "@/lib/platform/hosted";
import { withBase } from "@/lib/router";
import { pushToast } from "@/lib/store/appStore";
import { MAX_PROMPT, writePromptLink } from "./promptLink";

/**
 * Copies the draft as a prompt link: its text, the repository's name and the
 * chosen harness and model. Never a folder, a computer, a file or a chip.
 *
 * The hosted web app copies a link to itself, which works in any browser.
 * Everywhere else it is a `rein://` link: this page's own address means
 * nothing on another person's computer.
 */
export function CopyPromptLinkButton({
  prompt,
  repo,
  harness,
  model,
}: {
  prompt: string;
  /** The project's repository, or its name when it has no remote. */
  repo: string | null;
  harness: HarnessKind;
  /** The model the person picked; null while the draft follows the default. */
  model: string | null;
}) {
  const { t } = useTranslation("navigation");
  const copy = async () => {
    const webApp = isHostedWeb() ? `${window.location.origin}${withBase("/")}` : null;
    const link = writePromptLink({ prompt, repo, harness, model }, webApp);
    if (link === null) {
      pushToast({
        variant: "error",
        title: t("promptLink.copyTooLong"),
        description: t("promptLink.bad.tooLong", { max: MAX_PROMPT }),
      });
      return;
    }
    try {
      await navigator.clipboard.writeText(link);
      pushToast({
        variant: "success",
        title: t("promptLink.copied"),
        description: t("promptLink.copiedBody"),
      });
    } catch {
      pushToast({ variant: "error", title: t("promptLink.copyFailed") });
    }
  };
  return (
    <Tip label={t("promptLink.copy")}>
      <button
        type="button"
        className="q-ibtn"
        aria-label={t("promptLink.copy")}
        disabled={prompt.trim() === ""}
        onClick={() => void copy()}
      >
        <Link2Icon className="q-icon" strokeWidth={1.5} aria-hidden />
      </button>
    </Tip>
  );
}
