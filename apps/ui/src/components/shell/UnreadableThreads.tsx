import { useEffect, useLayoutEffect, useRef } from "react";
import { useTranslation } from "react-i18next";

import { LazyModalOverlay, unreadableDialog } from "@/components/shell/lazyDialogs";
import {
  closeUnreadable,
  openUnreadable,
  setUnreadableRoom,
  useUnreadableLine,
  useUnreadableView,
} from "@/features/threads/unreadable";
import { observeResize } from "@/lib/observeResize";

/*
 * "1 conversation could not be read" (ADR-302). The number comes with a computer's
 * answer, long after the list is drawn, so the line only takes room that nothing
 * else has: in the sidebar the free room over the folded sections, which stand at
 * its bottom, or, when the threads fill it, the end of the list past them. On the
 * phone, the room beside New thread that every list ends with.
 */

/** The line's height and the gap under it, as `.q-unreadable-room` gives them. */
const ROOM_PX = 34;

function Line({ count }: { count: number }) {
  const { t } = useTranslation("shell");
  return (
    <button
      type="button"
      className="q-unreadable"
      aria-haspopup="dialog"
      onClick={openUnreadable}
      data-drag-slide=""
    >
      <span>{t("unreadable.line", { count })}</span>
    </button>
  );
}

/** The sidebar's line while there is free room over the folded sections. */
export function UnreadableRoom() {
  const count = useUnreadableLine();
  return count > 0 ? <Room count={count} /> : null;
}

function Room({ count }: { count: number }) {
  const { hasRoom } = useUnreadableView();
  const room = useRef<HTMLDivElement | null>(null);
  useLayoutEffect(() => {
    const element = room.current;
    if (!element) return;
    // It takes what is free, up to the line's room, and pushes nothing.
    const measure = () => setUnreadableRoom(element.getBoundingClientRect().height > ROOM_PX - 1);
    measure();
    const stop = observeResize(element, measure);
    return () => {
      stop();
      setUnreadableRoom(false);
    };
  }, []);
  return (
    <div ref={room} className="q-unreadable-room">
      {hasRoom ? <Line count={count} /> : null}
    </div>
  );
}

/** The line at the end of the list. `isListed`: the list is there, not its skeleton. */
export function UnreadableEnd({ isListed }: { isListed: boolean }) {
  const count = useUnreadableLine();
  const { hasRoom } = useUnreadableView();
  return isListed && count > 0 && !hasRoom ? <Line count={count} /> : null;
}

/** The dialog the line opens. It goes with the list it was opened from. */
export function UnreadableDialogHost() {
  const { t } = useTranslation("shell");
  const { open } = useUnreadableView();
  useEffect(() => closeUnreadable, []);
  return (
    <LazyModalOverlay
      pane={unreadableDialog}
      props={{ open, onClose: closeUnreadable }}
      open={open}
      title={t("unreadable.title")}
      onClose={closeUnreadable}
    />
  );
}
