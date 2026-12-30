/**
 * Settings → Sharing & access → Council review, for one computer.
 *
 * Off until the person turns it on. The switch only opens the panel: nothing
 * is on before Save sends a panel that can run. Turning it off is sent at
 * once and leaves the stored seats alone, so a seat whose generator or agent
 * has since gone never stands in the way. The computer's generators, agents
 * and models are read only while the panel is being edited.
 */

import { PlusIcon, XIcon } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { SwapLabel } from "@/components/common/SwapLabel";
import { HeldGroup } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { Tip } from "@/components/ui/tooltip";
import { type HarnessStore, useHarnessStoreOf } from "@/features/harnesses/harnessStore";
import { ModelField, type RemoteModels } from "@/features/models/ModelField";
import { useComputerClient } from "@/features/settingsScope/perComputer";
import { useComputerSetting } from "@/features/settingsScope/resource";
import { OutdatedNote } from "@/features/settingsScope/ScopedControls";
import type { ScopeComputer } from "@/features/settingsScope/scope";
import { type ComputerModels, computerModels } from "@/features/subagents/remoteSubagents";
import {
  type TextGenerationStore,
  useTextGenerationStoreOf,
} from "@/features/text-generation/textGenerationStore";
import type {
  AcpAgent,
  CouncilReviewer,
  CouncilSettings,
  HarnessKind,
  HarnessModelCatalog,
  ProtoError,
  TextGenerator,
} from "@/gen";
import { errorWords } from "@/lib/client/errors";
import { HARNESS_LABELS } from "@/lib/entities";
import { formatNumber } from "@/lib/i18n";
import { HARNESS_DEFAULT_MODEL, isModelPlaceholder } from "@/lib/models";
import { sliceFor, useApp } from "@/lib/store/appStore";
import { councilResource, TOOL_HARNESSES } from "./store";

const MAX_REVIEWERS = 8;
const SCORES = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
/** The switch as an administrator's policy names it; the seats are never locked. */
const POLICY_KEY = "agentTools.councilReview";

type HarnessReviewer = Extract<CouncilReviewer, { kind: "harness" }>;
/** One seat being edited; `reviewer` is `null` until one is chosen. */
type Seat = { key: number; reviewer: CouncilReviewer | null };
type Draft = { optIn: boolean; threshold: number; seats: Seat[] };

let nextSeat = 1;

function newSeat(reviewer: CouncilReviewer | null): Seat {
  return { key: nextSeat++, reviewer };
}

/** Which generator, harness or ACP agent a seat is for, as its picker's value. */
function choiceOf(reviewer: CouncilReviewer | null): string {
  if (!reviewer) return "";
  if (reviewer.kind === "generator") return `generator:${reviewer.generator_id}`;
  return reviewer.harness === "acp"
    ? `acp:${reviewer.agent_id ?? ""}`
    : `harness:${reviewer.harness}`;
}

function reviewerFor(choice: string): CouncilReviewer {
  const at = choice.indexOf(":");
  const kind = choice.slice(0, at);
  const id = choice.slice(at + 1);
  if (kind === "generator") return { kind: "generator", generator_id: id };
  if (kind === "acp") return { kind: "harness", harness: "acp", model: "", agent_id: id };
  return { kind: "harness", harness: id as HarnessKind, model: "" };
}

/**
 * A seat as it is saved. An ACP agent may name no models, so its empty field
 * is saved as the placeholder that lets the agent use its own.
 */
function savedReviewer(reviewer: CouncilReviewer): CouncilReviewer {
  if (reviewer.kind === "generator") return reviewer;
  const model = reviewer.model.trim();
  return {
    ...reviewer,
    model: reviewer.harness === "acp" && isModelPlaceholder(model) ? HARNESS_DEFAULT_MODEL : model,
  };
}

/** Tells two seats apart, whatever order their fields came in. */
function reviewerKey(reviewer: CouncilReviewer): string {
  const saved = savedReviewer(reviewer);
  return JSON.stringify([choiceOf(saved), saved.kind === "harness" ? saved.model : null]);
}

/** What one computer offers for a seat, and how the reads of it stand. */
type Offered = {
  generators: TextGenerator[];
  harnesses: HarnessKind[];
  agents: AcpAgent[];
  /** A list was read, so what it leaves out is known to be missing. */
  read: { generators: boolean; harnesses: boolean; agents: boolean };
  loading: boolean;
  generatorsError: ProtoError | null;
  agentsError: ProtoError | null;
  retry: () => void;
};

/** Asks only for the lists that are not in yet, or whose last read failed. */
function loadOffered(harnessStore: HarnessStore, generatorStore: TextGenerationStore): void {
  const harness = harnessStore.getHarnessState();
  if (!harness.loading && (!harness.loaded || harness.error)) {
    void harnessStore.loadHarnessVersions();
  }
  if (!harness.agentsLoading && (!harness.agentsLoaded || harness.agentsError)) {
    void harnessStore.loadAcpAgents();
  }
  const text = generatorStore.getTextGenerationState();
  if (!text.loading && (!text.loaded || text.error)) void generatorStore.loadTextGenerators();
}

/** The computer's own generators, installed harnesses and ACP agents, from its stores. */
function useOffered(computer: ScopeComputer): Offered {
  const harnessStore = useHarnessStoreOf(computer.key);
  const generatorStore = useTextGenerationStoreOf(computer.key);
  const harness = harnessStore.useHarnesses((state) => state);
  const text = generatorStore.useTextGeneration((state) => state);

  useEffect(() => loadOffered(harnessStore, generatorStore), [harnessStore, generatorStore]);

  return {
    generators: text.generators,
    harnesses: TOOL_HARNESSES.filter(
      (kind) =>
        kind !== "acp" &&
        harness.rows.some(
          (row) =>
            row.harness === kind && (row.installed !== null || row.version_timed_out === true),
        ),
    ),
    agents: harness.agents,
    read: {
      generators: text.loaded && !text.loading && !text.error,
      harnesses: harness.loaded && !harness.loading && !harness.error,
      agents: harness.agentsLoaded && !harness.agentsLoading && !harness.agentsError,
    },
    loading:
      !text.loaded ||
      text.loading ||
      !harness.loaded ||
      harness.loading ||
      !harness.agentsLoaded ||
      harness.agentsLoading,
    generatorsError: text.error,
    agentsError: harness.error ?? harness.agentsError,
    retry: () => loadOffered(harnessStore, generatorStore),
  };
}

type Problem =
  | { kind: "choose" | "model" | "gone" | "notInstalled" }
  | { kind: "duplicate"; number: number };

/** Why a seat can't be saved as it is, or `null`. A list that wasn't read proves nothing. */
function seatProblem(seats: readonly Seat[], index: number, offered: Offered): Problem | null {
  const reviewer = seats[index]?.reviewer ?? null;
  if (!reviewer) return { kind: "choose" };
  if (reviewer.kind === "generator") {
    if (
      offered.read.generators &&
      !offered.generators.some((generator) => generator.id === reviewer.generator_id)
    ) {
      return { kind: "gone" };
    }
  } else if (reviewer.harness === "acp") {
    const agent = offered.agents.find((entry) => entry.id === reviewer.agent_id);
    if (offered.read.agents && !agent) return { kind: "gone" };
    if (offered.read.agents && !agent?.installed) return { kind: "notInstalled" };
  } else {
    if (offered.read.harnesses && !offered.harnesses.includes(reviewer.harness)) {
      return { kind: "notInstalled" };
    }
    if (!reviewer.model.trim()) return { kind: "model" };
  }
  const key = reviewerKey(reviewer);
  const first = seats.findIndex((seat) => seat.reviewer && reviewerKey(seat.reviewer) === key);
  return first < index ? { kind: "duplicate", number: first + 1 } : null;
}

const COUNCIL_OFF: CouncilSettings = { enabled: false, threshold: 9, reviewers: [] };

export function CouncilReviewSettings({ computer }: { computer: ScopeComputer }) {
  const { t } = useTranslation(["settings", "common"]);
  const setting = useComputerSetting(councilResource, computer);
  const locked = useApp(
    (state) =>
      sliceFor(computer.key, state)?.managedPolicy?.locked_settings.includes(POLICY_KEY) === true,
  );
  const [draft, setDraft] = useState<Draft | null>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  // Off, as on a new computer, until the read answers.
  const council = setting.waiting ? COUNCIL_OFF : setting.value?.council;
  const on = council?.enabled === true || draft !== null;

  const write = async (patch: Partial<CouncilSettings>, optIn = false) => {
    const stored = await setting.save((current) =>
      current.council ? { council: { ...current.council, ...patch }, optIn } : null,
    );
    // A save that failed may still have landed (its answer was lost): the
    // switch goes by what the computer says it stores.
    if (!stored) setting.reload();
    return stored;
  };
  const edit = (from: CouncilSettings) =>
    setDraft({
      optIn: !from.enabled,
      threshold: from.threshold,
      seats: from.reviewers.map(newSeat),
    });
  // The buttons that close the panel go with it; the heading takes the focus.
  // An edit made while `sent` was on its way keeps the panel open.
  const close = (sent: Draft) => {
    setDraft((now) => (now === sent || !now ? null : { ...now, optIn: false }));
    heading.current?.focus();
  };

  return (
    <HeldGroup waiting={setting.waiting} label={t("common:loading")}>
      <h2 ref={heading} tabIndex={-1} className="outline-none">
        {t("access.council.title")}
      </h2>
      <p className="desc">{t("access.council.hint")}</p>
      <p className="desc">{t("access.council.privacy")}</p>
      {setting.value === null && setting.error ? (
        <div className="q-empty">
          <p className="m-0">{errorWords(setting.error).message}</p>
          <button
            type="button"
            className="q-btn secondary mt-3"
            disabled={setting.loading}
            onClick={setting.reload}
          >
            {t("common:tryAgain")}
          </button>
        </div>
      ) : !council ? (
        <OutdatedNote computers={[computer]} />
      ) : (
        <>
          <div className="q-field">
            <div className="lab" style={{ flex: 1 }}>
              <div className="t">{t("access.council.label")}</div>
              <div className="s" role="status">
                {council.enabled
                  ? t("access.council.on")
                  : draft
                    ? t("access.council.draft")
                    : t("access.council.off")}
              </div>
            </div>
            <div className="ctl" style={{ flex: "0 1 auto", justifyContent: "flex-end" }}>
              <Switch
                checked={on}
                aria-label={t("access.council.label")}
                disabled={setting.saving || locked}
                onCheckedChange={() => {
                  if (!on) {
                    edit(council);
                    return;
                  }
                  setDraft(null);
                  if (council.enabled) void write({ enabled: false });
                }}
              />
            </div>
          </div>
          {draft ? (
            <PanelEditor
              computer={computer}
              stored={council}
              draft={draft}
              onDraft={setDraft}
              saving={setting.saving}
              onCancel={() => close(draft)}
              onSave={async (reviewers) => {
                const stored = await write(
                  { enabled: true, threshold: draft.threshold, reviewers },
                  draft.optIn,
                );
                // Refused: every edit stays, so Save can try again.
                if (stored) close(draft);
              }}
            />
          ) : council.enabled ? (
            <div className="q-field">
              <div className="lab" style={{ flex: 1 }}>
                <div className="t">{t("access.council.panel")}</div>
                <div className="s">
                  {council.reviewers.length === 0
                    ? t("access.council.problems.empty")
                    : t("access.council.summary", {
                        count: council.reviewers.length,
                        score: formatNumber(council.threshold),
                      })}
                </div>
              </div>
              <div className="ctl" style={{ flex: "0 1 auto", justifyContent: "flex-end" }}>
                <button
                  type="button"
                  className="q-btn secondary"
                  disabled={setting.saving}
                  onClick={() => edit(council)}
                >
                  {t("access.council.edit")}
                </button>
              </div>
            </div>
          ) : null}
          <OutdatedNote
            computers={[]}
            readOnly={locked ? [computer] : []}
            unreadable={setting.error && !setting.loading ? [computer] : []}
          />
        </>
      )}
    </HeldGroup>
  );
}

/** The passing score and the seats, as rows of the card with Save at its end. */
function PanelEditor({
  computer,
  stored,
  draft,
  onDraft,
  saving,
  onCancel,
  onSave,
}: {
  computer: ScopeComputer;
  stored: CouncilSettings;
  draft: Draft;
  onDraft: (next: Draft) => void;
  saving: boolean;
  onCancel: () => void;
  onSave: (reviewers: CouncilReviewer[]) => Promise<void>;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const offered = useOffered(computer);
  // Save was pressed on a panel that can't run: what is left to fill in shows.
  const [tried, setTried] = useState(false);
  const id = useId();
  const addId = `${id}-add`;
  const seatId = (seat: Seat) => `${id}-seat-${seat.key}`;
  // An added seat's picker, or the control nearest a removed one, takes the focus.
  const focusNext = useRef<string | null>(null);
  useEffect(() => {
    if (focusNext.current === null) return;
    document.getElementById(focusNext.current)?.focus();
    focusNext.current = null;
  });

  const { seats, threshold } = draft;
  const options = [
    ...offered.generators.map((generator) => ({
      value: `generator:${generator.id}`,
      label: generator.name,
      hint: t("access.council.generatorOption", { model: generator.model }),
    })),
    ...offered.harnesses.map((harness) => ({
      value: `harness:${harness}`,
      label: HARNESS_LABELS[harness],
      hint: t("access.council.harnessOption"),
    })),
    ...offered.agents
      .filter((agent) => agent.installed)
      .map((agent) => ({
        value: `acp:${agent.id}`,
        label: agent.name,
        hint: t("access.council.harnessOption"),
      })),
  ];
  const problems = seats.map((_, index) => seatProblem(seats, index, offered));
  const tooMany = seats.length > MAX_REVIEWERS;
  const blocked = seats.length === 0 || tooMany || problems.some((problem) => problem !== null);
  const reviewers = seats.flatMap((seat) => (seat.reviewer ? [savedReviewer(seat.reviewer)] : []));
  const changed =
    !stored.enabled ||
    threshold !== stored.threshold ||
    reviewers.length !== seats.length ||
    reviewers.map(reviewerKey).join() !== stored.reviewers.map(reviewerKey).join();
  const change = (key: number, reviewer: CouncilReviewer) =>
    onDraft({
      ...draft,
      seats: seats.map((seat) => (seat.key === key ? { ...seat, reviewer } : seat)),
    });

  const note = tooMany
    ? t("access.council.problems.tooMany", { max: formatNumber(MAX_REVIEWERS) })
    : tried && seats.length === 0
      ? t("access.council.problems.empty")
      : tried && blocked
        ? t("access.council.problems.fix")
        : null;

  return (
    <>
      <div className="q-field">
        <div className="lab" style={{ flex: 1 }}>
          <div className="t">{t("access.council.threshold")}</div>
          <div className="s">{t("access.council.thresholdHint")}</div>
        </div>
        <div className="ctl" style={{ flex: "0 1 auto", justifyContent: "flex-end" }}>
          <ChipSelect<string>
            label={t("access.council.threshold")}
            value={String(threshold)}
            options={SCORES.map((score) => ({
              value: String(score),
              label: t("access.council.score", { score: formatNumber(score) }),
            }))}
            disabled={saving}
            onChange={(score) => onDraft({ ...draft, threshold: Number(score) })}
          />
        </div>
      </div>
      {seats.map((seat, index) => (
        <SeatRow
          key={seat.key}
          id={seatId(seat)}
          number={index + 1}
          computer={computer}
          reviewer={seat.reviewer}
          offered={offered}
          options={options}
          problem={problems[index] ?? null}
          tried={tried}
          disabled={saving}
          onChange={(reviewer) => change(seat.key, reviewer)}
          onRemove={() => {
            const near = seats[index + 1] ?? seats[index - 1];
            focusNext.current = near ? seatId(near) : addId;
            onDraft({ ...draft, seats: seats.filter((entry) => entry.key !== seat.key) });
          }}
        />
      ))}
      <div className="q-field">
        <div className="lab" style={{ flex: 1 }}>
          <div className="s">
            {offered.loading
              ? t("access.council.reading")
              : options.length === 0 && !offered.generatorsError && !offered.agentsError
                ? t("access.council.none", { computer: computer.name })
                : t("access.council.addHint", { max: formatNumber(MAX_REVIEWERS) })}
          </div>
          {offered.generatorsError ? (
            <div className="s q-danger" role="alert">
              {t("access.council.generatorsUnread", {
                error: errorWords(offered.generatorsError).message,
              })}
            </div>
          ) : null}
          {offered.agentsError ? (
            <div className="s q-danger" role="alert">
              {t("access.council.agentsUnread", {
                error: errorWords(offered.agentsError).message,
              })}
            </div>
          ) : null}
        </div>
        <div className="ctl" style={{ flex: "0 1 auto", justifyContent: "flex-end" }}>
          {offered.generatorsError || offered.agentsError ? (
            <button
              type="button"
              className="q-btn ghost"
              disabled={offered.loading}
              onClick={offered.retry}
            >
              {t("common:tryAgain")}
            </button>
          ) : null}
          <button
            id={addId}
            type="button"
            className="q-btn secondary"
            disabled={saving || options.length === 0 || seats.length >= MAX_REVIEWERS}
            onClick={() => {
              const seat = newSeat(null);
              focusNext.current = seatId(seat);
              onDraft({ ...draft, seats: [...seats, seat] });
            }}
          >
            <PlusIcon className="q-icon s14" aria-hidden />
            {t("access.council.add")}
          </button>
        </div>
      </div>
      <div className="q-savebar">
        <span className={note ? "note err" : "note"} role={note ? "alert" : "status"}>
          {note ?? (changed ? t("common:unsavedChanges") : "")}
        </span>
        <button type="button" className="q-btn ghost" disabled={saving} onClick={onCancel}>
          {t("common:cancel")}
        </button>
        <button
          type="button"
          className="q-btn primary"
          disabled={saving || !changed}
          onClick={() => {
            setTried(true);
            if (!blocked) void onSave(reviewers);
          }}
        >
          <SwapLabel labels={[t("common:save"), t("common:saving")]} on={saving} />
        </button>
      </div>
    </>
  );
}

/** One seat: who reviews, on which model, and what they are given. */
function SeatRow({
  id,
  number,
  computer,
  reviewer,
  offered,
  options,
  problem,
  tried,
  disabled,
  onChange,
  onRemove,
}: {
  id: string;
  number: number;
  computer: ScopeComputer;
  reviewer: CouncilReviewer | null;
  offered: Offered;
  options: { value: string; label: string; hint: string }[];
  problem: Problem | null;
  tried: boolean;
  disabled: boolean;
  onChange: (reviewer: CouncilReviewer) => void;
  onRemove: () => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const seat = formatNumber(number);
  const choice = choiceOf(reviewer);
  const listed = options.some((option) => option.value === choice);
  // The stored one its computer no longer offers: named for what it is, not offered.
  const missing = () => {
    if (reviewer?.kind === "generator") {
      return t("access.council.goneGenerator", { id: reviewer.generator_id });
    }
    if (reviewer?.harness !== "acp") return reviewer ? HARNESS_LABELS[reviewer.harness] : "";
    const agent = offered.agents.find((entry) => entry.id === reviewer.agent_id);
    return agent?.name ?? t("access.council.goneAgent", { id: reviewer.agent_id ?? "" });
  };
  // What is still to be filled in shows once Save was tried; the rest at once.
  const shown =
    problem && (tried || (problem.kind !== "choose" && problem.kind !== "model")) ? problem : null;
  return (
    <div className="q-field q-field-block">
      <div className="lab">
        <div className="t">{t("access.council.seat", { number: seat })}</div>
        {reviewer ? (
          <div className="s">
            {reviewer.kind === "generator"
              ? t("access.council.generatorSeat")
              : t("access.council.harnessSeat")}
          </div>
        ) : null}
        {shown ? (
          <div className="s q-danger" role="alert">
            {shown.kind === "duplicate"
              ? t("access.council.problems.duplicate", { number: formatNumber(shown.number) })
              : t(`access.council.problems.${shown.kind}`, { computer: computer.name })}
          </div>
        ) : null}
      </div>
      <div className="ctl" style={{ alignItems: "flex-start" }}>
        <ChipSelect<string>
          id={id}
          label={t("access.council.seat", { number: seat })}
          placeholder={t("access.council.choose")}
          value={choice}
          options={
            reviewer && !listed
              ? [...options, { value: choice, label: missing(), disabled: true }]
              : options
          }
          disabled={disabled}
          onChange={(next) => {
            // Picking the same one again keeps its model.
            if (next !== choice) onChange(reviewerFor(next));
          }}
        />
        {reviewer?.kind === "harness" ? (
          <SeatModel
            // Each harness or agent has its own list: a new choice starts over.
            key={choice}
            computer={computer}
            reviewer={reviewer}
            agent={offered.agents.find((entry) => entry.id === reviewer.agent_id)}
            label={t("access.council.seatModel", { number: seat })}
            onChange={(model) => onChange({ ...reviewer, model })}
          />
        ) : null}
        <Tip label={t("access.council.removeSeat", { number: seat })}>
          <button
            type="button"
            className="q-ibtn"
            disabled={disabled}
            aria-label={t("access.council.removeSeat", { number: seat })}
            onClick={onRemove}
          >
            <XIcon className="q-icon" aria-hidden />
          </button>
        </Tip>
      </div>
    </div>
  );
}

function SeatModel({
  computer,
  reviewer,
  agent,
  label,
  onChange,
}: {
  computer: ScopeComputer;
  reviewer: HarnessReviewer;
  /** The configured agent of an ACP seat, once the list is in. */
  agent: AcpAgent | undefined;
  label: string;
  onChange: (model: string) => void;
}) {
  const { t } = useTranslation("settings");
  const acp = reviewer.harness === "acp";
  const agentId = acp ? (reviewer.agent_id ?? null) : null;
  const remote = useRemoteModels(computer, reviewer.harness, agentId);
  return (
    <ModelField
      harness={reviewer.harness}
      agentId={agentId}
      name={acp ? (agent?.name ?? HARNESS_LABELS.acp) : HARNESS_LABELS[reviewer.harness]}
      value={acp && isModelPlaceholder(reviewer.model) ? "" : reviewer.model}
      onChange={onChange}
      extra={acp ? (agent?.models.map((model) => model.id) ?? []) : []}
      ariaLabel={label}
      {...(acp ? { placeholder: t("access.council.agentPicks") } : {})}
      className="flex-1 basis-56"
      remote={remote}
    />
  );
}

/**
 * A model list of a computer that is not in front, read from that computer;
 * `null` for the one in front, whose lists the model store already follows.
 */
function useRemoteModels(
  computer: ScopeComputer,
  harness: HarnessKind,
  agentId: string | null,
): RemoteModels | null {
  const client = useComputerClient(computer.key);
  const machine = computer.front ? null : computer.key;
  // `undefined` while it is read, `null` when the read failed.
  const [models, setModels] = useState<ComputerModels | null | undefined>(undefined);
  // Each read, Refresh's included, bumps this.
  const [read, setRead] = useState({ n: 0, refresh: false });
  // biome-ignore lint/correctness/useExhaustiveDependencies: a reconnected computer has a new client and is read again.
  useEffect(() => {
    if (machine === null) return;
    let live = true;
    void computerModels(machine, harness, agentId, { refresh: read.refresh }).then((answer) => {
      if (live) setModels(answer);
    });
    return () => {
      live = false;
    };
  }, [machine, client, harness, agentId, read]);
  // Its detection events reach only its own app, so a list still being
  // detected is read again.
  const detecting =
    machine !== null &&
    (models?.catalog?.status === "detecting" || models?.catalog?.refreshing === true);
  // biome-ignore lint/correctness/useExhaustiveDependencies: each answer still detecting schedules the next read.
  useEffect(() => {
    if (!detecting) return;
    const timer = setTimeout(() => setRead((last) => ({ n: last.n + 1, refresh: false })), 2000);
    return () => clearTimeout(timer);
  }, [detecting, models]);

  if (machine === null) return null;
  return {
    computer: machine,
    // A computer whose reply has no list for it lists no models.
    catalog: models
      ? (models.catalog ??
        ({
          harness,
          status: "ready",
          models: models.models,
          source: models.source,
          fetched_at: null,
        } as HarnessModelCatalog))
      : undefined,
    failed: models === null,
    refresh: () => setRead((last) => ({ n: last.n + 1, refresh: true })),
  };
}
