import { Check, CircleCheck, Clock, CornerDownLeft, Delete, ShieldCheck } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { ThinkingOrb } from "thinking-orbs";

type Phase = "asking" | "resolving" | "running" | "done" | "settled";
type Verdict = "approved" | "denied";

const COMMAND = "CI=1 pnpm vitest run --project auth --repeat 20";

function useModKey() {
  const [mod, setMod] = useState("Ctrl");
  useEffect(() => {
    if (/Mac|iPhone|iPad/.test(navigator.userAgent)) setMod("⌘");
  }, []);
  return mod;
}

function Orb({
  state,
  paused,
  label,
}: {
  state: "working" | "weaving" | "breathing";
  paused?: boolean;
  label: string;
}) {
  return (
    <span className="s-glyph" title={label}>
      <ThinkingOrb
        state={state}
        size={20}
        {...(paused ? { paused: true, speed: 0.35 } : {})}
        style={{ width: 14, height: 14 }}
        aria-label={label}
      />
    </span>
  );
}

function YouDot({ label }: { label: string }) {
  return (
    <span className="s-glyph" role="img" aria-label={label}>
      <span className="s-you" />
    </span>
  );
}

type RowProps = {
  title: string;
  meta: string;
  time: string;
  glyph: React.ReactNode;
  status: string;
  tone?: "you" | "warn" | undefined;
  selected?: boolean;
};

function Row({ title, meta, time, glyph, status, tone, selected }: RowProps) {
  return (
    <li className="s-row" data-selected={selected || undefined}>
      <div className="s-row-line">
        {glyph}
        <span className="s-row-title">{title}</span>
        <span className="s-row-time num">{time}</span>
      </div>
      <div className="s-row-line s-row-meta">
        <span className="s-row-where">{meta}</span>
        <span className="s-row-status" data-tone={tone}>
          {status}
        </span>
      </div>
    </li>
  );
}

/**
 * The thread lifecycle, played with the app's own vocabulary: one approval
 * resolves, the turn runs, finishes unread, and settles. Blue only ever marks
 * what needs the visitor.
 */
export function Lifecycle() {
  const mod = useModKey();
  const [phase, setPhase] = useState<Phase>("asking");
  const [verdict, setVerdict] = useState<Verdict>("approved");
  const timers = useRef<number[]>([]);

  const clear = useCallback(() => {
    for (const t of timers.current) window.clearTimeout(t);
    timers.current = [];
  }, []);
  useEffect(() => clear, [clear]);

  const later = (ms: number, fn: () => void) => {
    timers.current.push(window.setTimeout(fn, ms));
  };

  const resolve = (next: Verdict) => {
    if (phase !== "asking") return;
    setVerdict(next);
    setPhase("resolving");
    later(180, () => setPhase("running"));
    later(next === "approved" ? 3400 : 2600, () => setPhase("done"));
  };

  const undo = () => {
    clear();
    setPhase("asking");
  };

  const reset = () => {
    clear();
    setPhase("asking");
  };

  const onKeyDown = (event: React.KeyboardEvent) => {
    if (!(event.ctrlKey || event.metaKey)) return;
    if (event.key === "Enter") {
      event.preventDefault();
      resolve("approved");
    } else if (event.key === "Backspace") {
      event.preventDefault();
      resolve("denied");
    }
  };

  const needsYou =
    (phase === "asking" || phase === "resolving" ? 1 : 0) + (phase === "done" ? 1 : 0);
  const running = phase === "running";

  const first: RowProps =
    phase === "asking" || phase === "resolving"
      ? {
          title: "Fix flaky auth test",
          meta: "api · atlas · Claude Code",
          time: "2m",
          glyph: <YouDot label="Needs you" />,
          status: "Needs approval",
          tone: "you",
        }
      : running
        ? {
            title: "Fix flaky auth test",
            meta: "api · atlas · Claude Code",
            time: "now",
            glyph: (
              <Orb state="working" label={verdict === "approved" ? "Running tests" : "Thinking"} />
            ),
            status: verdict === "approved" ? "Running tests" : "Finding another way",
          }
        : {
            title: "Fix flaky auth test",
            meta: "api · atlas · Claude Code",
            time: "now",
            glyph: <YouDot label="Unread" />,
            status: "Unread",
            tone: "you",
          };

  return (
    <section className="s-section" aria-labelledby="you-title">
      <div className="s-wrap s-split">
        <div className="s-split-copy">
          <h2 id="you-title">Blue means you.</h2>
          <p>
            Agents running, queued or finished stay graphite. The only blue on screen is something
            waiting on your answer, so a screen with no blue on it needs nothing from you.
          </p>
          <p>
            Try it: answer the request with the buttons or with <kbd className="s-kbd">{mod}</kbd>
            <kbd className="s-kbd">
              <CornerDownLeft size={12} strokeWidth={2} aria-label="Enter" />
            </kbd>
            , the same keys the app uses.
          </p>
          <dl className="s-terms">
            <div>
              <dt>Working</dt>
              <dd>
                A turn is running, queued, waiting on approval, or scheduled to resume after a usage
                limit.
              </dd>
            </div>
            <div>
              <dt>Unread</dt>
              <dd>The turn finished and you haven't looked. It keeps its blue dot until you do.</dd>
            </div>
            <div>
              <dt>Settled</dt>
              <dd>
                Acknowledged, or left alone for a day. Permission to forget, one click to bring
                back.
              </dd>
            </div>
          </dl>
        </div>

        {/* biome-ignore lint/a11y/noStaticElementInteractions: keyboard shortcuts for the focused demo */}
        <div className="s-demo" onKeyDown={onKeyDown}>
          <aside className="s-demo-side" aria-label="Demo threads">
            <div className="s-demo-side-head">
              <span>Threads</span>
              <span
                className="s-demo-count"
                data-tone={needsYou ? "you" : undefined}
                aria-live="polite"
              >
                {needsYou ? "1 needs you" : "Nothing needs you"}
              </span>
            </div>
            <ul className="s-rows">
              {phase !== "settled" && <Row {...first} selected />}
              <Row
                title="Migrate session store to Redis"
                meta="rein · orion · Codex"
                time="4m"
                glyph={<Orb state="weaving" label="Editing" />}
                status="Editing"
              />
              <Row
                title="Index usage events by harness"
                meta="rein · atlas · Claude Code"
                time="1h"
                glyph={
                  <span className="s-glyph s-warn" title="Usage limit">
                    <Clock size={14} strokeWidth={1.75} aria-hidden="true" />
                  </span>
                }
                status="Resumes 17:00"
                tone="warn"
              />
              <Row
                title="Bump xterm and fix resize"
                meta="desktop · atlas · OpenCode"
                time="3h"
                glyph={<Orb state="breathing" paused label="Queued" />}
                status="Queued"
              />
            </ul>
            <div className="s-demo-shelf">
              <span>Settled</span>
              <span className="num">{phase === "settled" ? 15 : 14}</span>
            </div>
          </aside>

          <div className="s-demo-main">
            <div className="s-demo-thread">
              <p className="s-demo-user">
                The auth test fails on CI only. Fix it and pin the clock.
              </p>
              <p className="s-demo-agent">
                <span className="s-demo-who">Claude Code on atlas</span>
                The assertion isn't the problem: the pool reads <code>Date.now()</code> before the
                fake clock is installed. I'll pin it and run the suite twenty times.
              </p>
            </div>

            {(phase === "asking" || phase === "resolving") && (
              <div className="s-approval" data-leaving={phase === "resolving" || undefined}>
                <div className="s-approval-head">
                  <ShieldCheck size={16} strokeWidth={1.75} aria-hidden="true" />
                  <div>
                    <p className="s-approval-title">Claude Code on atlas wants to run a command</p>
                    <p className="s-approval-where">~/code/api</p>
                  </div>
                  <span className="s-approval-time">now</span>
                </div>
                <pre className="s-approval-cmd">
                  <code>{COMMAND}</code>
                </pre>
                <div className="s-approval-actions">
                  <button
                    type="button"
                    className="s-btn s-btn-quiet s-btn-sm"
                    onClick={() => resolve("denied")}
                  >
                    Deny
                    <span className="s-keys" aria-hidden="true">
                      {mod}
                      <Delete size={12} strokeWidth={2} />
                    </span>
                  </button>
                  <button
                    type="button"
                    className="s-btn s-btn-primary s-btn-sm"
                    onClick={() => resolve("approved")}
                  >
                    Approve
                    <span className="s-keys" aria-hidden="true">
                      {mod}
                      <CornerDownLeft size={12} strokeWidth={2} />
                    </span>
                  </button>
                </div>
              </div>
            )}

            {(phase === "running" || phase === "done") && (
              <div className="s-receipt" role="status">
                <Check size={14} strokeWidth={2} aria-hidden="true" />
                <span>
                  {verdict === "approved" ? "Approved" : "Denied"} <code>{COMMAND}</code>
                </span>
                {phase === "running" && (
                  <button type="button" className="s-link" onClick={undo}>
                    Undo
                  </button>
                )}
              </div>
            )}

            {phase === "running" && (
              <p className="s-demo-live">
                <Orb state="working" label="Working" />
                {verdict === "approved"
                  ? "Running 20 repeats of the auth suite…"
                  : "Looking for a way to test without running the suite…"}
              </p>
            )}

            {phase === "done" && (
              <div className="s-result">
                <p>
                  <CircleCheck
                    className="s-result-ok"
                    size={14}
                    strokeWidth={1.75}
                    aria-hidden="true"
                  />
                  {verdict === "approved"
                    ? "20 of 20 runs passed. 2 files changed, +18\u00a0−4."
                    : "Pinned the clock without running the suite. 2 files changed, +18\u00a0−4."}
                </p>
                <div className="s-result-actions">
                  <button
                    type="button"
                    className="s-btn s-btn-quiet s-btn-sm"
                    onClick={() => setPhase("settled")}
                  >
                    Mark read and settle
                  </button>
                </div>
              </div>
            )}

            {phase === "settled" && (
              <div className="s-result">
                <p>Settled. Nothing on this screen needs you now.</p>
                <div className="s-result-actions">
                  <button type="button" className="s-btn s-btn-quiet s-btn-sm" onClick={reset}>
                    Play it again
                  </button>
                </div>
              </div>
            )}
          </div>
        </div>
      </div>
    </section>
  );
}
