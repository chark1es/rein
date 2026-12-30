import { createContext, useContext, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { connectionOf } from "@/features/remote/machineStatus";
import type { ForgeAccount, ForgeRepoRef } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientFor, connectedMachines, getClient, useApp } from "@/lib/store/appStore";
import { LOCAL_MACHINE, type MachineKey } from "@/lib/store/machines";
import { mayNotRead, prMemory } from "../pageMemory";
import type { ForgeApi } from "../store";
import {
  type Access,
  type AccessRead,
  accountChoiceKey,
  type PrAccount,
  resolveAccount,
  useAccountChoices,
} from "./account";
import { chooseRoute, useRouteChoice } from "./choice";
import { computerApi, frontApi } from "./request";

export type { Access };

/** One computer the repository's pull requests could go through. */
export type RouteComputer = {
  key: MachineKey;
  name: string;
  online: boolean;
  /** Its account list: still being read, unreadable, or known. */
  access: "reading" | "failed" | "known";
  /** Its account for this repository's host, when it has one. */
  account: ForgeAccount | undefined;
};

export type PrRoute = {
  /** The computer picked for this repository, or null for the one in front. */
  machine: MachineKey | null;
  front: MachineKey;
  frontName: string;
  /** Requests go to a computer that is not in front. */
  away: boolean;
  /** The name of the computer requests go to. */
  name: string;
  online: boolean;
  /** Its client, for live updates; null while it is not connected. */
  client: ReinClient | null;
  api: () => ForgeApi;
  access: Access;
  /** The account on that computer every request for the repository names. */
  account: PrAccount;
  /** The same on the computer in front, which hands pull requests to agents. */
  frontAccount: PrAccount;
  /** Picks the account on the computer requests go to. */
  chooseAccount: (accountId: string) => void;
  computers: RouteComputer[];
  /** Another computer could be used, or one is picked and can be changed. */
  choosable: boolean;
  /** Computers with an account for this repository, when the one in front has none. */
  offers: RouteComputer[];
  /** Some other connected computer has a forge account at all. */
  elsewhere: boolean;
  /** Another computer's account list is still being read. */
  reading: boolean;
  choose: (machine: MachineKey) => void;
};

const NO_ACCESS: Access = { accounts: [], capabilities: [] };
const NO_ACCOUNT: PrAccount = {
  status: "ready",
  id: null,
  account: undefined,
  candidates: [],
  chosen: false,
};
const SEPARATOR = "\u0000";

/**
 * The forge accounts of the connected computers that are not in front. Only
 * names and capabilities come back; a daemon never sends a token.
 */
function useOtherAccess(keys: string, nonce: number): Record<MachineKey, Access | "failed"> {
  const [read, setRead] = useState<Record<MachineKey, Access | "failed">>(() =>
    Object.fromEntries(
      keys.split(SEPARATOR).flatMap((key) => {
        const client = key === "" ? null : clientFor(key);
        const known = client && prMemory(client).access;
        return known ? [[key, known]] : [];
      }),
    ),
  );
  useEffect(() => {
    void nonce;
    if (keys === "") return;
    let cancelled = false;
    for (const key of keys.split(SEPARATOR)) {
      const settle = (access: Access | "failed") => {
        if (!cancelled) setRead((current) => ({ ...current, [key]: access }));
      };
      const client = clientFor(key);
      const memory = client && prMemory(client);
      const era = memory?.era ?? 0;
      computerApi(key, key)
        .accounts()
        .then(
          (access) => {
            // What another page keeps by now is not this answer's to change.
            if (!cancelled) settle(memory ? memory.keepAccess(access) : access);
          },
          (cause: unknown) => {
            if (memory && mayNotRead(cause)) {
              // As with the computer in front: what its accounts read goes with them.
              if (cancelled) memory.forgetLateAccess(era);
              else memory.forgetAccess();
            }
            settle("failed");
          },
        );
    }
    return () => {
      cancelled = true;
    };
  }, [keys, nonce]);
  return read;
}

/**
 * Which computer a repository's pull requests are read and changed through.
 *
 * The computer in front is used until the person picks another one for the
 * repository. Nothing here picks for them: a computer that has access is only
 * offered, since acting through it means acting as its account.
 */
export function usePrRoute(
  repo: ForgeRepoRef | null,
  /** The accounts of the computer in front; undefined while they are read. */
  frontAccess: AccessRead,
  /** Bumped to read the other computers' accounts again. */
  nonce: number,
): PrRoute {
  const { t } = useTranslation("pullRequests");
  const choice = useRouteChoice(repo);
  const machine = choice?.machine ?? null;
  const front = useApp((state) => state.focus ?? LOCAL_MACHINE);
  const infos = useApp((state) => state.machines);
  const connected = useApp((state) => connectedMachines(state).join(SEPARATOR));
  const live = useApp((state) =>
    connectedMachines(state)
      .filter((key) => connectionOf(state, key)?.status === "online")
      .join(SEPARATOR),
  );
  const client = useApp(() => (machine === null ? getClient() : clientFor(machine)));
  const others = live
    .split(SEPARATOR)
    .filter((key) => key !== "" && key !== front)
    .join(SEPARATOR);
  const read = useOtherAccess(others, nonce);
  const { choices, choose: chooseAccount } = useAccountChoices();
  const accountOn = (key: MachineKey, access: AccessRead): PrAccount =>
    repo ? resolveAccount(access, repo, choices[accountChoiceKey(key, repo)]) : NO_ACCOUNT;

  const picked = choice?.name ?? "";
  const api = useMemo(
    () => (machine === null ? frontApi : () => computerApi(machine, picked)),
    [machine, picked],
  );

  const nameOf = (key: MachineKey) =>
    infos[key]?.name ||
    (key === machine && picked) ||
    (key === LOCAL_MACHINE ? t("route.thisComputer") : key);
  const onlineKeys = live.split(SEPARATOR);
  const keys = connected === "" ? [] : connected.split(SEPARATOR);
  if (machine !== null && !keys.includes(machine)) keys.push(machine);

  const computers = keys
    .map((key): RouteComputer => {
      const access = key === front ? frontAccess : read[key];
      const { account, candidates } = accountOn(key, access);
      return {
        key,
        name: nameOf(key),
        online: onlineKeys.includes(key),
        access: access === undefined ? "reading" : access === "failed" ? "failed" : "known",
        // One whose chosen account is gone can still be used: the page asks.
        account: account ?? candidates[0],
      };
    })
    .sort((left, right) => left.name.localeCompare(right.name));
  const usable = computers.filter((item) => item.key !== front && item.online && item.account);

  const away = machine !== null && machine !== front;
  const online = machine === null || onlineKeys.includes(machine);
  // Nothing reads the accounts of a computer that is away, so a request says
  // that it cannot be reached instead of waiting for them.
  const routed = away ? (read[machine] ?? (online ? undefined : "failed")) : frontAccess;
  const target = away ? machine : front;
  const frontAccount = accountOn(front, frontAccess);
  const account = away ? accountOn(target, routed) : frontAccount;
  return {
    machine,
    front,
    frontName: nameOf(front),
    away,
    name: nameOf(machine ?? front),
    online,
    client,
    api,
    access: routed === undefined || routed === "failed" ? NO_ACCESS : routed,
    account,
    frontAccount,
    chooseAccount: (accountId) => {
      if (!repo) return;
      // What the account before saw is not the next one's to show. The one in use picked
      // again stays, and nothing would read its rows anew.
      if (client && accountId !== account.account?.account_id) prMemory(client).forgetRead();
      chooseAccount(target, repo, accountId);
    },
    computers,
    choosable: repo !== null && (machine !== null || usable.length > 0),
    offers: repo && machine === null && frontAccount.candidates.length === 0 ? usable : [],
    elsewhere:
      machine !== null ||
      Object.entries(read).some(
        ([key, access]) =>
          key !== front &&
          onlineKeys.includes(key) &&
          access !== "failed" &&
          access.accounts.length > 0,
      ),
    reading: computers.some(
      (item) => item.key !== front && item.online && item.access === "reading",
    ),
    choose: (key) => {
      if (!repo) return;
      chooseRoute(repo, key === front ? null : { machine: key, name: nameOf(key) });
    },
  };
}

/** Runs `back` when the computer behind the page can be reached again. */
export function useRouteReturn(online: boolean, back: () => void): void {
  const before = useRef(online);
  const latest = useRef(back);
  useEffect(() => {
    latest.current = back;
  });
  useEffect(() => {
    if (online && !before.current) latest.current();
    before.current = online;
  }, [online]);
}

const PrApiContext = createContext<() => ForgeApi>(frontApi);

/** Gives a pull request's controls the computer its page reads through. */
export const PrApiProvider = PrApiContext.Provider;

/** Opens the page's route; the computer in front outside a routed page. */
export function usePrApi(): () => ForgeApi {
  return useContext(PrApiContext);
}
