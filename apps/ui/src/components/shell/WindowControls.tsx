import { bindPersistentLayer, supportsTopLayer } from "@ui-sdk/core";
import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";
import {
  chromeKind,
  createSnapHover,
  type WindowBridge,
  windowBridge,
  windowPlatform,
} from "@/lib/platform/windowChrome";
import { useBarePane } from "./barePane";

type Glyph = "minimize" | "maximize" | "restore" | "close";

/** Windows' caption glyphs in Segoe Fluent Icons and Segoe MDL2 Assets. */
const CAPTION_CODEPOINTS: Record<Glyph, string> = {
  minimize: "",
  maximize: "",
  restore: "",
  close: "",
};

const CAPTION_FONTS = '"Segoe Fluent Icons", "Segoe MDL2 Assets"';

let captionFont: boolean | null = null;

/**
 * Whether the system has Windows' caption-glyph font: the glyphs measure
 * differently with it than with the fallback alone. Measured once.
 */
export function hasCaptionFont(): boolean {
  if (captionFont !== null) return captionFont;
  captionFont = false;
  try {
    const context = document.createElement("canvas").getContext("2d");
    if (context) {
      const sample = Object.values(CAPTION_CODEPOINTS).join("");
      context.font = "10px monospace";
      const fallback = context.measureText(sample).width;
      context.font = `10px ${CAPTION_FONTS}, monospace`;
      captionFont = context.measureText(sample).width !== fallback;
    }
  } catch {
    captionFont = false;
  }
  return captionFont;
}

/** The same glyphs as 10px outlines with a 1px stroke, where the font is missing. */
function GlyphSvg({ glyph }: { glyph: Glyph }) {
  const path = {
    minimize: "M0 5.5H10",
    maximize: "M0.5 0.5H9.5V9.5H0.5Z",
    restore: "M0.5 2.5H7.5V9.5H0.5Z M2.5 2.5V0.5H9.5V7.5H7.5",
    close: "M0.5 0.5L9.5 9.5M9.5 0.5L0.5 9.5",
  }[glyph];
  return (
    <svg
      viewBox="0 0 10 10"
      fill="none"
      stroke="currentColor"
      strokeWidth={1}
      shapeRendering={glyph === "close" ? "geometricPrecision" : "crispEdges"}
      aria-hidden="true"
      data-glyph={glyph}
    >
      <path d={path} />
    </svg>
  );
}

function CaptionGlyph({ glyph, font }: { glyph: Glyph; font: boolean }) {
  if (!font) return <GlyphSvg glyph={glyph} />;
  return (
    <span className="q-winctl-glyph" aria-hidden="true" data-glyph={glyph}>
      {CAPTION_CODEPOINTS[glyph]}
    </span>
  );
}

/**
 * Minimize, maximize (restore while maximized) and close for the Windows and
 * Linux desktop window, which has no native frame (ADR-131). Drawn like
 * Windows' own caption buttons: 46px wide, the full header height, flush with
 * the window's top right corner, glyphs dimmed while the window is inactive.
 * On Windows, resting on maximize opens the snap-layout menu. The header
 * under them keeps their room free (`--chrome-controls-w` in quiet.css). Like
 * the toast region they live in the top layer and stay live over modal
 * dialogs. Renders nothing elsewhere.
 */
export function WindowControls() {
  const bridge = useMemo(() => (chromeKind() === "controls" ? windowBridge() : null), []);
  if (!bridge) return null;
  return <Controls bridge={bridge} windows={windowPlatform() === "windows"} />;
}

function Controls({ bridge, windows }: { bridge: WindowBridge; windows: boolean }) {
  const { t } = useTranslation("shell");
  const [maximized, setMaximized] = useState(false);
  const [active, setActive] = useState(() => document.hasFocus());
  const font = useMemo(() => windows && hasCaptionFont(), [windows]);
  const ref = useRef<HTMLDivElement | null>(null);
  // Over a headerless pane's empty strip the separator has nothing to set apart.
  const bare = useBarePane();
  const snap = useMemo(
    () =>
      windows
        ? createSnapHover(() => {
            void bridge.snapLayouts().catch(() => undefined);
          })
        : null,
    [bridge, windows],
  );

  useEffect(() => {
    let live = true;
    const sync = () => {
      bridge
        .isMaximized()
        .then((value) => {
          if (live) setMaximized(value);
        })
        .catch(() => undefined);
    };
    sync();
    const stop = bridge.onResize(sync);
    return () => {
      live = false;
      void stop.then((unlisten) => unlisten());
    };
  }, [bridge]);

  // Native caption buttons dim while their window is inactive.
  useEffect(() => {
    const focus = () => setActive(true);
    const blur = () => {
      setActive(false);
      snap?.blur();
    };
    window.addEventListener("focus", focus);
    window.addEventListener("blur", blur);
    return () => {
      window.removeEventListener("focus", focus);
      window.removeEventListener("blur", blur);
      snap?.leave();
    };
  }, [snap]);

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    if (supportsTopLayer()) {
      try {
        el.showPopover();
      } catch {
        // Already shown, or the element left the page.
      }
    }
    return bindPersistentLayer(el);
  }, []);

  const act = (step: () => Promise<void>) => () => {
    void step().catch(() => undefined);
  };

  const toggleLabel = maximized ? t("window.restore") : t("window.maximize");

  return (
    // biome-ignore lint/a11y/useSemanticElements: the window's caption buttons, not a set of form fields
    <div
      ref={ref}
      className="q-winctl"
      role="group"
      aria-label={t("window.label")}
      popover={supportsTopLayer() ? "manual" : undefined}
      data-no-drag
      data-inactive={active ? undefined : ""}
      data-bare-pane={bare ? "" : undefined}
    >
      <span className="q-winctl-sep" aria-hidden="true" />
      <Tip label={t("window.minimize")}>
        <button
          type="button"
          className="q-winctl-btn"
          aria-label={t("window.minimize")}
          onClick={act(bridge.minimize)}
        >
          <CaptionGlyph glyph="minimize" font={font} />
        </button>
      </Tip>
      {/* No tooltip: on Windows a rest here opens the snap-layout menu instead. */}
      <button
        type="button"
        className="q-winctl-btn"
        aria-label={toggleLabel}
        onClick={act(bridge.toggleMaximize)}
        onPointerEnter={(event) => snap?.enter(event.buttons)}
        onPointerMove={(event) => snap?.enter(event.buttons)}
        onPointerLeave={() => snap?.leave()}
        onPointerDown={() => snap?.press()}
      >
        <CaptionGlyph glyph={maximized ? "restore" : "maximize"} font={font} />
      </button>
      <Tip label={t("window.close")}>
        <button
          type="button"
          className="q-winctl-btn close"
          aria-label={t("window.close")}
          onClick={act(bridge.close)}
        >
          <CaptionGlyph glyph="close" font={font} />
        </button>
      </Tip>
    </div>
  );
}
