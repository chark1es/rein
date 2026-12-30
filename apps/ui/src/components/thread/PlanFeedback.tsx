import { useTranslation } from "react-i18next";

import { isAltGraph } from "@/lib/keybindings";
import { isImeKey } from "@/lib/softwareKeyboard";

/** What the person wants changed before the plan is approved; optional. */
export function PlanFeedback({
  value,
  onChange,
  disabled,
  onKeepPlanning,
}: {
  value: string;
  onChange: (value: string) => void;
  disabled: boolean;
  onKeepPlanning: () => void;
}) {
  const { t } = useTranslation("threadShell");
  return (
    <input
      className="q-input q-ask-q-in"
      value={value}
      disabled={disabled}
      placeholder={t("approval.planFeedback")}
      aria-label={t("approval.planFeedback")}
      onChange={(event) => onChange(event.target.value)}
      onKeyDown={(event) => {
        if (event.key !== "Enter" || event.altKey || isAltGraph(event) || isImeKey(event)) return;
        event.preventDefault();
        if (!disabled && !event.repeat && value.trim()) onKeepPlanning();
      }}
    />
  );
}
