/**
 * The new-device notice on the account's apps, and the waiting screen on a
 * device that needs approval (ADR-121).
 */
import { ShieldAlertIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import type { ConnectDevice, DeviceApproval } from "@/gen";
import { useNow } from "@/hooks/use-now";
import { useVisibleInterval } from "@/hooks/use-visible-interval";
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
  const { t } = useTranslation("settings");
  const user = useRemote((state) => state.user);
  const now = useNow(1_000);
  const account = user ? (user.email ?? user.display_name ?? user.id) : "";

  useVisibleInterval(() => void refresh(), WAITING_POLL_MS);

  return (
    <main className="q-main" aria-label={t("devices.approval.waitingTitle")}>
      <div className="q-center-empty">
        <div className="q-approval-wait" role="status">
          <h1>{t("devices.approval.waitingTitle")}</h1>
          <p>{t("devices.approval.waitingBody", { account })}</p>
          <code className="q-mono q-approval-code">{wait.code}</code>
          <p className="q-approval-meta q-num">
            {t("devices.approval.expires", { time: timeLeft(wait.expires_at, now) })}
          </p>
          <button type="button" className="q-btn ghost" onClick={() => void signOut()}>
            {t("devices.approval.cancel")}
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
export function NewDeviceNotice() {
  const { t } = useTranslation("settings");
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
  const nameOf = (id: string) =>
    devices.find((device) => device.id === id)?.name ?? t("devices.approval.unnamed");

  return (
    <section className="q-device-notice" aria-label={t("devices.approval.region")}>
      {pending.map((entry) => (
        <div key={entry.device_id} className="q-device-notice-row">
          <ShieldAlertIcon className="q-icon s16" strokeWidth={1.5} aria-hidden />
          <span className="q-device-notice-text">
            {t("devices.approval.waitingRow", {
              name: nameOf(entry.device_id),
              code: entry.code,
              time: timeLeft(entry.expires_at, now),
            })}
          </span>
          <span className="q-device-notice-actions">
            <button
              type="button"
              className="q-btn primary sm"
              onClick={() => void approveWaitingDevice(entry.device_id)}
            >
              {t("devices.approval.approve")}
            </button>
            <button
              type="button"
              className="q-btn ghost sm"
              onClick={() => void revokeDevice(entry.device_id)}
            >
              {t("devices.approval.remove")}
            </button>
          </span>
        </div>
      ))}
      {fresh.map((device: ConnectDevice) => (
        <div key={device.id} className="q-device-notice-row">
          <ShieldAlertIcon className="q-icon s16" strokeWidth={1.5} aria-hidden />
          <span className="q-device-notice-text">
            {t("devices.approval.signedInRow", { name: device.name })}
          </span>
          <span className="q-device-notice-actions">
            <button
              type="button"
              className="q-btn secondary sm"
              onClick={() => {
                markDevicesSeen(userId, Date.parse(device.created_at));
                setSeenVersion((version) => version + 1);
              }}
            >
              {t("devices.approval.itsMe")}
            </button>
            <button
              type="button"
              className="q-btn ghost sm"
              onClick={() => void revokeDevice(device.id)}
            >
              {t("devices.approval.remove")}
            </button>
          </span>
        </div>
      ))}
    </section>
  );
}
