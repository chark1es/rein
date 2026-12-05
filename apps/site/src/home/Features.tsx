import { useEffect, useRef, useState } from "react";

import type { Theme } from "../shared/theme";

const FEATURES = [
  {
    id: "subagents",
    name: "Subagents",
    line: "A real tree across harnesses: who spawned what, where it runs, its budget, and which child is waiting on you.",
    alt: "The Subagents panel: a parent thread with four children on atlas and a WSL host, one needing approval, with budget and credential details.",
  },
  {
    id: "terminal",
    name: "Terminal",
    line: "A PTY in the thread's own folder, docked under the composer so an approval never scrolls out of view.",
    alt: "A terminal drawer under the composer running the auth test suite.",
  },
  {
    id: "ide",
    name: "IDE",
    line: "Open the thread's project with one shortcut. Tabs, search, and diffs by turn, branch or commit.",
    alt: "The IDE view: a test file diffed against the agent's turn, with the workspace tree on the right.",
  },
  {
    id: "limits",
    name: "Usage limits",
    line: "How much is left on every account and when it resets. A limited turn resumes on its own, or fails over.",
    alt: "The Limits page: five-hour and weekly allowances for Codex, Claude Code, OpenCode Go and Antigravity accounts.",
  },
  {
    id: "pr",
    name: "Pull requests",
    line: "Checks, review comments and their diff context. Hand any comment back to the agent in one step.",
    alt: "A pull request with its review conversation, checks and the linked thread.",
  },
  {
    id: "mcp",
    name: "MCP servers",
    line: "Set a server up once and share it across harnesses and machines. Its secrets stay on the host that owns them.",
    alt: "MCP settings: a server's credential stored on atlas and a table of where it runs, per host and harness.",
  },
  {
    id: "hosts",
    name: "Hosts",
    line: "Every machine and WSL distro in one menu, with presence, latency and the route each one is on.",
    alt: "The hosts menu: atlas, orion and a WSL distro online, buildbox unreachable, with latency and route.",
  },
] as const;

export function Features({ theme }: { theme: Theme }) {
  const [active, setActive] = useState(0);
  const tabs = useRef<Array<HTMLButtonElement | null>>([]);
  const feature = FEATURES[active] ?? FEATURES[0];
  const section = useRef<HTMLElement>(null);

  // Once the tour is near the viewport, warm every shot in this theme so
  // switching tabs never flashes an empty frame.
  useEffect(() => {
    const node = section.current;
    if (!node) return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (!entries.some((entry) => entry.isIntersecting)) return;
        observer.disconnect();
        for (const f of FEATURES) new Image().src = `/shots/${f.id}-${theme}.webp`;
      },
      { rootMargin: "400px" },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [theme]);

  const onKeyDown = (event: React.KeyboardEvent) => {
    const keys: Record<string, number> = {
      ArrowDown: 1,
      ArrowRight: 1,
      ArrowUp: -1,
      ArrowLeft: -1,
    };
    let next: number | null = null;
    if (event.key in keys)
      next = (active + (keys[event.key] ?? 0) + FEATURES.length) % FEATURES.length;
    if (event.key === "Home") next = 0;
    if (event.key === "End") next = FEATURES.length - 1;
    if (next === null) return;
    event.preventDefault();
    setActive(next);
    tabs.current[next]?.focus();
  };

  return (
    <section className="s-section" id="features" aria-labelledby="features-title" ref={section}>
      <div className="s-wrap">
        <div className="s-section-head">
          <h2 id="features-title">Everything a thread touches, one click away.</h2>
          <p>
            The desktop app keeps one sidebar, the thread, and one panel. These are the places you
            reach from it. Every screen here is the shipping app on demo data.
          </p>
        </div>
        <div className="s-tour">
          <div
            className="s-tour-tabs"
            role="tablist"
            aria-label="Features"
            aria-orientation="vertical"
          >
            {FEATURES.map((f, i) => (
              <button
                key={f.id}
                ref={(el) => {
                  tabs.current[i] = el;
                }}
                type="button"
                role="tab"
                id={`tab-${f.id}`}
                aria-selected={i === active}
                aria-controls="tour-panel"
                tabIndex={i === active ? 0 : -1}
                className="s-tour-tab"
                onClick={() => setActive(i)}
                onKeyDown={onKeyDown}
              >
                <span className="s-tour-name">{f.name}</span>
                <span className="s-tour-line">{f.line}</span>
              </button>
            ))}
          </div>
          <div
            className="s-tour-panel"
            role="tabpanel"
            id="tour-panel"
            aria-labelledby={`tab-${feature.id}`}
          >
            <p className="s-tour-line s-tour-line-mobile">{feature.line}</p>
            <div className="s-shot">
              <img
                key={`${feature.id}-${theme}`}
                src={`/shots/${feature.id}-${theme}.webp`}
                alt={feature.alt}
                width={2880}
                height={1800}
                loading="lazy"
              />
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}
