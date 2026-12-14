import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { clearThreadSelection } from "@/features/threads/selection";
import { runBulkThreadAction, setUi, summaryOf, unpinThread, useApp } from "@/lib/store/appStore";

/**
 * "Unpin thread?" for a device with "Confirm before unpinning" on, as T3
 * asks. Only the menus and the shortcut ask; Undo still follows the unpin.
 * A multi-select's Unpin (ADR-146) asks once for all of its threads; the
 * selection ends on Unpin and stays on Cancel.
 */
export function UnpinConfirmDialog() {
  const { t } = useTranslation("sidebar");
  const target = useApp((state) => state.ui.unpinConfirm);
  const many = Array.isArray(target) ? (target as readonly string[]) : null;
  const one = typeof target === "string" ? target : null;
  const title = useApp((state) => (one ? summaryOf(one, state)?.title : undefined));
  return (
    <ConfirmDialog
      open={target !== null}
      tone="default"
      title={
        many
          ? t("unpinConfirm.titleMany", { count: many.length })
          : title
            ? t("unpinConfirm.title", { title })
            : t("unpinConfirm.titleUntitled")
      }
      description={t("unpinConfirm.body")}
      confirmLabel={t("menu.unpin")}
      onOpenChange={(open) => {
        if (!open) setUi({ unpinConfirm: null });
      }}
      onConfirm={() => {
        if (many) {
          clearThreadSelection();
          void runBulkThreadAction("unpin", many);
        }
        else if (one) void unpinThread(one);
      }}
    />
  );
}
