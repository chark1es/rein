import { useTranslation } from "react-i18next";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { buttonVariants } from "@/components/ui/button";
import {
  Sheet,
  SheetBody,
  SheetClose,
  SheetContent,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
} from "@/components/ui/sheet";
import { Switch } from "@/components/ui/switch";
import { Tip } from "@/components/ui/tooltip";
import type { ThreadSummary } from "@/gen";
import { harnessLabel, harnessSeed } from "@/lib/entities";
import { respondApproval } from "@/lib/store/appStore";
import type { ApprovalItem } from "@/lib/store/projection";

function shortPath(path: string): string {
  return path.replace(/^\/(?:home|Users)\/[^/]+/, "~");
}

export { PhoneApprovalSummary } from "./PhoneApprovalSummary";

/** Phone review sheet with the real deny/approve actions. */
export function PhoneApprovalSheet({
  thread,
  hostName,
  approval,
  onClose,
}: {
  thread: ThreadSummary;
  hostName: string;
  approval: ApprovalItem;
  onClose: () => void;
}) {
  const { t } = useTranslation("thread");
  const harness = harnessLabel(thread.harness);
  const respond = (decision: "approve" | "deny") => () => {
    void respondApproval(thread.thread_id, approval.approvalId, decision);
  };
  return (
    <Sheet defaultOpen onOpenChangeComplete={(open) => (open ? undefined : onClose())}>
      <SheetContent>
        <SheetHeader className="items-center gap-2.5">
          <EntityAvatar
            seed={harnessSeed(thread.host, thread.harness)}
            kind="harness"
            label={harness}
            size={24}
          />
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <SheetTitle>
              {approval.approvalKind === "command"
                ? t("approval.phone.runCommandOn", { host: hostName })
                : t("approval.phone.reviewRequestOn", { host: hostName })}
            </SheetTitle>
            <SheetDescription className="truncate">
              {harness} · {thread.title}
            </SheetDescription>
          </div>
        </SheetHeader>
        <SheetBody className="gap-4 px-0 pt-1">
          <div className="q-cmd q-ph-sheet-cmd">{approval.prompt}</div>
          <div className="q-ph-group">
            <div className="q-ph-li">
              <span className="grow q-muted">{t("approval.phone.folder")}</span>
              <span className="q-mono max-w-2/3 text-end wrap-anywhere">
                {shortPath(thread.workspace_path)}
              </span>
            </div>
            <div className="q-ph-li">
              <span className="grow q-muted">{t("approval.phone.asked")}</span>
              <span>{t("approval.now")}</span>
            </div>
            <div className="q-ph-li">
              <span className="grow">{t("approval.phone.alwaysAllow")}</span>
              <Tip label={t("approval.notAvailable")}>
                <Switch checked={false} disabled aria-label={t("approval.phone.alwaysAllow")} />
              </Tip>
            </div>
          </div>
        </SheetBody>
        <SheetFooter>
          <SheetClose className={buttonVariants({ variant: "secondary" })} action={respond("deny")}>
            {t("approval.deny")}
          </SheetClose>
          <SheetClose className={buttonVariants()} action={respond("approve")}>
            {t("approval.approve")}
          </SheetClose>
        </SheetFooter>
      </SheetContent>
    </Sheet>
  );
}
