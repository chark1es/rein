import { useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { usePress } from "@/hooks/use-press";
import { copyText } from "@/lib/clipboard";
import type { UnsentWords } from "@/lib/unsentWords";

/** Why it did not get them: it refuses this device, left the account, another pairing replaced it, or nobody can say which one it was. */
type Why = "refuses" | "left" | "replaced" | "unsure";
const BODY = {
  refuses: "body",
  left: "leftBody",
  replaced: "replacedBody",
  unsure: "unsureBody",
} as const;

/** Words the person wrote for a computer that never got them. */
export type Unsent = {
  id: string;
  kind: "reply" | "draft" | "edit" | "comment" | UnsentWords["kind"];
  /** The file it is about. */
  about?: string;
  text: string;
  discard: () => void;
};

/** What was written for a computer that is out of reach, to copy or discard. */
export function UnsentDialog({
  open,
  onOpenChange,
  name,
  why,
  unsent,
  onDiscarded,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  name: string;
  why: Why;
  unsent: Unsent[];
  onDiscarded: () => void;
}) {
  const { t } = useTranslation("shell");
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent size="md">
        <DialogHeader>
          <DialogTitle>{t("hiddenComputer.title", { name })}</DialogTitle>
          <DialogDescription>
            {t(`hiddenComputer.${unsent.length === 0 ? "empty" : BODY[why]}`, { name })}
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          <ul className="flex flex-col gap-3">
            {unsent.map((words) => (
              <UnsentRow
                key={words.id}
                words={words}
                onDiscard={() => {
                  words.discard();
                  onDiscarded();
                }}
              />
            ))}
          </ul>
        </DialogBody>
      </DialogContent>
    </Dialog>
  );
}

function UnsentRow({ words, onDiscard }: { words: Unsent; onDiscard: () => void }) {
  const { t } = useTranslation(["shell", "common"]);
  const [copied, setCopied] = useState(false);
  // The buttons are the same in every row: said with what the row is.
  const about = useId();
  const press = usePress();
  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 1_500);
    return () => clearTimeout(timer);
  }, [copied]);
  const copy = () => {
    // It says so itself when the browser took nothing: these words may be discarded next.
    void copyText(words.text).then(setCopied);
  };
  return (
    <li className="flex flex-col gap-1.5 rounded-lg border border-line p-3">
      <span id={about} className="text-small break-words text-fg-2">
        {t(`hiddenComputer.${words.kind}`)}
        {words.about ? <bdi className="font-mono"> · {words.about}</bdi> : null}
      </span>
      <p className="max-h-48 overflow-y-auto text-sm break-words whitespace-pre-wrap" dir="auto">
        {words.text}
      </p>
      <div className="flex justify-end gap-2">
        <Button
          type="button"
          variant="ghost"
          size="sm"
          aria-describedby={about}
          {...press.button(JSON.stringify([words.id, words.text]), { onClick: onDiscard })}
        >
          {t("hiddenComputer.discard")}
        </Button>
        <Button type="button" variant="secondary" size="sm" aria-describedby={about} onClick={copy}>
          <SwapLabel labels={[t("common:copy"), t("connection.copied")]} on={copied} />
        </Button>
      </div>
    </li>
  );
}
