import { useTranslation } from "react-i18next";

import { Switch } from "@/components/ui/switch";
import {
  setThreadRowItem,
  THREAD_ROW_ITEMS,
  type ThreadRowItem,
  useThreadRowLayout,
} from "@/lib/threadRowLayout";

/**
 * Settings → Threads → Thread rows: what each sidebar row shows under its
 * title on this device (T3's customizable rows, kept to switches, ADR-112).
 */
export function ThreadRowSettings() {
  const { t } = useTranslation("settings");
  const layout = useThreadRowLayout();
  const label = (item: ThreadRowItem) => t(`threadRows.${item}`);
  return (
    <div className="q-group">
      <h2>{t("threadRows.title")}</h2>
      <p className="q-field-note">{t("threadRows.lead")}</p>
      {THREAD_ROW_ITEMS.map((item) => (
        <div className="q-field" key={item}>
          <div className="lab">
            <div className="t">{label(item)}</div>
          </div>
          <div className="ctl">
            <Switch
              checked={layout[item]}
              aria-label={label(item)}
              onCheckedChange={() => setThreadRowItem(item, !layout[item])}
            />
          </div>
        </div>
      ))}
    </div>
  );
}
