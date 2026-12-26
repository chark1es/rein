import { MessageSquareDashedIcon } from "lucide-react";
import { useEffect, useMemo, useReducer, useState } from "react";
import { useTranslation } from "react-i18next";

import { savedNewThreadDrafts, subscribeSavedDrafts } from "@/features/drafts/saved";
import { CHAT_DRAFT_SLOT } from "@/features/newThread/prefs";
import { useRemote } from "@/features/remote/remoteStore";
import type { MachineSummary } from "@/gen";
import { machineName } from "@/hooks/use-inbox-input";
import { projectAbbreviation, projectName } from "@/lib/grouping";
import { mainHost } from "@/lib/host-switch";
import { type AppState, chatPlaces, openNewThreadOn, sliceFor, useApp } from "@/lib/store/appStore";
import { LOCAL_MACHINE, machineIdOf, scopedHostId } from "@/lib/store/machines";

/** How many drafts show before "Show more", so they never push the threads away. */
const FIRST_DRAFTS = 3;

/** A computer, by its account id when it has one, and its daemon's host id. */
type HostOwner = [computer: string, host: string];

/** The host of every computer the app keeps, one that is offline included once it is known. */
function keptOwners(state: AppState): HostOwner[] {
  return [state.focus, ...Object.keys(state.elsewhere)].flatMap((key): HostOwner[] => {
    const slice = sliceFor(key, state);
    if (!slice?.localHostId) return [];
    // One computer reached two ways is still one.
    const computer = machineIdOf(key) ?? slice.daemonMachineId ?? key ?? LOCAL_MACHINE;
    return [[computer, slice.localHostId]];
  });
}

/**
 * The host id a computer on the account has, online or not. Connect has ids of
 * its own, so it is made from the name as the daemon does (`host_id_for`), and
 * from the computer's own name while it lists no host (`primary_host`).
 */
function accountOwner(machine: MachineSummary): HostOwner {
  const main = mainHost(machine);
  const slug = (name: string) =>
    name
      .replace(/[^A-Za-z0-9]+/g, "_")
      .replace(/^_|_$/g, "")
      .toLowerCase();
  const host =
    main?.kind === "wsl"
      ? `host_wsl_${slug(main.distro ?? main.name)}`
      : `host_${slug(main?.name ?? machine.name)}`;
  return [machine.id, host];
}

/** The hosts more than one computer goes by: the same host name, or WSL distribution. */
function sharedHosts(owners: readonly HostOwner[]): Set<string> {
  const first = new Map<string, string>();
  const shared = new Set<string>();
  for (const [computer, host] of owners) {
    const known = first.get(host);
    if (known === undefined) first.set(host, computer);
    else if (known !== computer) shared.add(host);
  }
  return shared;
}

/**
 * The unfinished new threads on the phone's inbox. A draft is saved per
 * project, and a phone has no start screen that reopens the last one, so
 * without these rows nothing leads back to it after Back or a restart.
 * Only drafts of connected computers are listed: another one cannot open.
 *
 * A draft is saved by host id, which two computers can share. Nothing says
 * which of them it is for, and opening it uploads its files, so it is left out.
 * So are the drafts of a computer reached through the account until the account's
 * list names it: a saved host id is there before the list that shows a namesake.
 */
export function SavedDrafts({ projectNames }: { projectNames: ReadonlyMap<string, string> }) {
  const { t } = useTranslation("sidebar");
  const [changes, changed] = useReducer((count: number) => count + 1, 0);
  const [all, setAll] = useState(false);
  useEffect(() => {
    // One may have changed between the first render and this.
    changed();
    return subscribeSavedDrafts(changed);
  }, []);
  const front = useApp((state) => state.focus) ?? LOCAL_MACHINE;
  const machines = useApp((state) => state.machines);
  // One string, so the answer is stable between store updates.
  const placesKey = useApp((state) => JSON.stringify(chatPlaces(state)));
  const places = useMemo(() => JSON.parse(placesKey) as ReturnType<typeof chatPlaces>, [placesKey]);

  const keptKey = useApp((state) => JSON.stringify(keptOwners(state)));
  const account = useRemote((state) => state.machines);
  const shared = useMemo(
    () => sharedHosts([...(JSON.parse(keptKey) as HostOwner[]), ...account.map(accountOwner)]),
    [keptKey, account],
  );

  // biome-ignore lint/correctness/useExhaustiveDependencies: `changes` says the drafts are others now.
  const rows = useMemo(() => {
    const known = places.filter(({ machine, host }) => {
      const id = machineIdOf(machine);
      return !shared.has(host) && (id === null || account.some((listed) => listed.id === id));
    });
    return savedNewThreadDrafts(new Set(known.map((place) => place.host))).flatMap((draft) => {
      const place = known.find((candidate) => candidate.host === draft.host);
      return place ? [{ ...draft, machine: place.machine }] : [];
    });
  }, [places, shared, account, changes]);
  if (rows.length === 0) return null;
  const shown = all ? rows : rows.slice(0, FIRST_DRAFTS);
  const hidden = rows.length - shown.length;

  return (
    <section className="q-ph-pg" aria-label={t("sections.drafts")}>
      <h2 className="q-ph-shelf m-0">{t("sections.drafts")}</h2>
      <div className="q-rows">
        {shown.map(({ key, host, machine, workspace, title }) => {
          const chat = workspace === CHAT_DRAFT_SLOT;
          const nameHost = machine === front ? host : scopedHostId(machine, host);
          const project = chat
            ? t("chats.title")
            : (projectNames.get(`${nameHost}\u0000${workspace}`) ?? projectName(workspace));
          return (
            <button
              key={key}
              type="button"
              className="q-row"
              onClick={() =>
                openNewThreadOn(chat ? { machine, host } : { machine, host, workspace })
              }
            >
              <span className="q-row-st" aria-hidden>
                {chat ? (
                  <MessageSquareDashedIcon className="q-icon s12" strokeWidth={1.5} />
                ) : (
                  <span className="q-row-proj">{projectAbbreviation(project)}</span>
                )}
              </span>
              <span className="q-row-main">
                <span className="q-row-l1">
                  <span className="q-row-title" dir="auto">
                    {title || t("untitledThread")}
                  </span>
                </span>
                <span className="q-row-l2">
                  <span className="q-row-meta">{project}</span>
                  {places.length > 1 ? (
                    <span className="q-row-meta">
                      {machineName(machine, machines[machine]?.name)}
                    </span>
                  ) : null}
                </span>
              </span>
            </button>
          );
        })}
      </div>
      {hidden > 0 ? (
        <button type="button" className="q-ph-shelf-more" onClick={() => setAll(true)}>
          {t("sections.showMore", { count: hidden })}
        </button>
      ) : null}
    </section>
  );
}
