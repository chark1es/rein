import { AlertCircleIcon, Trash2Icon } from "lucide-react";
import { useId, useRef, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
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
import { rememberNeighbours } from "@/lib/focus";

import { ACCOUNT_DELETE_CONFIRMATION } from "./connect";
import { type RemoteError, remoteErrorText } from "./remoteError";
import { type AccountDeletion, deleteAccount } from "./remoteStore";

const ITEMS = ["account", "devices", "alerts", "usage", "skills", "log"] as const;

/**
 * Settings → Account → Delete account (ADR-068).
 *
 * The dialog says what Connect deletes and what it leaves (the computers' own
 * data and the OrbitID login), and asks for the confirmation word before the
 * button works. A failure keeps the dialog open with the reason; success has
 * already signed this device out.
 */
export function DeleteAccountButton({
  onDone,
  remove = deleteAccount,
}: {
  onDone?: () => void;
  /** The deletion itself; tests pass their own. */
  remove?: () => Promise<AccountDeletion>;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const [open, setOpen] = useState(false);
  const [typed, setTyped] = useState("");
  const [deleting, setDeleting] = useState(false);
  const [error, setError] = useState<RemoteError | null>(null);
  const restoreFocus = useRef<(() => Promise<void>) | null>(null);
  const inputId = useId();
  const confirmed = typed.trim() === ACCOUNT_DELETE_CONFIRMATION;

  const change = (next: boolean) => {
    // Closing mid-request would hide its outcome; the request decides.
    if (deleting) return;
    setOpen(next);
    if (!next) {
      setTyped("");
      setError(null);
      void restoreFocus.current?.();
    }
  };

  const submit = async () => {
    if (!confirmed || deleting) return;
    setDeleting(true);
    setError(null);
    const result = await remove();
    setDeleting(false);
    if (!result.ok) {
      setError(result.error);
      return;
    }
    setOpen(false);
    setTyped("");
    onDone?.();
  };

  return (
    <>
      <button
        type="button"
        className="q-btn danger"
        onClick={(event) => {
          restoreFocus.current = rememberNeighbours(event.currentTarget);
          setOpen(true);
        }}
      >
        <Trash2Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        {t("account.delete.label")}
      </button>
      <Dialog open={open} onOpenChange={change}>
        <DialogContent size="sm">
          <DialogHeader>
            <DialogTitle>{t("account.delete.title")}</DialogTitle>
            <DialogDescription>{t("account.delete.intro")}</DialogDescription>
          </DialogHeader>
          <DialogBody>
            <ul className="m-0 list-disc pl-5 text-sm text-foreground">
              {ITEMS.map((item) => (
                <li key={item}>{t(`account.delete.items.${item}`)}</li>
              ))}
            </ul>
            <p className="m-0 text-sm text-muted-foreground">{t("account.delete.kept")}</p>
            <form
              className="flex flex-col gap-1.5"
              onSubmit={(event) => {
                event.preventDefault();
                void submit();
              }}
            >
              <label htmlFor={inputId} className="text-sm text-foreground">
                <Trans
                  t={t}
                  i18nKey="account.delete.typeLabel"
                  values={{ word: ACCOUNT_DELETE_CONFIRMATION }}
                  components={{ code: <span className="q-mono" /> }}
                />
              </label>
              <input
                id={inputId}
                className="q-input"
                value={typed}
                autoComplete="off"
                autoCapitalize="characters"
                autoCorrect="off"
                spellCheck={false}
                disabled={deleting}
                onChange={(event) => setTyped(event.target.value)}
              />
            </form>
            {error ? (
              <div className="q-banner err wrap q-signin-err" role="alert" style={{ margin: 0 }}>
                <AlertCircleIcon className="q-icon s14 ic" strokeWidth={1.5} aria-hidden />
                <div className="grow">
                  <b>{t("account.delete.failed")}</b>
                  <div>{remoteErrorText(error)}</div>
                </div>
              </div>
            ) : null}
          </DialogBody>
          <DialogFooter>
            <Button variant="ghost" disabled={deleting} onClick={() => change(false)}>
              {t("common:cancel")}
            </Button>
            <Button
              variant="destructive"
              disabled={!confirmed || deleting}
              onClick={() => void submit()}
            >
              <SwapLabel
                labels={[t("account.delete.confirm"), t("account.delete.deleting")]}
                on={deleting}
              />
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  );
}
