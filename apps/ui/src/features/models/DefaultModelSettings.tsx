import { ChevronDownIcon, ChevronUpIcon, StarIcon, XIcon } from "lucide-react";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Popover, PopoverContent, PopoverTitle, PopoverTrigger } from "@/components/ui/popover";
import { Tip } from "@/components/ui/tooltip";
import { useAcpAgents, useHarnesses, useHarnessVersions } from "@/features/harnesses/harnessStore";
import { useProjects } from "@/features/projects/store";
import { hostEnabled } from "@/lib/host-switch";
import { detectedHarnesses } from "@/lib/models";
import { useApp } from "@/lib/store/appStore";
import { focusedComputerName } from "@/lib/store/machines";
import { defaultThreadHostId } from "@/lib/thread-hosts";
import {
  BUILT_INS,
  defaultProviders,
  type ModelScope,
  modelHostKey,
  setDefaultModel,
  useDefaultModels,
} from "./defaults";
import { isFavorite, moveFavorite, toggleFavorite, useModelFavorites } from "./favorites";
import { type ModelPickerGroup, ModelPickerList, modelOptions } from "./ModelPicker";
import { useModels } from "./modelStore";

function DefaultPicker({
  host,
  scope,
  title,
  hint,
  groups,
  loading,
}: {
  host: string;
  scope: ModelScope;
  title: string;
  hint?: string;
  groups: ModelPickerGroup[];
  loading: boolean;
}) {
  const { t } = useTranslation("settings");
  const [open, setOpen] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const saved = useDefaultModels(host).find((row) => row.scope === scope);
  const group = groups.find((group) => group.key === saved?.provider);
  const option = group?.options.find((option) => option.id === saved?.model);
  const value = saved
    ? [group?.label ?? saved.provider, option?.label ?? saved.model].join(" · ")
    : t("threads.automaticModel");
  const available = groups.some((group) => group.options.length > 0);
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t">{title}</div>
        {hint && <div className="s">{hint}</div>}
        {!loading && (!available || (saved && !option)) && (
          <div className="s" role="status">
            {t(saved ? "threads.modelMissing" : "threads.noModels")}
          </div>
        )}
      </div>
      <div className="ctl">
        <Popover open={open} onOpenChange={setOpen} modal="trap-focus">
          {/* The whole name, which the button may cut. */}
          <Tip label={value} type="description">
            <PopoverTrigger
              className="q-btn secondary q-choice min-w-0 max-w-full"
              disabled={!available || !host}
              aria-label={`${title}: ${value}`}
            >
              <span className="truncate">{value}</span>
              <ChevronDownIcon className="size-3.5 shrink-0" aria-hidden />
            </PopoverTrigger>
          </Tip>
          <PopoverContent
            align="end"
            className="flex w-96 flex-col overflow-hidden p-0 [scrollbar-gutter:auto]"
            initialFocus={() => input.current}
          >
            <PopoverTitle className="sr-only">{title}</PopoverTitle>
            <ModelPickerList
              label={title}
              groups={groups}
              inputRef={input}
              value={saved?.model ?? ""}
              selectedGroup={saved?.provider}
              allowCustom={false}
              onEscape={() => setOpen(false)}
              onPick={(model, provider) => {
                setDefaultModel(host, scope, { model, provider });
                setOpen(false);
              }}
            />
          </PopoverContent>
        </Popover>
        {saved && (
          <Tip label={t("threads.resetModel", { name: title })}>
            <button
              type="button"
              className="q-ibtn shrink-0"
              aria-label={t("threads.resetModel", { name: title })}
              onClick={() => setDefaultModel(host, scope, null)}
            >
              <XIcon className="size-4" aria-hidden />
            </button>
          </Tip>
        )}
      </div>
    </div>
  );
}

export function DefaultModelSettings() {
  const { t } = useTranslation("settings");
  useHarnessVersions();
  useAcpAgents();
  const hosts = useApp((state) => state.hosts);
  const local = useApp((state) => state.localHostId);
  const focus = useApp((state) => state.focus);
  const online = Object.values(hosts)
    .filter((row) => row.online && hostEnabled(row))
    .sort((a, b) => a.name.localeCompare(b.name));
  const hostId = defaultThreadHostId(online, local) ?? "";
  const host = modelHostKey(focus, hostId);
  const defaults = useDefaultModels(host);
  const projects = useProjects((state) => state.projects);
  const harnesses = useHarnesses((state) => state);
  const models = useModels((state) => state);
  const favorites = useModelFavorites();
  const installed = detectedHarnesses(
    BUILT_INS,
    harnesses.rows.filter((row) => row.installed !== null).map((row) => row.harness),
    hosts[hostId]?.harnesses,
  );
  const providers = defaultProviders(installed, models, harnesses);
  const groups = providers.map(({ key, label, ids }) => ({
    key,
    label,
    options: modelOptions(ids, models.catalogs[key]?.models ?? []).map((option) => ({
      ...option,
      ...(isFavorite(favorites, key, option.id)
        ? { icon: <StarIcon className="size-3.5 fill-current" aria-hidden /> }
        : {}),
    })),
  }));
  const common = {
    host,
    groups,
    loading:
      (!models.loaded && !models.error) ||
      providers.some((p) => p.pending) ||
      !harnesses.loaded ||
      !!hosts[hostId]?.harnesses_detecting,
  };
  const name = useApp(focusedComputerName) ?? hosts[hostId]?.name ?? hostId;
  const primary = defaults.find((row) => row.scope === "primary");
  const alternatives = groups.map((group) =>
    group.key !== primary?.provider
      ? group
      : {
          ...group,
          options: group.options.filter((option) => option.id !== primary.model),
        },
  );
  const overrides = defaults.filter((row) => row.scope.startsWith("project:"));
  return (
    <>
      <DefaultPicker
        key={host}
        {...common}
        scope="primary"
        title={t("threads.defaultModel")}
        hint={host ? t("threads.modelHint", { name }) : ""}
      />
      {(primary || overrides.length > 0) &&
        (alternatives.some((group) => group.options.length > 0) ||
          defaults.some((row) => row.scope === "fallback")) && (
          <DefaultPicker
            key={`${host}-fallback`}
            {...common}
            scope="fallback"
            title={t("threads.fallbackModel")}
            hint={t("threads.fallbackHint")}
            groups={alternatives}
          />
        )}
      {overrides.map((row) => {
        const id = row.scope.slice("project:".length);
        const project = projects.find((p) => p.host === hostId && p.id === id);
        return (
          <DefaultPicker
            key={host + row.scope}
            {...common}
            scope={row.scope}
            title={t("threads.projectModel", { name: project?.name ?? id })}
            hint={project?.path ?? ""}
          />
        );
      })}
      {favorites.length > 0 && (
        <details className="py-2">
          <summary className="cursor-pointer text-sm">{t("threads.favoriteOrder")}</summary>
          <p className="q-field-note">{t("threads.favoriteHint")}</p>
          {favorites.map((entry, index) => {
            const group = groups.find((g) => g.key === entry.provider);
            const name = [
              group?.label ?? entry.provider,
              group?.options.find((o) => o.id === entry.model)?.label ?? entry.model,
            ].join(" · ");
            return (
              <div
                key={JSON.stringify([entry.provider, entry.model])}
                className="flex items-center gap-1 py-1 text-sm"
              >
                <span className="min-w-0 flex-1 truncate" title={name}>
                  {name}
                </span>
                {([-1, 1] as const).map((step) => (
                  <button
                    key={step}
                    type="button"
                    className="q-ibtn"
                    disabled={!favorites[index + step]}
                    onClick={() => moveFavorite(entry, step)}
                    aria-label={t(step === -1 ? "threads.raiseFavorite" : "threads.lowerFavorite", {
                      name,
                    })}
                  >
                    {step === -1 ? (
                      <ChevronUpIcon className="size-4" aria-hidden />
                    ) : (
                      <ChevronDownIcon className="size-4" aria-hidden />
                    )}
                  </button>
                ))}
                <button
                  type="button"
                  className="q-ibtn"
                  aria-label={t("threads.removeFavorite", { name })}
                  onClick={() => toggleFavorite(entry.provider, entry.model)}
                >
                  <XIcon className="size-4" aria-hidden />
                </button>
              </div>
            );
          })}
        </details>
      )}
    </>
  );
}
