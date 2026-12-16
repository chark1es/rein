import { CircleCheckIcon, KeyRoundIcon, PlusIcon, TriangleAlertIcon } from "lucide-react";
import { createContext, type ReactNode, useContext, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import { storeGeneration } from "@/features/settingsScope/perComputer";
import type { SettingsComputer } from "@/features/settingsScope/ScopedPage";
import type { TextGeneratorDraft, TextGeneratorId, TextGeneratorKind, TitleModelMode } from "@/gen";
import { formatNumber, i18n } from "@/lib/i18n";
import { useApp } from "@/lib/store/appStore";
import { SharedModelChoice } from "./SharedModelChoice";

import {
  frontTextGenerationStore,
  type TextGenerationStore,
  textGenerationStoreOf,
  useTextGenerationStoreOf,
  validateGeneratorDraft,
} from "./textGenerationStore";

const MODES: TitleModelMode[] = ["off", "coding_agent", "text_generator"];

/**
 * The computer whose generators and title model this part of Settings shows
 * (ADR-159); outside a computer's section it is the computer in front's.
 */
const TextGenerationStoreContext = createContext<TextGenerationStore | null>(null);

export function useTextGenerationStore(): TextGenerationStore {
  return useContext(TextGenerationStoreContext) ?? frontTextGenerationStore;
}

/**
 * A computer's generators and title model. The computer in front's are the
 * app's own (Voice and the composer read them), so a generator added or
 * removed in Settings shows there at once; another computer has its own.
 */
export function textGenerationStoreFor(computer: { key: string }): TextGenerationStore {
  return textGenerationStoreOf(computer.key);
}

/** Lets a part of Settings show one computer's generator state (a test's result, say). */
export function TextGenerationStoreProvider({
  store,
  children,
}: {
  store: TextGenerationStore;
  children: ReactNode;
}) {
  return (
    <TextGenerationStoreContext.Provider value={store}>
      {children}
    </TextGenerationStoreContext.Provider>
  );
}

/**
 * The coding-agent picker has one value the protocol does not: `thread`
 * follows each thread's own agent (a `null` harness).
 */

const KINDS: TextGeneratorKind[] = ["open_ai_compatible", "anthropic"];

function useHostName(): string {
  // A computer's section names that computer: a key is stored where it is sent.
  const section = useContext(TextGenerationHostContext);
  const { t } = useTranslation(["settings", "common"]);
  const name = useApp((state) =>
    state.localHostId ? (state.hosts[state.localHostId]?.name ?? null) : null,
  );
  return section ?? name ?? t("textGeneration.thisHost");
}

function kindLabel(kind: TextGeneratorKind): string {
  return i18n.t(`settings:textGeneration.kinds.${kind}.label`);
}

function kindHint(kind: TextGeneratorKind): string {
  return i18n.t(`settings:textGeneration.kinds.${kind}.hint`);
}

export function TestResult({ generatorId }: { generatorId: TextGeneratorId }) {
  const textGen = useTextGenerationStore();
  const report = textGen.useTextGeneration((state) => state.reports[generatorId]);
  const error = textGen.useTextGeneration((state) => state.testErrors[generatorId]);
  const testing = textGen.useTextGeneration((state) => state.testing[generatorId] === true);
  const { t } = useTranslation(["settings", "common"]);
  if (testing) {
    return (
      <span className="q-faint" style={{ fontSize: 12 }}>
        {t("textGeneration.sendingPrompt")}
      </span>
    );
  }
  if (error) {
    return (
      <span className="q-danger text-xs" role="alert">
        {error.message}
        {error.hint ? ` ${error.hint}` : ""}
      </span>
    );
  }
  if (!report) return null;
  if (report.ok) {
    return (
      <span className="q-ok text-xs">
        <CircleCheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />{" "}
        {report.reply
          ? t("textGeneration.repliedWith", {
              latency: formatNumber(Number(report.latency_ms), {
                style: "unit",
                unit: "millisecond",
                unitDisplay: "short",
              }),
              reply: report.reply,
            })
          : t("textGeneration.replied", {
              latency: formatNumber(Number(report.latency_ms), {
                style: "unit",
                unit: "millisecond",
                unitDisplay: "short",
              }),
            })}
      </span>
    );
  }
  return (
    <span className="q-danger text-xs" role="alert">
      <TriangleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />{" "}
      {report.error ?? t("textGeneration.noAnswer")}
      {report.hint ? ` ${report.hint}` : ""}
    </span>
  );
}

function GeneratorRow({ id, testable }: { id: TextGeneratorId; testable: boolean }) {
  const textGen = useTextGenerationStore();
  const generator = textGen.useTextGeneration((state) =>
    state.generators.find((candidate) => candidate.id === id),
  );
  const testing = textGen.useTextGeneration((state) => state.testing[id] === true);
  const host = useHostName();
  const { t } = useTranslation(["settings", "common"]);
  if (!generator) return null;
  return (
    <div className="q-field" style={{ alignItems: "flex-start" }}>
      <div className="lab">
        <div className="t">{generator.name}</div>
        <div className="s">
          {kindLabel(generator.kind)} · {generator.model}
        </div>
        <div className="s q-mono" style={{ overflowWrap: "anywhere" }}>
          {generator.base_url}
        </div>
      </div>
      <div className="ctl" style={{ display: "block" }}>
        <div className="flex gap-2 items-center flex-wrap">
          <span className="q-secret">
            <KeyRoundIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {generator.has_api_key
              ? t("textGeneration.keyStored", { host })
              : t("textGeneration.noKey")}
          </span>
          <button
            type="button"
            className="q-btn secondary"
            disabled={testing || !testable}
            onClick={() => void textGen.testTextGenerator(generator.id)}
          >
            {testing ? t("textGeneration.testing") : t("textGeneration.test")}
          </button>
          <button
            type="button"
            className="q-btn ghost"
            onClick={() => void textGen.removeTextGenerator(generator.id)}
          >
            {t("common:remove")}
          </button>
        </div>
        <div className="mt-1.5">
          <TestResult generatorId={generator.id} />
        </div>
      </div>
    </div>
  );
}

/** The add form, exported so its reset behaviour can be tested. */
export function AddGenerator() {
  const textGen = useTextGenerationStore();
  const { t } = useTranslation(["settings", "common"]);
  const [open, setOpen] = useState(false);
  const [name, setName] = useState("");
  const [kind, setKind] = useState<TextGeneratorKind>("open_ai_compatible");
  const [baseUrl, setBaseUrl] = useState("");
  const [model, setModel] = useState("");
  const [apiKey, setApiKey] = useState("");
  const [errors, setErrors] = useState<ReturnType<typeof validateGeneratorDraft>>(null);
  const [saving, setSaving] = useState(false);
  const saveError = textGen.useTextGeneration((state) => state.saveError);
  const host = useHostName();

  // Closing the form always forgets the key and everything typed beside it,
  // so a cancelled attempt leaves no secret on screen or in the next draft.
  const reset = () => {
    setName("");
    setKind("open_ai_compatible");
    setBaseUrl("");
    setModel("");
    setApiKey("");
    setErrors(null);
    setSaving(false);
    textGen.clearGeneratorSaveError();
  };

  if (!open) {
    return (
      <button type="button" className="q-btn secondary" onClick={() => setOpen(true)}>
        <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        {t("textGeneration.addGenerator")}
      </button>
    );
  }

  const draft: TextGeneratorDraft = {
    name,
    kind,
    base_url: baseUrl,
    model,
    api_key: apiKey.trim() || null,
  };

  return (
    <div className="q-group" style={{ marginTop: 12 }}>
      <h2>{t("textGeneration.newGenerator")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("textGeneration.name")}</div>
          {errors?.name ? (
            <div className="s q-danger" role="alert">
              {errors.name}
            </div>
          ) : (
            <div className="s">{t("textGeneration.nameHint")}</div>
          )}
        </div>
        <div className="ctl">
          <input
            className="q-input text-xs"
            value={name}
            aria-label={t("textGeneration.nameLabel")}
            onChange={(event) => setName(event.target.value)}
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("textGeneration.kind")}</div>
          <div className="s">{kindHint(kind)}</div>
        </div>
        <div className="ctl">
          <ChipSelect<TextGeneratorKind>
            label={t("textGeneration.kindLabel")}
            value={kind}
            options={KINDS.map((entry) => ({
              value: entry,
              label: kindLabel(entry),
              hint: kindHint(entry),
            }))}
            onChange={setKind}
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("forges.add.baseUrl")}</div>
          {errors?.base_url ? (
            <div className="s q-danger" role="alert">
              {errors.base_url}
            </div>
          ) : (
            <div className="s">{t("textGeneration.baseUrlHint")}</div>
          )}
        </div>
        <div className="ctl">
          <input
            className="q-input q-mono"
            value={baseUrl}
            aria-label={t("textGeneration.baseUrlLabel")}
            placeholder={
              kind === "anthropic" ? "https://api.anthropic.com" : "https://api.openai.com/v1"
            }
            onChange={(event) => setBaseUrl(event.target.value)}
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("sourceControl.model")}</div>
          {errors?.model ? (
            <div className="s q-danger" role="alert">
              {errors.model}
            </div>
          ) : (
            <div className="s">{t("textGeneration.modelHint")}</div>
          )}
        </div>
        <div className="ctl">
          <input
            className="q-input q-mono"
            value={model}
            aria-label={t("textGeneration.modelLabel")}
            placeholder="gpt-5.4-mini"
            onChange={(event) => setModel(event.target.value)}
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("textGeneration.apiKey")}</div>
          <div className="s">{t("textGeneration.apiKeyHint", { host })}</div>
        </div>
        <div className="ctl">
          <input
            className="q-input q-mono"
            type="password"
            value={apiKey}
            aria-label={t("textGeneration.apiKeyLabel")}
            placeholder={t("textGeneration.writeOnly")}
            onChange={(event) => setApiKey(event.target.value)}
          />
        </div>
      </div>
      <div className="flex gap-2 justify-end">
        <button
          type="button"
          className="q-btn ghost"
          onClick={() => {
            reset();
            setOpen(false);
          }}
        >
          {t("common:cancel")}
        </button>
        <button
          type="button"
          className="q-btn primary"
          disabled={saving}
          onClick={() => {
            const invalid = validateGeneratorDraft(draft);
            setErrors(invalid);
            if (invalid) return;
            setSaving(true);
            void textGen.addTextGenerator(draft).then((generator) => {
              setSaving(false);
              if (!generator) return;
              reset();
              setOpen(false);
            });
          }}
        >
          {saving ? t("common:saving") : t("textGeneration.saveGenerator")}
        </button>
      </div>
      {saveError ? (
        <p className="q-danger text-xs mt-2" role="alert">
          {saveError.message}
          {saveError.hint ? ` ${saveError.hint}` : ""}
        </p>
      ) : null}
    </div>
  );
}

/** One computer's text generators; a generator is that computer's own (ADR-159). */
export function ComputerGenerators({ hostName }: { hostName: string }) {
  const textGen = useTextGenerationStore();
  const { t } = useTranslation(["settings", "common"]);
  // Only an online computer has a section.
  const connection = "online";
  const generators = textGen.useTextGeneration((state) => state.generators);
  const loaded = textGen.useTextGeneration((state) => state.loaded);
  const loading = textGen.useTextGeneration((state) => state.loading);
  const error = textGen.useTextGeneration((state) => state.error);
  // Only a successful read of this computer, through the client it uses now,
  // can be tested: a generator id is sent to the computer it came from.
  const current = textGen.useTextGeneration(
    (state) => state.loaded && !state.error && textGen.generatorsCurrent(),
  );
  const host = hostName;

  useEffect(() => {
    if (connection === "online") void textGen.loadTextGenerators();
  }, [textGen]);

  return (
    <div className="q-group">
      <h2>{t("textGeneration.title")}</h2>
      <p className="desc">{t("textGeneration.lead", { host })}</p>

      {loading && generators.length === 0 ? (
        <LoadingState label={t("common:loading")}>
          <SkeletonFields rows={1} />
        </LoadingState>
      ) : error ? (
        // A failed read shows the failure, never rows read before it.
        <div className="q-empty">
          <p className="m-0">{error.message}</p>
          <p className="q-faint" style={{ margin: "4px 0 12px" }}>
            {error.hint ?? t("textGeneration.retryOnline")}
          </p>
          <button
            type="button"
            className="q-btn secondary"
            onClick={() => void textGen.loadTextGenerators()}
          >
            {t("common:tryAgain")}
          </button>
        </div>
      ) : generators.length === 0 ? (
        <>
          <p className="desc">{t("textGeneration.empty")}</p>
          {loaded ? <AddGenerator /> : null}
        </>
      ) : (
        <>
          {generators.map((generator) => (
            <GeneratorRow key={generator.id} id={generator.id} testable={current} />
          ))}
          <AddGenerator />
        </>
      )}
    </div>
  );
}

/**
 * One choice out of three: a radio group, not a tab strip.
 *
 * Arrow keys move the choice and the focus together, Home and End jump to the
 * ends, and on a phone each target is thumb-sized.
 */
export function ModePicker({
  value,
  onChange,
}: {
  value: TitleModelMode;
  onChange: (next: TitleModelMode) => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  return (
    <SegmentedControl
      className="phone:w-full"
      aria-label={t("textGeneration.titleModelLabel")}
      value={value}
      onValueChange={(next) => {
        if (next) onChange(next as TitleModelMode);
      }}
    >
      {MODES.map((mode) => (
        <SegmentedControlItem key={mode} value={mode} className="phone:min-w-0 phone:flex-1">
          {t(`sourceControl.modes.${mode}`)}
        </SegmentedControlItem>
      ))}
    </SegmentedControl>
  );
}

/**
 * Settings → Threads. Who writes titles is edited together; under Text
 * generator each computer picks its own generator in the same form (ADR-159).
 */
export function ThreadSettings({ children }: { children?: ReactNode }) {
  const { t } = useTranslation(["settings", "common"]);
  return (
    <div className="q-form">
      <h1>{t("threads.title")}</h1>
      <p className="lead">{t("threads.lead")}</p>
      {children}
      <SharedModelChoice
        field="title"
        heading={t("textGeneration.titleModel")}
        hint={t("textGeneration.titleModelHint")}
      />
    </div>
  );
}

/** The name of the computer a text-generation section is for. */
const TextGenerationHostContext = createContext<string | null>(null);

export function TextGenerationScope({
  part,
  children,
}: {
  part: SettingsComputer;
  children: ReactNode;
}) {
  // A new client (switched off and on) is a new store, built on afresh.
  const store = useTextGenerationStoreOf(part.computer.key);
  return (
    <TextGenerationStoreContext.Provider value={store} key={storeGeneration(store)}>
      <TextGenerationHostContext.Provider value={part.computer.name}>
        {children}
      </TextGenerationHostContext.Provider>
    </TextGenerationStoreContext.Provider>
  );
}
