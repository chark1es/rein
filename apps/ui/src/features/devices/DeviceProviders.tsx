/**
 * Settings → Labs → Cloud devices and pools (ADR-153): the Expo accounts and
 * Simlock pools whose devices a computer can use, each with a token of its own
 * and the limits a person sets. The token goes to the computer once and is
 * never shown again.
 */

import { type FormEvent, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { Switch } from "@/components/ui/switch";
import type { DeviceProviderEntry, DeviceProviderSetup, ProtoError } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords } from "@/lib/client/errors";
import { removeDeviceProvider, saveDeviceProvider } from "./devicesStore";

type Kind = DeviceProviderSetup["kind"];

/** The form as typed; numbers stay text until they are sent. */
type Draft = {
  id: string | null;
  kind: Kind;
  label: string;
  /** The Expo project id, or the pool's address. */
  target: string;
  token: string;
  maxMinutes: string;
  idleMinutes: string;
  slots: string;
  agentsMayStart: boolean;
};

const EMPTY: Draft = {
  id: null,
  kind: "eas",
  label: "",
  target: "",
  token: "",
  // Short enough that a forgotten session costs little.
  maxMinutes: "30",
  idleMinutes: "10",
  slots: "1",
  agentsMayStart: false,
};

/** The longest a device of each kind may run, in minutes, as the computer checks it. */
const LONGEST: Record<Kind, number> = { eas: 115, simlock: 24 * 60 };

function draftOf({ provider }: DeviceProviderEntry): Draft {
  const { setup } = provider;
  const common = { ...EMPTY, id: provider.id, kind: setup.kind, label: provider.label };
  return setup.kind === "eas"
    ? {
        ...common,
        target: setup.app_id,
        maxMinutes: String(setup.max_minutes),
        idleMinutes: String(setup.idle_minutes),
        slots: String(setup.max_sessions),
        agentsMayStart: setup.agents_may_start,
      }
    : {
        ...common,
        target: setup.url,
        maxMinutes: String(setup.max_minutes),
        slots: String(setup.max_leases),
      };
}

function setupOf(draft: Draft): DeviceProviderSetup {
  const max_minutes = Number(draft.maxMinutes);
  return draft.kind === "eas"
    ? {
        kind: "eas",
        app_id: draft.target.trim(),
        max_minutes,
        idle_minutes: Number(draft.idleMinutes),
        max_sessions: Number(draft.slots),
        agents_may_start: draft.agentsMayStart,
      }
    : { kind: "simlock", url: draft.target.trim(), max_minutes, max_leases: Number(draft.slots) };
}

const whole = (text: string, max: number) => /^\d+$/.test(text) && +text >= 1 && +text <= max;

function complete(draft: Draft): boolean {
  return (
    draft.target.trim() !== "" &&
    (draft.id !== null || draft.token.trim() !== "") &&
    whole(draft.maxMinutes, LONGEST[draft.kind]) &&
    whole(draft.slots, 8) &&
    (draft.kind !== "eas" || whole(draft.idleMinutes, Number(draft.maxMinutes)))
  );
}

export function DeviceProviders({
  client,
  providers,
}: {
  client: ReinClient;
  providers: DeviceProviderEntry[];
}) {
  const { t } = useTranslation(["settings", "common"]);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<ProtoError | null>(null);

  const run = async (change: Promise<ProtoError | null>): Promise<boolean> => {
    setSaving(true);
    const failed = await change;
    setError(failed);
    setSaving(false);
    return failed === null;
  };
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (!draft || !complete(draft)) return;
    const token = draft.token.trim();
    const saved = await run(
      saveDeviceProvider(client, {
        ...(draft.id === null ? {} : { id: draft.id }),
        label: draft.label.trim() || t(`labs.providers.kind.${draft.kind}`),
        setup: setupOf(draft),
        ...(token === "" ? {} : { token }),
      }),
    );
    if (saved) setDraft(null);
  };

  const summary = ({ provider, has_token }: DeviceProviderEntry) => {
    const { setup } = provider;
    const count = setup.max_minutes;
    return [
      setup.kind === "eas" ? t("labs.providers.kind.eas") : setup.url,
      t("labs.providers.limit", { count }),
      ...(has_token ? [] : [t("labs.providers.noToken")]),
    ].join(" · ");
  };

  return (
    <>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("labs.providers.title")}</div>
          <div className="s">{t("labs.providers.hint")}</div>
        </div>
        {draft === null ? (
          <div className="ctl">
            <Button
              variant="secondary"
              size="sm"
              disabled={saving}
              onClick={() => {
                setError(null);
                setDraft(EMPTY);
              }}
            >
              {t("labs.providers.add")}
            </Button>
          </div>
        ) : null}
      </div>
      {providers.map((entry) => (
        <div className="q-field" key={entry.provider.id}>
          <div className="lab">
            <div className="t">{entry.provider.label}</div>
            <div className="s">{summary(entry)}</div>
          </div>
          <div className="ctl">
            <Button
              variant="ghost"
              size="sm"
              disabled={saving}
              aria-label={t("labs.providers.editNamed", { name: entry.provider.label })}
              onClick={() => {
                setError(null);
                setDraft(draftOf(entry));
              }}
            >
              {t("common:edit")}
            </Button>
            <Button
              variant="ghost"
              size="sm"
              disabled={saving}
              aria-label={t("labs.deviceHostRemove", { name: entry.provider.label })}
              onClick={() => {
                if (draft?.id === entry.provider.id) setDraft(null);
                void run(removeDeviceProvider(client, entry.provider.id));
              }}
            >
              {t("common:remove")}
            </Button>
          </div>
        </div>
      ))}
      {draft ? (
        <ProviderForm
          draft={draft}
          saving={saving}
          onChange={setDraft}
          onCancel={() => {
            setError(null);
            setDraft(null);
          }}
          onSubmit={(event) => void submit(event)}
        />
      ) : null}
      {error ? (
        <p className="q-danger mt-2 mx-0 mb-0 text-xs" role="alert">
          {[errorWords(error).message, errorWords(error).hint].filter(Boolean).join(" ")}
        </p>
      ) : null}
    </>
  );
}

function ProviderForm({
  draft,
  saving,
  onChange,
  onCancel,
  onSubmit,
}: {
  draft: Draft;
  saving: boolean;
  onChange: (draft: Draft) => void;
  onCancel: () => void;
  onSubmit: (event: FormEvent) => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const eas = draft.kind === "eas";
  const id = useId();
  const set = (patch: Partial<Draft>) => onChange({ ...draft, ...patch });
  const number = (key: "maxMinutes" | "idleMinutes" | "slots", label: string, max: number) => (
    <div className="flex min-w-32 flex-1 flex-col gap-1 text-xs">
      <label htmlFor={`${id}-${key}`}>{label}</label>
      <Input
        id={`${id}-${key}`}
        type="number"
        inputMode="numeric"
        min={1}
        max={max}
        step={1}
        value={draft[key]}
        aria-invalid={!whole(draft[key], max)}
        onChange={(event) => set({ [key]: event.currentTarget.value })}
      />
    </div>
  );
  return (
    <form className="mt-2 flex flex-col gap-3" onSubmit={onSubmit}>
      {draft.id === null ? (
        <SegmentedControl
          aria-label={t("labs.providers.kindLabel")}
          value={draft.kind}
          disabled={saving}
          onValueChange={(next) => {
            // Neither the address nor the token of one is any use to the other.
            if (next) set({ kind: next as Kind, target: "", token: "" });
          }}
        >
          <SegmentedControlItem value="eas">{t("labs.providers.kind.eas")}</SegmentedControlItem>
          <SegmentedControlItem value="simlock">
            {t("labs.providers.kind.simlock")}
          </SegmentedControlItem>
        </SegmentedControl>
      ) : null}
      <p className="q-field-note">
        {t(eas ? "labs.providers.easNote" : "labs.providers.simlockNote")}
      </p>
      <Input
        value={draft.target}
        maxLength={2048}
        placeholder={t(eas ? "labs.providers.project" : "labs.providers.address")}
        aria-label={t(eas ? "labs.providers.project" : "labs.providers.address")}
        autoCapitalize="off"
        autoComplete="off"
        spellCheck={false}
        onChange={(event) => set({ target: event.currentTarget.value })}
      />
      <Input
        type="password"
        value={draft.token}
        maxLength={4096}
        placeholder={t(
          draft.id !== null
            ? "labs.providers.tokenKeep"
            : eas
              ? "labs.providers.easToken"
              : "labs.providers.simlockToken",
        )}
        aria-label={t(eas ? "labs.providers.easToken" : "labs.providers.simlockToken")}
        autoComplete="off"
        onChange={(event) => set({ token: event.currentTarget.value })}
      />
      <Input
        value={draft.label}
        maxLength={64}
        placeholder={t("labs.deviceHostName")}
        aria-label={t("labs.deviceHostName")}
        onChange={(event) => set({ label: event.currentTarget.value })}
      />
      <div className="flex flex-wrap gap-2">
        {number("maxMinutes", t("labs.providers.maxMinutes"), LONGEST[draft.kind])}
        {eas
          ? number("idleMinutes", t("labs.providers.idleMinutes"), Number(draft.maxMinutes) || 1)
          : null}
        {number("slots", t("labs.providers.slots"), 8)}
      </div>
      {eas ? (
        <div className="q-field">
          <div className="lab">
            <div className="t" id={`${id}-agents`}>
              {t("labs.providers.agents")}
            </div>
            <div className="s">{t("labs.providers.agentsHint")}</div>
          </div>
          <div className="ctl">
            <Switch
              checked={draft.agentsMayStart}
              aria-labelledby={`${id}-agents`}
              disabled={saving}
              onCheckedChange={(agentsMayStart) => set({ agentsMayStart })}
            />
          </div>
        </div>
      ) : null}
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" size="sm" disabled={saving} onClick={onCancel}>
          {t("common:cancel")}
        </Button>
        <Button type="submit" variant="secondary" size="sm" disabled={saving || !complete(draft)}>
          {t("common:save")}
        </Button>
      </div>
    </form>
  );
}
