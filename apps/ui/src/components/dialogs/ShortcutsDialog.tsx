import { Trans, useTranslation } from "react-i18next";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { ENTER, ESC, KeyCaps, SHIFT, ShortcutCaps } from "@/components/ui/kbd";

import type { CaptureShortcutState } from "@/features/capture/shortcut";
import { useCaptureShortcut } from "@/features/capture/useCaptureShortcut";
import { commandGroupName, commandName } from "@/lib/keybindingLabels";
import { COMMAND_GROUPS, COMMANDS, chordKeys } from "@/lib/keybindings";
import { closeShortcuts, navigate, useApp } from "@/lib/store/appStore";

type TypingKey =
  | "send"
  | "newLine"
  | "recall"
  | "forward"
  | "mention"
  | "command"
  | "moveMenu"
  | "insert"
  | "closeMenu"
  | "closeDialog"
  | "acceptSuggestion"
  | "dismissSuggestion";

/** Keys that edit text rather than run commands. Keycaps read the same in every language. */
const TYPING: Array<[TypingKey, string[]]> = [
  ["send", [ENTER]],
  ["newLine", [SHIFT, ENTER]],
  ["recall", ["↑"]],
  ["forward", ["↓"]],
  ["mention", ["@"]],
  ["command", ["/"]],
  ["moveMenu", ["↑", "↓"]],
  ["insert", [ENTER, "Tab"]],
  ["closeMenu", [ESC]],
  ["closeDialog", [ESC]],
  // A suggested next prompt in the empty composer (ADR-143).
  ["acceptSuggestion", ["Tab", "→"]],
  ["dismissSuggestion", [ESC]],
];

/** Why the desktop's capture keys are not rein's to claim, under the row. */
function CaptureShortcutNote({ state }: { state: CaptureShortcutState }) {
  const { t } = useTranslation("commands");
  if (state.kind === "clash") {
    return (
      <p className="m-0 pb-2 text-xs" style={{ color: "var(--danger)" }}>
        {t("shortcutsDialog.captureClash", { command: commandName(state.command) })}
      </p>
    );
  }
  if (state.kind === "unverified") {
    return <p className="m-0 pb-2 text-xs text-fg-3">{t("shortcutsDialog.captureUnverified")}</p>;
  }
  return null;
}

/** The capture shortcut's row value: the keys when they work, else why not. */
function CaptureShortcutValue({ state }: { state: CaptureShortcutState }) {
  const { t } = useTranslation(["commands", "settings"]);
  switch (state.kind) {
    case "live":
      return state.desktop || !state.chord ? (
        <span className="text-fg-2">{state.desktop}</span>
      ) : (
        <KeyCaps value={chordKeys(state.chord).join(" ")} />
      );
    case "clash":
      return <span style={{ color: "var(--danger)" }}>{state.desktop}</span>;
    case "unverified":
      return <span className="text-fg-2">{state.desktop}</span>;
    case "pending":
      return <span className="text-fg-3">{t("shortcutsDialog.capturePending")}</span>;
    default:
      return <span className="text-fg-3">{t("settings:shortcuts.notSet")}</span>;
  }
}

export function ShortcutsDialog() {
  const open = useApp((state) => state.ui.shortcutsOpen);
  const { t } = useTranslation(["commands", "settings"]);
  // The desktop app's one global shortcut (ADR-154), while capture is on.
  const captureShortcut = useCaptureShortcut(open);

  return (
    <Dialog open={open} onOpenChange={(value) => (value ? undefined : closeShortcuts())}>
      <DialogContent size="lg" initialFocus="content">
        <DialogHeader>
          <DialogTitle>{commandName("shortcuts.open")}</DialogTitle>
          <DialogDescription>
            <Trans
              t={t}
              i18nKey="shortcutsDialog.description"
              components={{
                settings: (
                  <button
                    type="button"
                    className="q-link"
                    onClick={() => {
                      closeShortcuts();
                      navigate({
                        kind: "placeholder",
                        surface: "settings",
                        path: "/settings/shortcuts",
                      });
                    }}
                  />
                ),
              }}
            />
          </DialogDescription>
        </DialogHeader>

        {/* Newspaper columns: the groups differ a lot in length, and a grid
            would leave a hole beside each short one. */}
        <DialogBody>
          <div className="gap-x-6 sm:columns-2 [&>section]:mb-5 [&>section]:break-inside-avoid">
            {COMMAND_GROUPS.map((group) => (
              <section key={group} className="flex flex-col gap-1">
                <h3 className="m-0 text-xs font-medium text-muted-foreground">
                  {commandGroupName(group)}
                </h3>
                <dl className="m-0 divide-y divide-border">
                  {COMMANDS.filter((command) => command.group === group).map((command) => {
                    const label = commandName(command.id);
                    return (
                      <div key={command.id} className="flex h-8 items-center justify-between gap-2">
                        <dt className="truncate text-sm text-fg-2" title={label}>
                          {label}
                        </dt>
                        <dd className="m-0 shrink-0">
                          <ShortcutCaps
                            command={command.id}
                            unset={t("settings:shortcuts.notSet")}
                          />
                        </dd>
                      </div>
                    );
                  })}
                </dl>
              </section>
            ))}
            <section className="flex flex-col gap-1">
              <h3 className="m-0 text-xs font-medium text-muted-foreground">
                {t("shortcutsDialog.whileTyping")}
              </h3>
              <dl className="m-0 divide-y divide-border">
                {TYPING.map(([key, keys]) => {
                  const label = t(`shortcutsDialog.typing.${key}`);
                  return (
                    <div key={key} className="flex h-8 items-center justify-between gap-2">
                      <dt className="truncate text-sm text-fg-2" title={label}>
                        {label}
                      </dt>
                      <dd className="m-0 shrink-0">
                        <KeyCaps value={keys.join(" ")} />
                      </dd>
                    </div>
                  );
                })}
              </dl>
            </section>
            {captureShortcut ? (
              <section className="flex flex-col gap-1">
                <h3 className="m-0 text-xs font-medium text-muted-foreground">
                  {t("shortcutsDialog.everywhere")}
                </h3>
                <dl className="m-0 divide-y divide-border">
                  <div>
                    <div className="flex h-8 items-center justify-between gap-2">
                      <dt className="shrink-0 text-sm text-fg-2">
                        {t("shortcutsDialog.captureWindow")}
                      </dt>
                      <dd className="m-0 min-w-0 truncate text-right text-sm">
                        <CaptureShortcutValue state={captureShortcut} />
                      </dd>
                    </div>
                    <CaptureShortcutNote state={captureShortcut} />
                  </div>
                </dl>
              </section>
            ) : null}
          </div>
        </DialogBody>
      </DialogContent>
    </Dialog>
  );
}
