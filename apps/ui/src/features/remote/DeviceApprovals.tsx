/**
 * The new-device notice on the account's apps, and the waiting screen on a
 * device that needs approval (ADR-121).
 */
import { ShieldAlertIcon, XIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import {
  Popover,
  PopoverClose,
  PopoverContent,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import type { ConnectDevice, DeviceApproval } from "@/gen";
import { useNow } from "@/hooks/use-now";
import { AskingRow, aboveIn } from "@/hooks/use-press";
import { useVisibleInterval } from "@/hooks/use-visible-interval";
import { useBackHold } from "@/lib/platform/backStack";
import {
  devicesSeenAt,
  markDevicesSeen,
  newDevices,
  othersWaiting,
  ownWait,
  timeLeft,
} from "./deviceApprovalRules";
import { approveWaitingDevice, refresh, revokeDevice, signOut, useRemote } from "./remoteStore";

/** How often a signed-in app rereads its account for new devices. */
const ACCOUNT_POLL_MS = 120_000;

/** How often a waiting device asks whether it was let in. */
const WAITING_POLL_MS = 3_000;

/** This device, if it is waiting for approval. */
export function useOwnWait(): DeviceApproval | null {
  const waiting = useRemote((state) => state.waiting);
  const selfId = useRemote((state) => state.device?.id ?? null);
  return ownWait(waiting, selfId);
}

/**
 * Shown instead of the app on a device that waits for approval: its code,
 * where to approve it, and how long is left.
 */
export function WaitingForApproval({ wait }: { wait: DeviceApproval }) {
  const { t } = useTranslation("shell", { keyPrefix: "deviceApproval" });
  const user = useRemote((state) => state.user);
  const now = useNow(1_000);
  const account = user ? (user.email ?? user.display_name ?? user.id) : "";

  useVisibleInterval(() => void refresh(), WAITING_POLL_MS);
  // Cancel signs out, so Back must not stand in for it.
  useBackHold();

  return (
    <main className="q-main" aria-label={t("waitingTitle")}>
      <div className="q-center-empty">
        <div className="q-approval-wait" role="status">
          <h1>{t("waitingTitle")}</h1>
          <p>{t("waitingBody", { account })}</p>
          <code className="q-mono q-approval-code">{wait.code}</code>
          <p className="q-approval-meta q-num">
            {t("expires", { time: timeLeft(wait.expires_at, now) })}
          </p>
          <button type="button" className="q-btn ghost" onClick={() => void signOut()}>
            {t("cancel")}
          </button>
        </div>
      </div>
    </main>
  );
}

/**
 * A quiet notice above the app on the account's other devices: who is
 * waiting for approval, and who signed in since this app last looked.
 */
export function NewDeviceNotice({ phone = false }: { phone?: boolean }) {
  const { t: common } = useTranslation("common");
  const { t } = useTranslation("shell", { keyPrefix: "deviceApproval" });
  const phase = useRemote((state) => state.phase);
  const user = useRemote((state) => state.user);
  const devices = useRemote((state) => state.devices);
  const waiting = useRemote((state) => state.waiting);
  const selfId = useRemote((state) => state.device?.id ?? null);
  const signedIn = phase === "signed_in" && user !== null;
  // The countdown only runs while another device is waiting to be let in.
  const counting =
    signedIn &&
    waiting.some(
      (entry) => entry.device_id !== selfId && Date.parse(entry.expires_at) > Date.now(),
    );
  const now = useNow(counting ? 1_000 : null);
  const userId = user?.id ?? null;
  // "It's me" writes the mark to storage; this re-reads it.
  const [, setSeenVersion] = useState(0);

  useVisibleInterval(() => void refresh(), ACCOUNT_POLL_MS, signedIn);

  // The first time this app sees the account, everything on it is known.
  useEffect(() => {
    if (userId && devicesSeenAt(userId) === null) markDevicesSeen(userId, Date.now());
  }, [userId]);

  if (!signedIn || !userId || ownWait(waiting, selfId)) return null;
  const pending = othersWaiting(waiting, selfId, now);
  const fresh = newDevices(devices, waiting, selfId, devicesSeenAt(userId));
  if (pending.length === 0 && fresh.length === 0) return null;
  const nameOf = (id: string) => devices.find((device) => device.id === id)?.name ?? t("unnamed");

  const above = aboveIn([...pending.map((entry) => entry.device_id), ...fresh.map(({ id }) => id)]);
  const notice = (
    <section className="q-device-notice" aria-label={t("region")}>
      {pending.map((entry) => (
        <AskingRow key={entry.device_id + entry.code} above={above(entry.device_id)}>
          {(press) => (
            <div className="q-device-notice-row">
              <ShieldAlertIcon className="q-icon s16" strokeWidth={1.5} aria-hidden />
              <span className="q-device-notice-text">
                {t("waitingRow", {
                  name: nameOf(entry.device_id),
                  code: entry.code,
                  time: timeLeft(entry.expires_at, now),
                })}
              </span>
              <span className="q-device-notice-actions">
                <button
                  type="button"
                  className="q-btn primary sm"
                  {...press.button(JSON.stringify(["approve", entry.device_id, entry.code]), {
                    onClick: () => void approveWaitingDevice(entry.device_id),
                  })}
                >
                  {t("approve")}
                </button>
                <button
                  type="button"
                  className="q-btn ghost sm"
                  {...press.button(JSON.stringify(["remove", entry.device_id]), {
                    onClick: () => void revokeDevice(entry.device_id),
                  })}
                >
                  {t("remove")}
                </button>
              </span>
            </div>
          )}
        </AskingRow>
      ))}
      {fresh.map((device: ConnectDevice) => (
        <AskingRow key={device.id} above={above(device.id)}>
          {(press) => (
            <div className="q-device-notice-row">
              <ShieldAlertIcon className="q-icon s16" strokeWidth={1.5} aria-hidden />
              <span className="q-device-notice-text">
                {t("signedInRow", { name: device.name })}
              </span>
              <span className="q-device-notice-actions">
                <button
                  type="button"
                  className="q-btn secondary sm"
                  {...press.button(JSON.stringify(["seen", device.id]), {
                    onClick: () => {
                      markDevicesSeen(userId, Date.parse(device.created_at));
                      setSeenVersion((version) => version + 1);
                    },
                  })}
                >
                  {t("itsMe")}
                </button>
                <button
                  type="button"
                  className="q-btn ghost sm"
                  {...press.button(JSON.stringify(["remove", device.id]), {
                    onClick: () => void revokeDevice(device.id),
                  })}
                >
                  {t("remove")}
                </button>
              </span>
            </div>
          )}
        </AskingRow>
      ))}
    </section>
  );
  if (!phone) return notice;
  return (
    <Popover>
      <PopoverTrigger className="q-ph-device" aria-label={t("region")}>
        <ShieldAlertIcon className="size-5" aria-hidden />
        <span className="absolute end-1 top-1 size-2 rounded-full bg-danger" aria-hidden />
      </PopoverTrigger>
      <PopoverContent align="end" className="p-0">
        <div className="flex items-center gap-2 ps-3">
          <PopoverTitle className="flex-1">{t("region")}</PopoverTitle>
          <PopoverClose className="grid size-11 place-items-center" aria-label={common("close")}>
            <XIcon className="size-4" aria-hidden />
          </PopoverClose>
        </div>
        {notice}
      </PopoverContent>
    </Popover>
  );
}
