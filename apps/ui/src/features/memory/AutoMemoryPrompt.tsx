import "@/styles/memory.css";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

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
import { Switch } from "@/components/ui/switch";
import { useOwnDaemon } from "@/features/remote/ownDaemon";
import type { MemorySettingsView } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { pushToast } from "@/lib/toast";

import { importSummary } from "./MemoryTransfer";
import { sendMemoryTo, useMemory } from "./store";
import { importMemory } from "./textStore";

async function readSettings(client: ReinClient): Promise<MemorySettingsView> {
  const body = await sendMemoryTo(client, { type: "get_settings" });
  // i18n-ignore-next-line: a reply of the wrong type is a daemon bug
  if (body.type !== "memory_settings") throw new Error(body.type);
  return body.settings;
}

async function answer(client: ReinClient, replace: boolean): Promise<void> {
  const body = await sendMemoryTo(client, {
    type: "set_settings",
    update: { replace_claude_auto_memory: replace },
  });
  // i18n-ignore-next-line: a reply of the wrong type is a daemon bug
  if (body.type !== "memory_settings") throw new Error(body.type);
}

/**
 * "Use rein memory instead of Claude's own auto-memory?" (DESIGN DL-20),
 * asked once per computer when memory is on: only in the desktop app, about
 * the daemon it runs, which is where Claude Code keeps its memory. A phone or
 * a browser has no local Claude, so it never asks. Import and switch brings
 * Claude's notes in as suggestions and turns the switch on; Keep both, or
 * closing the question, turns it off. Either way it is not asked again, and
 * Settings → Memory keeps the switch.
 */
export function AutoMemoryQuestion() {
  const { t } = useTranslation(["memory", "common"]);
  const own = useOwnDaemon();
  const client = own?.client ?? null;
  // The computer in front's memory switch: turning memory on there (this
  // computer, usually) is when to look again.
  const frontOn = useMemory((state) => state.settings?.settings.enabled === true);
  const [ask, setAsk] = useState(false);
  const [busy, setBusy] = useState(false);

  // biome-ignore lint/correctness/useExhaustiveDependencies: memory turned on in front asks again
  useEffect(() => {
    if (!client) {
      setAsk(false);
      return;
    }
    let live = true;
    readSettings(client)
      .then((view) => {
        if (!live) return;
        const unanswered =
          view.settings.replace_claude_auto_memory === null ||
          view.settings.replace_claude_auto_memory === undefined;
        setAsk(view.settings.enabled && unanswered && view.editable);
      })
      .catch(() => live && setAsk(false));
    return () => {
      live = false;
    };
  }, [client, frontOn]);

  if (!client) return null;

  const keepBoth = async () => {
    setAsk(false);
    try {
      await answer(client, false);
    } catch (error) {
      pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" });
    }
  };

  const importAndSwitch = async () => {
    setBusy(true);
    try {
      try {
        const report = await importMemory({ kind: "claude_code" }, false, client);
        pushToast({ title: importSummary(t, report), variant: "success" });
      } catch (error) {
        // Nothing to import still switches: the person chose rein memory.
        pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" });
      }
      await answer(client, true);
      setAsk(false);
    } catch (error) {
      pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" });
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      open={ask}
      onOpenChange={(next) => {
        if (!next && !busy) void keepBoth();
      }}
    >
      <DialogContent size="sm">
        <DialogHeader>
          <DialogTitle>{t("autoMemory.title")}</DialogTitle>
          <DialogDescription>{t("autoMemory.body")}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <p className="q-mem-fine">{t("autoMemory.switchHint")}</p>
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" disabled={busy} onClick={() => void keepBoth()}>
            {t("autoMemory.keep")}
          </Button>
          <Button
            disabled={busy}
            aria-busy={busy || undefined}
            onClick={() => void importAndSwitch()}
          >
            {t("autoMemory.switch")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/**
 * Settings → Memory's switch for one computer: rein memory instead of Claude
 * Code's auto-memory in the threads rein runs there.
 */
export function AutoMemoryField({
  value,
  editable,
  onChange,
}: {
  value: boolean;
  editable: boolean;
  onChange: (next: boolean) => Promise<void>;
}) {
  const { t } = useTranslation("memory");
  const [saving, setSaving] = useState(false);
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t">{t("autoMemory.setting")}</div>
        <div className="s">{t("autoMemory.settingHint")}</div>
      </div>
      <div className="ctl">
        <Switch
          checked={value}
          aria-label={t("autoMemory.setting")}
          disabled={!editable || saving}
          onCheckedChange={() => {
            setSaving(true);
            void onChange(!value).finally(() => setSaving(false));
          }}
        />
      </div>
    </div>
  );
}
