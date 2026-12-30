import {
  CircleCheckIcon,
  CircleDotIcon,
  KeyRoundIcon,
  MoreHorizontalIcon,
  PencilIcon,
  PlusIcon,
  RefreshCwIcon,
  Trash2Icon,
  TriangleAlertIcon,
  XIcon,
} from "lucide-react";
import {
  createContext,
  type ReactNode,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Trans, useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Checkbox } from "@/components/ui/checkbox";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "@/components/ui/collapsible";
import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { LoadingState, Skeleton, SkeletonFields } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { Tip } from "@/components/ui/tooltip";
import { storeGeneration } from "@/features/settingsScope/perComputer";
import { EachComputer, type SettingsComputer } from "@/features/settingsScope/ScopedPage";
import {
  ComputerGenerators,
  TextGenerationScope,
} from "@/features/text-generation/TextGenerationSettings";
import type {
  AgentState,
  HarnessKind,
  ProxyAccessKey,
  ProxyCapabilities,
  ProxyDiagnostic,
  ProxyModel,
  ProxyProfile,
  ProxyProfileId,
  ThreadSummary,
} from "@/gen";
import { HARNESS_LABELS } from "@/lib/entities";
import { formatList, formatNumber, i18n } from "@/lib/i18n";
import { formatRelativeTime } from "@/lib/i18n/durations";
import { sliceFor, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import {
  accessKeysOf,
  firstAccessKey,
  frontProxyStore,
  harnessAccessKey,
  type ProxyStore,
  proxyCatalogKey,
  proxyPatch,
  supportsAccessKeys,
  useProxyStoreOf,
} from "./proxyStore";

const HARNESSES: HarnessKind[] = ["claude_code", "codex", "opencode", "antigravity"];

const p = () => i18n.getFixedT(null, "settings", "proxy");

function buildLabel(capabilities: ProxyCapabilities | null): string {
  const t = p();
  if (!capabilities) return t("build.notTested");
  const fork =
    capabilities.performance ||
    capabilities.fork_model_enrichment ||
    capabilities.usage_queue ||
    capabilities.cooldowns;
  if (fork) return t("build.fork");
  if (capabilities.credentials_verify || capabilities.legacy_usage) return t("build.upstream");
  return t("build.unknown");
}

type ProbeRow = { label: string; value: string; ok: boolean | "neutral"; hint?: string };

/** profile id → `detected_at` of the probe whose results were hidden, on this device. */
const PROBE_HIDDEN_KEY = "rein.proxyProbeHidden";

function readHiddenProbes(): Record<string, string> {
  try {
    const raw = window.localStorage.getItem(PROBE_HIDDEN_KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : {};
    return parsed && typeof parsed === "object" ? (parsed as Record<string, string>) : {};
  } catch {
    return {};
  }
}

/**
 * Whether this profile's probe results are hidden. Hiding is tied to the probe
 * it was done on, so the next probe's results show again.
 */
function useProbeHidden(
  profileId: ProxyProfileId,
  detectedAt: string | null,
): [boolean, (hidden: boolean) => void] {
  const [hiddenAt, setHiddenAt] = useState<string | null>(
    () => readHiddenProbes()[profileId] ?? null,
  );
  const set = (hidden: boolean) => {
    const next = hidden ? detectedAt : null;
    setHiddenAt(next);
    try {
      const all = readHiddenProbes();
      if (next) all[profileId] = next;
      else delete all[profileId];
      window.localStorage.setItem(PROBE_HIDDEN_KEY, JSON.stringify(all));
    } catch {
      // Non-fatal: the choice still applies until the page reloads.
    }
  };
  return [detectedAt !== null && hiddenAt === detectedAt, set];
}

function managementValue(capabilities: ProxyCapabilities): string {
  const t = p();
  const state =
    capabilities.management === "available"
      ? t("management.available")
      : capabilities.management === "open"
        ? t("management.open")
        : capabilities.management === "needs_key"
          ? t("management.needsKey")
          : capabilities.management === "disabled"
            ? t("management.disabled")
            : t("management.unknown");
  return capabilities.version ? `${state} · ${capabilities.version}` : state;
}

/** What a person needs from a probe of a proxy that answered. */
function summaryRows(capabilities: ProxyCapabilities, explained: boolean): ProbeRow[] {
  const t = p();
  const shapes = [
    capabilities.claude_models ? "Claude" : null,
    capabilities.openai_models ? "OpenAI" : null,
    capabilities.gemini_models ? "Gemini" : null,
  ].filter((shape): shape is string => shape !== null);
  const usageKnown = capabilities.usage_queue || capabilities.legacy_usage;
  return [
    {
      label: t("summary.management"),
      value: managementValue(capabilities),
      ok: capabilities.management === "available" || capabilities.management === "open",
      // The probe's own words, above, say more than this does.
      ...(explained
        ? {}
        : capabilities.management === "needs_key"
          ? { hint: t("summary.needsKeyHint") }
          : capabilities.management === "disabled"
            ? { hint: t("summary.disabledHint") }
            : {}),
    },
    {
      label: t("summary.modelShape"),
      value:
        shapes.length > 0 ? formatList(shapes, "conjunction", "narrow") : t("summary.noneDetected"),
      ok: shapes.length > 0,
    },
    {
      label: t("summary.usageHistory"),
      value: usageKnown ? t("summary.usageFromProxy") : t("summary.usageLocal"),
      ok: usageKnown ? true : "neutral",
    },
  ];
}

const yesNo = (value: boolean, yes: string, no: string): ProbeRow["value"] => (value ? yes : no);

/** Everything else the probe learned, behind a disclosure. */
function detailRows(capabilities: ProxyCapabilities): ProbeRow[] {
  const t = p();
  const row = (label: string, value: string, ok: boolean): ProbeRow => ({ label, value, ok });
  const supported = t("detail.supported");
  const missing = t("detail.notAvailable");
  const route = t("detail.routePresent");
  const reported = t("detail.reported");
  const notReported = t("detail.notReported");
  return [
    row(t("detail.build"), buildLabel(capabilities), true),
    ...(capabilities.commit ? [row(t("detail.commit"), capabilities.commit, true)] : []),
    row(
      t("detail.usageQueue"),
      yesNo(capabilities.usage_queue, supported, missing),
      capabilities.usage_queue,
    ),
    row(
      t("detail.legacyUsage"),
      yesNo(capabilities.legacy_usage, t("detail.supportedLegacy"), missing),
      capabilities.legacy_usage,
    ),
    row(
      t("detail.configV8"),
      yesNo(capabilities.v8_config, supported, missing),
      capabilities.v8_config,
    ),
    row(
      t("detail.performance"),
      yesNo(capabilities.performance, route, missing),
      capabilities.performance,
    ),
    row(
      t("detail.credentialsVerify"),
      yesNo(capabilities.credentials_verify, route, missing),
      capabilities.credentials_verify,
    ),
    row(
      t("detail.cooldowns"),
      yesNo(capabilities.cooldowns, reported, notReported),
      capabilities.cooldowns,
    ),
    row(
      t("detail.quotaProviders"),
      yesNo(capabilities.quota_providers, reported, notReported),
      capabilities.quota_providers,
    ),
  ];
}

/**
 * The computer whose CLIProxyAPI profiles this part of the page shows
 * (ADR-159): a profile, its keys and its overrides are that computer's own.
 * Outside a computer's section it is the computer in front.
 */
const ProxyScope = createContext<{ store: ProxyStore; host: string; key: string } | null>(null);

const NO_THREADS: Record<string, ThreadSummary> = {};

function useProxyStore(): ProxyStore {
  return useContext(ProxyScope)?.store ?? frontProxyStore;
}

function useHostName(): string {
  const { t } = useTranslation(["settings", "common"]);
  const scoped = useContext(ProxyScope)?.host ?? null;
  const name = useApp((state) =>
    state.localHostId ? (state.hosts[state.localHostId]?.name ?? null) : null,
  );
  return scoped ?? name ?? t("textGeneration.thisHost");
}

/** "480" → "8 min": a cooldown a person can plan around. */
function cooldownText(seconds: bigint | number | null | undefined): string {
  const t = p();
  if (seconds == null) return t("cooldown.plain");
  const value = Number(seconds);
  const unit = (amount: number, name: "second" | "minute" | "hour") =>
    formatNumber(amount, { style: "unit", unit: name, unitDisplay: "short" });
  const left =
    value < 60
      ? unit(Math.max(1, Math.round(value)), "second")
      : value < 3_600
        ? unit(Math.round(value / 60), "minute")
        : unit(Math.round(value / 3_600), "hour");
  return t("cooldown.left", { left });
}

/** What a probe found wrong, or worth knowing, and what to do about it. */
function Diagnostics({ diagnostics }: { diagnostics: ProxyDiagnostic[] }) {
  return (
    <ul className="q-probe-notes">
      {diagnostics.map((diagnostic) => (
        <li key={`${diagnostic.code}:${diagnostic.message}`}>
          {diagnostic.level === "info" ? (
            <CircleDotIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
          ) : (
            <TriangleAlertIcon
              className={cn("q-icon s14", diagnostic.level === "error" ? "q-danger" : "q-warn")}
              strokeWidth={1.5}
              aria-hidden
            />
          )}
          <div>
            <div className="t">{withCode(sentence(diagnostic.message))}</div>
            {diagnostic.hint ? <div className="s">{withCode(diagnostic.hint)}</div> : null}
          </div>
        </li>
      ))}
    </ul>
  );
}

/** The daemon's messages start in lower case, to follow a name; here they stand alone. */
function sentence(message: string): string {
  return message.charAt(0).toLocaleUpperCase() + message.slice(1);
}

/** The daemon marks config names with backticks; they are set in the code face. */
function withCode(text: string): ReactNode {
  return text.split("`").map((part, index) =>
    index % 2 === 1 ? (
      // biome-ignore lint/suspicious/noArrayIndexKey: the parts of one fixed sentence
      <code key={index} className="q-mono">
        {part}
      </code>
    ) : (
      part
    ),
  );
}

/** A row's glyph: works, doesn't, or neither. */
function ProbeGlyph({ ok }: { ok: ProbeRow["ok"] }) {
  const Icon = ok === true ? CircleCheckIcon : ok === false ? TriangleAlertIcon : CircleDotIcon;
  return (
    <Icon
      className={cn("q-icon s14", ok === true ? "q-ok" : ok === false ? "q-warn" : "q-faint")}
      strokeWidth={1.5}
      aria-hidden
    />
  );
}

/**
 * The connection's state and the last probe of it: one line that says whether
 * it works, then what is wrong and what the proxy offers.
 */
function ProbeRows({ profile }: { profile: ProxyProfile }) {
  const proxy = useProxyStore();
  const { t } = useTranslation(["settings", "common"]);
  const host = useHostName();
  const report = proxy.useProxy((state) => state.reports[profile.id]);
  const testing = proxy.useProxy((state) => state.testing[profile.id] ?? false);
  // Probe sends this profile's id to this computer: only once its own read succeeded.
  const readOk = proxy.useProxy(proxyReadOk);
  const caps = report?.capabilities ?? profile.capabilities;
  const [hidden, setHidden] = useProbeHidden(profile.id, caps?.detected_at ?? null);
  const problems = (report?.diagnostics ?? []).filter((entry) => entry.level !== "info");
  const notes = (report?.diagnostics ?? []).filter((entry) => entry.level === "info");
  // An unreachable proxy told rein nothing else: the rest would only read "no".
  const found = caps?.reachable ? caps : null;
  const hasResults = problems.length > 0 || found !== null;
  const summary = found ? summaryRows(found, report !== undefined) : [];
  const latency = report?.capabilities.reachable
    ? formatNumber(Number(report.latency_ms), {
        style: "unit",
        unit: "millisecond",
        unitDisplay: "short",
      })
    : null;

  return (
    <>
      <div className="q-field q-field-auto">
        <div className="lab">
          <div className="t q-probe-state" role="status">
            {testing ? (
              <>
                <RefreshCwIcon
                  className="q-icon s14 q-spin q-faint"
                  strokeWidth={1.5}
                  aria-hidden
                />
                {t("proxy.probe.probing")}
              </>
            ) : caps ? (
              <>
                {caps.reachable ? (
                  <ProbeGlyph ok={problems.length === 0} />
                ) : (
                  <TriangleAlertIcon
                    className="q-icon s14 q-danger"
                    strokeWidth={1.5}
                    aria-hidden
                  />
                )}
                {!caps.reachable
                  ? t("proxy.summary.unreachable")
                  : problems.length > 0
                    ? t("proxy.probe.connectedProblems", { count: problems.length })
                    : t("proxy.probe.connected")}
              </>
            ) : (
              <>
                <ProbeGlyph ok="neutral" />
                {t("proxy.probe.never")}
              </>
            )}
          </div>
          {caps ? (
            <div className="s">
              {[
                latency,
                t("proxy.probe.when", { when: formatRelativeTime(caps.detected_at), host }),
              ]
                .filter(Boolean)
                .join(" · ")}
            </div>
          ) : null}
        </div>
        <div className="ctl">
          {hasResults && !testing ? (
            <button
              type="button"
              className="q-btn ghost"
              aria-expanded={!hidden}
              onClick={() => setHidden(!hidden)}
            >
              <SwapLabel labels={[t("proxy.probe.hide"), t("proxy.probe.show")]} on={hidden} />
            </button>
          ) : null}
          <button
            type="button"
            className="q-btn secondary"
            disabled={testing || !readOk}
            onClick={() => void proxy.testProxyProfile(profile.id)}
          >
            {t("proxy.probe.title")}
          </button>
        </div>
      </div>
      {hasResults && !hidden ? (
        <div className="q-field q-field-block q-probe-results" data-stale={testing || undefined}>
          {problems.length > 0 ? <Diagnostics diagnostics={problems} /> : null}
          {found ? (
            <>
              <dl className="q-probe-facts">
                {summary.map((row) => (
                  <div key={row.label}>
                    <dt>{row.label}</dt>
                    <dd>
                      <ProbeGlyph ok={row.ok} />
                      <span>
                        {row.value}
                        {row.ok === false && row.hint ? (
                          <span className="q-faint"> · {row.hint}</span>
                        ) : null}
                      </span>
                    </dd>
                  </div>
                ))}
              </dl>
              <Collapsible className="text-xs">
                <CollapsibleTrigger className="gap-2 text-xs">
                  {t("proxy.probe.details")}
                </CollapsibleTrigger>
                <CollapsiblePanel>
                  <dl className="q-probe-facts compact">
                    {detailRows(found).map((row) => (
                      <div key={row.label}>
                        <dt>{row.label}</dt>
                        <dd className={row.ok ? undefined : "q-faint"}>
                          <span>{row.value}</span>
                        </dd>
                      </div>
                    ))}
                  </dl>
                  {notes.length > 0 ? <Diagnostics diagnostics={notes} /> : null}
                </CollapsiblePanel>
              </Collapsible>
            </>
          ) : null}
        </div>
      ) : null}
    </>
  );
}

function ModelTableHead() {
  const { t } = useTranslation(["settings", "common"]);
  return (
    <thead>
      <tr>
        <th>{t("proxy.models.model")}</th>
        <th>{t("proxy.models.mapsTo")}</th>
        <th className="r">{t("proxy.models.context")}</th>
      </tr>
    </thead>
  );
}

function ModelTable({ models, loading }: { models: ProxyModel[]; loading: boolean }) {
  const { t } = useTranslation(["settings", "common"]);
  if (loading && models.length === 0) {
    return (
      <LoadingState label={t("proxy.models.reading")}>
        <table className="q-tbl">
          {/* The real table's header, so the columns do not move when rows arrive. */}
          <ModelTableHead />
          <tbody>
            {["52%", "38%", "60%"].map((width) => (
              <tr key={width}>
                <td>
                  <Skeleton width={width} height={10} />
                </td>
                <td>
                  <Skeleton width={64} height={9} />
                </td>
                <td className="r">
                  <Skeleton width={36} height={9} style={{ marginLeft: "auto" }} />
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </LoadingState>
    );
  }
  if (models.length === 0) {
    return (
      <p className="q-faint" style={{ fontSize: 12, margin: 0 }}>
        {t("proxy.models.empty")}
      </p>
    );
  }
  return (
    <table className="q-tbl">
      <ModelTableHead />
      <tbody>
        {models.map((model) => (
          <tr key={`${model.id}:${model.source}`} className="hov">
            <td>
              <span className="q-mono">{model.id}</span>
              {model.alias_of ? (
                <span className="q-badge" style={{ height: 18, marginLeft: 6 }}>
                  {t("proxy.models.custom")}
                </span>
              ) : null}
            </td>
            <td data-label={t("proxy.models.mapsTo")} className="q-faint">
              {model.alias_of ? (
                <>
                  <span className="q-mono">{model.alias_of}</span> · {t("proxy.models.keepsId")}
                </>
              ) : (
                "—"
              )}
            </td>
            <td data-label={t("proxy.models.context")} className="r num">
              {model.context_length != null ? formatContext(Number(model.context_length)) : "—"}
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

function formatContext(tokens: number): string {
  return formatNumber(tokens, { notation: "compact", maximumFractionDigits: 1 });
}

type KeyDraft = { id: number; label: string; key: string };

let keyDraftId = 0;

function newKeyDraft(label: string): KeyDraft {
  keyDraftId += 1;
  return { id: keyDraftId, label, key: "" };
}

/** The new-profile form; the section's heading opens it. */
function AddProfile({ onClose }: { onClose: () => void }) {
  const proxy = useProxyStore();
  const { t } = useTranslation(["settings", "common"]);
  const host = useHostName();
  const [name, setName] = useState("CLIProxyAPI");
  const [baseUrl, setBaseUrl] = useState("http://127.0.0.1:8317");
  const [managementKey, setManagementKey] = useState("");
  const [keys, setKeys] = useState<KeyDraft[]>(() => [newKeyDraft(t("proxy.keys.defaultLabel"))]);
  const [isDefault, setIsDefault] = useState(false);
  const [saving, setSaving] = useState(false);
  // A key with a value needs a label; a row left blank is skipped.
  const entered = keys.filter((key) => key.key.trim());
  const unlabelled = entered.some((key) => !key.label.trim());

  return (
    <div className="q-group">
      <h2>{t("proxy.add.title")}</h2>
      <p className="desc">{t("proxy.add.hint", { host })}</p>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("proxy.add.label")}</div>
        </div>
        <div className="ctl">
          <input
            className="q-input"
            value={name}
            onChange={(event) => setName(event.target.value)}
            aria-label={t("proxy.add.labelLabel")}
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("forges.add.baseUrl")}</div>
        </div>
        <div className="ctl">
          <input
            className="q-input q-mono"
            value={baseUrl}
            onChange={(event) => setBaseUrl(event.target.value)}
            aria-label={t("proxy.add.baseUrlLabel")}
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("proxy.managementKey")}</div>
          <div className="s">{t("textGeneration.writeOnly")}</div>
        </div>
        <div className="ctl">
          <input
            className="q-input q-mono"
            type="password"
            value={managementKey}
            onChange={(event) => setManagementKey(event.target.value)}
            placeholder={t("proxy.storedOn", { host })}
            aria-label={t("proxy.managementKey")}
          />
        </div>
      </div>
      <div className="q-field" style={{ alignItems: "flex-start" }}>
        <div className="lab">
          <div className="t">{t("proxy.keys.title")}</div>
          <div className="s">{t("proxy.accessKeyHint")}</div>
        </div>
        <div className="ctl" style={{ display: "block" }}>
          <div className="q-keydrafts">
            {keys.map((key, index) => (
              <div key={key.id} className="row">
                <input
                  className="q-input lbl"
                  value={key.label}
                  onChange={(event) =>
                    setKeys(
                      keys.map((row) =>
                        row.id === key.id ? { ...row, label: event.target.value } : row,
                      ),
                    )
                  }
                  placeholder={t("proxy.keys.labelPlaceholder")}
                  aria-label={t("proxy.keys.labelLabel", { index: index + 1 })}
                  maxLength={64}
                />
                <input
                  className="q-input q-mono"
                  type="password"
                  value={key.key}
                  onChange={(event) =>
                    setKeys(
                      keys.map((row) =>
                        row.id === key.id ? { ...row, key: event.target.value } : row,
                      ),
                    )
                  }
                  placeholder={t("proxy.storedOn", { host })}
                  aria-label={t("proxy.keys.secretLabel", {
                    label: key.label.trim() || t("proxy.keys.labelPlaceholder"),
                  })}
                />
                {keys.length > 1 ? (
                  <button
                    type="button"
                    className="q-ibtn"
                    onClick={() => setKeys(keys.filter((row) => row.id !== key.id))}
                    aria-label={t("proxy.keys.removeDraft", {
                      label: key.label.trim() || t("proxy.keys.labelPlaceholder"),
                    })}
                  >
                    <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  </button>
                ) : null}
              </div>
            ))}
          </div>
          <button
            type="button"
            className="q-btn ghost q-inline-start"
            style={{ marginTop: 6 }}
            onClick={() => setKeys([...keys, newKeyDraft("")])}
          >
            <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("proxy.keys.addAnother")}
          </button>
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("common:default")}</div>
        </div>
        <div className="ctl">
          <Checkbox
            checked={isDefault}
            aria-label={t("proxy.add.defaultLabel")}
            onCheckedChange={(next) => setIsDefault(next === true)}
          />
        </div>
      </div>
      <div className="q-savebar">
        <button type="button" className="q-btn ghost" onClick={onClose}>
          {t("common:cancel")}
        </button>
        <button
          type="button"
          className="q-btn primary"
          disabled={saving || !name.trim() || !baseUrl.trim() || unlabelled}
          onClick={() => {
            setSaving(true);
            void proxy
              .addProxyProfile({
                name: name.trim(),
                base_url: baseUrl.trim(),
                management_key: managementKey.trim() || null,
                // The first key also goes as `api_key`: a daemon from before
                // access keys ignores the list and keeps that one.
                api_key: entered[0]?.key.trim() || null,
                access_keys: entered.map((key) => ({
                  label: key.label.trim(),
                  key: key.key.trim(),
                })),
                default: isDefault,
              })
              .then((profile) => {
                setSaving(false);
                if (profile) onClose();
              });
          }}
        >
          <SwapLabel labels={[t("proxy.add.save"), t("common:saving")]} on={saving} />
        </button>
      </div>
    </div>
  );
}

function ProfileField({
  label,
  value,
  onSave,
}: {
  label: string;
  value: string;
  onSave: (next: string) => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const [draft, setDraft] = useState(value);
  useEffect(() => setDraft(value), [value]);
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t">{label}</div>
      </div>
      <div className="ctl">
        <input
          className="q-input q-mono"
          value={draft}
          onChange={(event) => setDraft(event.target.value)}
          aria-label={label}
        />
        <button
          type="button"
          className="q-btn primary"
          disabled={draft === value}
          onClick={() => onSave(draft.trim())}
        >
          {t("common:save")}
        </button>
      </div>
    </div>
  );
}

function SecretField({
  label,
  sub,
  hasKey,
  onReplace,
  onClear,
}: {
  label: string;
  sub?: string;
  hasKey: boolean;
  onReplace: (value: string) => void;
  onClear: () => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const host = useHostName();
  const [editing, setEditing] = useState(false);
  const [value, setValue] = useState("");
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t">{label}</div>
        {sub ? <div className="s">{sub}</div> : null}
      </div>
      <div className="ctl">
        {editing ? (
          <>
            <input
              className="q-input q-mono"
              type="password"
              value={value}
              onChange={(event) => setValue(event.target.value)}
              placeholder={t("proxy.newKey")}
              aria-label={t("proxy.newKeyLabel", { label })}
            />
            <button type="button" className="q-btn ghost" onClick={() => setEditing(false)}>
              {t("common:cancel")}
            </button>
            <button
              type="button"
              className="q-btn primary"
              disabled={!value.trim()}
              onClick={() => {
                onReplace(value.trim());
                setValue("");
                setEditing(false);
              }}
            >
              {t("common:save")}
            </button>
          </>
        ) : (
          <>
            <span className="q-secret">
              <KeyRoundIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {hasKey ? t("proxy.storedOn", { host }) : t("proxy.noKeyStored")}
            </span>
            {hasKey ? (
              <button type="button" className="q-btn ghost danger" onClick={onClear}>
                {t("common:remove")}
              </button>
            ) : null}
            <button type="button" className="q-btn secondary" onClick={() => setEditing(true)}>
              {t("proxy.replace")}
            </button>
          </>
        )}
      </div>
    </div>
  );
}

/** The harnesses whose enabled toggle uses `key`, in display order. */
function harnessesUsing(profile: ProxyProfile, key: ProxyAccessKey): HarnessKind[] {
  return HARNESSES.filter((harness) => {
    const override = profile.harnesses.find((candidate) => candidate.harness === harness);
    return override?.enabled === true && harnessAccessKey(profile, override) === key.id;
  });
}

/** One stored key: its label, where it is used, and rename / replace / remove. */
function AccessKeyRow({
  profile,
  accessKey,
}: {
  profile: ProxyProfile;
  accessKey: ProxyAccessKey;
}) {
  const proxy = useProxyStore();
  const { t } = useTranslation(["settings", "common"]);
  const host = useHostName();
  const [mode, setMode] = useState<"view" | "rename" | "replace">("view");
  const [value, setValue] = useState("");
  const [confirmRemove, setConfirmRemove] = useState(false);
  // Only a daemon that read the secret says it is stored.
  const stored = accessKey.has_secret === true;
  const users = harnessesUsing(profile, accessKey);
  const close = () => {
    setMode("view");
    setValue("");
  };
  const save = () => {
    const next = value.trim();
    if (!next) return;
    void proxy
      .updateProxyProfile(
        profile.id,
        proxyPatch({
          update_access_keys: [
            mode === "rename"
              ? { id: accessKey.id, label: next, key: null }
              : { id: accessKey.id, label: null, key: next },
          ],
        }),
      )
      .then((saved) => {
        if (saved) close();
      });
  };
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t">{accessKey.label}</div>
        <div className="s">
          {users.length > 0
            ? t("proxy.keys.usedBy", {
                harnesses: formatList(
                  users.map((harness) => HARNESS_LABELS[harness]),
                  "conjunction",
                ),
              })
            : t("proxy.keys.unused")}
        </div>
      </div>
      <div className="ctl">
        {mode === "view" ? (
          <>
            {stored ? (
              <span className="q-secret">
                <KeyRoundIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {t("proxy.storedOn", { host })}
              </span>
            ) : (
              <span className="q-secret q-warn" title={t("proxy.keys.missingHint", { host })}>
                <TriangleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {t("proxy.keys.missing")}
              </span>
            )}
            <button
              type="button"
              className="q-btn secondary"
              onClick={() => setMode("replace")}
              aria-label={t("proxy.keys.replaceLabel", { label: accessKey.label })}
            >
              {t("proxy.replace")}
            </button>
            {/* Rename and Remove fold into a menu so the row fits the
                settings column in every language. */}
            <Menu>
              <MenuTrigger
                className="q-ibtn"
                aria-label={t("proxy.keys.actions", { label: accessKey.label })}
              >
                <MoreHorizontalIcon className="q-icon" aria-hidden />
              </MenuTrigger>
              <MenuContent align="end" className="w-44">
                <MenuItem
                  icon={<PencilIcon />}
                  onSelect={() => {
                    setValue(accessKey.label);
                    setMode("rename");
                  }}
                >
                  {t("proxy.keys.rename")}
                </MenuItem>
                <MenuSeparator />
                <MenuItem icon={<Trash2Icon />} destructive onSelect={() => setConfirmRemove(true)}>
                  {t("common:remove")}
                </MenuItem>
              </MenuContent>
            </Menu>
            <ConfirmDialog
              open={confirmRemove}
              title={t("proxy.keys.removeTitle", { label: accessKey.label })}
              description={t("proxy.keys.removeDescription", { host })}
              confirmLabel={t("proxy.keys.removeButton")}
              onOpenChange={setConfirmRemove}
              onConfirm={() =>
                void proxy.updateProxyProfile(
                  profile.id,
                  proxyPatch({ remove_access_keys: [accessKey.id] }),
                )
              }
            />
          </>
        ) : (
          <form
            className="contents"
            onSubmit={(event) => {
              event.preventDefault();
              save();
            }}
          >
            <input
              className={cn("q-input", mode === "replace" && "q-mono")}
              type={mode === "replace" ? "password" : "text"}
              value={value}
              onChange={(event) => setValue(event.target.value)}
              placeholder={
                mode === "replace" ? t("proxy.newKey") : t("proxy.keys.labelPlaceholder")
              }
              aria-label={
                mode === "replace"
                  ? t("proxy.newKeyLabel", { label: accessKey.label })
                  : t("proxy.keys.renameLabel", { label: accessKey.label })
              }
              maxLength={mode === "rename" ? 64 : undefined}
              // biome-ignore lint/a11y/noAutofocus: the field the person just asked to edit
              autoFocus
            />
            <button type="button" className="q-btn ghost" onClick={close}>
              {t("common:cancel")}
            </button>
            <button type="submit" className="q-btn primary" disabled={!value.trim()}>
              {t("common:save")}
            </button>
          </form>
        )}
      </div>
    </div>
  );
}

/** The row that adds one key to a stored profile; the heading's Add key opens it. */
function AddAccessKey({ profile, onClose }: { profile: ProxyProfile; onClose: () => void }) {
  const proxy = useProxyStore();
  const { t } = useTranslation(["settings", "common"]);
  const host = useHostName();
  const [label, setLabel] = useState("");
  const [key, setKey] = useState("");
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t">{t("proxy.keys.newTitle")}</div>
        <div className="s">{t("proxy.keys.newHint")}</div>
      </div>
      <form
        className="ctl"
        style={{ display: "block" }}
        onSubmit={(event) => {
          event.preventDefault();
          if (!label.trim() || !key.trim()) return;
          void proxy
            .updateProxyProfile(
              profile.id,
              proxyPatch({ add_access_keys: [{ label: label.trim(), key: key.trim() }] }),
            )
            .then((saved) => {
              if (saved) onClose();
            });
        }}
      >
        <div className="q-keydrafts">
          <div className="row">
            <input
              className="q-input lbl"
              value={label}
              onChange={(event) => setLabel(event.target.value)}
              placeholder={t("proxy.keys.labelPlaceholder")}
              aria-label={t("proxy.keys.newLabelLabel")}
              maxLength={64}
              // biome-ignore lint/a11y/noAutofocus: the form the person just opened
              autoFocus
            />
            <input
              className="q-input q-mono"
              type="password"
              value={key}
              onChange={(event) => setKey(event.target.value)}
              placeholder={t("proxy.storedOn", { host })}
              aria-label={t("proxy.keys.secretLabel", {
                label: label.trim() || t("proxy.keys.labelPlaceholder"),
              })}
            />
          </div>
        </div>
        <div className="q-acts">
          <button type="button" className="q-btn ghost" onClick={onClose}>
            {t("common:cancel")}
          </button>
          <button type="submit" className="q-btn primary" disabled={!label.trim() || !key.trim()}>
            {t("proxy.keys.addShort")}
          </button>
        </div>
      </form>
    </div>
  );
}

function AccessKeys({ profile }: { profile: ProxyProfile }) {
  const proxy = useProxyStore();
  const { t } = useTranslation(["settings", "common"]);
  const [adding, setAdding] = useState(false);
  if (!supportsAccessKeys(profile)) {
    // A daemon from before access keys stores one key per profile.
    return (
      <div className="q-group">
        <h2>{t("proxy.keys.title")}</h2>
        <SecretField
          label={t("proxy.accessKey")}
          sub={t("proxy.accessKeyHint")}
          hasKey={profile.has_api_key}
          onReplace={(value) =>
            void proxy.updateProxyProfile(profile.id, proxyPatch({ api_key: value }))
          }
          onClear={() =>
            void proxy.updateProxyProfile(profile.id, proxyPatch({ clear_api_key: true }))
          }
        />
      </div>
    );
  }
  return (
    <div className="q-group">
      <div className="q-group-head">
        <h2>{t("proxy.keys.title")}</h2>
        {adding ? null : (
          <button type="button" className="q-btn secondary" onClick={() => setAdding(true)}>
            <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("proxy.keys.add")}
          </button>
        )}
      </div>
      <p className="desc">{t("proxy.keys.hint")}</p>
      {accessKeysOf(profile).length === 0 ? (
        <p className="q-faint" style={{ fontSize: 12, margin: 0 }}>
          {t("proxy.keys.none")}
        </p>
      ) : (
        accessKeysOf(profile).map((accessKey) => (
          <AccessKeyRow key={accessKey.id} profile={profile} accessKey={accessKey} />
        ))
      )}
      {adding ? <AddAccessKey profile={profile} onClose={() => setAdding(false)} /> : null}
    </div>
  );
}

function HarnessRow({ profile, harness }: { profile: ProxyProfile; harness: HarnessKind }) {
  const proxy = useProxyStore();
  const { t } = useTranslation(["settings", "common"]);
  const host = useHostName();
  const override = profile.harnesses.find((candidate) => candidate.harness === harness);
  const enabled = override?.enabled ?? false;
  const saving = proxy.useProxy(
    (state) => state.overridesSaving[`${profile.id}:${harness}`] ?? false,
  );
  // With one key there is nothing to choose; with several, the row names the
  // key and offers the others.
  const keyId = harnessAccessKey(profile, override);
  const several = accessKeysOf(profile).length > 1;
  const keyLabel = accessKeysOf(profile).find((key) => key.id === keyId)?.label;
  return (
    <>
      <div className="q-field q-harness">
        <div className="lab">
          <div className="t">{HARNESS_LABELS[harness]}</div>
          <div className="s">
            {!enabled
              ? t("proxy.harness.own")
              : several && keyLabel
                ? t("proxy.harness.routedWith", { key: keyLabel })
                : t("proxy.harness.routed")}
          </div>
        </div>
        <div className="ctl">
          <span className="q-mono q-faint q-cfgpath" title={override?.config_path}>
            {override?.config_path?.split(" · ").map((path) => {
              const file = path.lastIndexOf("/") + 1;
              return (
                <span key={path} className="block">
                  {path.slice(0, file)}
                  <wbr />
                  {path.slice(file)}
                </span>
              );
            })}
          </span>
          {several && enabled && override ? (
            <ChipSelect
              size="chip"
              label={t("proxy.harness.keyLabel", { harness: HARNESS_LABELS[harness] })}
              value={keyId ?? ""}
              disabled={saving}
              options={accessKeysOf(profile).map((key) => ({ value: key.id, label: key.label }))}
              onChange={(next) => {
                if (next !== keyId) void proxy.setHarnessAccessKey(profile.id, harness, next);
              }}
            />
          ) : null}
          <Switch
            checked={enabled}
            aria-label={t("proxy.harness.routeLabel", { harness: HARNESS_LABELS[harness] })}
            disabled={saving}
            onCheckedChange={() => void proxy.setHarnessOverride(profile.id, harness, !enabled)}
          />
        </div>
      </div>
      {enabled && override && override.preview.length > 0 ? (
        <section
          className="q-envprev"
          aria-label={t("proxy.harness.preview", { harness: HARNESS_LABELS[harness] })}
        >
          {override.preview.map((line) => (
            <div key={line.name} className="ln">
              <span className="sg">+</span>
              <span className="q-mono">
                {line.name}:{" "}
                {line.value === null ? (
                  <span className="q-faint">{t("proxy.harness.storedOn", { host })}</span>
                ) : (
                  line.value
                )}
              </span>
            </div>
          ))}
        </section>
      ) : null}
    </>
  );
}

const RUNNING_STATES: ReadonlySet<AgentState> = new Set([
  "thinking",
  "searching",
  "reading",
  "editing",
  "running_tool",
  "awaiting_approval",
]);

/** The footer of the override group: what applying will interrupt, and the button. */
/** The latest finished read of this computer's profiles succeeded. */
function proxyReadOk(state: { profilesRead: boolean }): boolean {
  return state.profilesRead;
}

function ApplyBar({ profile }: { profile: ProxyProfile }) {
  const proxy = useProxyStore();
  const { t } = useTranslation(["settings", "common"]);
  const host = useHostName();
  const dirty = proxy.useProxy((state) => state.overridesDirty[profile.id] ?? false);
  const applying = proxy.useProxy((state) => state.applying[profile.id] ?? false);
  // Applying restarts this computer's harnesses: only once its own read succeeded.
  const readOk = proxy.useProxy(proxyReadOk);
  const applied = proxy.useProxy((state) => state.applied[profile.id]);
  // The section's own computer: its running threads are the ones an apply interrupts.
  const key = useContext(ProxyScope)?.key ?? null;
  const threads = useApp((state) =>
    key === null ? state.threads : (sliceFor(key, state)?.threads ?? NO_THREADS),
  );
  const localHostId = useApp((state) =>
    key === null ? state.localHostId : (sliceFor(key, state)?.localHostId ?? null),
  );
  const routed = new Set(profile.harnesses.filter((row) => row.enabled).map((row) => row.harness));
  const live = Object.values(threads).filter(
    (thread) =>
      thread.host === localHostId &&
      routed.has(thread.harness) &&
      RUNNING_STATES.has(thread.agent_state),
  );
  const note =
    live.length === 1 ? (
      <Trans
        t={t}
        i18nKey="proxy.apply.interruptsOne"
        values={{ title: live[0]?.title ?? "", host }}
        components={{ em: <em /> }}
      />
    ) : live.length > 1 ? (
      t("proxy.apply.interruptsMany", { count: live.length, host })
    ) : applied && !dirty ? (
      applied.restarted > 0 ? (
        t("proxy.apply.restarted", { count: applied.restarted })
      ) : (
        t("proxy.apply.applied")
      )
    ) : (
      t("proxy.apply.keepOld")
    );
  return (
    <div className="q-savebar">
      <span className="note" role="status">
        {note}
      </span>
      <button
        type="button"
        className="q-btn primary"
        disabled={!dirty || applying || !readOk}
        onClick={() => void proxy.applyProxyOverrides(profile.id)}
      >
        <SwapLabel labels={[t("proxy.apply.button"), t("proxy.apply.restarting")]} on={applying} />
      </button>
    </div>
  );
}

function ProfileDetail({ profile }: { profile: ProxyProfile }) {
  const proxy = useProxyStore();
  const { t } = useTranslation(["settings", "common"]);
  const report = proxy.useProxy((state) => state.reports[profile.id]);
  // The catalogue shown is one key's: a proxy can list different models per key.
  const [viewKey, setViewKey] = useState<string | null>(null);
  const shownKey =
    viewKey && accessKeysOf(profile).some((key) => key.id === viewKey)
      ? viewKey
      : firstAccessKey(profile);
  const catalog = proxy.useProxy((state) => state.catalogs[proxyCatalogKey(profile.id, shownKey)]);
  const limits = proxy.useProxy((state) => state.limits[profile.id]);
  const catalogLoading = proxy.useProxy((state) => state.catalogLoading);
  const caps = report?.capabilities ?? profile.capabilities;
  const models = catalog?.models ?? [];

  return (
    <>
      <div className="q-group">
        <h2>
          {t("proxy.connection")}
          <span className="grow" />
          <span className="q-faint" style={{ fontSize: 12, fontWeight: 400 }}>
            {caps && !caps.reachable ? null : buildLabel(caps)}
          </span>
        </h2>
        <ProfileField
          label={t("forges.add.baseUrl")}
          value={profile.base_url}
          onSave={(next) =>
            void proxy.updateProxyProfile(profile.id, proxyPatch({ base_url: next }))
          }
        />
        <SecretField
          label={t("proxy.managementKey")}
          hasKey={profile.has_management_key}
          onReplace={(value) =>
            void proxy.updateProxyProfile(profile.id, proxyPatch({ management_key: value }))
          }
          onClear={() =>
            void proxy.updateProxyProfile(profile.id, proxyPatch({ clear_management_key: true }))
          }
        />
        <ProbeRows profile={profile} />
      </div>

      <AccessKeys profile={profile} />

      <div className="q-group">
        <div className="q-group-head">
          <h2>
            {t("proxy.models.title")}
            {accessKeysOf(profile).length > 1 ? (
              <ChipSelect
                size="chip"
                className="ml-2 font-normal"
                label={t("proxy.models.keyLabel")}
                value={shownKey ?? ""}
                options={accessKeysOf(profile).map((key) => ({ value: key.id, label: key.label }))}
                onChange={(next) => {
                  setViewKey(next);
                  void proxy.loadProxyModels(profile.id, { accessKey: next });
                }}
              />
            ) : null}
          </h2>
          <div className="q-harness-head">
            <span className="q-faint" style={{ fontSize: 12 }}>
              {catalogLoading
                ? null
                : catalog?.aliases_merged
                  ? t("proxy.models.fromAliases", { count: models.length })
                  : t("proxy.models.fromResponses", { count: models.length })}
            </span>
            <Tip
              label={t("proxy.models.refreshTitle", { profile: profile.name })}
              type="description"
            >
              <button
                type="button"
                className="q-btn ghost"
                disabled={catalogLoading}
                onClick={() =>
                  void proxy.loadProxyModels(profile.id, {
                    refresh: true,
                    ...(shownKey ? { accessKey: shownKey } : {}),
                  })
                }
                aria-label={t("proxy.models.refreshAria")}
              >
                <RefreshCwIcon
                  className={cn("q-icon s14", catalogLoading && "q-spin")}
                  strokeWidth={1.5}
                  aria-hidden
                />
                {t("common:refresh")}
              </button>
            </Tip>
          </div>
        </div>
        <ModelTable models={models} loading={catalogLoading} />
      </div>

      <div className="q-group">
        <h2>{t("proxy.harness.title")}</h2>
        <p className="desc">{t("proxy.harness.hint")}</p>
        {HARNESSES.map((harness) => (
          <HarnessRow key={harness} profile={profile} harness={harness} />
        ))}
        <ApplyBar profile={profile} />
      </div>

      <div className="q-group">
        <h2>{t("proxy.health.title")}</h2>
        {!limits ? (
          <p className="q-faint" style={{ fontSize: 12, margin: 0 }}>
            {t("proxy.health.none")}
          </p>
        ) : !limits.available ? (
          <p className="q-faint" style={{ fontSize: 12, margin: 0 }}>
            {limits.note ?? t("proxy.health.unreadable")}
          </p>
        ) : limits.credentials.length === 0 ? (
          <p className="q-faint" style={{ fontSize: 12, margin: 0 }}>
            {t("proxy.health.noCredentials")}
          </p>
        ) : (
          <table className="q-tbl">
            <thead>
              <tr>
                <th>{t("proxy.health.credential")}</th>
                <th>{t("proxy.health.provider")}</th>
                <th>{t("proxy.health.status")}</th>
                <th className="r">{t("proxy.summary.ok")}</th>
                <th className="r">{t("proxy.health.failed")}</th>
                <th>{t("proxy.health.cooldown")}</th>
              </tr>
            </thead>
            <tbody>
              {limits.credentials.map((credential) => {
                const cooldown = credential.cooldowns[0];
                return (
                  <tr
                    key={credential.auth_index ?? credential.name ?? "credential"}
                    className="hov"
                  >
                    <td className="q-mono">{credential.name ?? "—"}</td>
                    <td data-label={t("proxy.health.provider")}>{credential.provider ?? "—"}</td>
                    <td
                      data-label={t("proxy.health.status")}
                      className={credential.disabled ? "q-danger" : undefined}
                    >
                      {credential.disabled
                        ? t("proxy.management.disabled")
                        : (credential.status ?? t("proxy.health.ready"))}
                    </td>
                    <td data-label={t("proxy.summary.ok")} className="r num">
                      {credential.success != null ? Number(credential.success) : "—"}
                    </td>
                    <td data-label={t("proxy.health.failed")} className="r num">
                      {credential.failed != null ? Number(credential.failed) : "—"}
                    </td>
                    <td data-label={t("proxy.health.cooldown")} className="q-faint">
                      {cooldown ? cooldownText(cooldown.remaining_seconds) : "—"}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </div>
    </>
  );
}

/**
 * Settings → Providers (ADR-159): each computer's CLIProxyAPI profiles and
 * text generators, one section per computer, each through its own client.
 */
export function ProxySettings() {
  const { t } = useTranslation(["settings", "sidebar"]);
  return (
    <div className="q-form">
      <h1>{t("sidebar:settingsNav.sections.providers")}</h1>
      <p className="lead">{t("proxy.pageLead")}</p>
      <EachComputer>{(part) => <ComputerProviders part={part} />}</EachComputer>
    </div>
  );
}

function ComputerProviders({ part }: { part: SettingsComputer }) {
  // The computer's one store, the same the composer uses for it while it is
  // in front; a new connection is a new store, built on afresh.
  const store = useProxyStoreOf(part.computer.key);
  return (
    <ProxyScope.Provider
      value={{ store, host: part.computer.name, key: part.computer.key }}
      key={storeGeneration(store)}
    >
      <ComputerProxy />
      <GeneratorsBelow part={part} />
    </ProxyScope.Provider>
  );
}

/** The generators stand under the profiles, so they come once those are known (ADR-299). */
function GeneratorsBelow({ part }: { part: SettingsComputer }) {
  const known = useProxyStore().useProxy((state) => state.loaded || state.profiles.length > 0);
  if (!known) return null;
  return (
    <TextGenerationScope part={part}>
      <ComputerGenerators hostName={part.computer.name} />
    </TextGenerationScope>
  );
}

/** One computer's CLIProxyAPI profiles. */
function ComputerProxy() {
  const proxy = useProxyStore();
  const { t } = useTranslation(["settings", "common"]);
  proxy.useProxyCatalog();
  const profiles = proxy.useProxy((state) => state.profiles);
  const selectedId = proxy.useProxy((state) => state.selectedId);
  const loading = proxy.useProxy((state) => state.loading);
  const loaded = proxy.useProxy((state) => state.loaded);
  const error = proxy.useProxy((state) => state.error);
  const saveError = proxy.useProxy((state) => state.saveError);
  const errorMessage = useRef<HTMLParagraphElement>(null);
  useEffect(() => {
    if (saveError) errorMessage.current?.scrollIntoView?.({ block: "nearest" });
  }, [saveError]);
  const key = useContext(ProxyScope)?.key ?? null;
  const connection = useApp((state) =>
    key === null ? state.connection.status : sliceFor(key, state)?.connection.status,
  );
  const host = useHostName();
  const [adding, setAdding] = useState(false);

  useEffect(() => {
    if (connection === "online") void proxy.loadProxyProfiles();
  }, [connection, proxy.loadProxyProfiles]);

  const selected = useMemo(
    () => profiles.find((profile) => profile.id === selectedId) ?? profiles[0] ?? null,
    [profiles, selectedId],
  );

  // Also before the read starts: "no profile" is said once it is known.
  if ((loading || (!loaded && connection === "online")) && profiles.length === 0) {
    return (
      <div className="q-group">
        <h2>CLIProxyAPI</h2>
        <LoadingState label={t("common:loading")}>
          <Skeleton width={260} height={10} className="mb-6" />
          <SkeletonFields rows={3} />
        </LoadingState>
      </div>
    );
  }

  if (error && profiles.length === 0) {
    return (
      <div className="q-group">
        <h2>CLIProxyAPI</h2>
        <div className="q-empty">
          <p className="m-0">{error.message}</p>
          <p className="q-faint" style={{ margin: "4px 0 12px" }}>
            {error.hint ?? t("proxy.startDaemon")}
          </p>
          <button
            type="button"
            className="q-btn secondary"
            onClick={() => void proxy.loadProxyProfiles()}
          >
            {t("common:tryAgain")}
          </button>
        </div>
      </div>
    );
  }

  return (
    <div>
      <div className="q-group">
        <div className="q-group-head">
          <h2>{selected?.name ?? "CLIProxyAPI"}</h2>
          <div className="q-harness-head">
            {profiles.length > 1 ? (
              <ChipSelect
                label={t("proxy.profile")}
                value={selected?.id ?? ""}
                options={profiles.map((profile) => ({
                  value: profile.id,
                  label: profile.name,
                  hint: profile.base_url,
                }))}
                onChange={(id) => proxy.selectProxyProfile(id as ProxyProfileId)}
              />
            ) : null}
            {adding ? null : (
              <button type="button" className="q-btn secondary" onClick={() => setAdding(true)}>
                <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {t("proxy.add.button")}
              </button>
            )}
          </div>
        </div>
        <p className="desc">{t("proxy.lead", { host })}</p>
        {error && !loading && profiles.length > 0 ? (
          // The profiles shown are the last read: say why they are not new,
          // and offer the read again (Probe and Apply wait for it).
          <div className="q-banner err mt-2" role="alert">
            <p className="m-0">{t("proxy.staleProfiles")}</p>
            <p className="m-0 q-faint">
              {error.message}
              {error.hint ? ` ${error.hint}` : ""}
            </p>
            <button
              type="button"
              className="q-btn secondary mt-2"
              onClick={() => void proxy.loadProxyProfiles()}
            >
              {t("common:tryAgain")}
            </button>
          </div>
        ) : null}
      </div>

      {adding ? (
        <AddProfile onClose={() => setAdding(false)} />
      ) : profiles.length === 0 ? (
        <div className="q-group">
          <h2>{t("proxy.noProfile")}</h2>
          <p className="desc">{t("proxy.noProfileHint")}</p>
        </div>
      ) : null}

      {selected ? <ProfileDetail profile={selected} /> : null}
      {saveError ? (
        <p ref={errorMessage} role="alert" className="q-danger text-xs mt-3">
          {saveError.message}
          {saveError.hint ? ` ${saveError.hint}` : ""}
        </p>
      ) : null}
    </div>
  );
}
