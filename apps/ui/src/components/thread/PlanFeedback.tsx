import { useTranslation } from "react-i18next";

import { isImeKey } from "@/lib/softwareKeyboard";

/** What the person wants changed before the plan is approved; optional. */
export function PlanFeedback({
  value,
  onChange,
  disabled,
  onKeepPlanning,
  shortcuts = false,
}: {
  value: string;
  onChange: (value: string) => void;
  disabled: boolean;
  onKeepPlanning: () => void;
  shortcuts?: boolean;
}) {
  const { t } = useTranslation("thread");
  return (
    <input
      className="q-input q-ask-q-in"
      value={value}
      disabled={disabled}
      placeholder={t("approval.planFeedback")}
      aria-label={t("approval.planFeedback")}
      onChange={(event) => onChange(event.target.value)}
      onKeyDown={(event) => {
        const mod = event.metaKey || event.ctrlKey;
        if (mod && event.key === "Backspace" && (value !== "" || !shortcuts)) {
          event.stopPropagation();
          return;
        }
        if (event.key !== "Enter" || isImeKey(event)) return;
        // Only the open thread owns the page's Approve shortcut. With
        // feedback in the field, Enter sends the requested changes instead.
        if (mod && shortcuts && value === "") return;
        event.preventDefault();
        if (!disabled && value.trim()) onKeepPlanning();
      }}
    />
  );
}
