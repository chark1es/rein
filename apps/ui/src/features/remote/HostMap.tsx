import { SwapLabel } from "@/components/common/SwapLabel";
import { Tip } from "@/components/ui/tooltip";
import "./hostMap.css";
import {
  ChevronDownIcon,
  CircleArrowUpIcon,
  MonitorIcon,
  PencilIcon,
  SmartphoneIcon,
} from "lucide-react";
import { type CSSProperties, useCallback, useId, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { HostFace, type HostMood } from "@/components/agent/HostFace";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { RefreshButton } from "@/components/common/RefreshButton";
import { Switch } from "@/components/ui/switch";
import {
  type ColorRow,
  ColorSwatches,
  useColorChoice,
  useColorRows,
} from "@/features/appearance/MachineColorPicker";
import {
  HarnessRunNotice,
  HostUpdateConfirm,
  HostVersionCell,
  UpdateAllButton,
  useFleet,
} from "@/features/hostUpdates/HostUpdates";
import {
  type FleetMachine,
  machineBehind,
  skipReason,
} from "@/features/hostUpdates/hostUpdateLogic";
import { probeMachines } from "@/features/hostUpdates/hostUpdateStore";
import type { MachineSummary, ThreadSummary } from "@/gen";
import { harnessLabel, hostPlatformLabel } from "@/lib/entities";
import { hostEnabled, mainHost } from "@/lib/host-switch";
import { formatList, formatNumber } from "@/lib/i18n";
import { hasLocalDaemon, isPhoneApp } from "@/lib/platform/phoneStart";
import { getState as getAppState, openThread, sliceFor, useApp } from "@/lib/store/appStore";
import { mergedRows, sshIdOf } from "@/lib/store/machines";
import { MACHINE_COLORS } from "@/lib/theme/machineColors";
import { statusFor } from "@/lib/threadStatus";
import { cn } from "@/lib/utils";
import { type Cord, HostCords } from "./HostCords";
import {
  type HostLink,
  type HostNode,
  hostMapModel,
  hostMapNodes,
  hostThreads,
  linkUp,
} from "./hostMapModel";
import { latencyText, pathLabel, relativeSeen } from "./hostText";
import { useMachineStateSignature } from "./machineStatus";
import { RenameComputerDialog, type RenameComputerTarget } from "./RenameComputerDialog";
import {
  activateMachine,
  type RemoteBusy,
  refresh,
  removeMachine,
  removeMachineFromAccount,
  setHostEnabled,
  useRemote,
} from "./remoteStore";
import { addMachineBack, useRemovedMachines } from "./removedMachines";

/** With more computers than this beside this one, the map draws them smaller. */
const ROOMY = 4;
/** Threads listed for a host before the rest become a count. */
const THREADS_SHOWN = 3;
/** The device itself, where it has no daemon of its own to stand for it. */
const DEVICE = "@device";

function moodOf(link: HostLink): HostMood {
  if (link === "disabled" || link === "removed") return "off";
  return link === "asleep" || link === "offline" ? "asleep" : "awake";
}

function tint(node: HostNode): CSSProperties | undefined {
  return node.color ? ({ "--mc": MACHINE_COLORS[node.color] } as CSSProperties) : undefined;
}

/** How a host is reached: SSH and WSL are ways in of their own. */
function wayIn(node: HostNode): string {
  if (node.key?.startsWith("wsl:")) return "WSL";
  return sshIdOf(node.key) === null ? pathLabel(node.transport ?? "") : "SSH";
}

/** A host's state in a few words, under its name. */
function StatusLine({ node, now }: { node: HostNode; now: number }) {
  const { t } = useTranslation("settings");
  const seen = node.lastSeen ? (
    <span className="last-seen">
      <span> · </span>
      {relativeSeen(node.lastSeen, now)}
    </span>
  ) : null;
  const inside = node.kind === "wsl" && node.key === null;
  const pace = node.latencyMs === null ? "" : ` · ${latencyText(node.latencyMs)}`;
  const text = (() => {
    switch (node.link) {
      case "own":
        return `${t("hosts.thisComputer")}${pace}`;
      case "connected":
        return `${inside ? "WSL" : wayIn(node)}${pace}`;
      case "connecting":
        return t("hosts.connecting");
      case "reachable":
        return t("hosts.reachable");
      case "asleep":
      case "offline":
        return (
          <>
            {node.link === "asleep" ? t("hosts.asleep") : t("hosts.offline")}
            {seen}
          </>
        );
      case "disabled":
        return t("hosts.disabled");
      case "removed":
        return t("hosts.removedHere");
    }
  })();
  return <span className={cn("st", node.link === "offline" && "q-danger")}>{text}</span>;
}

function HostButton({
  node,
  size,
  selected,
  behind,
  panelId,
  now,
  onSelect,
  faceRef,
}: {
  node: HostNode;
  size: "hub" | "away" | "sub";
  selected: boolean;
  /** An update for it can be started from here. */
  behind: boolean;
  panelId: string;
  now: number;
  onSelect: (id: string) => void;
  faceRef: (id: string, element: HTMLElement) => () => void;
}) {
  const { t } = useTranslation("settings");
  const { id } = node;
  const ref = useCallback((element: HTMLSpanElement) => faceRef(id, element), [faceRef, id]);
  return (
    <button
      type="button"
      className={cn("q-hm-host", size)}
      data-host={id}
      data-link={node.link}
      aria-current={selected ? "true" : undefined}
      aria-controls={panelId}
      style={tint(node)}
      onClick={() => onSelect(id)}
    >
      <span className="fc" ref={ref}>
        <HostFace seed={node.seed} color={node.color} mood={moodOf(node.link)} />
      </span>
      <span className="tx">
        <span className="nm q-host-name" title={node.name}>
          <span>{node.name}</span>
          {behind ? (
            <>
              <CircleArrowUpIcon className="q-icon s14" strokeWidth={1.75} aria-hidden />
              <span className="sr-only">{t("hosts.map.updateReady")}</span>
            </>
          ) : null}
        </span>
        <StatusLine node={node} now={now} />
      </span>
    </button>
  );
}

function ColorFact({ row }: { row: ColorRow }) {
  const choice = useColorChoice(row);
  return (
    <>
      <ColorSwatches row={row} choice={choice} />
      {choice.error || row.supported !== true ? (
        <p className={cn("note", choice.error && "q-danger")} role="status">
          {choice.note}
        </p>
      ) : null}
    </>
  );
}

function ThreadsFact({ threads, up }: { threads: readonly ThreadSummary[]; up: boolean }) {
  const { t } = useTranslation(["settings", "sidebar"]);
  const [expanded, setExpanded] = useState(false);
  if (threads.length === 0) return <span className="q-muted">{t("hosts.map.noThreads")}</span>;
  const more = threads.length - THREADS_SHOWN;
  return (
    <ul>
      {(expanded ? threads : threads.slice(0, THREADS_SHOWN)).map((thread) => {
        const status = statusFor(thread, up);
        return (
          <li key={thread.thread_id}>
            <button type="button" onClick={() => openThread(thread.thread_id)}>
              <span className="ttl" dir="auto">
                {thread.title}
              </span>
              <span className={cn("sts", status.tone)}>
                {t(`sidebar:row.status.${status.key}`, { rate: status.rate, what: status.what })}
              </span>
            </button>
          </li>
        );
      })}
      {more > 0 ? (
        <li>
          <button
            type="button"
            className="q-hm-more"
            aria-expanded={expanded}
            onClick={() => setExpanded(!expanded)}
          >
            <SwapLabel
              labels={[t("hosts.map.moreThreads", { count: more }), t("hosts.map.showLess")]}
              on={expanded}
            />
            <ChevronDownIcon size={13} aria-hidden />
          </button>
        </li>
      ) : null}
    </ul>
  );
}

/**
 * Everything about the chosen host, and everything that can be done to it.
 * It wears the computer's colour, so a change is made to the right one.
 */
function HostPanel({
  id,
  node,
  parent,
  facts,
  target,
  threads,
  removable,
  removing,
  onRemoveAccount,
  colorRow,
  onToggle,
  onRename,
}: {
  id: string;
  node: HostNode;
  parent: HostNode | null;
  facts: FleetMachine | undefined;
  target: string;
  /** Null where this device cannot see its threads. */
  threads: readonly ThreadSummary[] | null;
  removable: boolean;
  removing: boolean;
  onRemoveAccount: (machine: MachineSummary) => void;
  colorRow: ColorRow | undefined;
  onToggle: (enabled: boolean) => void;
  onRename: () => void;
}) {
  const { t } = useTranslation(["settings", "common", "sidebar"]);
  const headingId = useId();
  const switchHost = node.switchHost;
  const machineId = node.machine?.id ?? null;
  const inside = parent !== null;
  const host = node.host;
  // SSH twins are drawn only as SSH connections. Match the daemon's account
  // ID, never its SSH alias. A distribution sharing its parent's machine
  // must not offer to remove that parent.
  const sshMachineId = useApp((state) =>
    sshIdOf(node.key) === null ? null : sliceFor(node.key, state)?.daemonMachineId,
  );
  const sshMachine = useRemote((state) =>
    sshMachineId ? state.machines.find((machine) => machine.id === sshMachineId) : null,
  );
  const accountMachine = node.id === machineId ? node.machine : sshMachine;
  return (
    <section id={id} className="q-hm-panel" aria-labelledby={headingId}>
      <header>
        <HostFace seed={node.seed} color={node.color} mood={moodOf(node.link)} size={28} />
        <h3 id={headingId} className="q-host-name">
          {node.name}
        </h3>
        {inside || (node.key === null && machineId === null) ? null : (
          <Tip label={t("hosts.rename.button", { name: node.name })}>
            <button
              type="button"
              className="q-ibtn q-host-rename"
              aria-label={t("hosts.rename.button", { name: node.name })}
              onClick={onRename}
            >
              <PencilIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
        )}
        {switchHost ? (
          <span className="on">
            <span aria-hidden>
              {hostEnabled(switchHost) ? t("hosts.table.enabled") : t("hosts.disabled")}
            </span>
            <Switch
              checked={hostEnabled(switchHost)}
              aria-label={t("hosts.switch.label", { name: node.name })}
              onCheckedChange={onToggle}
            />
          </span>
        ) : null}
      </header>
      <dl>
        <div>
          <dt>{t("hosts.table.connection")}</dt>
          <dd className="q-hm-conn">
            <span>
              {inside ? (
                t("hosts.map.wslOn", { name: parent.name })
              ) : linkUp(node.link) ? (
                <>
                  {wayIn(node)} · {t("hosts.encrypted")}
                </>
              ) : (
                {
                  own: "",
                  connected: "",
                  connecting: t("hosts.connecting"),
                  reachable: t("hosts.reachable"),
                  asleep: t("hosts.asleep"),
                  offline: t("hosts.offline"),
                  disabled: t("hosts.disabled"),
                  removed: t("hosts.removedHere"),
                }[node.link]
              )}
            </span>
            {removable && machineId !== null ? (
              <button
                type="button"
                className="q-btn ghost danger"
                onClick={() => removeMachine(machineId)}
              >
                {t("hosts.removeHere")}
              </button>
            ) : null}
          </dd>
        </div>
        {host ? (
          <>
            <div>
              <dt>{t("hosts.table.system")}</dt>
              <dd>{hostPlatformLabel(host.platform).replace(/^wsl:/, "")}</dd>
            </div>
            <div>
              <dt>{t("hosts.table.harnesses")}</dt>
              <dd>
                {host.harnesses.length > 0 ? (
                  formatList(host.harnesses.map(harnessLabel), "conjunction", "narrow")
                ) : (
                  <span className="q-muted">
                    {host.harnesses_detecting ? t("common:checking") : t("hosts.noneInstalled")}
                  </span>
                )}
              </dd>
            </div>
          </>
        ) : null}
        {!inside && facts && node.link !== "disabled" ? (
          <div>
            <dt>{t("hostUpdate.version")}</dt>
            <dd>
              <HostVersionCell machine={facts} target={target} />
            </dd>
          </div>
        ) : null}
        {!inside && (colorRow || node.color) ? (
          <div>
            <dt>{t("hosts.map.color")}</dt>
            <dd>
              {colorRow ? (
                <ColorFact key={colorRow.key} row={colorRow} />
              ) : node.color ? (
                <>
                  {t(`appearance.machineColors.names.${node.color}`)}
                  <p className="note">{t("hosts.map.connectForColor", { name: node.name })}</p>
                </>
              ) : null}
            </dd>
          </div>
        ) : null}
        {threads ? (
          <div className="q-hm-work">
            <dt>{t("sidebar:settingsNav.sections.threads")}</dt>
            <dd className="q-hm-threads">
              <ThreadsFact key={node.id} threads={threads} up={host?.online ?? linkUp(node.link)} />
            </dd>
          </div>
        ) : null}
      </dl>
      {accountMachine ? (
        <footer className="q-hm-conn">
          <button
            type="button"
            className="q-btn ghost danger"
            disabled={removing}
            onClick={() => onRemoveAccount(accountMachine)}
          >
            {t("hosts.removeAccount")}
          </button>
        </footer>
      ) : null}
    </section>
  );
}

/**
 * Settings → Hosts & devices: this computer, the ones it holds, and the line
 * to each (ADR-232). Choosing a host updates the details in the same frame.
 */
export function HostMap({
  machines,
  activeId,
  connection,
  busy,
  now,
}: {
  machines: MachineSummary[];
  activeId: string | null;
  connection: { status: string; latencyMs: number | null; transport: string };
  busy: RemoteBusy | null;
  now: number;
}) {
  const { t } = useTranslation(["settings", "common", "sidebar"]);
  // Every computer connected here reports its own state (ADR-115); the rest
  // of what the model reads changes with one of these.
  const signature = useMachineStateSignature();
  const merged = useApp(mergedRows);
  const known = useApp((state) => state.machines);
  const localHostId = useApp((state) => state.localHostId);
  const removed = useRemovedMachines();
  const ownDaemon = hasLocalDaemon();
  const connectingId = busy?.kind === "connecting" ? busy.machineId : null;
  // biome-ignore lint/correctness/useExhaustiveDependencies: the model reads the store; these say when to read it again.
  const model = useMemo(
    () =>
      hostMapModel({
        app: getAppState(),
        machines,
        activeId,
        connection,
        connectingId,
        removed,
        ownDaemon,
      }),
    [
      signature,
      merged,
      known,
      localHostId,
      machines,
      activeId,
      connection,
      connectingId,
      removed,
      ownDaemon,
    ],
  );
  const nodes = useMemo(() => hostMapNodes(model), [model]);
  // Each machine's rein version, and updating it from here (ADR-095).
  const { list: fleet, target } = useFleet(machines);
  const factsOf = (node: HostNode) =>
    node.machine === null ? undefined : fleet.find((entry) => entry.machineId === node.machine?.id);
  const colorRows = useColorRows();
  const device = useRemote((state) => state.device);

  const [picked, setPicked] = useState<string | null>(null);
  const selected = nodes.find((node) => node.id === picked) ?? nodes[0] ?? null;
  const parentOf = (node: HostNode) =>
    [model.hub, ...model.away].find((entry) => entry?.children.includes(node)) ?? null;
  const [confirming, setConfirming] = useState<HostNode | null>(null);
  const [removal, setRemoval] = useState<MachineSummary | null>(null);
  const [removing, setRemoving] = useState(false);
  const [renaming, setRenaming] = useState<RenameComputerTarget | null>(null);
  const [asking, setAsking] = useState(false);

  const panelId = useId();
  const stage = useRef<HTMLElement>(null);
  const faces = useRef(new Map<string, HTMLElement>());
  // Cleaned up by element: a host that moves on the map is drawn in its new
  // place before its old one lets go.
  const faceRef = useCallback((id: string, element: HTMLElement) => {
    faces.current.set(id, element);
    return () => {
      if (faces.current.get(id) === element) faces.current.delete(id);
    };
  }, []);
  const faceOf = useCallback((id: string) => faces.current.get(id) ?? null, []);
  const deviceRef = useCallback((element: HTMLSpanElement) => faceRef(DEVICE, element), [faceRef]);
  // Small maps have room for one row of peers. Keep local distributions
  // together under their parent and leave remote distributions with theirs.
  const local = model.hub?.children;
  const tree =
    model.away.length + (local?.length ?? 0) <= 3 &&
    model.away.every((node) => !node.children.length);
  const peers = useMemo(() => {
    if (!tree || !local?.length) return model.away;
    const middle = Math.floor(model.away.length / 2);
    return [...model.away.slice(0, middle), ...local, ...model.away.slice(middle)];
  }, [tree, local, model.away]);
  const cords = useMemo<Cord[]>(
    () =>
      peers.map((node) => ({
        id: node.id,
        link: node.link,
        color: node.color ? MACHINE_COLORS[node.color] : null,
      })),
    [peers],
  );

  if (!selected) return null;

  const toggle = (node: HostNode, enabled: boolean) => {
    const { machine, switchHost } = node;
    if (!machine || !switchHost) return;
    // Switching off the machine this device is connected to ends the session,
    // so it asks first. Everything else moves at once.
    if (!enabled && machine.id === activeId && mainHost(machine)?.id === switchHost.id) {
      setConfirming(node);
      return;
    }
    void setHostEnabled(machine.id, switchHost.id, enabled);
  };

  const counted = nodes.filter((node) => node.link !== "disabled");
  const online = counted.filter((node) => linkUp(node.link) || node.link === "reachable");
  const button = (node: HostNode, size: "hub" | "away" | "sub") => {
    const facts = node.kind === "computer" ? factsOf(node) : undefined;
    return (
      <HostButton
        node={node}
        size={size}
        selected={node === selected}
        behind={
          facts !== undefined && machineBehind(facts, target) && skipReason(facts, target) === null
        }
        panelId={panelId}
        now={now}
        onSelect={setPicked}
        faceRef={faceRef}
      />
    );
  };
  const inside = (node: HostNode) =>
    node.children.length > 0 ? (
      <ul className="q-hm-subs">
        {node.children.map((entry) => (
          <li key={entry.id}>{button(entry, "sub")}</li>
        ))}
      </ul>
    ) : null;
  const parent = parentOf(selected);
  const Device = isPhoneApp() ? SmartphoneIcon : MonitorIcon;

  return (
    <div className="q-group q-hm-group q-settings-visual">
      <div className="q-group-head">
        <h2>
          {t("hosts.table.hosts")}{" "}
          <span className="q-hm-count q-num">
            {t("sidebar:hosts.onlineCount", {
              online: formatNumber(online.length),
              count: counted.length,
            })}
          </span>
        </h2>
        {machines.length > 0 ? (
          <div className="q-harness-head">
            <RefreshButton
              onRefresh={async () => {
                setAsking(true);
                try {
                  const ok = await refresh();
                  // A manual refresh asks every machine for its version again.
                  if (ok) await probeMachines(true);
                  return ok;
                } finally {
                  setAsking(false);
                }
              }}
            />
            <UpdateAllButton list={fleet} target={target} />
          </div>
        ) : null}
      </div>

      <div className="q-settings-split" style={tint(selected)}>
        <section
          className="q-hm q-settings-plot"
          ref={stage}
          aria-label={t("hosts.map.label")}
          data-tree={tree || undefined}
          data-dense={model.away.length > ROOMY || undefined}
        >
          <div className="q-hm-hub">
            {model.hub ? (
              <>
                {button(model.hub, "hub")}
                {tree ? null : inside(model.hub)}
              </>
            ) : (
              <div className="q-hm-host hub">
                <span className="fc q-hm-device" ref={deviceRef}>
                  <Device className="q-icon" strokeWidth={1.25} aria-hidden />
                </span>
                <span className="tx">
                  <span className="nm q-host-name">
                    <span>{device?.name ?? t("account.thisDevice")}</span>
                  </span>
                  {device?.name ? <span className="st">{t("account.thisDevice")}</span> : null}
                </span>
              </div>
            )}
          </div>
          {peers.length > 0 ? (
            <ul className="q-hm-away">
              {peers.map((node) => (
                <li key={node.id}>
                  <div className="q-hm-row">
                    {button(node, "away")}
                    {local?.includes(node) ? null : node.machine && node.link === "removed" ? (
                      <button
                        type="button"
                        className="q-btn secondary"
                        onClick={() => node.machine && addMachineBack(node.machine.id)}
                      >
                        {t("hosts.addBack")}
                      </button>
                    ) : node.machine &&
                      node.key === null &&
                      (node.link === "reachable" || node.machine.id === connectingId) ? (
                      <button
                        type="button"
                        className="q-btn secondary"
                        aria-label={t("hosts.map.connectTo", { name: node.name })}
                        disabled={busy !== null}
                        onClick={() => node.machine && void activateMachine(node.machine.id)}
                      >
                        <SwapLabel
                          labels={[t("hosts.connect"), t("hosts.connecting")]}
                          on={node.machine.id === connectingId}
                        />
                      </button>
                    ) : null}
                  </div>
                  {inside(node)}
                </li>
              ))}
            </ul>
          ) : (
            <p className="q-hm-alone">{t("hosts.map.alone")}</p>
          )}
          {/* Last, so every face is in place when it measures; drawn under them. */}
          <HostCords
            tree={tree}
            stage={stage}
            faceOf={faceOf}
            hub={model.hub?.id ?? DEVICE}
            cords={cords}
            selected={selected.id}
            busy={(cord) => cord.link === "connecting" || (asking && linkUp(cord.link))}
          />
        </section>

        <HostPanel
          id={panelId}
          node={selected}
          parent={parent}
          facts={factsOf(selected)}
          target={target}
          threads={selected.hostId !== null ? hostThreads(selected, merged.threads, now) : null}
          removable={
            parent === null &&
            selected.link !== "own" &&
            selected.link !== "removed" &&
            selected.link !== "disabled" &&
            selected.machine !== null &&
            (selected.key?.startsWith("machine:") === true || selected.machine.id === activeId)
          }
          colorRow={
            linkUp(selected.link) ? colorRows.find((row) => row.key === selected.key) : undefined
          }
          removing={removing}
          onRemoveAccount={setRemoval}
          onToggle={(enabled) => toggle(selected, enabled)}
          onRename={() =>
            setRenaming({
              key: selected.key,
              machineId: selected.machine?.id ?? null,
              name: selected.name,
            })
          }
        />
      </div>
      <HarnessRunNotice />
      <ConfirmDialog
        open={confirming !== null}
        title={t("hosts.switch.confirmTitle", { name: confirming?.name ?? "" })}
        description={t("hosts.switch.confirmBody")}
        confirmLabel={t("hosts.switch.confirm")}
        onOpenChange={(open) => {
          if (!open) setConfirming(null);
        }}
        onConfirm={() => {
          if (confirming?.machine && confirming.switchHost) {
            void setHostEnabled(confirming.machine.id, confirming.switchHost.id, false);
          }
        }}
      />
      <ConfirmDialog
        open={removal !== null}
        title={t("hosts.confirmRemoveAccount", { name: removal?.name ?? "" })}
        description={t("devices.confirmDescription.removeComputer", { name: removal?.name ?? "" })}
        confirmLabel={t("hosts.removeAccount")}
        onOpenChange={(open) => {
          if (!open) setRemoval(null);
        }}
        onConfirm={() => {
          if (!removal) return;
          setRemoving(true);
          void removeMachineFromAccount(removal).finally(() => setRemoving(false));
        }}
      />
      <HostUpdateConfirm />
      <RenameComputerDialog target={renaming} onClose={() => setRenaming(null)} />
    </div>
  );
}
