/**
 * The load notice (ADR-140): a calm note at the bottom of the sidebar, and a
 * pill at the bottom of the phone's inbox, while a computer is short of
 * memory or disk space or is overloaded.
 *
 * Loaded on first use (`LoadGate.tsx`): the startup bundle only asks the
 * store whether any computer warns. It names the computer while more than
 * one is connected, lists the agents using the most with a Stop for each,
 * and can be hidden on this device until the problem clears, for an hour or
 * until tomorrow.
 */

import "./loadNotice.css";

import {
  ChevronDownIcon,
  CpuIcon,
  HardDriveIcon,
  MemoryStickIcon,
  MoreHorizontalIcon,
} from "lucide-react";
import { type PointerEvent, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import {
  Menu,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuTrigger,
} from "@/components/ui/menu";
import {
  Sheet,
  SheetBody,
  SheetContent,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
} from "@/components/ui/sheet";
import type { HostLoad, LoadAgent, LoadLevel } from "@/gen";
import { machineName } from "@/hooks/use-inbox-input";
import { useNow } from "@/hooks/use-now";
import { toProtoError } from "@/lib/client/errors";
import { harnessLabel } from "@/lib/entities";
import { formatList, formatNumber, i18n } from "@/lib/i18n";
import { openThread, summaryOf, threadTarget, useApp } from "@/lib/store/appStore";
import { type MachineKey, scopedThreadId } from "@/lib/store/machines";
import { pushToast } from "@/lib/toast";
import { cn } from "@/lib/utils";

import {
  headline,
  hideLoad,
  type LoadDismissal,
  type LoadHide,
  type LoadKind,
  type LoadTarget,
  levelOf,
  loadTargets,
  pruneDismissals,
  readDismissals,
  writeDismissals,
} from "./hostLoadLogic";
import { formatSize, showsCpu, useHostLoads } from "./hostLoadStore";

const KIND_ICONS = { memory: MemoryStickIcon, disk: HardDriveIcon, cpu: CpuIcon } as const;

/** The merged list's id for a computer's own thread id. */
function rowIdOf(machine: MachineKey, threadId: string, front: MachineKey | null): string {
  return machine === front ? threadId : scopedThreadId(machine, threadId);
}

/**
 * One agent run: a later agent on the same thread is another. An older
 * computer names no run, so its agents are told apart by thread only.
 */
export function agentKey(agent: LoadAgent): string {
  return agent.agent_id === undefined
    ? agent.thread_id
    : `${agent.thread_id}\u0000${agent.agent_id}`;
}

/**
 * Force-stops one agent on its own computer; says so if it fails. The
 * computer refuses when that agent has already ended, so a stop chosen from
 * an older list never ends the agent that replaced it.
 */
async function forceStop(rowId: string, agent: LoadAgent, title: string): Promise<boolean> {
  const { client, threadId } = threadTarget(rowId);
  if (!client) return false;
  try {
    await client.request(
      agent.agent_id === undefined
        ? { type: "force_stop_agent", thread_id: threadId }
        : { type: "force_stop_agent", thread_id: threadId, agent_id: agent.agent_id },
    );
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      variant: "error",
      title: i18n.t("sidebar:load.stopFailed", { title }),
      description: proto.hint ?? proto.message,
    });
    return false;
  }
}

type Shown = {
  targets: LoadTarget[];
  title: { kind: LoadKind; level: LoadLevel };
  /** Whether to name computers: more than one is connected. */
  named: boolean;
  hide: (how: LoadHide) => void;
};

/** What the notice shows now, and its hide action; null when nothing is shown. */
function useShown(): Shown | null {
  const loads = useHostLoads();
  // A timed hide ends on its own: the clock moves once a minute.
  const now = useNow(60_000);
  const [dismissals, setDismissals] = useState<LoadDismissal[]>(() => readDismissals());
  const named = useApp((state) => Object.keys(state.elsewhere).length + (state.focus ? 1 : 0) > 1);
  const targets = useMemo(() => loadTargets(loads, dismissals, now), [loads, dismissals, now]);
  // Hides that can no longer hide anything are dropped, so storage stays small.
  useEffect(() => {
    const kept = pruneDismissals(dismissals, loads, now);
    if (kept.length !== dismissals.length) {
      setDismissals(kept);
      writeDismissals(kept);
    }
  }, [dismissals, loads, now]);
  const hide = useCallback(
    (how: LoadHide) => {
      const next = hideLoad(dismissals, targets, how, Date.now());
      setDismissals(next);
      writeDismissals(next);
    },
    [dismissals, targets],
  );
  const title = headline(targets);
  if (!title) return null;
  return { targets, title, named, hide };
}

function useWords() {
  const { t } = useTranslation("sidebar");
  const facts = (load: HostLoad, kinds: readonly LoadKind[]) =>
    kinds
      .map((kind) =>
        kind === "memory"
          ? load.memory_available_bytes !== undefined
            ? t("load.memoryFree", { size: formatSize(load.memory_available_bytes) })
            : null
          : kind === "disk"
            ? load.disk_free_bytes !== undefined
              ? t("load.diskFree", { size: formatSize(load.disk_free_bytes) })
              : null
            : t("load.cpuWaiting"),
      )
      .filter((fact): fact is string => fact !== null);
  const titleOf = (kind: LoadKind, level: LoadLevel) =>
    t(`load.title.${kind}.${level === "severe" ? "severe" : "elevated"}`);
  return { t, facts, titleOf };
}

/** The computers' names and each one's facts, for the line under the title. */
function useSubline(shown: Shown): string[] {
  const { t, facts } = useWords();
  const machines = useApp((state) => state.machines);
  const name = (key: MachineKey) => machineName(key, machines[key]?.name);
  if (shown.targets.length === 1) {
    const [target] = shown.targets;
    if (!target) return [];
    const parts = facts(target.load, target.kinds);
    return [shown.named ? name(target.machine) : null, ...parts].filter((part): part is string =>
      Boolean(part),
    );
  }
  return [
    t("load.onComputers", {
      computers: formatList(shown.targets.map((target) => name(target.machine))),
    }),
  ];
}

/**
 * The facts under the title. A line breaks between two facts, never inside
 * one ("7 GB"): each is unbreakable and ends with its separator, so a
 * wrapped line ends with the dot and the next starts with a fact.
 */
export function Facts({ parts }: { parts: readonly string[] }) {
  return parts.map((part, index) => (
    <span key={part}>
      {index > 0 ? " " : null}
      <span className="q-load-fact">{index < parts.length - 1 ? `${part} ·` : part}</span>
    </span>
  ));
}

/** One target's agents, with the thread each runs, worst first. */
function AgentList({ target, named }: { target: LoadTarget; named: boolean }) {
  const { t, facts, titleOf } = useWords();
  const front = useApp((state) => state.focus);
  const machines = useApp((state) => state.machines);
  const showAgents = target.kinds.includes("memory") || target.kinds.includes("cpu");
  const agents = showAgents ? target.load.agents : [];
  // A string, so a streaming thread elsewhere does not redraw the list.
  const titles = useApp((state) =>
    agents
      .map(
        (agent) => summaryOf(rowIdOf(target.machine, agent.thread_id, front), state)?.title ?? "",
      )
      .join("\u0000"),
  ).split("\u0000");
  const [stopping, setStopping] = useState<string | null>(null);
  const [stopped, setStopped] = useState<ReadonlySet<string>>(new Set());
  // Keyed by agent run, not thread: the agent that replaces a stopped one on
  // the same thread can be stopped too. One the computer no longer names is
  // forgotten.
  useEffect(() => {
    setStopped((before) => {
      const named = new Set(agents.map(agentKey));
      const kept = new Set([...before].filter((id) => named.has(id)));
      return kept.size === before.size ? before : kept;
    });
  }, [agents]);
  const [confirm, setConfirm] = useState<{ agent: LoadAgent; title: string } | null>(null);

  return (
    <div className="q-load-block">
      {named ? (
        <div className="q-load-machine">
          <span className="q-load-machine-name">
            {machineName(target.machine, machines[target.machine]?.name)}
          </span>
          <span className="q-load-machine-facts">
            <Facts
              parts={[
                ...target.kinds.map((kind) => titleOf(kind, levelOf(target.load, kind))),
                ...facts(target.load, target.kinds),
              ]}
            />
          </span>
        </div>
      ) : null}
      {agents.length > 0 ? (
        <>
          <div className="q-load-caption">{t("load.heaviest")}</div>
          <ul className="q-load-agents">
            {agents.map((agent, index) => {
              const title =
                titles[index] || t("load.agentOf", { harness: harnessLabel(agent.harness) });
              const rowId = rowIdOf(target.machine, agent.thread_id, front);
              const key = agentKey(agent);
              const done = stopped.has(key);
              // The figure the computer ranked by, so the list reads in order.
              const amount =
                showsCpu(target.load, agent) && agent.cpu_cores !== undefined
                  ? t("load.cores", {
                      count: agent.cpu_cores,
                      cores: formatNumber(agent.cpu_cores),
                    })
                  : formatSize(agent.memory_bytes);
              return (
                <li key={key} className="q-load-agent">
                  <button
                    type="button"
                    className="q-load-agent-title"
                    title={title}
                    onClick={() => openThread(rowId)}
                  >
                    {title}
                  </button>
                  <span className="q-load-agent-amount q-num">{amount}</span>
                  <button
                    type="button"
                    className="q-btn secondary q-load-stop"
                    disabled={done || stopping === key}
                    aria-label={t("load.stopLabel", { title })}
                    onClick={() => setConfirm({ agent, title })}
                  >
                    {done
                      ? t("load.stopped")
                      : stopping === key
                        ? t("load.stopping")
                        : t("load.stop")}
                  </button>
                </li>
              );
            })}
          </ul>
        </>
      ) : null}
      <ConfirmDialog
        open={confirm !== null}
        title={t("load.stopConfirmTitle")}
        description={
          confirm
            ? t("load.stopConfirmBody", {
                title: confirm.title,
                computer: machineName(target.machine, machines[target.machine]?.name),
              })
            : ""
        }
        confirmLabel={t("load.stop")}
        onOpenChange={(open) => {
          if (!open) setConfirm(null);
        }}
        onConfirm={() => {
          if (!confirm) return;
          const { agent, title } = confirm;
          const key = agentKey(agent);
          setStopping(key);
          void forceStop(rowIdOf(target.machine, agent.thread_id, front), agent, title).then(
            (ok) => {
              setStopping((now) => (now === key ? null : now));
              if (ok) setStopped((before) => new Set([...before, key]));
            },
          );
        }}
      />
    </div>
  );
}

function hasDetails(targets: readonly LoadTarget[], named: boolean): boolean {
  return targets.some(
    (target) =>
      (named && targets.length > 1) ||
      ((target.kinds.includes("memory") || target.kinds.includes("cpu")) &&
        target.load.agents.length > 0),
  );
}

function HideItems({ hide }: { hide: (how: LoadHide) => void }) {
  const { t } = useTranslation("sidebar");
  return (
    <MenuGroup>
      <MenuGroupLabel>{t("load.hide")}</MenuGroupLabel>
      <MenuItem onSelect={() => hide("untilClear")}>{t("load.hideUntilClear")}</MenuItem>
      <MenuItem onSelect={() => hide("hour")}>{t("load.hideHour")}</MenuItem>
      <MenuItem onSelect={() => hide("tomorrow")}>{t("load.hideTomorrow")}</MenuItem>
    </MenuGroup>
  );
}

/** The sidebar's notice, above the update capsule and the footer. */
export function SidebarLoadNotice() {
  const shown = useShown();
  if (!shown) return null;
  return <SidebarNoticeBody shown={shown} />;
}

function SidebarNoticeBody({ shown }: { shown: Shown }) {
  const { t, titleOf } = useWords();
  const [open, setOpen] = useState(false);
  const subline = useSubline(shown);
  const Icon = KIND_ICONS[shown.title.kind];
  const details = hasDetails(shown.targets, shown.named);
  const multi = shown.targets.length > 1;
  return (
    <section
      className={cn("q-load", shown.title.level === "severe" && "severe")}
      aria-label={t("load.label")}
    >
      <div className="q-load-head" role="status" aria-live="polite">
        <span className="q-load-ic">
          <Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </span>
        <span className="q-load-text">
          <span className="q-load-title">{titleOf(shown.title.kind, shown.title.level)}</span>
          {subline.length > 0 ? (
            <span className="q-load-sub">
              <Facts parts={subline} />
            </span>
          ) : null}
        </span>
        {details ? (
          <button
            type="button"
            className="q-ibtn hit-area q-load-toggle"
            aria-expanded={open}
            aria-label={open ? t("load.hideDetails") : t("load.showDetails")}
            onClick={() => setOpen((value) => !value)}
          >
            <ChevronDownIcon
              className={cn("q-icon s14", open && "open")}
              strokeWidth={1.5}
              aria-hidden
            />
          </button>
        ) : null}
        <Menu>
          <MenuTrigger className="q-ibtn hit-area" aria-label={t("load.hideMenu")}>
            <MoreHorizontalIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </MenuTrigger>
          <MenuContent align="end" className="min-w-48">
            <HideItems hide={shown.hide} />
          </MenuContent>
        </Menu>
      </div>
      {open && details ? (
        <div className="q-load-body">
          {shown.targets.map((target) => (
            <AgentList key={target.machine} target={target} named={multi} />
          ))}
        </div>
      ) : null}
    </section>
  );
}

/** How far a swipe goes before it hides the pill. */
const SWIPE_HIDE_PX = 72;
/** A pointer that moved less than this between down and up is a tap. */
const SWIPE_TAP_SLOP_PX = 6;

/** The phone's pill at the bottom of the inbox; a tap opens the details. */
export function PhoneLoadPill() {
  const shown = useShown();
  if (!shown) return null;
  return <PhonePillBody shown={shown} />;
}

function PhonePillBody({ shown }: { shown: Shown }) {
  const { t, titleOf } = useWords();
  const [open, setOpen] = useState(false);
  const subline = useSubline(shown);
  const Icon = KIND_ICONS[shown.title.kind];
  const swipe = useRef<{ x: number; id: number } | null>(null);
  const [offset, setOffset] = useState(0);
  // How far the last gesture went. A ref, not state: the click that follows
  // pointerup must still see it after the offset is reset.
  const dragged = useRef(0);
  const multi = shown.targets.length > 1;

  const onPointerDown = (event: PointerEvent<HTMLButtonElement>) => {
    swipe.current = { x: event.clientX, id: event.pointerId };
    dragged.current = 0;
  };
  const onPointerMove = (event: PointerEvent<HTMLButtonElement>) => {
    if (swipe.current?.id !== event.pointerId) return;
    const moved = event.clientX - swipe.current.x;
    dragged.current = Math.max(dragged.current, Math.abs(moved));
    setOffset(moved);
  };
  const onPointerEnd = () => {
    const moved = dragged.current;
    swipe.current = null;
    setOffset(0);
    // Swiped away: hidden until the problem clears (T3).
    if (moved >= SWIPE_HIDE_PX) shown.hide("untilClear");
  };

  return (
    <>
      <div className="q-load-pill-row">
        <button
          type="button"
          className={cn("q-load-pill", shown.title.level === "severe" && "severe")}
          style={
            offset
              ? {
                  transform: `translateX(${offset}px)`,
                  opacity: Math.max(0.3, 1 - Math.abs(offset) / 200),
                }
              : undefined
          }
          aria-haspopup="dialog"
          aria-label={t("load.pillLabel", {
            title: titleOf(shown.title.kind, shown.title.level),
            details: subline.join(" · "),
          })}
          onClick={() => {
            // A swipe that stopped short is not a tap.
            if (dragged.current < SWIPE_TAP_SLOP_PX) setOpen(true);
            dragged.current = 0;
          }}
          onPointerDown={onPointerDown}
          onPointerMove={onPointerMove}
          onPointerUp={onPointerEnd}
          onPointerCancel={onPointerEnd}
        >
          <Icon className="q-icon s14 q-load-pill-ic" strokeWidth={1.5} aria-hidden />
          <span className="q-load-pill-title">{titleOf(shown.title.kind, shown.title.level)}</span>
          {subline.length > 0 ? (
            <span className="q-load-pill-sub">{subline.join(" · ")}</span>
          ) : null}
        </button>
      </div>
      <Sheet open={open} onOpenChange={setOpen}>
        <SheetContent>
          <SheetHeader className="flex-col gap-1">
            <SheetTitle>{titleOf(shown.title.kind, shown.title.level)}</SheetTitle>
            {subline.length > 0 ? (
              <SheetDescription>
                <Facts parts={subline} />
              </SheetDescription>
            ) : null}
          </SheetHeader>
          <SheetBody>
            {shown.targets.map((target) => (
              <AgentList key={target.machine} target={target} named={multi} />
            ))}
            <p className="q-load-hint">{t("load.swipeHint")}</p>
          </SheetBody>
          <SheetFooter className="grid-flow-row auto-rows-fr grid-cols-1 gap-2 pb-3">
            <button
              type="button"
              className="q-btn secondary"
              onClick={() => {
                shown.hide("untilClear");
                setOpen(false);
              }}
            >
              {t("load.hideUntilClearLong")}
            </button>
            <button
              type="button"
              className="q-btn secondary"
              onClick={() => {
                shown.hide("hour");
                setOpen(false);
              }}
            >
              {t("load.hideHourLong")}
            </button>
            <button
              type="button"
              className="q-btn secondary"
              onClick={() => {
                shown.hide("tomorrow");
                setOpen(false);
              }}
            >
              {t("load.hideTomorrowLong")}
            </button>
          </SheetFooter>
        </SheetContent>
      </Sheet>
    </>
  );
}
