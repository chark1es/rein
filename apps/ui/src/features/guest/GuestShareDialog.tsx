import "@/styles/viewParts.css";

import { CheckIcon, CopyIcon, LinkIcon, LoaderCircleIcon, ShieldIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { useNow } from "@/hooks/use-now";
import { formatDateTime, i18n } from "@/lib/i18n";
import { formatDuration } from "@/lib/i18n/durations";
import { pushToast, useApp } from "@/lib/store/appStore";
import {
  closeGuestShare,
  copyGuestLink,
  guestErrorText,
  loadGuestSharing,
  setGuestLinksEnabled,
  shareThreadWithGuest,
  stopGuestSharing,
  useGuest,
} from "./guestStore";

/** Whether a guest URL names this machine's own loopback. */
function isLoopbackLink(url: string): boolean {
  try {
    const host = new URL(url).hostname.replace(/^\[|\]$/g, "").toLowerCase();
    return host === "localhost" || host === "::1" || /^127\.\d+\.\d+\.\d+$/.test(host);
  } catch {
    return false;
  }
}

/** When a guest link stops working, to the minute within a day. */
export function expiryText(expiresAt: string, now: number): string {
  const left = new Date(expiresAt).getTime() - now;
  if (!Number.isFinite(left) || left <= 0) return i18n.t("dialogs:guest.expired");
  const minutes = Math.max(1, Math.round(left / 60_000));
  if (minutes < 24 * 60) {
    return i18n.t("dialogs:guest.expiresIn", { duration: formatDuration(minutes * 60_000) });
  }
  return i18n.t("dialogs:guest.expiresAt", { date: formatDateTime(expiresAt) });
}

/** One thread's dialog: what is on its way for it never blocks another thread's. */
export function GuestShareDialog() {
  return <GuestShare key={useGuest().dialogThreadId ?? ""} />;
}

function GuestShare() {
  const { t } = useTranslation(["dialogs", "common", "thread"]);
  const threadId = useGuest().dialogThreadId;
  const sharing = useGuest().sharing[threadId ?? ""];
  const loading = useGuest().sharingLoading[threadId ?? ""] ?? false;
  const creating = useGuest().creating[threadId ?? ""] ?? false;
  const stopping = useGuest().stopping[threadId ?? ""] ?? false;
  const settingsEnabled = useGuest().settingsEnabled;
  const settingsSaving = useGuest().settingsSaving;
  const error = useGuest().error;
  const thread = useApp((app) => (threadId ? app.threads[threadId] : undefined));
  const now = useNow(30_000);
  const [copied, setCopied] = useState(false);
  const [busy, setBusy] = useState<"settings" | "create" | "stop" | null>(null);

  useEffect(() => {
    if (!threadId) return;
    setCopied(false);
  }, [threadId]);

  useEffect(() => {
    if (threadId) void loadGuestSharing(threadId);
  }, [threadId]);

  const open = Boolean(threadId && thread);
  const link = sharing?.link ?? null;

  const copy = async () => {
    if (!link) return;
    const ok = await copyGuestLink(link);
    if (ok) {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1800);
    } else {
      pushToast({
        variant: "info",
        title: t("guest.copyFallback.title"),
        description: t("guest.copyFallback.description"),
      });
    }
  };

  const create = async () => {
    if (!threadId) return;
    setBusy("create");
    const created = await shareThreadWithGuest(threadId);
    setBusy(null);
    if (created) setCopied(false);
  };

  const errorNote = error ? (
    <p className="q-danger m-0 text-xs" role="alert">
      {guestErrorText(error)}
    </p>
  ) : null;

  return (
    <Dialog open={open} onOpenChange={(value) => (value ? undefined : closeGuestShare())}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("guest.title")}</DialogTitle>
          <DialogDescription>{t("guest.description")}</DialogDescription>
        </DialogHeader>

        {!thread || !threadId ? null : settingsEnabled === false ? (
          <>
            <DialogBody>
              <div className="q-guest-off">
                <ShieldIcon className="q-icon" strokeWidth={1.5} aria-hidden />
                <div>
                  <div className="font-medium">{t("guest.off.title")}</div>
                  <p className="q-muted mt-0.5 mb-0">{t("guest.off.body")}</p>
                </div>
              </div>
              {errorNote}
            </DialogBody>
            <DialogFooter>
              <Button variant="ghost" onClick={closeGuestShare}>
                {t("common:close")}
              </Button>
              <Button
                variant="secondary"
                disabled={busy === "settings" || settingsSaving}
                onClick={async () => {
                  setBusy("settings");
                  const next = await setGuestLinksEnabled(true);
                  setBusy(null);
                  if (next) await loadGuestSharing(threadId);
                }}
              >
                <SwapLabel
                  labels={[t("guest.off.turnOn"), t("common:saving")]}
                  on={busy === "settings" || settingsSaving}
                />
              </Button>
            </DialogFooter>
          </>
        ) : (
          <>
            <DialogBody className="gap-3.5">
              <div className="q-field" style={{ padding: 0, border: 0 }}>
                <div className="lab">
                  <div className="t">{t("guest.thread")}</div>
                  <div className="s" dir="auto">
                    {thread.title}
                  </div>
                </div>
              </div>

              {loading && !sharing ? (
                <LoadingState label={t("guest.reading")} bodyClassName="grid gap-1.5">
                  <Skeleton width={56} height={8} style={{ marginBlock: 3 }} />
                  <div className="flex gap-2">
                    <Skeleton shape="block" height={30} className="flex-1" />
                    <Skeleton shape="block" width={30} height={30} />
                  </div>
                </LoadingState>
              ) : link ? (
                <>
                  <div className="grid gap-1.5">
                    <span className="q-faint text-xs">{t("guest.link")}</span>
                    {link.url ? (
                      <div className="flex gap-2">
                        <input
                          id="guest-link-url"
                          aria-label={t("guest.linkLabel")}
                          className="q-input q-mono text-xs"
                          value={link.url}
                          readOnly
                          onFocus={(event) => event.currentTarget.select()}
                        />
                        <Button
                          variant={copied ? "secondary" : "default"}
                          onClick={() => void copy()}
                          aria-live="polite"
                        >
                          {copied ? (
                            <CheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                          ) : (
                            <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                          )}
                          <SwapLabel labels={[t("common:copy"), t("common:copied")]} on={copied} />
                        </Button>
                      </div>
                    ) : link.no_serving_listener ? (
                      <p className="q-danger m-0 text-sm" role="note">
                        {t("guest.noListener")}
                      </p>
                    ) : (
                      <p className="q-muted m-0 text-sm">{t("guest.noUrl")}</p>
                    )}
                    <div className="q-faint text-xs tabular-nums">
                      {expiryText(link.expires_at, now)}
                      {link.no_serving_listener ? null : (
                        <> · {link.bound ? t("guest.bound") : t("guest.unbound")}</>
                      )}
                    </div>
                    {link.url && isLoopbackLink(link.url) ? (
                      <p className="q-danger m-0 text-xs" role="note">
                        {t("guest.loopback")}
                      </p>
                    ) : null}
                  </div>
                  <p className="q-muted m-0 text-sm">{t("guest.sees")}</p>
                </>
              ) : (
                <p className="q-muted m-0 text-sm">{t("guest.anyone")}</p>
              )}
              {errorNote}
            </DialogBody>
            {loading && !sharing ? null : link ? (
              <DialogFooter>
                <Button
                  variant="destructive"
                  disabled={stopping || creating || busy !== null}
                  onClick={async () => {
                    setBusy("stop");
                    await stopGuestSharing(threadId);
                    setBusy(null);
                  }}
                >
                  <SwapLabel
                    labels={[t("guest.stop"), t("thread:header.stopping")]}
                    on={stopping}
                  />
                </Button>
                <Button
                  variant="secondary"
                  disabled={creating || stopping || busy !== null}
                  onClick={() => void create()}
                >
                  {creating ? (
                    <LoaderCircleIcon className="animate-spin" aria-hidden />
                  ) : (
                    <LinkIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  )}
                  {t("guest.newLink")}
                </Button>
              </DialogFooter>
            ) : (
              <DialogFooter>
                <Button variant="ghost" onClick={closeGuestShare}>
                  {t("common:cancel")}
                </Button>
                <Button disabled={creating || busy !== null} onClick={() => void create()}>
                  {creating ? (
                    <LoaderCircleIcon className="animate-spin" aria-hidden />
                  ) : (
                    <LinkIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  )}
                  {t("guest.create")}
                </Button>
              </DialogFooter>
            )}
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
