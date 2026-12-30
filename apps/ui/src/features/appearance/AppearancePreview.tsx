import type { ITheme } from "@xterm/xterm";
import { type CSSProperties, lazy, Suspense, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { HostFace } from "@/components/agent/HostFace";
import { currentTerminalTheme } from "@/features/terminal/theme";
import { machineSeed } from "@/lib/entities";
import { useMathRendering } from "@/lib/math/detect";
import { useApp } from "@/lib/store/appStore";
import { useAppearance } from "@/lib/theme/appearance";
import { MACHINE_COLORS } from "@/lib/theme/machineColors";
import { useColorRows } from "./MachineColorPicker";

const FormulaView = lazy(() =>
  import("@/components/thread/MathMarkdownBlock").then((module) => ({
    default: module.FormulaView,
  })),
);

// i18n-ignore-next-line: TeX, the same in every language
const RUN = { tex: "q", source: "$q$", display: false };
// i18n-ignore-next-line: TeX, the same in every language
const CHANCE = { tex: "p = 1 - (1 - q)^{20}", source: "$p = 1 - (1 - q)^{20}$", display: false };
// i18n-ignore-next-line: a shell command, the same in every language
const COMMAND = "vitest run --repeat 20";
// i18n-ignore-next-line: a test runner's output, the same in every language
const RESULT = "✓ 20 passed";

function Formula({ formula, typeset }: { formula: typeof RUN; typeset: boolean }) {
  const source = <span className="q-mono">{formula.source}</span>;
  if (!typeset) return source;
  return (
    <Suspense fallback={source}>
      <FormulaView formula={formula} />
    </Suspense>
  );
}

/** The terminal's colours, read again whenever the page's theme changes. */
function useTerminalColors(): ITheme {
  const [colors, setColors] = useState(currentTerminalTheme);
  useEffect(() => {
    const read = () => setColors(currentTerminalTheme());
    read();
    const observer = new MutationObserver(read);
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["class", "data-terminal-theme", "data-palette-rev"],
    });
    return () => observer.disconnect();
  }, []);
  return colors;
}

/**
 * Settings → Appearance: an open thread as this device draws it now, so the
 * theme, the terminal, math and the title bar tint each show what they do
 * (ADR-232). The computer in it is the one in front; the thread is a sample.
 */
export function AppearancePreview() {
  const { t } = useTranslation(["settings", "threadShell"]);
  const math = useMathRendering();
  const { titlebarTint } = useAppearance();
  const terminal = useTerminalColors();
  const focus = useApp((state) => state.focus);
  const rows = useColorRows();
  const machine = rows.find((row) => row.key === focus) ?? rows[0];
  const color = machine?.color ?? null;
  const tinted = titlebarTint && color !== null;
  // The sentence holds one formula where its language puts it.
  const [before = "", after = ""] = t("appearance.preview.text").split(RUN.source);
  return (
    <div
      className="q-ap-stage q-settings-plot"
      style={color ? ({ "--mc": MACHINE_COLORS[color] } as CSSProperties) : undefined}
    >
      <div className="q-ap-label">{t("threadShell:panel.preview")}</div>
      <div className="q-ap" role="img" aria-label={t("appearance.preview.label")}>
        <div className={tinted ? "bar tinted" : "bar"}>
          <span className="ttl">{t("appearance.editor.preview.title")}</span>
          {machine ? (
            <span className="who">
              <span>{machine.name}</span>
              <HostFace seed={machineSeed(machine.seed)} size={20} color={color} />
            </span>
          ) : null}
        </div>
        <div className="body">
          <p>
            {before}
            <Formula formula={RUN} typeset={math} />
            {after}
          </p>
          <span className="formula">
            <Formula formula={CHANCE} typeset={math} />
          </span>
          <pre
            className="term"
            style={{ background: terminal.background, color: terminal.foreground }}
          >
            <span style={{ color: terminal.brightBlack }}>$ </span>
            {COMMAND}
            {"\n"}
            <span style={{ color: terminal.green }}>{RESULT}</span>
          </pre>
        </div>
      </div>
    </div>
  );
}
