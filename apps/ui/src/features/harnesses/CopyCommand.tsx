import { CheckIcon, CopyIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Tip } from "@/components/ui/tooltip";

/** An update command with a Copy button that confirms for a moment. */
export function CopyCommand({ command }: { command: string }) {
  const { t } = useTranslation(["settings", "common"]);
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1_500);
    return () => window.clearTimeout(timer);
  }, [copied]);
  return (
    <div className="q-harness-cmd">
      <code className="q-mono">{command}</code>
      <Tip label={copied ? t("common:copied") : t("harnesses.copyCommand")}>
        <button
          type="button"
          className="q-btn ghost q-harness-copy"
          aria-label={copied ? t("common:copied") : t("harnesses.copyCommand")}
          onClick={() => {
            void navigator.clipboard?.writeText(command).then(
              () => setCopied(true),
              () => undefined,
            );
          }}
        >
          {copied ? (
            <CheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          ) : (
            <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          )}
        </button>
      </Tip>
    </div>
  );
}
