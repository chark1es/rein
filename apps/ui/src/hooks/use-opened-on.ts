import { useEffect, useState } from "react";

import { useLatest } from "@/hooks/use-latest";
import { i18n } from "@/lib/i18n";
import { pushToast, useApp } from "@/lib/store/appStore";
import { isInFront, type OpenedOn, openedOn } from "@/lib/store/openedOn";

/**
 * Binds a dialog to the computer it is opened for, for as long as it is `open`. True once
 * another one is there. With `onGone` the dialog goes then, and a notice says why, also
 * where the list it was opened from goes first. One that holds typed words stays without
 * it: it says so itself, and sends nothing.
 */
export function useOpenedOn(open: boolean, onGone?: () => void): boolean {
  const [at, setAt] = useState<{ open: boolean; on: OpenedOn | null }>({ open: false, on: null });
  if (open !== at.open) setAt({ open, on: open ? openedOn() : null });
  const { on } = at;
  // Opened before anybody had answered, it is for the first one that does.
  const answering = useApp(() => (on && !on.computer ? on.client.computer : 0));
  if (on && !on.computer && answering) setAt({ open, on: { ...on, computer: answering } });
  const isGone = useApp(() => on !== null && !isInFront(on));
  const gone = useLatest(onGone);
  useEffect(() => {
    if (isGone) gone.current?.();
  }, [isGone]);
  useEffect(() => {
    if (!on) return;
    return () => {
      if (!gone.current || isInFront(on)) return;
      gone.current();
      pushToast({
        title: i18n.t("shell:computerReplaced.title"),
        description: i18n.t("shell:computerReplaced.closed"),
      });
    };
  }, [on]);
  return isGone;
}
