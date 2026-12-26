import { DownloadIcon, PlusIcon, SearchIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import type { AcpAgentSpec, ProviderCatalogEntry } from "@/gen";
import { formatList } from "@/lib/i18n";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { modeLabel } from "@/lib/threadControls";
import { AcpRegistryDialog } from "./AcpRegistryDialog";
import { CopyCommand } from "./CopyCommand";
import type { HarnessStore } from "./harnessStore";

/** `wanted`, or `wanted-2`, `wanted-3`, … when an agent already has that id. */
export function freeAgentId(wanted: string, taken: readonly string[]): string {
  if (!taken.includes(wanted)) return wanted;
  let number = 2;
  while (taken.includes(`${wanted}-${number}`)) number += 1;
  return `${wanted}-${number}`;
}

/**
 * The agents rein knows by name on one computer: which are here, what each can
 * do under rein, and the way in for the ones that are missing. An older daemon
 * has no such list, so the section is left out there.
 */
export function ProviderCatalog({ harnesses }: { harnesses: HarnessStore }) {
  const { t } = useTranslation(["settings", "common"]);
  const agents = harnesses.useHarnesses((state) => state.agents);
  const [revision, setRevision] = useState(0);
  const [providers, setProviders] = useState<ProviderCatalogEntry[] | null>(null);
  /** The registry dialog, open on one agent's install or on the whole list. */
  const [registry, setRegistry] = useState<{ start: string | null } | null>(null);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a changed agent list changes which providers are added
  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const response = await harnesses.agentsClient().request({ type: "list_provider_catalog" });
        if (!cancelled) setProviders(response.providers);
      } catch {
        if (!cancelled) setProviders(null);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [harnesses, agents, revision]);

  if (!providers) return null;
  return (
    <div className="q-group">
      <div className="q-group-head">
        <h2>{t("harnesses.providers.title")}</h2>
        <button
          type="button"
          className="q-btn ghost"
          onClick={() => setRevision((current) => current + 1)}
        >
          {t("common:refresh")}
        </button>
        <button
          type="button"
          className="q-btn secondary"
          onClick={() => setRegistry({ start: null })}
        >
          <SearchIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("harnesses.providers.browse")}
        </button>
      </div>
      <p className="desc">{t("harnesses.providers.hint")}</p>
      {providers.map((provider) => (
        <ProviderRow
          key={provider.id}
          provider={provider}
          onAdd={(agent) =>
            harnesses.addAcpAgent({
              ...agent,
              id: freeAgentId(
                agent.id,
                agents.map((known) => known.id),
              ),
            })
          }
          onInstall={(id) => setRegistry({ start: id })}
        />
      ))}
      {registry ? (
        <AcpRegistryDialog
          harnesses={harnesses}
          start={registry.start}
          onClose={() => setRegistry(null)}
        />
      ) : null}
    </div>
  );
}

function ProviderRow({
  provider,
  onAdd,
  onInstall,
}: {
  provider: ProviderCatalogEntry;
  onAdd: (agent: AcpAgentSpec) => Promise<string | null>;
  onInstall: (registryId: string) => void;
}) {
  const { t } = useTranslation("settings");
  const [adding, setAdding] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const added = provider.configured.length > 0;
  const sdk = provider.id.endsWith("-sdk");
  const ready = provider.missing.length === 0;
  const registryId = provider.path ? undefined : provider.registry_id;
  // The daemon quotes for PowerShell when a path needs it, and says so with
  // `&`; cmd cannot run that line.
  const powerShell = provider.sign_in_command.startsWith("& ");

  return (
    <>
      <div className="q-field">
        <div className="lab">
          <div className="t">{provider.name}</div>
          <div className="s">
            {added
              ? t("harnesses.providers.addedAs", { ids: formatList(provider.configured) })
              : ready
                ? provider.path
                : t("harnesses.providers.needs", { commands: formatList(provider.missing) })}
          </div>
          <div className="s">
            {t("harnesses.providers.runsIn", { modes: formatList(provider.modes.map(modeLabel)) })}
          </div>
          {sdk && added && !ready ? (
            <div className="s">
              {t("harnesses.providers.needs", { commands: formatList(provider.missing) })}
            </div>
          ) : null}
          {sdk ? <div className="s">{t("harnesses.providers.sdk")}</div> : null}
          {provider.id === "cursor-sdk" ? (
            <div className="s">{t("harnesses.providers.cursorAuth")}</div>
          ) : null}
          {provider.limitations.map((limitation) => (
            <div key={limitation} className="s">
              {t(`harnesses.providers.limits.${limitation}`)}
            </div>
          ))}
        </div>
        <div className="ctl">
          <button
            type="button"
            className="q-btn ghost"
            aria-label={t("harnesses.providers.docsLabel", { name: provider.name })}
            onClick={() => void openExternalUrl(provider.docs_url)}
          >
            {t("harnesses.providers.docs")}
          </button>
          {added ? null : ready ? (
            <button
              type="button"
              className="q-btn secondary"
              disabled={adding}
              aria-label={t("harnesses.providers.addLabel", { name: provider.name })}
              onClick={() => {
                setAdding(true);
                void onAdd(provider.agent).then((message) => {
                  setAdding(false);
                  setError(message);
                });
              }}
            >
              <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("harnesses.providers.add")}
            </button>
          ) : registryId ? (
            <button
              type="button"
              className="q-btn secondary"
              aria-label={t("harnesses.providers.installLabel", { name: provider.name })}
              onClick={() => onInstall(registryId)}
            >
              <DownloadIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("harnesses.providers.install")}
            </button>
          ) : null}
        </div>
      </div>
      {!ready && (sdk || !added) && provider.install_command ? (
        <div className="q-harness-manual">
          {provider.install_command.startsWith("& ")
            ? t("harnesses.providers.installPowerShell")
            : t("harnesses.providers.installYourself")}
          <CopyCommand command={provider.install_command} />
        </div>
      ) : (ready || added) && provider.sign_in_command ? (
        <div className="q-harness-manual">
          {t(powerShell ? "harnesses.providers.signInPowerShell" : "harnesses.providers.signIn")}
          <CopyCommand command={provider.sign_in_command} />
        </div>
      ) : null}
      {error ? (
        <p className="q-harness-manual" role="alert" style={{ color: "var(--danger)" }}>
          {error}
        </p>
      ) : null}
    </>
  );
}
