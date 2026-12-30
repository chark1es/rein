import { ChevronRightIcon } from "lucide-react";
import { createContext, type ReactNode, useContext, useId, useState } from "react";
import { useTranslation } from "react-i18next";

import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import type { ReinClient } from "@/lib/client/client";
import { machineSeed } from "@/lib/entities";
import { clientFor, getState, type MachineSlice, sliceFor, useApp } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import { perComputer, resetPerComputerStoresForTests } from "./perComputer";

import { type ScopeComputer, useResolvedSettingsScope } from "./scope";
import { SectionOnline } from "./sectionLink";

/** Stands for a computer that has not answered yet. */
function Connecting() {
  const { t } = useTranslation("common");
  return (
    <LoadingState label={t("loading")}>
      <SkeletonFields rows={3} />
    </LoadingState>
  );
}

/**
 * A computer-backed Settings page under the Settings scope (ADR-159). Nothing
 * is drawn for a chosen computer that cannot be reached (the scope bar says
 * so): no control is left that could write somewhere else. A page opened while
 * it was online stays, with what was typed in it, and writes only to that
 * computer (ADR-297).
 */
export function ScopedPage({ children }: { children: ReactNode }) {
  const scope = useResolvedSettingsScope();
  if (scope.scope.kind === "computer" && scope.mounted.length === 0) {
    return scope.unreachable ? null : <Connecting />;
  }
  return <>{children}</>;
}

/** The computer a part of a Settings page reads and writes. */
export type SettingsComputer = {
  computer: ScopeComputer;
  client: ReinClient;
  /** Its connection fields now (version gates, its local host id). */
  slice: () => MachineSlice | undefined;
};

const ComputerContext = createContext<SettingsComputer | null>(null);

/**
 * The computer this part of the page belongs to. Outside Settings' own
 * sections (a test, a dialog opened elsewhere) it is the computer in front.
 */
export function useSettingsComputer(): SettingsComputer | null {
  const own = useContext(ComputerContext);
  const front = useApp((state) => state.focus);
  if (own) return own;
  const frontClient = front === null ? null : clientFor(front);
  if (front === null || !frontClient) return null;
  return {
    computer: { key: front, name: front, seed: front, online: true, front: true },
    client: frontClient,
    slice: () => sliceFor(front),
  };
}

/**
 * A computer's own contents (its harnesses, schedules, secrets, projects),
 * under the scope: grouped by computer under All computers, one foldable
 * section per connected computer headed by its face and name, each reading and writing
 * its own computer; just the chosen computer's otherwise. Each section is
 * its own subtree, so nothing it holds carries to another computer. Once
 * drawn it stays while its computer reconnects (ADR-297): `computer.online`
 * says whether a change can be sent now.
 */
export function EachComputer({
  children,
}: {
  children: (computer: SettingsComputer) => ReactNode;
}) {
  const scope = useResolvedSettingsScope();
  const grouped = scope.scope.kind === "all" && scope.computers.length > 1;
  // The scope re-renders this when a computer connects, drops or reconnects.
  const parts = scope.mounted.flatMap((computer) => {
    const client = clientFor(computer.key);
    return client ? [{ computer, client, slice: () => sliceFor(computer.key, getState()) }] : [];
  });
  // Nothing to draw yet, but a computer in scope is on its way.
  const connecting =
    scope.scope.kind === "all"
      ? scope.computers.some(({ waiting }) => waiting)
      : scope.mounted.length === 0 && scope.unreachable === null;
  if (!grouped) {
    const part = parts[0];
    if (!part) return connecting ? <Connecting /> : null;
    return (
      <ComputerContext.Provider key={part.computer.key} value={part}>
        <SectionOnline.Provider value={part.computer.online}>
          {children(part)}
        </SectionOnline.Provider>
      </ComputerContext.Provider>
    );
  }
  if (parts.length === 0 && connecting) return <Connecting />;
  return (
    <>
      {parts.map((part) => (
        <ComputerSection key={part.computer.key} part={part}>
          {children}
        </ComputerSection>
      ))}
    </>
  );
}

/**
 * One computer's row under All computers: its face and name, folding its
 * contents. The computer in front starts open, the others folded. Contents
 * mount on the first open and stay mounted, so a folded draft survives.
 */
function ComputerSection({
  part,
  children,
}: {
  part: SettingsComputer;
  children: (computer: SettingsComputer) => ReactNode;
}) {
  const id = useId();
  // Until the person folds or opens it, it follows which computer is in front.
  const [chosen, setChosen] = useState<boolean | null>(null);
  const open = chosen ?? part.computer.front;
  const [mounted, setMounted] = useState(open);
  if (open && !mounted) setMounted(true);
  return (
    <section className="q-scope-section" aria-label={part.computer.name}>
      <h3 className="q-scope-section-h">
        <button
          type="button"
          aria-expanded={open}
          aria-controls={id}
          onClick={() => setChosen(!open)}
        >
          <EntityAvatar
            seed={machineSeed(part.computer.seed)}
            kind="machine"
            label={part.computer.name}
            size={18}
          />
          <span className="truncate">{part.computer.name}</span>
          <ChevronRightIcon className="q-icon s14 q-disclosure-chev" aria-hidden />
        </button>
      </h3>
      <div id={id} className="q-scope-section-body" hidden={!open}>
        {mounted || open ? (
          <ComputerContext.Provider value={part}>
            <SectionOnline.Provider value={part.computer.online}>
              {children(part)}
            </SectionOnline.Provider>
          </ComputerContext.Provider>
        ) : null}
      </div>
    </section>
  );
}

/**
 * One instance of a per-computer store for each computer and connection
 * (ADR-159): a store written as a factory over "the client to use" gets an
 * instance per computer, bound to that computer's client; a new connection
 * (switched off and on, reconnected) gets a new, empty one, and the last one
 * sends nothing more (`perComputer`).
 */
const registries = new Map<string, ReturnType<typeof perComputer<unknown>>>();

export function storeForComputer<T>(
  id: string,
  key: MachineKey,
  create: (client: () => ReinClient | null) => T,
): T {
  let registry = registries.get(id);
  if (registry === undefined) {
    registry = perComputer<unknown>((_key, clientOf) => create(clientOf));
    registries.set(id, registry);
  }
  return registry.of(key) as T;
}

/** Forgets every per-computer store instance, between tests. */
export function resetComputerStoresForTests(): void {
  resetPerComputerStoresForTests();
}
