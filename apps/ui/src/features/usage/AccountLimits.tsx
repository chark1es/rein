import { Fragment } from "react";
import { useTranslation } from "react-i18next";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { Skeleton } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import type {
  AccountLimit,
  AccountLimitDetailCode,
  AccountLimitMachine,
  AccountLimitSource,
  LimitWindow,
} from "@/gen";
import { useNow } from "@/hooks/use-now";
import { harnessLabel, harnessSeed } from "@/lib/entities";
import { absoluteDateTime, absoluteTime } from "@/lib/format";
import { formatList, formatRelativeTime } from "@/lib/i18n";
import { navigate, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

import {
  alsoOnText,
  blockingWindows,
  formatPercent,
  limitTone,
  machineName,
  resetCountdown,
  windowAmountLeft,
  windowName,
  windowRemainingPercent,
} from "./presentation";
import { loadAccountLimits, useUsage } from "./usageStore";

/** Providers named the way their makers write them; anything else keeps its id, capitalised. */
const PROVIDER_NAMES: Record<string, string> = {
  claude: "Claude",
  anthropic: "Anthropic",
  codex: "Codex",
  openai: "OpenAI",
  antigravity: "Antigravity",
  gemini: "Gemini",
  "opencode-go": "OpenCode Go",
  synthetic: "Synthetic",
};

function providerName(provider: string): string {
  const key = provider.toLowerCase();
  // Own keys only: a provider id is daemon data, not a trusted key.
  const known = Object.hasOwn(PROVIDER_NAMES, key) ? PROVIDER_NAMES[key] : undefined;
  if (known) return known;
  return provider ? provider.charAt(0).toUpperCase() + provider.slice(1) : provider;
}

/** Subscriptions sold apart from their harness, named themselves rather than by the harness. */
const OWN_NAME = new Set(["opencode-go"]);

/**
 * A local account is its harness; a proxy credential is its provider. A
 * subscription sold apart from its harness (OpenCode Go) is named itself.
 */
function accountName(source: AccountLimitSource, account: AccountLimit): string {
  if (source.kind === "local" && account.harness && !OWN_NAME.has(account.provider)) {
    return harnessLabel(account.harness);
  }
  return providerName(account.provider);
}

/** Sections are per machine and source; the same source id recurs on every machine. */
function sourceKey(source: AccountLimitSource): string {
  return `${source.machine?.id ?? ""}:${source.kind}:${source.id}`;
}

function openProxySettings(): void {
  navigate({ kind: "placeholder", surface: "settings", path: "/settings/providers" });
}

/** "Checked 2 minutes ago" for the page's context line, ticking with the page. */
export function AccountLimitsChecked() {
  const { t } = useTranslation("usage");
  const checkedAt = useUsage((state) => state.accountLimits?.checked_at ?? null);
  const now = useNow(30_000);
  if (!checkedAt) return null;
  return (
    <>
      <Tip label={absoluteDateTime(checkedAt)} type="description">
        <span>{t("accountLimits.checked", { when: formatRelativeTime(checkedAt, now) })}</span>
      </Tip>
      <AccountLimitsRemoteNote />
    </>
  );
}

/** Whether a report still carries any other machine's reading, as a section or folded into one. */
export function showsOtherMachines(sources: AccountLimitSource[]): boolean {
  return sources.some(
    (source) =>
      (source.machine && !source.machine.local) ||
      source.accounts.some((account) => account.machines.some((machine) => !machine.local)),
  );
}

/**
 * One quiet line when other machines' accounts are missing: signed out of
 * Connect, Connect unreachable, or a Connect too old to share them; or when
 * Connect did not store this machine's own, so the others may miss it.
 * Nothing while every machine is in.
 *
 * Unreachable and unsupported are only reported by a daemon signed in to
 * Connect, so they always show. Signed out shows only when the user has other
 * machines: more than one Connect machine or more than one host here.
 */
export function AccountLimitsRemoteNote({ phone = false }: { phone?: boolean }) {
  const { t } = useTranslation("usage");
  const remote = useUsage((state) => state.accountLimits?.remote_state ?? null);
  // While Connect cannot be reached the daemon keeps showing the other
  // machines it last read, marked stale; the line says which it is.
  const showsOthers = useUsage((state) => showsOtherMachines(state.accountLimits?.sources ?? []));
  const otherMachines = useApp(
    (state) =>
      Object.keys(state.hostSwitches ?? {}).length > 1 || Object.keys(state.hosts ?? {}).length > 1,
  );
  const shareFailed = useUsage((state) => state.accountLimits?.share_failed ?? false);
  if (!remote || (remote === "ok" && !shareFailed)) return null;
  if (remote === "signed_out" && !otherMachines) return null;
  const text =
    remote === "ok"
      ? t("accountLimits.remote.shareFailed")
      : remote === "unreachable" && showsOthers
        ? t("accountLimits.remote.unreachableStale")
        : t(`accountLimits.remote.${remote}`);
  if (phone) return <p className="q-faint q-acct-remote">{text}</p>;
  return (
    <>
      <span className="q-sep">·</span>
      <span>{text}</span>
    </>
  );
}

/** How much is left on every account a harness here uses, one section per source. */
export function AccountLimits({ phone = false }: { phone?: boolean }) {
  const { t } = useTranslation(["usage", "common", "shell"]);
  const report = useUsage((state) => state.accountLimits);
  const loading = useUsage((state) => state.accountLimitsLoading);
  const error = useUsage((state) => state.accountLimitsError);
  const unsupported = useUsage((state) => state.accountLimitsUnsupported);
  const now = useNow(30_000);

  if (unsupported) {
    const body = (
      <div className="q-empty" style={{ padding: phone ? "20px 16px" : "28px 0" }}>
        <h3>{t("shell:errors.accountLimitsUnsupported.message")}</h3>
        <p>{t("shell:errors.accountLimitsUnsupported.hint")}</p>
      </div>
    );
    return phone ? <div className="q-ph-group">{body}</div> : <div className="q-sec">{body}</div>;
  }

  if (!report) {
    if (error && !loading) {
      const body = (
        <div className="q-empty" style={{ padding: phone ? "20px 16px" : "28px 0" }}>
          <p className="m-0">{error.message}</p>
          <p className="q-faint m-0">{error.hint ?? t("accountLimits.errorHint")}</p>
          {/* The daemon may have finished the timed-out read meanwhile: ask
              for its cached answer rather than starting another slow read. */}
          <button
            type="button"
            className="q-btn secondary"
            onClick={() => void loadAccountLimits(false)}
          >
            {t("common:tryAgain")}
          </button>
        </div>
      );
      return phone ? <div className="q-ph-group">{body}</div> : <div className="q-sec">{body}</div>;
    }
    return <AccountLimitsSkeleton phone={phone} />;
  }

  if (report.sources.length === 0) {
    const body = (
      <div className="q-empty" style={{ padding: phone ? "20px 16px" : "28px 0" }}>
        <h3>{t("accountLimits.empty.title")}</h3>
        <p>{t("accountLimits.empty.body")}</p>
      </div>
    );
    return phone ? <div className="q-ph-group">{body}</div> : <div className="q-sec">{body}</div>;
  }

  return (
    <>
      {report.sources.map((source) => (
        <Source key={sourceKey(source)} source={source} now={now} phone={phone} />
      ))}
    </>
  );
}

const LOCAL_MACHINE: AccountLimitMachine = { id: "", label: "", local: true, observed_at: "" };

/**
 * What a section is called: "This machine" and other machines by name for
 * their own CLIs, a proxy profile by its name.
 */
function sourceHeading(source: AccountLimitSource): string {
  if (source.kind === "proxy") return source.label || source.id;
  return machineName(source.machine ?? LOCAL_MACHINE, true);
}

function SourceAside({ source, now }: { source: AccountLimitSource; now: number }) {
  const { t } = useTranslation("usage");
  const harnesses =
    source.harnesses.length > 0
      ? formatList(source.harnesses.map(harnessLabel), "conjunction", "narrow")
      : t("accountLimits.noHarness");
  const parts: Array<{ key: string; node: React.ReactNode }> = [];
  // A stale section is shown as of its read, whether another machine's or
  // this machine's proxy folded from another machine's old snapshot.
  if (source.stale) {
    // The section's own read time: a folded hub's is the reading machine's.
    const seen = source.checked_at;
    parts.push({
      key: "stale",
      node: (
        <Tip
          label={t("accountLimits.staleHint", { time: absoluteDateTime(seen) })}
          type="description"
        >
          <span>{t("accountLimits.observed", { when: formatRelativeTime(seen, now) })}</span>
        </Tip>
      ),
    });
  }
  // A proxy profile read by another machine says whose it is.
  if (source.kind === "proxy" && source.machine && !source.machine.local) {
    parts.push({ key: "machine", node: machineName(source.machine, true) });
  }
  if (source.kind === "proxy") parts.push({ key: "proxy", node: "CLIProxyAPI" });
  parts.push({ key: "harnesses", node: harnesses });
  return (
    <>
      {parts.map((part, index) => (
        <Fragment key={part.key}>
          {index > 0 ? <span className="q-sep">·</span> : null}
          {part.node}
        </Fragment>
      ))}
    </>
  );
}

function Source({
  source,
  now,
  phone,
}: {
  source: AccountLimitSource;
  now: number;
  phone: boolean;
}) {
  const { t } = useTranslation("usage");
  const heading = sourceHeading(source);
  const headingId = `q-acct-src-${sourceKey(source).replace(/[^\w-]/g, "-")}`;

  const body =
    source.state !== "ok" ? (
      <SourceUnavailable source={source} phone={phone} />
    ) : source.accounts.length === 0 ? (
      <p className={cn("q-faint q-acct-src-note", phone && "phone")}>
        {t("accountLimits.noAccounts")}
      </p>
    ) : (
      <div className={cn("q-acct-list", !phone && "q-list")}>
        {source.accounts.map((account) => (
          <Account key={account.id} source={source} account={account} now={now} />
        ))}
      </div>
    );

  if (phone) {
    return (
      <section aria-labelledby={headingId}>
        <div className="q-ph-gh q-acct-gh">
          <h2 id={headingId}>{heading}</h2>
          <span className="aside">
            <SourceAside source={source} now={now} />
          </span>
        </div>
        <div className="q-ph-group">{body}</div>
      </section>
    );
  }

  return (
    <section className="q-sec" aria-labelledby={headingId}>
      <div className="q-sec-h">
        <h2 id={headingId}>{heading}</h2>
        <span className="aside">
          <SourceAside source={source} now={now} />
        </span>
      </div>
      {body}
    </section>
  );
}

function SourceUnavailable({ source, phone }: { source: AccountLimitSource; phone: boolean }) {
  const { t } = useTranslation("usage");
  const keyProblem =
    source.state === "management_key_missing" || source.state === "management_key_rejected";
  const reason = t(
    `accountLimits.sourceState.${source.state as Exclude<typeof source.state, "ok">}`,
  );
  return (
    <p className={cn("q-faint q-acct-src-note", phone && "phone")}>
      {source.detail ? (
        <Tip label={source.detail} type="description">
          <span>{reason}</span>
        </Tip>
      ) : (
        reason
      )}
      {keyProblem ? (
        <>
          {" "}
          <button type="button" className="q-link" onClick={openProxySettings}>
            {t("accountLimits.openProxySettings")}
          </button>
        </>
      ) : null}
    </p>
  );
}

function AccountMark({ account, name }: { account: AccountLimit; name: string }) {
  const host = useApp((state) => state.localHostId) ?? "rein";
  if (account.harness) {
    return (
      <EntityAvatar
        seed={harnessSeed(host, account.harness)}
        kind="harness"
        label={name}
        size={16}
      />
    );
  }
  return (
    <span className="q-acct-mono" aria-hidden>
      {name.charAt(0)}
    </span>
  );
}

function Account({
  source,
  account,
  now,
}: {
  source: AccountLimitSource;
  account: AccountLimit;
  now: number;
}) {
  const name = accountName(source, account);
  const raw = account.label ?? (source.kind === "proxy" ? account.id : null);
  // OpenCode Go has no email; its label is its name.
  const label = raw === name ? null : raw;
  const disabled = account.state === "disabled";

  return (
    <div className={cn("q-acct", disabled && "off")}>
      <div className="q-acct-h">
        <AccountMark account={account} name={name} />
        <span className="who">
          <span className="name">{name}</span>
          {label ? (
            <span className="label" title={label}>
              {label}
            </span>
          ) : null}
          {account.plan ? <span className="plan">{account.plan}</span> : null}
        </span>
        <AccountMeta
          account={account}
          sourceStale={source.stale}
          sourceAt={source.checked_at}
          now={now}
        />
      </div>
      {account.windows.length > 0 && !disabled ? (
        <div className="q-lw-list">
          {account.windows.map((window) => (
            <WindowRow
              key={window.id}
              window={window}
              provider={account.provider}
              blockedBy={blockingWindows(window, account.windows, account.provider)}
              now={now}
            />
          ))}
        </div>
      ) : (
        <AccountNote account={account} name={name} />
      )}
    </div>
  );
}

/**
 * Where else the same account was found, in the line's faint text; the Tip
 * lists every machine it was read on and when.
 */
function AlsoOn({ account, now }: { account: AccountLimit; now: number }) {
  const { t } = useTranslation("usage");
  const text = alsoOnText(account);
  if (!text) return null;
  const body = <span>{text}</span>;
  if (account.machines.length === 0) return body;
  return (
    <Tip
      type="description"
      label={
        <span className="q-acct-seen">
          {account.machines.map((machine) => (
            <span key={`${machine.local}:${machine.id}`}>
              {t("accountLimits.readOn", {
                machine: machineName(machine, true),
                when: formatRelativeTime(machine.observed_at, now),
              })}
            </span>
          ))}
        </span>
      }
    >
      {body}
    </Tip>
  );
}

/**
 * The facts beside the account's name: where else it was found, then what
 * changes what it can do now (cooling, disabled, observed, credits).
 */
function AccountMeta({
  account,
  sourceStale,
  sourceAt,
  now,
}: {
  account: AccountLimit;
  sourceStale: boolean;
  sourceAt: string;
  now: number;
}) {
  const { t } = useTranslation("usage");
  const staleAt = rowStaleAt(account, sourceStale, sourceAt);
  const cooling =
    account.cooling_until && Date.parse(account.cooling_until) > now ? account.cooling_until : null;
  const observedAt = account.windows
    .filter((window) => window.observed && window.observed_at)
    .map((window) => window.observed_at as string)
    .sort()[0];
  const items: React.ReactNode[] = [];
  if (account.also_in.length > 0) items.push(<AlsoOn key="also" account={account} now={now} />);
  if (cooling) {
    items.push(
      <Tip
        key="cooling"
        type="description"
        label={t("accountLimits.resetsIn", { countdown: resetCountdown(cooling, now) ?? "" })}
      >
        <span className="q-warn">
          {t("accountLimits.coolingUntil", { time: absoluteTime(cooling) })}
        </span>
      </Tip>,
    );
  }
  if (account.state === "disabled") {
    items.push(<span key="disabled">{t("accountLimits.disabled")}</span>);
  }
  if (staleAt && account.state !== "disabled") {
    const time = absoluteDateTime(staleAt);
    // This machine's own last good read standing in for one that just
    // failed: say so, and why, rather than blame a machine that did not
    // share.
    const label = isLocalStandIn(account) ? (
      <span className="q-acct-seen">
        <span>{t("accountLimits.standInHint", { time })}</span>
        {account.detail ? <span>{account.detail}</span> : null}
      </span>
    ) : (
      t("accountLimits.staleHint", { time })
    );
    items.push(
      <Tip key="stale" type="description" label={label}>
        <span>{t("accountLimits.observed", { when: formatRelativeTime(staleAt, now) })}</span>
      </Tip>,
    );
  } else if (observedAt && account.state !== "disabled") {
    items.push(
      <Tip key="observed" type="description" label={t("accountLimits.observedHint")}>
        <span>{t("accountLimits.observed", { when: formatRelativeTime(observedAt, now) })}</span>
      </Tip>,
    );
  }
  if (account.reset_credits && account.state !== "disabled") {
    items.push(
      <span key="credits">
        {t("accountLimits.resetCredits", { count: account.reset_credits })}
      </span>,
    );
  }
  if (items.length === 0) return null;
  return <span className="meta">{items}</span>;
}

/**
 * Whether a stale row is this machine's own last good read standing in for
 * a read that just failed (another machine's old snapshot is stale for a
 * different reason).
 */
export function isLocalStandIn(account: AccountLimit): boolean {
  return account.stale && account.state === "ok" && account.read_on?.local === true;
}

/** Readings this far apart are dated separately. */
const SAME_MOMENT_MS = 60_000;

/**
 * When a row's reading is old and the section's date does not already say
 * so: a reading folded in from another machine's old snapshot is dated by
 * that reading, unless the section is stale and dated (within a minute) to
 * the same moment. A section put together from readings of different ages
 * dates each row that differs.
 */
export function rowStaleAt(
  account: AccountLimit,
  sourceStale: boolean,
  sourceAt: string,
): string | null {
  const readAt = account.read_on?.observed_at ?? null;
  if (!account.stale || !readAt) return null;
  if (!sourceStale) return readAt;
  const row = Date.parse(readAt);
  const section = Date.parse(sourceAt);
  if (!Number.isFinite(row) || !Number.isFinite(section)) return readAt;
  return Math.abs(row - section) > SAME_MOMENT_MS ? readAt : null;
}

/** The words for each detail code this client knows. */
const DETAIL_TEXT = {
  sign_in_expired: "accountLimits.signInExpired",
  cli_too_old: "accountLimits.cliTooOld",
  key_rejected: "accountLimits.keyRejected",
  too_many_accounts: "accountLimits.tooManyAccounts",
} as const satisfies Record<Exclude<AccountLimitDetailCode, "unknown">, string>;

/** One faint line for an account with nothing to measure. */
function AccountNote({ account, name }: { account: AccountLimit; name: string }) {
  const { t } = useTranslation("usage");
  if (account.state === "disabled") return null;
  const code = account.detail_code;
  const coded = code && code !== "unknown" ? DETAIL_TEXT[code] : undefined;
  const text = coded
    ? t(coded, { harness: name })
    : account.state === "ok"
      ? t("accountLimits.noWindows")
      : t(`accountLimits.accountState.${account.state}`);
  return (
    <p className="q-acct-note">
      {account.state === "error" && account.detail ? (
        <Tip label={account.detail} type="description">
          <span>{text}</span>
        </Tip>
      ) : (
        text
      )}
    </p>
  );
}

function WindowRow({
  window,
  provider,
  blockedBy,
  now,
}: {
  window: LimitWindow;
  provider: string;
  /** Used-up account-wide windows that leave this one nothing to spend. */
  blockedBy: LimitWindow[];
  now: number;
}) {
  const { t } = useTranslation("usage");
  const name = windowName(window, provider);
  // A blocked window has nothing usable left whatever its own meter says, and
  // opens again only once the limit holding it resets (the later of the two).
  const blocked = blockedBy.length > 0;
  const remaining = blocked ? 0 : windowRemainingPercent(window);
  const tone = limitTone(remaining);
  const amount = blocked ? null : windowAmountLeft(window);
  const left =
    amount ??
    (remaining === null
      ? "—"
      : t("accountLimits.percentLeft", { percent: formatPercent(remaining) }));
  // A blocker with no reset time leaves the window's reopening unknown.
  const resetsAt = blockedBy.some((blocker) => !blocker.resets_at)
    ? null
    : blockedBy.reduce(
        (latest: string | null, blocker) => laterReset(latest, blocker.resets_at),
        window.resets_at,
      );
  const countdown = resetCountdown(resetsAt, now);
  const reset = resetsAt
    ? countdown
      ? t("accountLimits.resetsIn", { countdown })
      : t("accountLimits.resetsNow")
    : null;
  const blockedNote = blocked
    ? t("accountLimits.blockedBy", {
        window: formatList(blockedBy.map((blocker) => windowName(blocker, provider))),
      })
    : null;
  const summary = [
    countdown
      ? t("accountLimits.meterResets", { window: name, left, countdown })
      : t("accountLimits.meter", { window: name, left }),
    blockedNote,
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <div className="q-lw">
      <span className="q-lw-n" title={name}>
        {name}
      </span>
      {remaining === null ? (
        <span className="q-lw-none" aria-hidden />
      ) : (
        <div className={cn("q-meter", tone)} role="img" aria-label={summary}>
          <i style={{ width: `${remaining}%` }} />
        </div>
      )}
      {blockedNote ? (
        <Tip label={blockedNote} type="description">
          <span className={cn("q-lw-v", tone && `q-${tone}`)}>{left}</span>
        </Tip>
      ) : (
        <span className={cn("q-lw-v", tone && `q-${tone}`)}>{left}</span>
      )}
      {reset && resetsAt ? (
        <Tip label={absoluteDateTime(resetsAt)} type="description">
          <span className="q-lw-r">{reset}</span>
        </Tip>
      ) : (
        <span className="q-lw-r" />
      )}
    </div>
  );
}

/** The later of two reset times; a missing one leaves the other. */
function laterReset(own: string | null, other: string | null): string | null {
  if (!own) return other;
  if (!other) return own;
  return Date.parse(other) > Date.parse(own) ? other : own;
}

function AccountLimitsSkeleton({ phone }: { phone: boolean }) {
  const accounts = ["a", "b"].map((key) => (
    <div className="q-acct" key={key}>
      <div className="q-acct-h">
        <Skeleton className="size-4 rounded-full" />
        <Skeleton className="h-2.5 w-45 rounded-sm" />
      </div>
      <div className="q-lw-list">
        {["1", "2"].map((row) => (
          <div className="q-lw" key={row}>
            <Skeleton className="q-lw-n h-2 w-16 rounded-sm" />
            <Skeleton className="h-1.5 rounded-sm" />
          </div>
        ))}
      </div>
    </div>
  ));
  return phone ? (
    <div className="q-ph-group q-acct-list q-skel-wait" aria-hidden>
      {accounts}
    </div>
  ) : (
    <div className="q-sec q-skel-wait" aria-hidden>
      <Skeleton className="mb-3 h-3 w-30 rounded-sm" />
      <div className="q-list q-acct-list">{accounts}</div>
    </div>
  );
}
