/**
 * Settings → Sync (ADR-249): where vault sync stands on each computer, what
 * waits, what is held back or held for review, and which computers to trust
 * with end-to-end data. The account's switch lives in Labs; each computer
 * reports its own state, so under All computers every computer has its own
 * section.
 */
import { KeyRoundIcon } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import { attachedToLocalDaemon } from "@/features/remote/computerSignIn";
import { EachComputer, type SettingsComputer } from "@/features/settingsScope/ScopedPage";
import type { VaultItem, VaultStatus, VaultTrustAsk } from "@/gen";
import { readBootConfig } from "@/lib/client/config";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatRelativeTime } from "@/lib/i18n/durations";
import { settingsPath } from "@/lib/settings";
import { navigate } from "@/lib/store/appStore";
import { pushToast } from "@/lib/toast";

import {
  copyIntoAccount,
  decideTrust,
  dismissNotices,
  loadVaultSwitch,
  readVaultStatus,
  syncNow,
  useVaultSwitch,
} from "./store";

/** Trust is answered only in the app on the computer itself (the daemon refuses others). */
function answeredHere(): boolean {
  return attachedToLocalDaemon() || readBootConfig().mock;
}

export function SyncSettings() {
  const { t } = useTranslation(["sync", "common"]);
  const on = useVaultSwitch((value) => value.on);
  // The switch's own group stands above the computers when it is off, so they
  // wait until the account has said, or could not.
  const known = useVaultSwitch(
    (value) => value.on !== null || value.unavailable !== null || value.error !== null,
  );
  useEffect(() => {
    void loadVaultSwitch();
  }, []);
  return (
    <div className="q-form">
      <h1>{t("title")}</h1>
      <p className="lead">{t("lead")}</p>
      {on === false ? (
        <div className="q-group">
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("off.title")}</div>
              <div className="s">{t("off.body")}</div>
            </div>
            <div className="ctl">
              <Button
                variant="secondary"
                onClick={() =>
                  navigate({ kind: "placeholder", surface: "settings", path: settingsPath("labs") })
                }
              >
                {t("off.open")}
              </Button>
            </div>
          </div>
        </div>
      ) : null}
      {known ? (
        <EachComputer>{(part) => <ComputerSync part={part} />}</EachComputer>
      ) : (
        <LoadingState label={t("common:loading")}>
          <SkeletonFields rows={2} />
        </LoadingState>
      )}
    </div>
  );
}

/**
 * How often an open Sync page reads the status again. A round finishes after
 * the action that started it returned, and other computers change what waits
 * or whom to trust, so the page follows along while it is open.
 */
export const STATUS_REFRESH_MS = 5000;

/** One computer's sync. */
export function ComputerSync({ part }: { part: SettingsComputer }) {
  const { t } = useTranslation(["sync", "common"]);
  const [status, setStatus] = useState<VaultStatus | null>(null);
  const [unsupported, setUnsupported] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    try {
      const next = await readVaultStatus(part.client);
      if (next === null) setUnsupported(true);
      else setStatus(next);
      setError(null);
    } catch (failure) {
      setError(errorWords(toProtoError(failure)).message);
    }
  }, [part.client]);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    const timer = window.setInterval(() => {
      if (document.hidden) return;
      void load();
    }, STATUS_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [load]);

  const act = async (action: () => Promise<VaultStatus | undefined>) => {
    setBusy(true);
    try {
      const next = await action();
      if (next) setStatus(next);
      else await load();
    } catch (failure) {
      pushToast({
        title: t("actionFailed"),
        description: errorWords(toProtoError(failure)).message,
        variant: "error",
      });
    } finally {
      setBusy(false);
    }
  };

  if (unsupported) {
    return <p className="q-field-note">{t("unsupported", { computer: part.computer.name })}</p>;
  }
  if (error) {
    return (
      <p className="q-danger text-xs" role="alert">
        {error}
      </p>
    );
  }
  if (!status) {
    return (
      <LoadingState label={t("common:loading")}>
        <SkeletonFields rows={2} />
      </LoadingState>
    );
  }

  return (
    <>
      <div className="q-group">
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("status.label")}</div>
            <div className="s" role="status">
              <StateText status={status} />
            </div>
            {status.state === "waiting_for_key" ? (
              <div className="s">{t("status.waitingForKeyHint")}</div>
            ) : null}
            {status.waiting > 0 ? (
              <div className="s">{t("waiting", { count: status.waiting })}</div>
            ) : null}
            {status.account_on === true && !status.memory_on ? (
              <div className="s">{t("memoryOff")}</div>
            ) : null}
          </div>
          <div className="ctl">
            <Button
              variant="secondary"
              disabled={busy || status.account_on !== true}
              onClick={() => void act(() => syncNow(part.client))}
            >
              {t("syncNow")}
            </Button>
          </div>
        </div>
        {status.this_fingerprint ? (
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("thisKey")}</div>
              <div className="s">{t("thisKeyHint")}</div>
            </div>
            <div className="ctl">
              <span className="q-fingerprint">
                <span className="sr-only">{t("fingerprintLabel")}: </span>
                {status.this_fingerprint}
              </span>
            </div>
          </div>
        ) : null}
      </div>

      {status.notices.length > 0 ? (
        <div className="q-group">
          <div className="q-field">
            <div className="lab">
              {status.notices.map((notice) => (
                <div key={notice.seq} className="s">
                  {t("restored", { title: notice.title, computer: notice.computer })}
                </div>
              ))}
            </div>
            <div className="ctl">
              <Button
                variant="secondary"
                disabled={busy}
                onClick={() => {
                  const last = status.notices[status.notices.length - 1];
                  if (last) void act(() => dismissNotices(part.client, last.seq));
                }}
              >
                {t("dismiss")}
              </Button>
            </div>
          </div>
        </div>
      ) : null}

      {status.trust.length > 0 ? (
        <div className="q-group">
          <h2>{t("trust.title")}</h2>
          <p className="desc">{t("trust.hint")}</p>
          <div className="grid gap-2">
            {status.trust.map((ask) => (
              <TrustAsk
                key={ask.device_id}
                ask={ask}
                busy={busy}
                onDecide={(trust) =>
                  void act(async () => {
                    await decideTrust(part.client, ask.device_id, ask.fingerprint, trust);
                    return undefined;
                  })
                }
              />
            ))}
          </div>
        </div>
      ) : null}

      {status.detached > 0 ? (
        <div className="q-group">
          <div className="q-field">
            <div className="lab">
              <div className="s">{t("detached", { count: status.detached })}</div>
            </div>
            <div className="ctl">
              <Button
                variant="secondary"
                disabled={busy}
                onClick={() =>
                  void act(async () => {
                    const next = await copyIntoAccount(part.client);
                    pushToast({ title: t("copied"), variant: "success" });
                    return next;
                  })
                }
              >
                {t("copyIn")}
              </Button>
            </div>
          </div>
        </div>
      ) : null}

      <ItemList title={t("held.title")} hint={t("held.hint")} items={status.held} />
      <ItemList
        title={t("quarantined.title")}
        hint={t("quarantined.hint")}
        items={status.quarantined}
      />
      {status.unreadable > 0 ? (
        <p className="q-field-note">{t("unreadable", { count: status.unreadable })}</p>
      ) : null}
    </>
  );
}

function StateText({ status }: { status: VaultStatus }) {
  const { t } = useTranslation("sync");
  switch (status.state) {
    case "synced":
      return status.last_synced_at
        ? t("status.syncedAt", { when: formatRelativeTime(status.last_synced_at) })
        : t("status.synced");
    case "syncing":
      return t("status.syncing");
    case "waiting_for_key":
      return t("status.waiting_for_key");
    case "offline":
      return t("status.offline");
    case "failed":
      return t("status.failed");
    case "limited":
      return t("status.limited");
    case "signed_out":
      return t("status.signed_out");
    case "needs_update":
      return t("status.needs_update");
    case "off":
      return t("status.off");
  }
}

function TrustAsk({
  ask,
  busy,
  onDecide,
}: {
  ask: VaultTrustAsk;
  busy: boolean;
  onDecide: (trust: boolean) => void;
}) {
  const { t } = useTranslation("sync");
  const here = answeredHere();
  return (
    <div className="q-conflict q-ask">
      <KeyRoundIcon className="q-icon q-faint" aria-hidden />
      <div className="grow min-w-0">
        <div className="t">{t("trust.ask", { name: ask.name })}</div>
        <div className="q-muted text-xs mt-0.5">{t("trust.body", { name: ask.name })}</div>
        {ask.key_changed ? (
          <div className="q-warn text-xs mt-1">{t("trust.keyChanged")}</div>
        ) : null}
        <div className="q-fingerprint mt-2">
          <span className="sr-only">{t("fingerprintLabel")}: </span>
          {ask.fingerprint}
        </div>
        {here ? (
          <div className="q-acts">
            <Button variant="secondary" disabled={busy} onClick={() => onDecide(false)}>
              {t("trust.no")}
            </Button>
            <Button disabled={busy} onClick={() => onDecide(true)}>
              {t("trust.yes")}
            </Button>
          </div>
        ) : (
          <div className="q-faint text-xs mt-2">{t("trust.localOnly")}</div>
        )}
      </div>
    </div>
  );
}

function ItemList({ title, hint, items }: { title: string; hint: string; items: VaultItem[] }) {
  const { t } = useTranslation(["sync", "instructions"]);
  if (items.length === 0) return null;
  return (
    <div className="q-group">
      <h2>{title}</h2>
      <p className="desc">{hint}</p>
      {items.map((item) => (
        <div className="q-field" key={`${item.kind}:${item.id}`}>
          <div className="lab">
            <div className="t">{item.title || t("held.hidden")}</div>
            <div className="s">
              {t(`kind.${item.kind}`)} ·{" "}
              {item.reason.reason === "secret"
                ? t("held.secret", { kind: t(`instructions:secret.${item.reason.secret}`) })
                : t("held.tooLarge")}
            </div>
          </div>
        </div>
      ))}
    </div>
  );
}
