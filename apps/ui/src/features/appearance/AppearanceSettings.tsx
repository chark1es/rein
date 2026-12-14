import "@/styles/appearance.css";
import { Radio, RadioGroup } from "@ui-sdk/react/radio";
import type { TFunction } from "i18next";
import { CheckIcon, DownloadIcon, UploadIcon } from "lucide-react";
import { type CSSProperties, useId, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { Input } from "@/components/ui/input";
import { ShortcutCaps } from "@/components/ui/kbd";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import type { MachineColor } from "@/gen";
import { machineName } from "@/hooks/use-inbox-input";
import { machineSeed } from "@/lib/entities";
import { formatNumber } from "@/lib/i18n";
import { isPhoneApp } from "@/lib/platform/phoneStart";
import { pushToast, resolvedTheme, setMachineColor, useApp } from "@/lib/store/appStore";
import { LOCAL_MACHINE, type MachineKey, machineIdOf } from "@/lib/store/machines";
import {
  type CustomCssProblem,
  setCustomCss,
  setCustomCssOn,
  setCustomTheme,
  setPalette,
  setTitlebarTint,
  useAppearance,
} from "@/lib/theme/appearance";
import { contrast, isHex, parseColor } from "@/lib/theme/color";
import { MACHINE_COLOR_ORDER, MACHINE_COLORS } from "@/lib/theme/machineColors";
import {
  BUILT_IN_THEMES,
  type CustomTheme,
  type DerivedTheme,
  deriveTheme,
  type Mode,
  type PaletteId,
  paletteTokens,
  QUIET_SEEDS,
  SEED_KEYS,
  type Seeds,
  startingCustomTheme,
  TEXT_FLOOR,
  type ThemeToken,
  type Tokens,
} from "@/lib/theme/palette";
import { cn } from "@/lib/utils";
import { downloadTheme, parseThemeJson } from "./themeFile";

/** The colours a theme card draws: page, sidebar, text and accent. */
function swatch(id: PaletteId, mode: Mode, custom: CustomTheme | null): Seeds {
  const tokens = paletteTokens(id, mode, custom);
  if (!tokens) return QUIET_SEEDS[mode];
  return { bg: tokens.bg, side: tokens["bg-side"], fg: tokens.fg, accent: tokens.accent };
}

/** A small drawing of a theme: a sidebar strip, two text lines and an accent dot. */
function ThemeSwatch({ seeds }: { seeds: Seeds }) {
  return (
    <span className="q-theme-sw" style={{ background: seeds.bg }} aria-hidden="true">
      <span className="side" style={{ background: seeds.side }} />
      <span className="lines">
        <span style={{ background: seeds.fg }} />
        <span style={{ background: seeds.fg, opacity: 0.45 }} />
      </span>
      <span className="dot" style={{ background: seeds.accent }} />
    </span>
  );
}

/** The theme cards: each built-in, and the person's own once there is one. */
export function ThemePicker() {
  const { t } = useTranslation("settings");
  const appearance = useAppearance();
  const ids: PaletteId[] = [...BUILT_IN_THEMES.map((theme) => theme.id), "custom"];
  const labelId = useId();
  return (
    <div className="q-field q-field-block">
      <div className="lab">
        <div className="t" id={labelId}>
          {t("appearance.themes.label")}
        </div>
        <div className="s">{t(`appearance.themes.about.${appearance.palette}`)}</div>
      </div>
      <RadioGroup<PaletteId>
        className="q-theme-grid"
        aria-labelledby={labelId}
        value={appearance.palette}
        onValueChange={(id) => {
          if (id === "custom" && !appearance.custom) {
            setCustomTheme(startingCustomTheme(builtInOf(appearance.palette)));
          } else if (id) setPalette(id);
        }}
      >
        {ids.map((id) => {
          const selected = appearance.palette === id;
          const missing = id === "custom" && !appearance.custom;
          return (
            <Radio key={id} value={id} className="q-theme-card">
              {/* Both halves, so a theme's light and dark read at a glance. */}
              <span className="pair">
                <ThemeSwatch seeds={swatch(missing ? "quiet" : id, "light", appearance.custom)} />
                <ThemeSwatch seeds={swatch(missing ? "quiet" : id, "dark", appearance.custom)} />
              </span>
              <span className="nm">
                {id === "custom" && appearance.custom?.name
                  ? appearance.custom.name
                  : t(missing ? "appearance.themes.create" : `appearance.themes.names.${id}`)}
                {selected ? <CheckIcon className="q-icon s14" strokeWidth={2} aria-hidden /> : null}
              </span>
            </Radio>
          );
        })}
      </RadioGroup>
      {appearance.safeMode ? <p className="q-theme-note">{t("appearance.safeMode.on")}</p> : null}
    </div>
  );
}

function builtInOf(id: PaletteId) {
  return id === "custom" ? "quiet" : id;
}

const SEED_LABELS: Record<keyof Seeds, "page" | "sidebar" | "text" | "accent"> = {
  bg: "page",
  side: "sidebar",
  fg: "text",
  accent: "accent",
};

/** One seed: the system colour well and the hex beside it. */
function SeedField({
  seed,
  value,
  onChange,
}: {
  seed: keyof Seeds;
  value: string;
  onChange: (value: string) => void;
}) {
  const { t } = useTranslation("settings");
  const [draft, setDraft] = useState<string | null>(null);
  const label = t(`appearance.editor.seeds.${SEED_LABELS[seed]}`);
  return (
    <div className="q-seed">
      <input
        type="color"
        className="well"
        value={value}
        aria-label={label}
        onChange={(event) => onChange(event.currentTarget.value)}
      />
      <span className="nm">{label}</span>
      <Input
        className="hex q-mono"
        value={draft ?? value}
        spellCheck={false}
        maxLength={7}
        aria-label={t("appearance.editor.hexLabel", { name: label })}
        aria-invalid={draft !== null && !isHex(draft) ? true : undefined}
        onChange={(event) => {
          const next = event.currentTarget.value.trim();
          setDraft(next);
          if (isHex(next)) onChange(next.toLowerCase());
        }}
        onBlur={() => setDraft(null)}
      />
    </div>
  );
}

/**
 * A miniature of the app in the edited mode, drawn from the derived tokens,
 * so the mode not on screen can be judged too.
 */
function ThemePreview({ tokens }: { tokens: Tokens }) {
  const { t } = useTranslation("settings");
  const vars = Object.fromEntries(
    Object.entries(tokens).map(([key, value]) => [`--${key}`, value]),
  ) as CSSProperties;
  return (
    <div className="q-theme-preview" style={vars} aria-hidden="true">
      <div className="side">
        <span className="row sel">
          <span className="ttl">{t("appearance.editor.preview.thread")}</span>
          <span className="you" />
        </span>
        <span className="row">
          <span className="ttl dim">{t("appearance.editor.preview.other")}</span>
        </span>
      </div>
      <div className="main">
        <span className="h">{t("appearance.editor.preview.title")}</span>
        <span className="meta">{t("appearance.editor.preview.meta")}</span>
        <span className="code">{t("appearance.editor.preview.code")}</span>
        <span className="acts">
          <span className="link">{t("appearance.editor.preview.link")}</span>
          <span className="btn">{t("appearance.editor.preview.button")}</span>
        </span>
      </div>
    </div>
  );
}

/** The tokens an accent seed decides; when one falls short, the accent can help. */
const ACCENT_TOKENS: readonly ThemeToken[] = ["accent-fg", "accent-tx", "focus"];

/**
 * What the editor says when some text stays below its floor: which mode
 * falls short, and the seeds that can fix it. The accent is named only when
 * a token it decides is among those short.
 */
export function unreadableWarning(
  derived: Record<Mode, DerivedTheme>,
  t: TFunction<["settings", "common"]>,
): string | null {
  const light = derived.light.unreadable;
  const dark = derived.dark.unreadable;
  if (light.length === 0 && dark.length === 0) return null;
  const accent = [...light, ...dark].some((token) => ACCENT_TOKENS.includes(token));
  const which = light.length > 0 && dark.length > 0 ? "both" : light.length > 0 ? "light" : "dark";
  return t("appearance.editor.unreadable.message", {
    where: t(`appearance.editor.unreadable.${which}`),
    advice: t("appearance.editor.unreadable.advice"),
    accent: accent ? t("appearance.editor.unreadable.accent") : "",
  });
}

/** The person's own theme: four colours per mode, a preview, import and export. */
export function CustomThemeEditor() {
  const { t } = useTranslation(["settings", "common"]);
  const appearance = useAppearance();
  const scheme = useApp((state) => state.ui.theme);
  const [mode, setMode] = useState<Mode>(resolvedTheme(scheme));
  const fileRef = useRef<HTMLInputElement>(null);
  const theme = appearance.custom;
  if (!theme || appearance.palette !== "custom") return null;
  const seeds = theme[mode];
  const fg = parseColor(seeds.fg);
  const bg = parseColor(seeds.bg);
  const ratio = fg && bg ? contrast(fg, bg) : 0;
  // Worked out on every edit, for both modes: the preview's tokens, and
  // whether any text still falls short once rein has moved it as far as it
  // can, so a shortfall in the mode not on screen still shows.
  const derived = deriveTheme(seeds);
  const warning = unreadableWarning(
    { light: deriveTheme(theme.light), dark: deriveTheme(theme.dark) },
    t,
  );
  const update = (key: keyof Seeds, value: string) =>
    setCustomTheme({ ...theme, [mode]: { ...seeds, [key]: value } });

  const exportTheme = () => downloadTheme(theme);

  const importTheme = async (file: File) => {
    const result = parseThemeJson(await file.text());
    if (!result.ok) {
      pushToast({
        title: t("appearance.editor.importFailed"),
        description: t(`appearance.editor.importProblems.${result.reason}`),
        variant: "error",
      });
      return;
    }
    setCustomTheme(result.theme);
    pushToast({
      title: t("appearance.editor.imported", {
        name: result.theme.name || t("appearance.themes.names.custom"),
      }),
      variant: "success",
    });
  };

  return (
    <div className="q-group">
      <h2>{t("appearance.editor.title")}</h2>
      <p className="desc">{t("appearance.editor.lead")}</p>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("appearance.editor.name")}</div>
        </div>
        <div className="ctl">
          <Input
            className="q-theme-name"
            value={theme.name}
            maxLength={60}
            placeholder={t("appearance.themes.names.custom")}
            aria-label={t("appearance.editor.name")}
            onChange={(event) => setCustomTheme({ ...theme, name: event.currentTarget.value })}
          />
        </div>
      </div>
      <div className="q-field q-field-block">
        <div className="q-theme-edit">
          <div className="seeds">
            <SegmentedControl
              aria-label={t("appearance.editor.mode")}
              value={mode}
              onValueChange={(value) => {
                if (value) setMode(value as Mode);
              }}
            >
              <SegmentedControlItem value="light">
                {t("appearance.schemes.light")}
              </SegmentedControlItem>
              <SegmentedControlItem value="dark">
                {t("appearance.schemes.dark")}
              </SegmentedControlItem>
            </SegmentedControl>
            {SEED_KEYS.map((key) => (
              <SeedField
                key={`${mode}-${key}`}
                seed={key}
                value={seeds[key]}
                onChange={(value) => update(key, value)}
              />
            ))}
            <p className={cn("q-theme-ratio", ratio < TEXT_FLOOR && "low")} aria-live="polite">
              {ratio < TEXT_FLOOR
                ? t("appearance.editor.lowContrast", {
                    ratio: formatNumber(ratio, { maximumFractionDigits: 1 }),
                  })
                : t("appearance.editor.contrast", {
                    ratio: formatNumber(ratio, { maximumFractionDigits: 1 }),
                  })}
            </p>
            {warning ? <p className="q-theme-ratio low">{warning}</p> : null}
          </div>
          <ThemePreview tokens={derived.tokens} />
        </div>
        <div className="q-theme-actions">
          <button type="button" className="q-btn secondary" onClick={exportTheme}>
            <DownloadIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("appearance.editor.export")}
          </button>
          <button
            type="button"
            className="q-btn secondary"
            onClick={() => fileRef.current?.click()}
          >
            <UploadIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("appearance.editor.import")}
          </button>
          <input
            ref={fileRef}
            type="file"
            accept="application/json,.json"
            hidden
            onChange={(event) => {
              const file = event.currentTarget.files?.[0];
              event.currentTarget.value = "";
              if (file) void importTheme(file);
            }}
          />
          <span className="grow" />
          <button
            type="button"
            className="q-btn ghost"
            onClick={() => setCustomTheme({ ...startingCustomTheme(), name: theme.name })}
          >
            {t("appearance.editor.reset")}
          </button>
        </div>
      </div>
    </div>
  );
}

// i18n-ignore-next-line: CSS source, the same in every language
const CSS_EXAMPLE = '[data-slot="button"] {\n  border-radius: 4px;\n}';
// i18n-ignore-next-line: the URL flag itself, typed as is in every language
const SAFE_MODE_FLAG = "?safe-mode";

/** Custom CSS: what it is, what can go wrong, and the way back. */
export function CustomCssSection() {
  const { t } = useTranslation(["settings", "common"]);
  const appearance = useAppearance();
  const [draft, setDraft] = useState(appearance.customCss);
  const [problem, setProblem] = useState<CustomCssProblem | null>(null);
  const textId = useId();
  if (isPhoneApp()) {
    return (
      <div className="q-group">
        <h2>{t("appearance.css.title")}</h2>
        <p className="desc">{t("appearance.css.phone")}</p>
      </div>
    );
  }
  const dirty = draft !== appearance.customCss;
  return (
    <div className="q-group">
      <h2>{t("appearance.css.title")}</h2>
      <p className="desc">{t("appearance.css.lead")}</p>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("appearance.css.toggle")}</div>
          <div className="s">
            {appearance.safeMode
              ? t("appearance.safeMode.on")
              : appearance.customCssOn
                ? t("appearance.css.on")
                : t("appearance.css.off")}
          </div>
        </div>
        <div className="ctl">
          <Switch
            checked={appearance.customCssOn}
            aria-label={t("appearance.css.toggle")}
            disabled={!appearance.customCss.trim()}
            onCheckedChange={(on) => setCustomCssOn(on)}
          />
        </div>
      </div>
      <div className="q-field q-field-block">
        <label className="q-css-label" htmlFor={textId}>
          {t("appearance.css.label")}
        </label>
        <Textarea
          id={textId}
          className="q-css-input q-mono"
          value={draft}
          spellCheck={false}
          placeholder={CSS_EXAMPLE}
          aria-invalid={problem ? true : undefined}
          aria-describedby={`${textId}-help`}
          onChange={(event) => {
            setDraft(event.currentTarget.value);
            setProblem(null);
          }}
        />
        <div className="q-css-foot">
          <p id={`${textId}-help`} className={cn("q-css-help", problem && "err")}>
            {problem ? t(`appearance.css.problems.${problem}`) : t("appearance.css.help")}
          </p>
          <button
            type="button"
            className="q-btn primary"
            disabled={!dirty}
            onClick={() => setProblem(setCustomCss(draft))}
          >
            {t("appearance.css.apply")}
          </button>
        </div>
        <div className="q-css-risk">
          <p>{t("appearance.css.risks")}</p>
          <p>
            {t("appearance.css.recover")} <ShortcutCaps command="appearance.reset" />{" "}
            {t("appearance.css.recoverUrl")} <code>{SAFE_MODE_FLAG}</code>
          </p>
        </div>
      </div>
    </div>
  );
}

type ColorRow = {
  key: MachineKey;
  name: string;
  seed: string;
  color: MachineColor | null;
  supported: boolean | undefined;
};

function useColorRows(): ColorRow[] {
  const machines = useApp((state) => state.machines);
  const focus = useApp((state) => state.focus);
  const elsewhere = useApp((state) => state.elsewhere);
  const own = useApp((state) =>
    state.focus === LOCAL_MACHINE
      ? state.daemonMachineId
      : (state.elsewhere[LOCAL_MACHINE]?.daemonMachineId ?? null),
  );
  return useMemo(() => {
    const connected = new Set<MachineKey>([...(focus ? [focus] : []), ...Object.keys(elsewhere)]);
    return [...connected].map((key) => ({
      key,
      name: machineName(key, machines[key]?.name),
      seed: machineIdOf(key) ?? own ?? key,
      color: machines[key]?.color ?? null,
      supported: machines[key]?.colorSupported,
    }));
  }, [machines, focus, elsewhere, own]);
}

/** One computer's colour: none, or one of the six. */
function ColorPicker({ row }: { row: ColorRow }) {
  const { t } = useTranslation("settings");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Only a computer that said it keeps a colour gets the picker: an older
  // daemon, or one whose hello has not arrived yet, cannot store one.
  const disabled = busy || row.supported !== true;
  const choose = async (color: MachineColor | null) => {
    if (color === row.color) return;
    setBusy(true);
    setError(null);
    const result = await setMachineColor(row.key, color);
    setBusy(false);
    if (!result.ok) setError(result.error);
  };
  const options: Array<MachineColor | null> = [null, ...MACHINE_COLOR_ORDER];
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t q-mc-name">
          <EntityAvatar seed={machineSeed(row.seed)} kind="machine" label={row.name} size={16} />
          <span>{row.name}</span>
        </div>
        <div className={cn("s", error && "q-err-text")}>
          {error ??
            (row.supported === false
              ? t("appearance.machineColors.update", { name: row.name })
              : row.supported === undefined
                ? t("appearance.machineColors.checking", { name: row.name })
                : row.color
                  ? t(`appearance.machineColors.names.${row.color}`)
                  : t("appearance.machineColors.none"))}
        </div>
      </div>
      <RadioGroup<MachineColor | "none">
        className="ctl q-mc-pick"
        aria-label={t("appearance.machineColors.pickLabel", { name: row.name })}
        value={row.color ?? "none"}
        disabled={disabled}
        onValueChange={(value) => void choose(!value || value === "none" ? null : value)}
      >
        {options.map((color) => {
          const label = color
            ? t(`appearance.machineColors.names.${color}`)
            : t("appearance.machineColors.none");
          return (
            <Radio
              key={color ?? "none"}
              value={color ?? "none"}
              aria-label={label}
              title={label}
              className={cn("q-mc-opt", !color && "none")}
              style={(color ? { "--mc": MACHINE_COLORS[color] } : {}) as CSSProperties}
            />
          );
        })}
      </RadioGroup>
    </div>
  );
}

/** A colour per computer, saved on each computer, and the title bar tint. */
export function MachineColorsSection() {
  const { t } = useTranslation("settings");
  const rows = useColorRows();
  const appearance = useAppearance();
  return (
    <div className="q-group">
      <h2>{t("appearance.machineColors.title")}</h2>
      <p className="desc">{t("appearance.machineColors.lead")}</p>
      {rows.length === 0 ? (
        <p className="desc">{t("appearance.machineColors.empty")}</p>
      ) : (
        rows.map((row) => <ColorPicker key={row.key} row={row} />)
      )}
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("appearance.machineColors.tint")}</div>
          <div className="s">{t("appearance.machineColors.tintHint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={appearance.titlebarTint}
            aria-label={t("appearance.machineColors.tint")}
            onCheckedChange={(on) => setTitlebarTint(on)}
          />
        </div>
      </div>
    </div>
  );
}
