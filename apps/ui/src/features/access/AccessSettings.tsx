/**
 * Settings → Sharing & access.
 *
 * Two groups: outside agents that signed in through OAuth, and the switches
 * that decide which harnesses get rein's own tools. The daemon owns the state;
 * this page is the view and the two actions people need (copy the URL, revoke).
 */

import { CheckIcon, CopyIcon, KeyRoundIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { SwapLabel, SwapText } from "@/components/common/SwapLabel";
import { HarnessIcon } from "@/components/thread/HarnessIcon";
import {
  HeldGroup,
  LoadingAnnouncement,
  LoadingState,
  SkeletonFields,
  SwitchSkeleton,
} from "@/components/ui/skeleton";
import { useOwnDaemon } from "@/features/remote/ownDaemon";
import { type FieldSpec, useScopedSettings } from "@/features/settingsScope/resource";
import { OutdatedNote, ScopedSwitch } from "@/features/settingsScope/ScopedControls";
import {
  EachComputer,
  type SettingsComputer,
  storeForComputer,
} from "@/features/settingsScope/ScopedPage";
import type { OutsideAgentLevel, OutsideAgentSignIn, OutsideAgentView } from "@/gen";
import { aboveIn, usePress } from "@/hooks/use-press";
import type { ReinClient } from "@/lib/client/client";
import { errorWords } from "@/lib/client/errors";
import { HARNESS_LABELS } from "@/lib/entities";
import { absoluteDateTime } from "@/lib/format";
import { formatRelativeTime } from "@/lib/i18n/durations";
import { cn } from "@/lib/utils";
import { visibleInterval } from "@/lib/visibleInterval";
import { CouncilReviewSettings } from "./CouncilSettings";
import {
  type AccessStore,
  AGENT_CAPABILITIES,
  type AgentCapability,
  agentToolsResource,
  createAccessStore,
  levelDescription,
  levelLabel,
  previewTunnelResource,
  TOOL_HARNESSES,
  type ToolSwitches,
  type TunnelSetting,
} from "./store";

const LEVELS: OutsideAgentLevel[] = ["read_only", "supervised", "full_access"];

/** A copy button that confirms in place instead of opening a toast. */
function CopyButton({ value, label }: { value: string; label: string }) {
  const { t } = useTranslation(["settings", "common"]);
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1600);
    return () => window.clearTimeout(timer);
  }, [copied]);
  const disabled = !value || !navigator.clipboard;
  return (
    <button
      type="button"
      className="q-btn secondary"
      disabled={disabled}
      aria-label={label}
      onClick={() => {
        if (disabled) return;
        void navigator.clipboard.writeText(value).then(() => setCopied(true));
      }}
    >
      {copied ? (
        <CheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      ) : (
        <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      )}
      <SwapLabel labels={[t("access.copyMcpUrl"), t("common:copied")]} on={copied} />
    </button>
  );
}

function AgentRow({
  agent,
  busy,
  onRevoke,
}: {
  agent: OutsideAgentView;
  busy: boolean;
  onRevoke: () => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t" style={{ overflow: "hidden", textOverflow: "ellipsis" }}>
          {agent.name}
        </div>
        <div className="s">
          {levelLabel(agent.level)} · {levelDescription(agent.level)}
        </div>
        <div className="q-faint" style={{ fontSize: 12 }}>
          {t("access.connected", { when: formatRelativeTime(agent.connected_at) })}
          {agent.last_used_at
            ? ` · ${t("access.lastUsed", { when: formatRelativeTime(agent.last_used_at) })}`
            : ""}
          {" · "}
          <span title={absoluteDateTime(agent.expires_at)}>
            {t("access.signInUntil", { when: absoluteDateTime(agent.expires_at) })}
          </span>
        </div>
      </div>
      <div className="ctl">
        <button
          type="button"
          className="q-btn ghost danger"
          disabled={busy}
          onClick={onRevoke}
          aria-label={t("access.revokeLabel", { name: agent.name })}
        >
          {t("common:revoke")}
        </button>
      </div>
    </div>
  );
}

/**
 * One sign-in waiting for the person.
 *
 * The client's browser cannot grant anything; this card is the grant. The name
 * is the client's own choice, so it is labelled as unverified, and no level is
 * preselected: approving needs an explicit choice.
 */
function SignInCard({
  signIn,
  store,
  above,
}: {
  signIn: OutsideAgentSignIn;
  store: AccessStore;
  above: string;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const [level, setLevel] = useState<OutsideAgentLevel | null>(null);
  const busy = store.useAccess((state) => Boolean(state.pending[signIn.request_id]));
  const press = usePress({ asks: above });
  const about = (what: string) =>
    JSON.stringify([signIn.request_id, signIn.client_name, signIn.redirect_origin, what]);
  return (
    <div className="q-field q-field-block">
      <div className="lab">
        <div className="t">{t("access.wantsToConnect", { name: signIn.client_name })}</div>
        <div className="s">
          <Trans
            t={t}
            i18nKey="access.unverifiedName"
            values={{ origin: signIn.redirect_origin }}
            components={{ code: <span className="q-mono" /> }}
          />
        </div>
      </div>
      <div
        role="radiogroup"
        className="my-2"
        aria-label={t("access.mayDo", { name: signIn.client_name })}
      >
        {LEVELS.map((entry) => (
          <label key={entry} className="q-resolve-opt">
            <input
              type="radio"
              name={`outside-level-${signIn.request_id}`}
              className="sr-only"
              checked={level === entry}
              onChange={() => setLevel(entry)}
            />
            <span className={cn("q-radio", level === entry && "on")} aria-hidden />
            <span>
              <span className="font-medium">{levelLabel(entry)}</span>
              <span className="q-faint sub">{levelDescription(entry)}</span>
            </span>
          </label>
        ))}
      </div>
      <div className="flex justify-end gap-1.5">
        <button
          type="button"
          className="q-btn ghost"
          disabled={busy}
          {...press.button(about("deny"), {
            onClick: () => void store.respondSignIn(signIn, "deny", null),
          })}
        >
          {t("access.deny")}
        </button>
        <button
          type="button"
          className="q-btn primary"
          disabled={busy || !level}
          {...press.button(about(`approve ${level}`), {
            onClick: () => void store.respondSignIn(signIn, "approve", level),
          })}
        >
          {t("access.approve")}
        </button>
      </div>
    </div>
  );
}

/**
 * Settings → Sharing & access (ADR-159). Which harnesses get rein's tools and
 * whether dev servers can be opened from other devices are settings every
 * computer has, edited together under All computers; each computer's own
 * council review, outside agents and sign-ins are in its own section.
 */
export function AccessSettings() {
  const { t } = useTranslation(["settings", "common"]);
  return (
    <div className="q-form">
      <h1>{t("access.title")}</h1>
      <p className="lead">{t("access.lead")}</p>
      <ToolsSetting />
      <AgentCapabilitySettings />
      <PreviewTunnelSetting />
      <EachComputer>
        {(part) => (
          <>
            <CouncilReviewSettings computer={part.computer} />
            <ComputerOutsideAgents part={part} />
          </>
        )}
      </EachComputer>
    </div>
  );
}

/** Rein's tools per harness on every computer in scope, Mixed where they differ. */
function ToolsSetting() {
  const { t } = useTranslation(["settings", "common"]);
  const scoped = useScopedSettings(agentToolsResource);
  if (scoped.writable.length === 0) return null;
  const switches = scoped.value;
  // Every computer has the same rows, so they stand from the start.
  const held = switches === null && scoped.loading;
  return (
    <HeldGroup waiting={held} label={t("common:loading")}>
      <h2>{t("access.tools")}</h2>
      <p className="q-faint" style={{ marginTop: -4, marginBottom: 12 }}>
        {t("access.toolsHint")}
      </p>
      {switches === null && scoped.error && !scoped.loading ? (
        // No computer answered: say why and offer another read, not a skeleton.
        <div className="q-empty">
          <p className="m-0">{errorWords(scoped.error).message}</p>
          <button
            type="button"
            className="q-btn secondary"
            style={{ marginTop: 12 }}
            onClick={scoped.reload}
          >
            {t("common:tryAgain")}
          </button>
        </div>
      ) : (
        <OutdatedNote computers={scoped.outdated} unreadable={scoped.unreadable} />
      )}
      {switches === null && !held
        ? null
        : TOOL_HARNESSES.map((harness) => {
            const enabled = switches?.[harness] ?? true;
            const mixed = scoped.mixed((value) => value[harness]);
            return (
              <div className="q-field" key={harness}>
                <div className="lab" style={{ flex: 1 }}>
                  <div className="t flex items-center gap-2">
                    <HarnessIcon harness={harness} className="size-4 shrink-0" />
                    {HARNESS_LABELS[harness]}
                  </div>
                  <div className="s">
                    {/* Its room stands empty while the answer is out, or not one. */}
                    <SwapText
                      texts={[t("access.toolsOff"), t("access.toolsOn")]}
                      on={held || mixed ? null : enabled}
                    />
                  </div>
                </div>
                <div className="ctl" style={{ flex: "0 1 auto", justifyContent: "flex-end" }}>
                  <ScopedSwitch
                    checked={enabled}
                    mixed={mixed}
                    label={t("access.toolsIn", { harness: HARNESS_LABELS[harness] })}
                    disabled={scoped.saving}
                    onChange={(next) => void scoped.save({ [harness]: next })}
                  />
                </div>
              </div>
            );
          })}
    </HeldGroup>
  );
}

/** Each capability is for the daemons that send it; one from before it is named. */
const CAPABILITY_FIELDS: Record<AgentCapability, FieldSpec<ToolSwitches>> = {
  forge_actions: {
    policyKey: "agentTools.forgeActions",
    present: (value) => value.forge_actions !== undefined,
  },
  thread_coordination: {
    policyKey: "agentTools.threadCoordination",
    present: (value) => value.thread_coordination !== undefined,
  },
  project_management: {
    policyKey: "agentTools.projectManagement",
    present: (value) => value.project_management !== undefined,
  },
  environment_management: {
    policyKey: "agentTools.environmentManagement",
    present: (value) => value.environment_management !== undefined,
  },
  thread_moves: {
    policyKey: "agentTools.threadMoves",
    present: (value) => value.thread_moves !== undefined,
  },
  app_appearance: {
    policyKey: "agentTools.appAppearance",
    present: (value) => value.app_appearance !== undefined,
  },
  home_widgets: {
    policyKey: "agentTools.homeWidgets",
    present: (value) => value.home_widgets !== undefined,
  },
  issue_actions: {
    policyKey: "agentTools.issueActions",
    present: (value) => value.issue_actions !== undefined,
  },
  workflow_actions: {
    policyKey: "agentTools.workflowActions",
    present: (value) => value.workflow_actions !== undefined,
  },
};

/**
 * What else rein's tools may do, off until the person turns it on: act on pull
 * requests and CI, and reach the computer's other threads.
 */
function AgentCapabilitySettings() {
  const { t } = useTranslation("settings");
  const scoped = useScopedSettings(agentToolsResource);
  // The group above says why a read failed, with the retry; while it runs this
  // one already stands, each switch a skeleton.
  if (scoped.writable.length === 0 || (scoped.value === null && !scoped.loading)) return null;
  return (
    <div className="q-group">
      <h2>{t("access.capabilities.title")}</h2>
      <p className="q-faint" style={{ marginTop: -4, marginBottom: 12, textWrap: "pretty" }}>
        {t("access.capabilities.hint")}
      </p>
      {AGENT_CAPABILITIES.map((capability) => (
        <CapabilitySwitch key={capability} capability={capability} />
      ))}
    </div>
  );
}

function CapabilitySwitch({ capability }: { capability: AgentCapability }) {
  const { t } = useTranslation(["settings", "common"]);
  const scoped = useScopedSettings(agentToolsResource, CAPABILITY_FIELDS[capability]);
  const label = t(`access.capabilities.${capability}.label`);
  const known = scoped.value !== null;
  const change = async (next: boolean) => {
    // A save that failed may still have landed (its answer was lost), so the
    // switch goes by what the computer says it stores, not by the last read.
    if (!(await scoped.save({ [capability]: next }))) scoped.reload();
  };
  return (
    <>
      <div className="q-field">
        <div className="lab" style={{ flex: 1 }}>
          <div className="t">{label}</div>
          <div className="s">{t(`access.capabilities.${capability}.hint`)}</div>
        </div>
        {known || scoped.loading ? (
          <div className="ctl" style={{ flex: "0 1 auto", justifyContent: "flex-end" }}>
            {known ? (
              <ScopedSwitch
                checked={scoped.value?.[capability] === true}
                mixed={scoped.mixed((value) => value[capability] === true)}
                label={label}
                disabled={scoped.saving || !scoped.canEdit}
                onChange={(next) => void change(next)}
              />
            ) : (
              <SwitchSkeleton label={t("common:loading")} />
            )}
          </div>
        ) : null}
      </div>
      <OutdatedNote
        computers={scoped.skipped}
        readOnly={scoped.readOnly}
        unreadable={scoped.unreadable}
      />
    </>
  );
}

/** The tunnel, where this device may change it (admin scope). */
const TUNNEL_FIELD: FieldSpec<TunnelSetting> = { editable: (value) => value.editable };

/** The preview tunnel (ADR-158) on every computer in scope that has one. */
export function PreviewTunnelSetting() {
  const { t } = useTranslation("settings");
  // Only computers that let this device change it are written; the rest are named.
  const scoped = useScopedSettings(previewTunnelResource, TUNNEL_FIELD);
  if (scoped.writable.length === 0) return null;
  const setting = scoped.value;
  const mixed = scoped.mixed((value) => value.enabled);
  const enabled = setting?.enabled ?? true;
  return (
    <div className="q-group">
      <h2>{t("access.previewTunnel.title")}</h2>
      <p className="q-faint" style={{ marginTop: -4, marginBottom: 12, textWrap: "pretty" }}>
        {t("access.previewTunnel.hint")}
      </p>
      <div className="q-field">
        <div className="lab" style={{ flex: 1 }}>
          {/* The heading already names it; the row says how it stands. */}
          <div>
            {mixed
              ? t("access.previewTunnel.label")
              : enabled
                ? t("access.previewTunnel.on")
                : t("access.previewTunnel.off")}
          </div>
          {setting && !scoped.canEdit ? (
            <div className="q-faint" style={{ fontSize: 12 }}>
              {t("access.previewTunnel.adminOnly")}
            </div>
          ) : null}
        </div>
        <div className="ctl" style={{ flex: "0 1 auto", justifyContent: "flex-end" }}>
          <ScopedSwitch
            checked={enabled}
            mixed={mixed}
            label={t("access.previewTunnel.label")}
            disabled={scoped.saving || !setting || !scoped.canEdit}
            onChange={(next) => void scoped.save({ enabled: next })}
          />
        </div>
      </div>
      <OutdatedNote
        computers={scoped.outdated}
        unreadable={scoped.unreadable}
        readOnly={scoped.canEdit ? scoped.readOnly : []}
      />
    </div>
  );
}

/** One computer's outside agents: its MCP URL, waiting sign-ins and grants. */
function ComputerOutsideAgents({ part }: { part: SettingsComputer }) {
  const { t } = useTranslation(["settings", "common"]);
  const store = storeForComputer("access", part.computer.key, (client) =>
    createAccessStore(client as () => ReinClient),
  );
  const agents = store.useAccess((state) => state.agents);
  const signIns = store.useAccess((state) => state.signIns);
  const mcpUrl = store.useAccess((state) => state.mcpUrl);
  const outsideEnabled = store.useAccess((state) => state.outsideEnabled);
  const loading = store.useAccess((state) => state.loading);
  const error = store.useAccess((state) => state.error);
  const pending = store.useAccess((state) => state.pending);
  const [revoking, setRevoking] = useState<OutsideAgentView | null>(null);
  // Only this desktop's own daemon, proven (ADR-142), answers on this
  // device's loopback; any other computer's URL, a direct pairing's included,
  // is the address on that computer, so it works only there.
  const own = useOwnDaemon();
  const remote = own !== null && own.client === part.client ? null : part.computer;

  // A client's page says "approve this in rein"; this page polls so the request
  // is already here by the time the person looks.
  useEffect(() => {
    void store.loadAccess();
    // Polls only while the page is on screen; showing it again reads at once.
    return visibleInterval(() => void store.loadAccess(true), 3000);
  }, [store]);

  return (
    <>
      {outsideEnabled === true ? (
        <div className="q-group">
          <h2>{t("access.outsideAgents")}</h2>
          <p className="q-faint" style={{ marginTop: -4, marginBottom: 12 }}>
            {t("access.outsideAgentsHint")}
          </p>
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("access.mcpUrl")}</div>
              <div className="s">
                <span className="q-mono" style={{ wordBreak: "break-all" }}>
                  {mcpUrl || t("access.needsLoopback")}
                </span>
              </div>
            </div>
            <div className="ctl">
              {remote ? null : <CopyButton value={mcpUrl} label={t("access.copyMcpUrlLabel")} />}
            </div>
          </div>
          {remote ? (
            <p className="q-faint mt-2">{t("access.remoteNote", { machine: remote.name })}</p>
          ) : null}

          {signIns.length > 0 ? (
            <div className="mt-4">
              <h3 className="mt-0 mx-0 mb-2 text-sm font-semibold">{t("access.waiting")}</h3>
              {signIns.map((signIn) => (
                <SignInCard
                  key={signIn.request_id}
                  signIn={signIn}
                  store={store}
                  above={aboveIn(signIns.map((each) => each.request_id))(signIn.request_id)}
                />
              ))}
            </div>
          ) : null}

          {loading ? (
            <LoadingState label={t("access.readingAgents")}>
              <SkeletonFields rows={2} />
            </LoadingState>
          ) : error ? (
            <p className="q-faint mt-3">
              {error.message}
              {error.hint ? ` ${error.hint}` : ""}
            </p>
          ) : agents.length === 0 ? (
            <div className="q-empty" style={{ marginTop: 12 }}>
              <KeyRoundIcon className="q-icon" strokeWidth={1.5} aria-hidden />
              <div>
                <div className="t">{t("access.noneConnected")}</div>
                <div className="s">{t("access.noneConnectedHint")}</div>
              </div>
            </div>
          ) : (
            agents.map((agent) => (
              <AgentRow
                key={agent.client_id}
                agent={agent}
                busy={Boolean(pending[agent.client_id])}
                onRevoke={() => setRevoking(agent)}
              />
            ))
          )}
        </div>
      ) : outsideEnabled === false ? (
        <p className="q-faint">{t("access.inLabs")}</p>
      ) : error ? (
        // The computer is too old for outside agents, or did not answer: said, with
        // another read, never a placeholder that stays. The poll clears it too.
        <div className="q-group">
          <h2>{t("access.outsideAgents")}</h2>
          <div className="q-empty">
            <p className="m-0">
              {error.message}
              {error.hint ? ` ${error.hint}` : ""}
            </p>
            <button
              type="button"
              className="q-btn secondary"
              onClick={() => void store.loadAccess()}
            >
              {t("common:tryAgain")}
            </button>
          </div>
        </div>
      ) : (
        // Off is the default: the room of the line that says so.
        <div className="q-faint" aria-busy="true">
          <LoadingAnnouncement label={t("access.readingSetting")} />
          <SwapText texts={[t("access.inLabs")]} on={null} />
        </div>
      )}

      <ConfirmDialog
        open={Boolean(revoking)}
        title={revoking ? t("access.revokeTitle", { name: revoking.name }) : t("access.revokeThis")}
        description={t("access.revokeDescription")}
        confirmLabel={t("common:revoke")}
        onOpenChange={(open) => {
          if (!open) setRevoking(null);
        }}
        onConfirm={() => {
          if (!revoking) return;
          void store.revokeAccessAgent(revoking).finally(() => setRevoking(null));
        }}
      />
    </>
  );
}
