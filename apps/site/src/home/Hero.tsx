import { Blobatar } from "@blobatar/react";
import { ArrowUpRight, Play } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import {
  detectPlatform,
  type Platform,
  primaryDownload,
  RELEASES,
  type Release,
  WEB_APP,
} from "../shared/release";
import type { Theme } from "../shared/theme";

/** The real app in mock mode: the dev server locally, the bundled build in production. */
export const DEMO_URL = import.meta.env.DEV ? "http://127.0.0.1:1420/" : "/demo/";

export const HARNESSES = [
  { name: "Claude Code", seed: "harness:atlas:claude_code" },
  { name: "Codex", seed: "harness:atlas:codex" },
  { name: "OpenCode", seed: "harness:atlas:opencode" },
  { name: "Antigravity", seed: "harness:atlas:antigravity" },
] as const;

export function Hero({ theme, release }: { theme: Theme; release: Release }) {
  const [platform, setPlatform] = useState<Platform>("other");
  useEffect(() => setPlatform(detectPlatform()), []);
  const primary = primaryDownload(platform);

  return (
    <section className="s-hero" aria-labelledby="hero-title">
      <div className="s-wrap">
        <div className="s-hero-copy">
          <div>
            <h1 id="hero-title">
              One inbox for every coding agent, on every machine you&nbsp;own.
            </h1>
            <ul className="s-harnesses" aria-label="Works with">
              {HARNESSES.map((h) => (
                <li key={h.name}>
                  <Blobatar name={h.seed} size={20} background={false} aria-hidden="true" />
                  {h.name}
                </li>
              ))}
              <li className="s-harness-more">and any local ACP agent</li>
            </ul>
          </div>
          <div>
            <p className="s-lead">
              rein runs Claude Code, Codex, OpenCode and Antigravity on your workstation, laptop,
              WSL distro or server. Every thread lands in one place, on your desk and on your phone,
              and the only thing that asks for you is the thing that needs you.
            </p>
            <div className="s-actions">
              <a
                className="s-btn s-btn-primary"
                href={primary.asset ? release.url(primary.asset) : "#download"}
              >
                {primary.label}
              </a>
              <a className="s-btn s-btn-quiet" href="#demo" data-demo-open>
                <Play size={14} strokeWidth={2} aria-hidden="true" />
                Try the live demo
              </a>
            </div>
            <p className="s-hero-meta">
              <a href="#download">macOS, Windows, Linux and Android</a>
              <a href={WEB_APP}>Open in browser</a>
              <a href={RELEASES}>
                v{release.version} release notes
                <ArrowUpRight size={12} strokeWidth={2} aria-hidden="true" />
              </a>
            </p>
          </div>
        </div>
        <ProductFrame theme={theme} />
      </div>
    </section>
  );
}

function ProductFrame({ theme }: { theme: Theme }) {
  const [mode, setMode] = useState<"shot" | "live">("shot");
  const [loaded, setLoaded] = useState(false);
  const frameRef = useRef<HTMLDivElement>(null);

  // "Try the live demo" anywhere on the page switches this frame to live.
  useEffect(() => {
    const open = (event: MouseEvent) => {
      const target = (event.target as HTMLElement | null)?.closest("[data-demo-open]");
      if (!target) return;
      event.preventDefault();
      setMode("live");
      frameRef.current?.scrollIntoView({ block: "center" });
    };
    document.addEventListener("click", open);
    return () => document.removeEventListener("click", open);
  }, []);

  // A theme change reloads the demo in the new theme.
  // biome-ignore lint/correctness/useExhaustiveDependencies: theme is the trigger
  useEffect(() => setLoaded(false), [theme]);

  const src = `${DEMO_URL}?mock=1&theme=${theme}`;
  return (
    <div className="s-frame-block" id="demo" ref={frameRef}>
      <div className="s-frame-bar">
        <p className="s-frame-caption">
          {mode === "shot"
            ? "rein on demo data: a thread waiting for approval, with its changes open."
            : "The real app on demo data. Click anything; nothing runs and nothing leaves your browser."}
        </p>
        <div className="s-seg" role="radiogroup" aria-label="Product view">
          <SegButton active={mode === "shot"} onClick={() => setMode("shot")}>
            Screenshot
          </SegButton>
          <SegButton active={mode === "live"} onClick={() => setMode("live")}>
            Live demo
          </SegButton>
        </div>
      </div>
      <div className="s-frame" data-mode={mode}>
        <picture className="s-frame-shot" aria-hidden={mode === "live" || undefined}>
          <source media="(max-width: 639px)" srcSet={`/shots/phone-approval-${theme}.webp`} />
          <img
            src={`/shots/hero-${theme}.webp`}
            alt="The rein desktop app: a sidebar of threads across hosts, a Claude Code thread on atlas asking to run a test command, and the Changes panel showing the agent's diff."
            width={2880}
            height={1800}
            fetchPriority="high"
          />
        </picture>
        {mode === "live" && (
          <>
            <iframe
              key={src}
              className="s-frame-live"
              data-loaded={loaded || undefined}
              src={src}
              title="rein live demo"
              onLoad={() => setLoaded(true)}
            />
            {!loaded && (
              <div className="s-frame-loading" role="status">
                Starting the demo…
              </div>
            )}
          </>
        )}
      </div>
      {mode === "live" && (
        <p className="s-frame-foot">
          <a href={src} target="_blank" rel="noopener">
            Open the demo in its own tab
            <ArrowUpRight size={12} strokeWidth={2} aria-hidden="true" />
          </a>
        </p>
      )}
    </div>
  );
}

export function SegButton({
  active,
  onClick,
  children,
}: {
  active: boolean;
  onClick: () => void;
  children: React.ReactNode;
}) {
  return (
    // biome-ignore lint/a11y/useSemanticElements: a segmented control, not a form radio
    <button
      type="button"
      role="radio"
      aria-checked={active}
      tabIndex={active ? 0 : -1}
      onKeyDown={(event) => {
        const radios =
          event.currentTarget.parentElement?.querySelectorAll<HTMLButtonElement>('[role="radio"]');
        if (!radios?.length) return;
        const index = Array.from(radios).indexOf(event.currentTarget);
        const next: Record<string, number> = {
          ArrowRight: index + 1,
          ArrowDown: index + 1,
          ArrowLeft: index - 1,
          ArrowUp: index - 1,
          Home: 0,
          End: radios.length - 1,
        };
        const target = next[event.key];
        if (target === undefined) return;
        event.preventDefault();
        const radio = radios[(target + radios.length) % radios.length];
        radio?.focus();
        radio?.click();
      }}
      className="s-seg-btn"
      onClick={onClick}
    >
      {children}
    </button>
  );
}
