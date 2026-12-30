import { useEffect, useId, useRef, useState } from "react";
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
import { useApp } from "@/lib/store/appStore";
import {
  COMPUTER_NAME_MAX,
  COMPUTER_NAME_MAX_WIDE,
  type ComputerRef,
  checkComputerName,
  renameComputer,
  renameRoute,
} from "./computerName";
import { useRemote } from "./remoteStore";

/** The computer a rename dialog is open for. */
export type RenameComputerTarget = ComputerRef & { name: string };

/**
 * Renames a computer on every device (ADR-141). The name goes to the computer
 * itself while it is connected here; otherwise through rein-connect, and the
 * computer takes it when it next connects. An empty name gives it its host
 * name again.
 */
export function RenameComputerDialog({
  target,
  onClose,
}: {
  target: RenameComputerTarget | null;
  onClose: () => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const [value, setValue] = useState("");
  const [saving, setSaving] = useState(false);
  const input = useRef<HTMLInputElement | null>(null);
  const inputId = useId();
  const hintId = useId();
  const errorId = useId();
  const open = target !== null;
  const info = useApp((state) => (target?.key ? state.machines[target.key] : undefined));
  const signedIn = useRemote((state) => state.user !== null);
  const relayOnline = useRemote((state) =>
    target?.machineId
      ? state.machines.some((machine) => machine.id === target.machineId && machine.online)
      : false,
  );
  // Where the rename would go, and why, re-read whenever the computer's
  // connection changes; a string, so the selector's answer is stable.
  const route = useApp((state) => {
    if (!target) return null;
    const found = renameRoute(target, state, signedIn, undefined, relayOnline);
    return found.kind === "daemon" ? "daemon" : (`${found.kind}:${found.why}` as const);
  });
  const hostName = info?.hostName ?? null;
  const current = target?.name ?? "";
  // A computer nobody named shows an empty field over its host name.
  const initialValue = hostName !== null && current === hostName ? "" : current;

  // Seed once per opening: a name arriving from another device while this is
  // open must not replace what is being typed.
  const openedFor = useRef<{ id: string } | null>(null);
  useEffect(() => {
    if (!target) {
      openedFor.current = null;
      return;
    }
    const id = `${target.key ?? ""}|${target.machineId ?? ""}`;
    if (openedFor.current?.id === id) return;
    openedFor.current = { id };
    setValue(initialValue);
    setSaving(false);
    const frame = window.requestAnimationFrame(() => input.current?.select());
    return () => window.cancelAnimationFrame(frame);
  }, [target, initialValue]);

  const check = checkComputerName(value);
  const blocked = route?.startsWith("none:") ?? false;
  const unchanged =
    check.ok && (check.name ?? hostName) !== null && (check.name ?? hostName) === current;
  const canSave = open && check.ok && !blocked && !saving;

  const submit = async () => {
    if (!target || !canSave) return;
    if (unchanged) {
      onClose();
      return;
    }
    const opening = openedFor.current;
    setSaving(true);
    const ok = await renameComputer(target, value, current);
    // Closing and reopening while the request travels starts a new edit.
    if (opening !== openedFor.current) return;
    setSaving(false);
    if (ok) onClose();
    else {
      setValue(initialValue);
      input.current?.select();
    }
  };

  // What happens to the name, by why it goes where it goes.
  const note =
    route === "none:olderComputer"
      ? t("hosts.rename.olderComputer", { name: current })
      : route === "none:unreachable"
        ? t("hosts.rename.unreachable", { name: current })
        : route === "relay:olderComputer"
          ? t("hosts.rename.othersOnly", { name: current })
          : route === "relay:offline"
            ? t("hosts.rename.later", { name: current })
            : t("hosts.rename.everywhere");

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent size="sm">
        <DialogHeader>
          <DialogTitle>{t("hosts.rename.title", { name: current })}</DialogTitle>
          <DialogDescription>{note}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <form
            className="flex flex-col gap-1.5"
            onSubmit={(event) => {
              event.preventDefault();
              void submit();
            }}
          >
            <label htmlFor={inputId} className="text-sm text-foreground">
              {t("hosts.rename.field")}
            </label>
            <input
              id={inputId}
              ref={input}
              className="q-input"
              value={value}
              placeholder={hostName ?? undefined}
              autoComplete="off"
              spellCheck={false}
              autoCapitalize="none"
              autoCorrect="off"
              readOnly={saving}
              disabled={blocked}
              aria-invalid={!check.ok || undefined}
              aria-describedby={check.ok ? hintId : errorId}
              onChange={(event) => setValue(event.target.value)}
            />
            {check.ok ? (
              <p id={hintId} className="m-0 text-xs text-muted-foreground">
                {hostName
                  ? t("hosts.rename.hint", { host: hostName })
                  : t("hosts.rename.hintNoHost")}
              </p>
            ) : (
              <p id={errorId} className="m-0 text-xs text-danger" role="alert">
                {t(`hosts.rename.${check.reason}`, {
                  max: COMPUTER_NAME_MAX,
                  wide: COMPUTER_NAME_MAX_WIDE,
                })}
              </p>
            )}
          </form>
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            {t("common:cancel")}
          </Button>
          <Button disabled={!canSave} onClick={() => void submit()}>
            <SwapLabel labels={[t("hosts.rename.save"), t("common:saving")]} on={saving} />
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
