import { KeyRoundIcon } from "lucide-react";
import {
  type ComponentProps,
  useEffect,
  useMemo,
  useReducer,
  useState,
  useSyncExternalStore,
} from "react";
import { useTranslation } from "react-i18next";

import { LazyModalOverlay, unsentDialog } from "@/components/shell/lazyDialogs";
import { machineName } from "@/hooks/use-inbox-input";
import { useLatest } from "@/hooks/use-latest";
import { drafts, subscribeDraftChanges } from "@/lib/drafts";
import {
  dropOldDraft,
  type IsAsked,
  isAfter,
  oldEntries,
  onKeptTaken,
  splitHost,
  storedHost,
} from "@/lib/keptHost";
import type { UnsureHost } from "@/lib/oldHosts";
import {
  connectedMachines,
  discardUndeliveredReply,
  reachableOwners,
  sliceFor,
  type UndeliveredReply,
  undeliveredReplies,
  useApp,
} from "@/lib/store/appStore";
import { hereSince, signedOutElsewhere } from "@/lib/store/cache/instance";
import { useUnsentWork } from "@/lib/store/cache/keptWork";
import { keptComputers, ownersOf } from "@/lib/store/keptComputers";
import { LOCAL_MACHINE } from "@/lib/store/machines";
import { keptDataAccess, onRefusalsChange, type Refusal, useRefusals } from "@/lib/store/refusals";
import type { Unsent, UnsentDialog } from "./UnsentDialog";

/** What was written for one computer, besides its replies, and is out of reach. */
type Asked = {
  /** What its data is kept under. */
  target: string;
  /** Whose words: the hosts they are kept under, as one string (`JSON.stringify`). */
  owners: string;
  /** The host an older build kept them under, by its name alone. */
  bare: string | null;
  /** Only what was written there after this ({@link UnsureHost.since}), entry by entry. */
  since?: number;
  replies: readonly UndeliveredReply[];
  discardReply: (id: string) => void;
};

function useUnsent({ target, owners, bare, since = 0, replies, discardReply }: Asked): {
  unsent: Unsent[];
  changed: () => void;
} {
  const [changes, changed] = useReducer((count: number) => count + 1, 0);
  const [words, setWords] = useState<typeof import("@/lib/unsentWords") | null>(null);
  const isAskedHost = useLatest((host: string) => {
    const { owner } = splitHost(host);
    return owner === null ? host === bare : (JSON.parse(owners) as string[]).includes(owner);
  });
  useEffect(() => {
    // What is typed for another computer changes nothing here, and is not read again.
    const changedAt = (host: string) => {
      if (isAskedHost.current(host)) changed();
    };
    const stops = [
      subscribeDraftChanges(({ host }) => changedAt(host)),
      // A box can take words over as it renders.
      onKeptTaken(() => queueMicrotask(changed)),
    ];
    let isShown = true;
    // Only for a computer that is out of reach: the first screen has no other use for it.
    void import("@/lib/unsentWords").then(
      (module) => {
        if (!isShown) return;
        stops.push(module.onUnsentWords(changedAt));
        setWords(module);
      },
      () => undefined,
    );
    return () => {
      isShown = false;
      for (const stop of stops) stop();
    };
  }, []);
  const { unsent: work, discard } = useUnsentWork(target);
  const discardWaiting = useLatest(discardReply);
  // biome-ignore lint/correctness/useExhaustiveDependencies: `changes` says the words are others now.
  const unsent = useMemo(() => {
    const own = new Set(JSON.parse(owners) as string[]);
    const isAsked: IsAsked = (slot, at) => {
      const { owner } = splitHost(slot.host);
      if (owner !== null) return own.has(owner);
      return slot.host === bare && (at === undefined || isAfter(at, since));
    };
    return [
      ...replies.map(
        ({ id, text }): Unsent => ({
          id,
          kind: "reply",
          text,
          discard: () => discardWaiting.current(id),
        }),
      ),
      ...drafts.slots
        .all(isAsked)
        .filter(({ text }) => text.trim() !== "")
        .map(
          (draft): Unsent => ({
            id: `${draft.scope} ${draft.host} ${draft.target}`,
            kind: "draft",
            text: draft.text,
            discard: () => {
              const slot = { ...draft, host: storedHost(draft.host) };
              // An old one's files and chips would else come to the next empty box.
              const isGone = drafts.slots.clearIfRevision(slot, draft.revision);
              if (isGone && splitHost(draft.host).owner === null) dropOldDraft(draft);
            },
          }),
        ),
      ...(words?.unsentWordsOf(isAsked) ?? []),
      ...work.map(
        (kept): Unsent => ({
          id: kept.id,
          kind: kept.kind === "ide-edit" ? "edit" : "comment",
          about: kept.about,
          text: kept.text,
          discard: () => discard(kept),
        }),
      ),
    ];
  }, [replies, owners, bare, since, changes, words, work, discard, discardWaiting]);
  return { unsent, changed };
}

const NO_HOSTS: readonly UnsureHost[] = [];

/**
 * The hosts whose words cannot be tied to one computer (`lib/oldHosts.ts`), which
 * is loaded only when there can be any.
 */
function useUnsureHosts(): readonly UnsureHost[] {
  const [hosts, setHosts] = useState(NO_HOSTS);
  // Another computer in front may be one that gave way to it at its address.
  const front = useApp((state) => state.localHostId);
  const isNeeded = useMemo(
    () =>
      front !== undefined &&
      (oldEntries().length > 0 || Object.values(keptComputers()).some(({ replaced }) => replaced)),
    [front],
  );
  useEffect(() => {
    if (!isNeeded) return;
    let stop: (() => void) | null = null;
    let isShown = true;
    void import("@/lib/oldHosts").then(
      ({ onUnsureHosts, unsureHosts }) => {
        if (!isShown) return;
        const look = () =>
          setHosts((before) => {
            const next = unsureHosts();
            return JSON.stringify(next) === JSON.stringify(before) ? before : next;
          });
        stop = onUnsureHosts(look);
        look();
      },
      () => undefined,
    );
    return () => {
      isShown = false;
      stop?.();
    };
  }, [isNeeded]);
  return hosts;
}

/**
 * The computers that refuse this device (ADR-297): that their threads are
 * hidden and why, and the way to what was written for them and never sent. One
 * that left the account, or whose pairing another one replaced, stands here only
 * for such words (ADR-309, ADR-321). So do words that nobody can tell whose they
 * are (ADR-323).
 * The one in front is named by the connection notice already, so here it
 * stands only for such words. It sits after the thread list, with the other
 * late notices (ADR-299).
 *
 * None in a window whose session another one ended: the words kept here are the next
 * session's by then, and this one's refusals say nothing of them.
 */
export function HiddenComputers() {
  const refusals = useRefusals();
  const unsure = useUnsureHosts();
  const isOver = useSyncExternalStore(onRefusalsChange, signedOutElsewhere, signedOutElsewhere);
  if (isOver) return null;
  return (
    <>
      {Object.entries(refusals).map(([target, refusal]) => (
        <HiddenComputer
          key={target}
          target={target}
          refusal={refusal}
          isBareUnsure={unsure.some(({ host }) => host === refusal.host)}
        />
      ))}
      {unsure.map((each) => (
        <UnsureWords key={each.host} {...each} />
      ))}
    </>
  );
}

const NO_REPLIES: readonly UndeliveredReply[] = [];
const nothing = () => undefined;

function UnsureWords({ host, name, since }: UnsureHost) {
  const { t } = useTranslation("shell");
  const { owner } = splitHost(host);
  const { unsent, changed } = useUnsent({
    target: "",
    owners: JSON.stringify(owner === null ? [] : [owner]),
    bare: owner === null ? host : null,
    since,
    replies: NO_REPLIES,
    discardReply: nothing,
  });
  return (
    <UnsentBanner
      name={name}
      headline={t("hiddenComputer.unsure", { name })}
      body={t("hiddenComputer.unsureKept")}
      why="unsure"
      unsent={unsent}
      onDiscarded={changed}
      isWanted={false}
    />
  );
}

function HiddenComputer({
  target,
  refusal,
  isBareUnsure,
}: {
  target: string;
  refusal: Refusal;
  /** What is kept under its host's name alone is offered as nobody's. */
  isBareUnsure: boolean;
}) {
  const { t } = useTranslation("shell");
  const { computer, host } = refusal;
  const replies = useApp(() => undeliveredReplies(computer, target));
  // Reached another way, its words are where they were.
  const owners = useApp((state) => {
    const reachable = reachableOwners(state);
    return JSON.stringify(ownersOf(target).filter((owner) => !reachable.includes(owner)));
  });
  // What an older build kept is by host name, which another computer can share: it
  // is then still within reach there. Once somebody signed out here it can be another
  // person's as well, which only `lib/oldHosts.ts` tells apart.
  const shared = useApp((state) =>
    connectedMachines(state).some(
      (key) => keptDataAccess(key) === "use" && sliceFor(key, state)?.localHostId === host,
    ),
  );
  const { unsent, changed } = useUnsent({
    target,
    owners,
    bare: shared || isBareUnsure || hereSince() !== null ? null : host,
    replies,
    discardReply: (id) => discardUndeliveredReply(computer, id, target),
  });
  const front = useApp((state) => state.focus === refusal.computer);
  const kept = useApp((state) => connectedMachines(state).includes(refusal.computer));
  const left = refusal.left === true;
  // A replaced pairing goes by its key, which says nothing to a person.
  const name = machineName(
    refusal.replaced ? LOCAL_MACHINE : refusal.computer,
    refusal.name || undefined,
  );
  const gone = keptDataAccess(refusal.computer) === "delete";
  const headline = refusal.replaced
    ? "hiddenComputer.replaced"
    : left
      ? "hiddenComputer.left"
      : "connection.headline.authExpired";
  return (
    <UnsentBanner
      name={name}
      headline={t(headline, { name })}
      body={t(`hiddenComputer.${left ? "leftKept" : gone ? "deleted" : "hidden"}`)}
      why={refusal.replaced ? "replaced" : left ? "left" : "refuses"}
      unsent={unsent}
      onDiscarded={changed}
      isWanted={!left && !front && kept}
    />
  );
}

/** One notice, with the way to its words. Without any it stands only where it `isWanted`. */
function UnsentBanner({
  name,
  headline,
  body,
  why,
  unsent,
  onDiscarded,
  isWanted,
}: {
  name: string;
  headline: string;
  body: string;
  why: ComponentProps<typeof UnsentDialog>["why"];
  unsent: Unsent[];
  onDiscarded: () => void;
  isWanted: boolean;
}) {
  const { t } = useTranslation("shell");
  const [open, setOpen] = useState(false);
  if (unsent.length === 0 && !isWanted && !open) return null;
  return (
    <div className="q-banner wrap q-side-banner">
      <span className="ic">
        <KeyRoundIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      </span>
      <span className="grow">
        <b>{headline}</b> {body}
      </span>
      {unsent.length > 0 ? (
        <button
          type="button"
          className="q-btn ghost q-inline-end"
          style={{ height: 24 }}
          onClick={() => setOpen(true)}
        >
          {t("hiddenComputer.unsent", { count: unsent.length })}
        </button>
      ) : null}
      <LazyModalOverlay
        pane={unsentDialog}
        open={open}
        title={t("hiddenComputer.title", { name })}
        onClose={() => setOpen(false)}
        props={{ open, onOpenChange: setOpen, name, why, unsent, onDiscarded }}
      />
    </div>
  );
}
