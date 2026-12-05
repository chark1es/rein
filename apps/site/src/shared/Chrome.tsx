import { Monitor, Moon, Sun } from "lucide-react";
import { useEffect, useState } from "react";

import { Mark } from "./Logo";
import { REPO } from "./release";
import type { ThemePref } from "./theme";

export function GitHubIcon({ size = 16 }: { size?: number }) {
  return (
    <svg viewBox="0 0 16 16" width={size} height={size} aria-hidden="true" fill="currentColor">
      <path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27.68 0 1.36.09 2 .27 1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.013 8.013 0 0016 8c0-4.42-3.58-8-8-8z" />
    </svg>
  );
}

const THEME_LABEL: Record<ThemePref, string> = {
  system: "Theme follows the system",
  light: "Light theme",
  dark: "Dark theme",
};

const NEXT: Record<ThemePref, string> = {
  system: "switch to light",
  light: "switch to dark",
  dark: "follow the system",
};

export function ThemeButton({ pref, onCycle }: { pref: ThemePref; onCycle: () => void }) {
  const Icon = pref === "system" ? Monitor : pref === "light" ? Sun : Moon;
  const label = `${THEME_LABEL[pref]}; ${NEXT[pref]}`;
  return (
    <button type="button" className="s-iconbtn" onClick={onCycle} aria-label={label} title={label}>
      <Icon size={16} strokeWidth={1.75} aria-hidden="true" />
    </button>
  );
}

type HeaderProps = {
  pref: ThemePref;
  onCycleTheme: () => void;
  /** On the home page section links scroll; elsewhere they navigate home. */
  home?: boolean;
};

export function Header({ pref, onCycleTheme, home = false }: HeaderProps) {
  const [scrolled, setScrolled] = useState(false);
  useEffect(() => {
    const update = () => setScrolled(window.scrollY > 8);
    update();
    window.addEventListener("scroll", update, { passive: true });
    return () => window.removeEventListener("scroll", update);
  }, []);

  const prefix = home ? "" : "/";
  return (
    <header className="s-header" data-scrolled={scrolled || undefined}>
      <div className="s-wrap s-header-row">
        <a className="s-brand" href="/" aria-label="rein home">
          <Mark size={20} />
          <span>rein</span>
        </a>
        <nav className="s-nav" aria-label="Site">
          <a href={`${prefix}#features`}>Features</a>
          <a href={`${prefix}#phone`}>Phone</a>
          <a href={`${prefix}#self-host`}>Self-host</a>
          <a href={`${REPO}#readme`}>Docs</a>
        </nav>
        <div className="s-header-end">
          <a className="s-iconbtn" href={REPO} aria-label="rein on GitHub" title="rein on GitHub">
            <GitHubIcon />
          </a>
          <ThemeButton pref={pref} onCycle={onCycleTheme} />
          <a className="s-btn s-btn-quiet s-btn-sm" href={`${prefix}#download`}>
            Download
          </a>
        </div>
      </div>
    </header>
  );
}

export function Footer() {
  return (
    <footer className="s-footer">
      <div className="s-wrap s-footer-row">
        <div className="s-footer-brand">
          <a className="s-brand" href="/" aria-label="rein home">
            <Mark size={18} />
            <span>rein</span>
          </a>
          <p>© 2026 rein contributors. MIT licensed.</p>
        </div>
        <nav className="s-footer-links" aria-label="Footer">
          <div>
            <h2>Product</h2>
            <a href="/#download">Download</a>
            <a href="/demo/?mock=1">Live demo</a>
            <a href={`${REPO}/blob/main/CHANGELOG.md`}>Changelog</a>
          </div>
          <div>
            <h2>Source</h2>
            <a href={REPO}>GitHub</a>
            <a href={`${REPO}/blob/main/docs/self-hosting.md`}>Self-hosting</a>
            <a href={`${REPO}/issues`}>Issues</a>
          </div>
          <div>
            <h2>Legal</h2>
            <a href="/privacy/">Privacy</a>
            <a href="/terms/">Terms</a>
          </div>
        </nav>
      </div>
    </footer>
  );
}
