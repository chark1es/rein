/*
 * Classic JSX runtime: this lazy chunk then shares only `react` with the
 * startup bundle, not `react/jsx-runtime`, which would otherwise be split
 * into a startup chunk of its own (ADR-151).
 */
/** @jsxRuntime classic */
/** @jsx React.createElement */
/** @jsxFrag React.Fragment */

import type { ReactNode } from "react";
// biome-ignore lint/correctness/noUnusedImports: the classic JSX pragma above compiles to React.createElement.
import * as React from "react";

/*
 * The few icons the secret card and Settings → Secrets draw, as inline SVG
 * with lucide's own shapes (ISC licence, lucide.dev). Drawing them here keeps
 * this lazy chunk from sharing lucide's runtime with the startup bundle,
 * which would split that runtime into a chunk of its own (ADR-151).
 */

function Glyph({ size, children }: { size: 12 | 14; children: ReactNode }) {
  return (
    <svg
      className={`q-icon s${size}`}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.5}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
    >
      {children}
    </svg>
  );
}

export function KeyGlyph() {
  return (
    <Glyph size={14}>
      <path d="M2.586 17.414A2 2 0 0 0 2 18.828V21a1 1 0 0 0 1 1h3a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1h1a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1h.172a2 2 0 0 0 1.414-.586l.814-.814a6.5 6.5 0 1 0-4-4z" />
      <circle cx="16.5" cy="7.5" r=".5" />
    </Glyph>
  );
}

export function EyeGlyph() {
  return (
    <Glyph size={14}>
      <path d="M2.062 12.348a1 1 0 0 1 0-.696 10.75 10.75 0 0 1 19.876 0 1 1 0 0 1 0 .696 10.75 10.75 0 0 1-19.876 0" />
      <circle cx="12" cy="12" r="3" />
    </Glyph>
  );
}

export function EyeOffGlyph() {
  return (
    <Glyph size={14}>
      <path d="M10.733 5.076a10.744 10.744 0 0 1 11.205 6.575 1 1 0 0 1 0 .696 10.747 10.747 0 0 1-1.444 2.49" />
      <path d="M14.084 14.158a3 3 0 0 1-4.242-4.242" />
      <path d="M17.479 17.499a10.75 10.75 0 0 1-15.417-5.151 1 1 0 0 1 0-.696 10.75 10.75 0 0 1 4.446-5.143" />
      <path d="m2 2 20 20" />
    </Glyph>
  );
}

export function ExternalGlyph() {
  return (
    <Glyph size={14}>
      <path d="M15 3h6v6" />
      <path d="M10 14 21 3" />
      <path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6" />
    </Glyph>
  );
}

export function LockGlyph() {
  return (
    <Glyph size={12}>
      <rect width="18" height="11" x="3" y="11" rx="2" ry="2" />
      <path d="M7 11V7a5 5 0 0 1 10 0v4" />
    </Glyph>
  );
}

export function CheckGlyph() {
  return (
    <Glyph size={14}>
      <circle cx="12" cy="12" r="10" />
      <path d="m16 9-5.5 5.5L8 12" />
    </Glyph>
  );
}

export function AlertGlyph() {
  return (
    <Glyph size={14}>
      <circle cx="12" cy="12" r="10" />
      <line x1="12" x2="12" y1="8" y2="12" />
      <line x1="12" x2="12.01" y1="16" y2="16" />
    </Glyph>
  );
}
