import { RefreshCwIcon, SearchIcon, TriangleAlertIcon } from "lucide-react";
import { type ReactNode, useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import type { AcpRegistryAgent, AcpRegistryPlan } from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { formatList } from "@/lib/i18n";
import { openExternalUrl } from "@/lib/platform/openExternal";
import type { HarnessStore } from "./harnessStore";
import "./acpRegistry.css";

/** The daemon gives an install 20 minutes; its answer comes a little later. */
const INSTALL_TIMEOUT_MS = 21 * 60_000;
const READ_TIMEOUT_MS = 30_000;

function errorText(error: unknown): string {
  const proto = toProtoError(error);
  return proto.hint ? `${proto.message} ${proto.hint}` : proto.message;
}

/** The registry's agents whose name, id, publisher or description has every word of `query`. */
export function matchingAgents(agents: AcpRegistryAgent[], query: string): AcpRegistryAgent[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return agents;
  return agents.filter((agent) => {
    const text = [agent.name, agent.id, agent.description, ...agent.authors]
      .join(" ")
      .toLowerCase();
    return words.every((word) => text.includes(word));
  });
}

/**
 * Finding an agent in the public ACP registry and installing it.
 *
 * Choosing one only asks the computer what an install would do. The next step
 * shows that answer in full (where it comes from, the commands, and what a
 * thread starts), and nothing is downloaded until a person confirms it there.
 */
export function AcpRegistryDialog({
  harnesses,
  start,
  onClose,
}: {
  harnesses: HarnessStore;
  /** The registry id to open on; `null` for the list. */
  start: string | null;
  onClose: () => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const [chosen, setChosen] = useState<string | null>(start);
  const [agents, setAgents] = useState<AcpRegistryAgent[] | null>(null);
  const [plan, setPlan] = useState<AcpRegistryPlan | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [installing, setInstalling] = useState(false);

  const loadAgents = useCallback(
    async (refresh: boolean) => {
      setAgents(null);
      setError(null);
      try {
        const response = await harnesses
          .agentsClient()
          .request({ type: "list_acp_registry", refresh }, { timeoutMs: READ_TIMEOUT_MS });
        setAgents(response.agents);
      } catch (reason) {
        setError(errorText(reason));
      }
    },
    [harnesses],
  );

  useEffect(() => {
    if (chosen === null) {
      void loadAgents(false);
      return;
    }
    let cancelled = false;
    setPlan(null);
    setError(null);
    void (async () => {
      try {
        const response = await harnesses
          .agentsClient()
          .request(
            { type: "plan_acp_registry_install", registry_id: chosen },
            { timeoutMs: READ_TIMEOUT_MS },
          );
        if (!cancelled) setPlan(response.plan);
      } catch (reason) {
        if (!cancelled) setError(errorText(reason));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [chosen, harnesses, loadAgents]);

  const install = async (confirmed: AcpRegistryPlan) => {
    setInstalling(true);
    setError(null);
    try {
      await harnesses
        .agentsClient()
        .request(
          { type: "install_acp_registry_agent", confirmation: confirmed.confirmation },
          { timeoutMs: INSTALL_TIMEOUT_MS },
        );
      await harnesses.loadAcpAgents();
      onClose();
    } catch (reason) {
      // A plan is used up by one try, so the next one is looked at again.
      setPlan(null);
      setError(errorText(reason));
    } finally {
      setInstalling(false);
    }
  };

  const updating = Boolean(plan?.agent.installed_as);
  return (
    <Dialog
      open
      onOpenChange={(open, details) => {
        // An install goes on without this window, but closing it would hide
        // how that ended.
        if (open || installing) return;
        // Back, which arrives as Escape, returns to the list an agent was
        // picked from first (ADR-260).
        if (details.reason === "escape-key" && chosen !== null && start === null) setChosen(null);
        else onClose();
      }}
    >
      <DialogContent size="lg">
        <DialogHeader>
          <DialogTitle>
            {chosen === null
              ? t("harnesses.registry.title")
              : plan
                ? t(updating ? "harnesses.registry.updateTitle" : "harnesses.registry.planTitle", {
                    name: plan.agent.name,
                  })
                : t("harnesses.registry.planLoadingTitle")}
          </DialogTitle>
          <DialogDescription>
            {t(chosen === null ? "harnesses.registry.description" : "harnesses.registry.planLead")}
          </DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          {error ? (
            <p role="alert" className="q-acpr-error">
              {error}
            </p>
          ) : null}
          {chosen === null ? (
            agents ? (
              <RegistryList agents={agents} onChoose={setChosen} />
            ) : error ? null : (
              <LoadingState label={t("harnesses.registry.loading")}>
                <SkeletonFields rows={4} />
              </LoadingState>
            )
          ) : plan ? (
            <PlanDetails plan={plan} />
          ) : error ? null : (
            <LoadingState label={t("harnesses.registry.planLoading")}>
              <SkeletonFields rows={4} />
            </LoadingState>
          )}
        </DialogBody>
        <DialogFooter>
          {chosen === null ? (
            <>
              <Button variant="outline" onClick={() => void loadAgents(true)}>
                <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {t("harnesses.registry.refresh")}
              </Button>
              <Button variant="outline" onClick={onClose}>
                {t("common:close")}
              </Button>
            </>
          ) : (
            <>
              <Button variant="outline" disabled={installing} onClick={() => setChosen(null)}>
                {t("harnesses.registry.back")}
              </Button>
              <Button
                disabled={!plan || installing}
                aria-busy={installing || undefined}
                onClick={() => {
                  if (plan) void install(plan);
                }}
              >
                <SwapLabel
                  labels={[
                    t(updating ? "harnesses.registry.update" : "harnesses.registry.install"),
                    t("harnesses.registry.installing"),
                  ]}
                  on={installing}
                />
              </Button>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function RegistryList({
  agents,
  onChoose,
}: {
  agents: AcpRegistryAgent[];
  onChoose: (id: string) => void;
}) {
  const { t } = useTranslation("settings");
  const [query, setQuery] = useState("");
  const shown = matchingAgents(agents, query);
  return (
    <>
      <label className="q-acpr-search">
        <SearchIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
        <input
          type="search"
          autoCapitalize="none"
          autoCorrect="off"
          value={query}
          placeholder={t("harnesses.registry.search")}
          aria-label={t("harnesses.registry.search")}
          onChange={(event) => setQuery(event.target.value)}
        />
      </label>
      {shown.length === 0 ? (
        <p className="q-muted" role="status">
          {t("harnesses.registry.none")}
        </p>
      ) : (
        <ul className="q-acpr-list" aria-label={t("harnesses.registry.title")}>
          {shown.map((agent) => (
            <li key={agent.id} className="q-acpr-agent">
              <div className="q-acpr-about">
                <span className="q-acpr-name">
                  {agent.name} <span className="q-mono q-faint">{agent.version}</span>
                </span>
                <span className="q-acpr-desc">{agent.description}</span>
                <span className="q-acpr-desc">
                  {[formatList(agent.authors), agent.license].filter(Boolean).join(" · ")}
                </span>
              </div>
              <RegistryAction agent={agent} onChoose={onChoose} />
            </li>
          ))}
        </ul>
      )}
    </>
  );
}

function RegistryAction({
  agent,
  onChoose,
}: {
  agent: AcpRegistryAgent;
  onChoose: (id: string) => void;
}) {
  const { t } = useTranslation("settings");
  if (!agent.kind) {
    return <span className="q-faint">{t("harnesses.registry.notHere")}</span>;
  }
  if (agent.installed_version === agent.version) {
    return <span className="q-faint">{t("harnesses.registry.installed")}</span>;
  }
  const update = Boolean(agent.installed_as);
  return (
    <button
      type="button"
      className="q-btn secondary"
      aria-label={t(
        update ? "harnesses.registry.reviewUpdateLabel" : "harnesses.registry.reviewLabel",
        { name: agent.name },
      )}
      onClick={() => onChoose(agent.id)}
    >
      {t(update ? "harnesses.registry.reviewUpdate" : "harnesses.registry.review")}
    </button>
  );
}

function PlanDetails({ plan }: { plan: AcpRegistryPlan }) {
  const { t } = useTranslation("settings");
  const { agent } = plan;
  const updating = Boolean(agent.installed_as);
  // The computer sends a variable it sets as `NAME=value`, and one an update
  // keeps from the saved configuration as its name alone.
  const setVariables = plan.env.filter((variable) => variable.includes("="));
  const keptVariables = plan.env.filter((variable) => !variable.includes("="));
  return (
    <>
      <div className="q-acpr-warning" role="note">
        <TriangleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        <span>
          {t(
            plan.kind === "binary"
              ? "harnesses.registry.warnBinary"
              : "harnesses.registry.warnPackage",
          )}
        </span>
      </div>
      <dl className="q-acpr-plan">
        <Fact label={t("harnesses.registry.publisher")}>
          {formatList(agent.authors) || t("harnesses.registry.unknownPublisher")}
          {agent.url ? (
            <button
              type="button"
              className="q-btn ghost"
              onClick={() => void openExternalUrl(agent.url ?? "")}
            >
              {agent.url}
            </button>
          ) : null}
        </Fact>
        <Fact label={t("harnesses.registry.version")}>
          {agent.installed_version
            ? t("harnesses.registry.versionChange", {
                from: agent.installed_version,
                to: agent.version,
              })
            : agent.version}
        </Fact>
        <Fact label={t("harnesses.registry.license")}>{agent.license}</Fact>
        <Fact label={t(`harnesses.registry.source.${plan.kind}`)}>
          <code className="q-mono">{plan.source}</code>
        </Fact>
        {plan.kind === "binary" ? (
          <Fact label={t("harnesses.registry.checksum")}>
            {plan.sha256 ? (
              <code className="q-mono">{plan.sha256}</code>
            ) : (
              t("harnesses.registry.noChecksum")
            )}
          </Fact>
        ) : null}
        {plan.commands.length > 0 ? (
          <Fact label={t("harnesses.registry.commands")}>
            {plan.commands.map((command) => (
              <code key={command} className="q-mono">
                {command}
              </code>
            ))}
          </Fact>
        ) : null}
        <Fact label={t("harnesses.registry.folder")}>
          <code className="q-mono">{plan.directory}</code>
        </Fact>
        <Fact label={t("harnesses.registry.starts")}>
          <code className="q-mono">{plan.program}</code>
          {plan.args.map((arg, index) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: arguments are positional and can repeat
            <code key={index} className="q-mono">
              {arg}
            </code>
          ))}
          {updating ? (
            <span className="q-acpr-desc">{t("harnesses.registry.argumentsReplaced")}</span>
          ) : null}
        </Fact>
        {setVariables.length > 0 ? (
          <Fact label={t("harnesses.registry.variables")}>
            {setVariables.map((variable) => (
              <code key={variable} className="q-mono">
                {variable}
              </code>
            ))}
          </Fact>
        ) : null}
        {keptVariables.length > 0 ? (
          <Fact label={t("harnesses.registry.keptVariables")}>
            {keptVariables.map((name) => (
              <code key={name} className="q-mono">
                {name}
              </code>
            ))}
            <span className="q-acpr-desc">{t("harnesses.registry.keptVariablesNote")}</span>
          </Fact>
        ) : null}
        <Fact label={t("harnesses.registry.addedAs")}>
          <code className="q-mono">{plan.instance_id}</code>
        </Fact>
      </dl>
    </>
  );
}

function Fact({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div>
      <dt>{label}</dt>
      <dd>{children}</dd>
    </div>
  );
}
