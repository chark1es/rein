import { bindPersistentLayer, supportsTopLayer } from "@ui-sdk/core";
import { CopyIcon, MinusIcon, SquareIcon, XIcon } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";
import { chromeKind, type WindowBridge, windowBridge } from "@/lib/platform/windowChrome";

/**
 * Minimize, maximize (restore while maximized) and close for the Windows and
 * Linux desktop window, which has no native frame (ADR-131). Pinned to the top
 * right of the window over the header that sits there; that header keeps
 * their room free (`--chrome-controls-w` in quiet.css). Like the toast
 * region, it lives in the top layer and stays live over modal dialogs, so
 * the window can always be minimized or closed. Renders nothing elsewhere.
 */
export function WindowControls() {
  const bridge = useMemo(() => (chromeKind() === "controls" ? windowBridge() : null), []);
  if (!bridge) return null;
  return <Controls bridge={bridge} />;
}

function Controls({ bridge }: { bridge: WindowBridge }) {
  const { t } = useTranslation("shell");
  const [maximized, setMaximized] = useState(false);
  const ref = useRef<HTMLDivElement | null>(null);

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
    >
      <span className="q-winctl-sep" aria-hidden="true" />
      <Tip label={t("window.minimize")}>
        <button
          type="button"
          className="q-winctl-btn"
          aria-label={t("window.minimize")}
          onClick={act(bridge.minimize)}
        >
          <MinusIcon className="q-icon" strokeWidth={1.5} aria-hidden />
        </button>
      </Tip>
      <Tip label={toggleLabel}>
        <button
          type="button"
          className="q-winctl-btn"
          aria-label={toggleLabel}
          onClick={act(bridge.toggleMaximize)}
        >
          {maximized ? (
            <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          ) : (
            <SquareIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          )}
        </button>
      </Tip>
      <Tip label={t("window.close")}>
        <button
          type="button"
          className="q-winctl-btn close"
          aria-label={t("window.close")}
          onClick={act(bridge.close)}
        >
          <XIcon className="q-icon" strokeWidth={1.5} aria-hidden />
        </button>
      </Tip>
    </div>
  );
}
