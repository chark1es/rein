import { PlusIcon, XIcon } from "lucide-react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import type { WebhookFilter, WebhookFilterOp } from "@/gen";
import { filterOpLabel, MAX_WEBHOOK_FILTERS, WEBHOOK_FILTER_OPS } from "./scheduleForm";

/** The tests a webhook delivery must pass to start a run (ADR-268). */
export function WebhookFilters({
  filters,
  error,
  onChange,
}: {
  filters: WebhookFilter[];
  error?: string | undefined;
  onChange: (filters: WebhookFilter[]) => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const set = (index: number, patch: Partial<WebhookFilter>) =>
    onChange(filters.map((filter, at) => (at === index ? { ...filter, ...patch } : filter)));
  return (
    <div className="q-field q-field-block">
      <div className="lab">
        <div className="t">{t("schedules.filters.title")}</div>
        <div className="s">{t("schedules.filters.hint")}</div>
        {error ? (
          <div className="s" role="alert" style={{ color: "var(--danger)" }}>
            {error}
          </div>
        ) : null}
      </div>
      <div className="ctl" style={{ flexDirection: "column", alignItems: "stretch", gap: 8 }}>
        {filters.map((filter, index) => (
          <div
            // biome-ignore lint/suspicious/noArrayIndexKey: a row has no id of its own, and every field is controlled.
            key={index}
            style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 6 }}
          >
            <input
              className="q-input q-mono"
              style={{ flex: "2 1 200px", minWidth: 0 }}
              aria-label={t("schedules.filters.path", { row: index + 1 })}
              placeholder="body.action"
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
              value={filter.path}
              onChange={(event) => set(index, { path: event.target.value })}
            />
            <ChipSelect<WebhookFilterOp>
              label={t("schedules.filters.test", { row: index + 1 })}
              value={filter.op}
              className="w-35"
              options={WEBHOOK_FILTER_OPS.map((op) => ({ value: op, label: filterOpLabel(op) }))}
              onChange={(op) => set(index, { op })}
            />
            {filter.op === "exists" ? null : (
              <input
                className="q-input"
                style={{ flex: "1 1 120px", minWidth: 0 }}
                aria-label={t("schedules.filters.value", { row: index + 1 })}
                autoCapitalize="off"
                autoCorrect="off"
                spellCheck={false}
                value={filter.value}
                onChange={(event) => set(index, { value: event.target.value })}
              />
            )}
            <button
              type="button"
              className="q-ibtn"
              aria-label={t("schedules.filters.remove", { row: index + 1 })}
              onClick={() => onChange(filters.filter((_, at) => at !== index))}
            >
              <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            </button>
          </div>
        ))}
        <button
          type="button"
          className="q-btn secondary"
          style={{ alignSelf: "flex-start" }}
          disabled={filters.length >= MAX_WEBHOOK_FILTERS}
          onClick={() => onChange([...filters, { path: "", op: "equals", value: "" }])}
        >
          <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("schedules.filters.add")}
        </button>
      </div>
    </div>
  );
}
