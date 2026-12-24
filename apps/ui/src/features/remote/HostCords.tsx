import { type RefObject, useCallback, useEffect, useLayoutEffect, useRef } from "react";
import { useLatest } from "@/hooks/use-latest";
import { usePrefersReducedMotion } from "@/hooks/use-media-query";
import type { HostLink } from "./hostMapModel";

/** The map also spells out every connection state next to its face (ADR-232).
 * The lines themselves are decorative. */
export type Cord = { id: string; link: HostLink; color: string | null };

/** The end of a cord and the amount it hangs or retracts. */
type Shape = { x: number; y: number; sag: number };
type Body = Shape & {
  tree: boolean;
  from: { x: number; y: number };
  goal: Shape;
  v: Shape;
  loose: boolean;
};

const TAUT: ReadonlySet<HostLink> = new Set(["own", "connected"]);
const GONE: ReadonlySet<HostLink> = new Set(["disabled", "removed"]);
const AXES = [
  ["x", 170, 20],
  ["y", 170, 18],
  ["sag", 210, 13],
] as const;

/** Where a cord comes to rest, from the two faces' boxes on the map. */
export function cordShape(
  link: HostLink,
  from: { x: number; y: number },
  to: { left: number; width: number; middle: number },
): Shape {
  const gap = Math.max(0, to.left - from.x);
  const end = { x: to.left + to.width * 0.2, y: to.middle };
  if (GONE.has(link)) return { x: from.x, y: from.y, sag: 0 };
  if (link === "asleep" || link === "offline") {
    return { x: from.x + Math.max(0, gap - 9), y: to.middle + 5, sag: Math.min(12, gap * 0.1) };
  }
  if (link === "reachable") return { ...end, sag: Math.min(28, 6 + gap * 0.09) };
  return { ...end, sag: 0 };
}

/** How far down a line must go before it swings out past the words under the hand. */
const STEEP = { from: 50, over: 120 };

/** A cord as an SVG path. */
export function cordPath({ x, y, sag, from, loose }: Omit<Body, "goal" | "v" | "tree">): string {
  const n = (value: number) => Math.round(value * 10) / 10;
  const dx = x - from.x;
  const at = (part: number, down: number) => `${n(from.x + dx * part)} ${n(down)}`;
  // Straight between the faces while they are level; the further down the
  // other one is, the more the line goes across before it goes down.
  const steep = Math.min(1, Math.max(0, (Math.abs(y - from.y) - STEEP.from) / STEEP.over));
  const mix = (level: number, swung: number) => level + (swung - level) * steep;
  if (loose) {
    // Approach the sleeping face horizontally, ending just short of it.
    return `M${at(0, from.y)}C${at(0.33, from.y + (y - from.y) * 0.18)} ${at(0.46, y + sag)} ${at(1, y)}`;
  }
  // 4/3 makes `sag` the middle's real drop.
  const drop = (sag * 4) / 3;
  const down = y - from.y;
  return `M${at(0, from.y)}C${at(mix(1 / 3, 1), from.y + down * mix(1 / 3, 0) + drop)} ${at(mix(2 / 3, 0.6), from.y + down * mix(2 / 3, 1) + drop * (1 - steep))} ${at(1, y)}`;
}

/** Every branch starts at the same junction and turns down over its face.
 * Only the tip retracts for an offline host, keeping the row aligned. */
export function branchPath({ x, y, from, sag }: Shape & Pick<Body, "from">): string {
  const joint = (from.y + y) / 2;
  const tip = y - sag;
  const start = `M${from.x} ${joint}`;
  if (Math.abs(x - from.x) < 0.5) return `${start}V${tip}`;
  const radius = Math.min(12, Math.abs(x - from.x), Math.max(0, tip - joint));
  const bend = x - Math.sign(x - from.x) * radius;
  return `${start}H${bend}Q${x} ${joint} ${x} ${joint + radius}V${tip}`;
}

export function HostCords({
  stage,
  tree,
  faceOf,
  hub,
  cords,
  selected,
  busy,
}: {
  stage: RefObject<HTMLElement | null>;
  tree: boolean;
  /** The element that draws a host's face, by node id. */
  faceOf: (id: string) => HTMLElement | null;
  hub: string;
  cords: readonly Cord[];
  /** The host the others look at. */
  selected: string | null;
  /** The cords something is being asked over right now. */
  busy: (cord: Cord) => boolean;
}) {
  const still = usePrefersReducedMotion();
  const svg = useRef<SVGSVGElement>(null);
  const bodies = useRef(new Map<string, Body>());
  const frame = useRef(0);
  const drawing = useLatest({ faceOf, hub, cords, selected, tree });

  const paint = useCallback((id: string, body: Body) => {
    const group = svg.current?.querySelector(`[data-cord="${CSS.escape(id)}"]`);
    const d = body.tree ? branchPath(body) : cordPath(body);
    for (const path of group?.children ?? []) path.setAttribute("d", d);
  }, []);

  /** Reads the layout. `settle` puts every cord at rest; otherwise only its aim moves. */
  const measure = useCallback(
    (settle: boolean) => {
      const { faceOf, hub, cords, selected, tree } = drawing.current;
      const box = stage.current?.getBoundingClientRect();
      const hand = faceOf(hub)?.getBoundingClientRect();
      const root = stage.current?.querySelector(".q-hm-hub")?.getBoundingClientRect();
      if (!box || !hand || !root) return;
      const from = tree
        ? {
            x: hand.left - box.left + hand.width / 2,
            y: root.bottom - box.top + 8,
          }
        : {
            x: hand.right - box.left - hand.width * 0.14,
            y: hand.top - box.top + hand.height / 2,
          };
      const live = new Set<string>();
      for (const cord of cords) {
        const face = faceOf(cord.id)?.getBoundingClientRect();
        if (!face) continue;
        live.add(cord.id);
        const loose = cord.link === "asleep" || cord.link === "offline";
        const goal = tree
          ? {
              x: face.left - box.left + face.width / 2,
              y: face.top - box.top - 8,
              sag: loose ? 5 : 0,
            }
          : cordShape(cord.link, from, {
              left: face.left - box.left,
              width: face.width,
              middle: face.top - box.top + face.height / 2,
            });
        const known = bodies.current.get(cord.id);
        const body: Body =
          known && known.tree === tree && !settle
            ? { ...known, from, goal, loose }
            : { ...goal, tree, from, goal, loose, v: { x: 0, y: 0, sag: 0 } };
        bodies.current.set(cord.id, body);
        paint(cord.id, body);
      }
      for (const id of bodies.current.keys()) if (!live.has(id)) bodies.current.delete(id);

      const target = selected === null ? undefined : faceOf(selected)?.getBoundingClientRect();
      for (const element of stage.current?.querySelectorAll<HTMLElement>("[data-host]") ?? []) {
        const id = element.dataset.host as string;
        const own = faceOf(id)?.getBoundingClientRect();
        if (!own) continue;
        const dx = target ? target.left + target.width / 2 - own.left - own.width / 2 : 0;
        const dy = target ? target.top + target.height / 2 - own.top - own.height / 2 : 0;
        const far = id === selected ? 0 : Math.hypot(dx, dy);
        element.style.setProperty("--look-x", far ? `${((dx / far) * 7).toFixed(1)}px` : "0px");
        element.style.setProperty("--look-y", far ? `${((dy / far) * 5).toFixed(1)}px` : "0px");
      }
    },
    [stage, paint],
  );

  const run = useCallback(() => {
    cancelAnimationFrame(frame.current);
    let last = performance.now();
    const step = (now: number) => {
      const dt = Math.min(0.03, (now - last) / 1000);
      last = now;
      let moving = false;
      for (const [id, body] of bodies.current) {
        for (const [axis, pull, drag] of AXES) {
          body.v[axis] += ((body.goal[axis] - body[axis]) * pull - body.v[axis] * drag) * dt;
          body[axis] += body.v[axis] * dt;
          if (Math.abs(body.v[axis]) > 1 || Math.abs(body.goal[axis] - body[axis]) > 0.3) {
            moving = true;
          }
        }
        paint(id, body);
      }
      frame.current = moving ? requestAnimationFrame(step) : 0;
    };
    frame.current = requestAnimationFrame(step);
  }, [paint]);

  // Only a change of state moves a cord; the first drawing and any change of
  // layout just place it. Runs on every render: a name that wraps or a button
  // that leaves moves a face without resizing the map.
  const links = [hub, ...cords.map((cord) => `${cord.id}:${cord.link}`)].join("|");
  const drawn = useRef<string | null>(null);
  useLayoutEffect(() => {
    const before = drawn.current;
    drawn.current = links;
    const changed = before !== null && before !== links && before.split("|")[0] === hub;
    if (changed && !still) {
      measure(false);
      run();
    } else measure(still || frame.current === 0);
  });

  const hasPeers = cords.length > 0;
  useEffect(() => {
    const element = stage.current;
    if (!element) return;
    const observer = new ResizeObserver(() => {
      // A height that follows a state change belongs to that change's motion.
      measure(frame.current === 0);
    });
    observer.observe(element);
    // A translated name or a late font can move the row within a fixed map.
    const root = element.querySelector(".q-hm-hub");
    const peers = hasPeers ? element.querySelector(".q-hm-away") : null;
    if (root) observer.observe(root);
    if (peers) observer.observe(peers);
    return () => {
      observer.disconnect();
      cancelAnimationFrame(frame.current);
      frame.current = 0;
    };
  }, [stage, measure, hasPeers]);

  return (
    <svg ref={svg} className="q-hm-cords" aria-hidden="true" focusable="false">
      {cords.map((cord) => (
        <g
          key={cord.id}
          data-cord={cord.id}
          data-link={cord.link}
          data-tied={TAUT.has(cord.link) || undefined}
          data-busy={busy(cord) || undefined}
          style={cord.color ? { color: cord.color } : undefined}
        >
          <path />
          <path className="pulse" pathLength={1} />
        </g>
      ))}
    </svg>
  );
}
