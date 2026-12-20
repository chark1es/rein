//! One list of accounts from this machine's sources and every other
//! machine's snapshot (ADR-065).
//!
//! The same account is often seen more than once: two machines signed in to
//! one Codex account, or a Claude account signed in locally that a proxy
//! also holds. The merge lists it once:
//!
//! 1. Sources are ordered this machine first, then each other machine in
//!    connect's order; within a machine, as its report ordered them.
//! 2. Proxy profiles with the same `hub` (one remote endpoint) are one
//!    proxy: the first keeps its place, the others' accounts fold into it
//!    by credential id, and the source's harnesses are joined. When the
//!    first read no account itself, the one that did speaks for the source,
//!    its staleness included. Loopback
//!    profiles have no hub and are never folded. Which account a credential
//!    holds, and whether it is still there, disabled or cooling down, is the
//!    hub's latest confirmed listing's word (the newest source of that hub
//!    that listed its credentials): a credential that listing no longer has
//!    is dropped (unless the listing may be incomplete), one it lists as
//!    disabled is shown disabled, and its cooldown is that listing's. Only
//!    an enabled credential's quota may come from an older reading, and only
//!    from one of the account the listing names: an older reading of another
//!    account is replaced by the listing's own.
//! 3. Accounts with the same identity fold into the first one in that order.
//!    An identity that is another reading's alias (the email of an
//!    Antigravity account named by its Google account) stands for that
//!    reading's identity when exactly one reading claims it. A Codex identity
//!    without a workspace takes the workspace of the only other reading of
//!    that email that names one; with several workspaces known it is not
//!    merged. Two accounts in one source are never folded, and an account
//!    without an identity is never merged.
//! 4. A folded account keeps the best reading: an `ok` one over a failed
//!    one, then the freshest. A reading of passive windows only is as fresh
//!    as its observation, not as the fetch that returned it. The account
//!    keeps the most precise identity any of its readings knew, whichever
//!    reading wins, the weaker forms (an email key beside its Google
//!    account, a bare email beside its workspace) kept as aliases. Two
//!    readings of one hub credential with *peer* identities (two Google
//!    accounts, two workspaces) mean the credential was signed in to another
//!    account: the better reading is the account now and replaces the other
//!    whole; the other is neither shown nor aliased. `read_on` names the machine and moment of the reading
//!    shown and `stale` whether it came from an old snapshot; `machines`
//!    lists every machine it was seen on (this machine first) and `also_in`
//!    every other source.
//! 5. A source left with no accounts by the folding is dropped; one that had
//!    none to begin with (an unreachable proxy) stays.

use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use rein_harness::account_limits::identity::WORKSPACE_SEPARATOR;
use rein_protocol::{
    AccountLimit, AccountLimitMachine, AccountLimitSighting, AccountLimitSource,
    AccountLimitSourceState, AccountLimitState, AccountLimitsMachineSnapshot,
    AccountLimitsRemoteState, AccountLimitsReport,
};

/// This daemon's machine as connect names it; both empty when signed out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThisMachine {
    /// Connect's machine id.
    pub id: String,
    /// Connect's machine name.
    pub label: String,
}

/// One source in display order and the machine it came from.
struct Entry {
    source: AccountLimitSource,
    machine: AccountLimitMachine,
    /// Whether it had accounts before any folding.
    had_accounts: bool,
    removed: bool,
}

/// Merges this machine's `local` report with other machines' snapshots.
pub fn merge(
    local: &AccountLimitsReport,
    this: &ThisMachine,
    remotes: &[AccountLimitsMachineSnapshot],
    remote_state: Option<AccountLimitsRemoteState>,
) -> AccountLimitsReport {
    let mut entries: Vec<Entry> = Vec::new();
    for source in &local.sources {
        let machine = AccountLimitMachine {
            id: this.id.clone(),
            label: this.label.clone(),
            local: true,
            observed_at: source.checked_at,
        };
        let mut source = source.clone();
        source.machine = None;
        entries.push(entry(source, machine, false));
    }
    for remote in remotes {
        if !this.id.is_empty() && remote.machine_id == this.id {
            continue;
        }
        for source in &remote.report.sources {
            let machine = AccountLimitMachine {
                id: remote.machine_id.clone(),
                label: remote.machine_name.clone(),
                local: false,
                observed_at: source.checked_at,
            };
            let mut source = source.clone();
            source.machine = Some(machine.clone());
            entries.push(entry(source, machine, remote.stale));
        }
    }
    fold_hubs(&mut entries);
    fold_accounts(&mut entries);
    AccountLimitsReport {
        sources: entries
            .into_iter()
            .filter(|entry| {
                !entry.removed && (!entry.had_accounts || !entry.source.accounts.is_empty())
            })
            .map(|entry| entry.source)
            .collect(),
        checked_at: local.checked_at,
        remote_state,
        share_failed: false,
        config_revision: local.config_revision,
    }
}

fn entry(mut source: AccountLimitSource, machine: AccountLimitMachine, stale: bool) -> Entry {
    source.stale = stale;
    for account in &mut source.accounts {
        restore_stand_in(account);
        // A snapshot never carries another machine's merge.
        account.also_in.clear();
        account.machines = vec![AccountLimitMachine {
            observed_at: account.checked_at,
            ..machine.clone()
        }];
        account.read_on = Some(AccountLimitMachine {
            observed_at: reading_time(account).unwrap_or(account.checked_at),
            ..machine.clone()
        });
        // A local account may already be a last good read standing in for a
        // failed one (stale on its own).
        account.stale |= stale;
    }
    Entry {
        had_accounts: !source.accounts.is_empty(),
        source,
        machine,
        removed: false,
    }
}

/// Puts back a shared stand-in: another machine's last good read that
/// stands in for its failed one travels as an error row with its bars in
/// `last_good_windows` (so an older reader shows the failure). Read here, it
/// is that machine's last good reading again, marked stale, and still names
/// the failure in `detail`.
fn restore_stand_in(account: &mut AccountLimit) {
    if account.last_good_windows.is_empty() {
        return;
    }
    if account.state == AccountLimitState::Error && account.windows.is_empty() {
        account.windows = std::mem::take(&mut account.last_good_windows);
        account.state = AccountLimitState::Ok;
        account.stale = true;
    } else {
        account.last_good_windows.clear();
    }
}

/// A hub's latest confirmed listing: when it was made and what it listed.
struct Listing {
    at: DateTime<Utc>,
    /// Each listed credential's reading, by credential id.
    accounts: HashMap<String, AccountLimit>,
    /// Whether it may be missing credentials the hub has (a snapshot cut to
    /// connect's caps).
    partial: bool,
}

/// Each hub's latest confirmed listing: the newest source of that hub
/// whose listing succeeded (the first one on a tie).
fn latest_listings(entries: &[Entry]) -> HashMap<String, Listing> {
    let mut latest: HashMap<String, Listing> = HashMap::new();
    for entry in entries {
        let source = &entry.source;
        let Some(hub) = &source.hub else { continue };
        if source.state != AccountLimitSourceState::Ok {
            continue;
        }
        if latest
            .get(hub)
            .is_some_and(|seen| seen.at >= source.checked_at)
        {
            continue;
        }
        latest.insert(
            hub.clone(),
            Listing {
                at: source.checked_at,
                accounts: source
                    .accounts
                    .iter()
                    .map(|account| (account.id.clone(), account.clone()))
                    .collect(),
                // A snapshot cut to connect's caps says so; one from an
                // older daemon at the account cap may have been cut too.
                partial: source.partial
                    || source.accounts.len() >= rein_protocol::ACCOUNT_LIMITS_MAX_ACCOUNTS,
            },
        );
    }
    latest
}

/// Step 2: one source per remote proxy endpoint.
fn fold_hubs(entries: &mut [Entry]) {
    let latest = latest_listings(entries);
    for entry in entries.iter_mut() {
        let Some(listing) = entry.source.hub.as_ref().and_then(|hub| latest.get(hub)) else {
            continue;
        };
        if listing.at <= entry.source.checked_at {
            continue;
        }
        // The latest listing says which account each credential holds: an
        // older reading of another account (the credential was signed in
        // again since) is that listing's reading instead, so its quota is
        // never shown under the account the credential holds now.
        for account in &mut entry.source.accounts {
            if let Some(listed) = listing.accounts.get(&account.id)
                && !known_same_account(account, listed)
            {
                account.clone_from(listed);
            }
        }
        // A credential an older listing had and the latest no longer has was
        // removed from the hub, unless the latest may be missing some.
        if listing.partial {
            continue;
        }
        entry
            .source
            .accounts
            .retain(|account| listing.accounts.contains_key(&account.id));
        if listing.accounts.is_empty() {
            // The hub has no credentials now: the source stays, empty.
            entry.had_accounts = false;
        }
    }
    let mut first: HashMap<String, usize> = HashMap::new();
    for index in 0..entries.len() {
        let Some(hub) = entries[index].source.hub.clone() else {
            continue;
        };
        let Some(&kept) = first.get(&hub) else {
            first.insert(hub, index);
            continue;
        };
        let duplicate = std::mem::take(&mut entries[index].source);
        entries[index].removed = true;
        let target = &mut entries[kept];
        // Whether the kept source read any account itself.
        let readable = target.source.state == AccountLimitSourceState::Ok
            && target.source.accounts.iter().any(|account| {
                matches!(
                    account.state,
                    AccountLimitState::Ok | AccountLimitState::NoPlanLimits
                )
            });
        target.had_accounts |= !duplicate.accounts.is_empty();
        let source = &mut target.source;
        for harness in duplicate.harnesses {
            if !source.harnesses.contains(&harness) {
                source.harnesses.push(harness);
            }
        }
        // The machine that could read the proxy speaks for it, staleness
        // and all: a source whose only readings came from an old snapshot
        // is as old as that snapshot.
        if !readable && duplicate.state == AccountLimitSourceState::Ok {
            source.state = duplicate.state;
            source.detail = duplicate.detail;
            source.checked_at = duplicate.checked_at;
            source.stale = duplicate.stale;
        } else {
            source.stale &= duplicate.stale;
        }
        for account in duplicate.accounts {
            match source
                .accounts
                .iter_mut()
                .find(|seen| seen.id == account.id)
            {
                Some(seen) => absorb(seen, account),
                None => source.accounts.push(account),
            }
        }
    }
    for &kept in first.values() {
        let source = &mut entries[kept].source;
        let Some(listing) = source.hub.as_ref().and_then(|hub| latest.get(hub)) else {
            continue;
        };
        for account in &mut source.accounts {
            if let Some(listed) = listing.accounts.get(&account.id) {
                follow_listing(account, listed);
            }
        }
    }
}

/// Gives a folded hub credential what its latest listing says about it:
/// its cooldown and, when it is disabled, the disabled reading itself (an
/// older usable reading's allowance is not what the hub will use).
fn follow_listing(account: &mut AccountLimit, listed: &AccountLimit) {
    account.cooling_until = listed.cooling_until;
    if listed.state == AccountLimitState::Disabled && account.state != AccountLimitState::Disabled {
        account.state = AccountLimitState::Disabled;
        if listed.label.is_some() {
            account.label.clone_from(&listed.label);
        }
        account.detail.clone_from(&listed.detail);
        account.detail_code = listed.detail_code;
        account.windows.clone_from(&listed.windows);
        account.reset_credits = listed.reset_credits;
        account.checked_at = listed.checked_at;
        account.read_on.clone_from(&listed.read_on);
        account.stale = listed.stale;
    }
}

/// Step 3: one entry per account identity.
fn fold_accounts(entries: &mut [Entry]) {
    let resolve = workspace_resolver(entries);
    let mut first: HashMap<String, (usize, usize)> = HashMap::new();
    for source_index in 0..entries.len() {
        if entries[source_index].removed {
            continue;
        }
        let mut account_index = 0;
        while account_index < entries[source_index].source.accounts.len() {
            let identity = entries[source_index].source.accounts[account_index]
                .identity
                .as_deref()
                .and_then(&resolve);
            let Some(key) = identity else {
                account_index += 1;
                continue;
            };
            match first.get(&key) {
                Some(&(kept_source, kept_account)) if kept_source != source_index => {
                    let account = entries[source_index].source.accounts.remove(account_index);
                    let sighting = sighting(&entries[source_index]);
                    let kept = &mut entries[kept_source].source.accounts[kept_account];
                    let mut sightings = vec![sighting];
                    sightings.extend(account.also_in.iter().cloned());
                    absorb(kept, account);
                    for sighting in sightings {
                        if !kept.also_in.contains(&sighting) {
                            kept.also_in.push(sighting);
                        }
                    }
                    // The resolved key is the stronger name (a workspace, a
                    // Google account): the listed entry carries it.
                    if kept.identity.as_deref() != Some(key.as_str()) {
                        let weaker = kept.identity.replace(key);
                        add_alias(kept, weaker);
                    }
                }
                Some(_) => account_index += 1,
                None => {
                    first.insert(key, (source_index, account_index));
                    account_index += 1;
                }
            }
        }
    }
}

/// The merge key of each identity: an alias claimed by exactly one other
/// identity stands for it; a Codex email without a workspace takes the one
/// workspace seen for it, or is not merged when several are.
fn workspace_resolver(entries: &[Entry]) -> impl Fn(&str) -> Option<String> + use<> {
    let mut workspaces: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut claimed: HashMap<String, BTreeSet<String>> = HashMap::new();
    for entry in entries.iter().filter(|entry| !entry.removed) {
        for account in &entry.source.accounts {
            let Some(identity) = account.identity.as_deref() else {
                continue;
            };
            if let Some((base, workspace)) = identity.split_once(WORKSPACE_SEPARATOR) {
                workspaces
                    .entry(base.to_owned())
                    .or_default()
                    .insert(workspace.to_owned());
            }
            for alias in &account.aliases {
                if alias != identity {
                    claimed
                        .entry(alias.clone())
                        .or_default()
                        .insert(identity.to_owned());
                }
            }
        }
    }
    move |identity: &str| {
        // Conservative: an alias two identities claim names neither.
        let identity = match claimed.get(identity) {
            Some(owners) if owners.len() == 1 => {
                owners.iter().next().map_or(identity, String::as_str)
            }
            _ => identity,
        };
        if identity.contains(WORKSPACE_SEPARATOR) {
            return Some(identity.to_owned());
        }
        match workspaces.get(identity) {
            None => Some(identity.to_owned()),
            Some(known) if known.len() == 1 => known
                .iter()
                .next()
                .map(|workspace| format!("{identity}{WORKSPACE_SEPARATOR}{workspace}")),
            Some(_) => None,
        }
    }
}

/// Where an account was also found.
fn sighting(entry: &Entry) -> AccountLimitSighting {
    AccountLimitSighting {
        source_id: entry.source.id.clone(),
        kind: entry.source.kind,
        label: entry.source.label.clone(),
        machine: entry.machine.clone(),
    }
}

/// Adds `alias` to what `account` is also known by, unless it is its
/// identity or already there.
fn add_alias(account: &mut AccountLimit, alias: Option<String>) {
    if let Some(alias) = alias
        && account.identity.as_deref() != Some(alias.as_str())
        && !account.aliases.contains(&alias)
    {
        account.aliases.push(alias);
    }
}

/// How two readings' identities relate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kinship {
    /// The same name, or no name on either.
    Same,
    /// The first names the account more precisely than the second: any
    /// identity over none, a Google account over the email it aliases, a
    /// Codex workspace over the bare email.
    Stronger,
    /// The second names it more precisely.
    Weaker,
    /// Two strong names for different accounts (two Google accounts, two
    /// workspaces, two emails): on one credential, it was replaced.
    Peers,
}

/// How `a`'s identity relates to `b`'s.
fn kinship(a: &AccountLimit, b: &AccountLimit) -> Kinship {
    // Whether `strong` names the account `weak` names less precisely.
    fn refines(strong: &AccountLimit, strong_id: &str, weak_id: &str) -> bool {
        strong.aliases.iter().any(|alias| alias == weak_id)
            || strong_id
                .strip_prefix(weak_id)
                .is_some_and(|rest| rest.starts_with(WORKSPACE_SEPARATOR))
    }
    match (a.identity.as_deref(), b.identity.as_deref()) {
        (None, None) => Kinship::Same,
        (Some(_), None) => Kinship::Stronger,
        (None, Some(_)) => Kinship::Weaker,
        (Some(a_id), Some(b_id)) if a_id == b_id => Kinship::Same,
        (Some(a_id), Some(b_id)) if refines(a, a_id, b_id) => Kinship::Stronger,
        (Some(a_id), Some(b_id)) if refines(b, b_id, a_id) => Kinship::Weaker,
        _ => Kinship::Peers,
    }
}

/// Whether an older reading of a hub credential is known to name the same
/// account as the latest listing's reading of it. Two different accounts
/// (peer identities) are not; nor is a pair where only one side names an
/// account at all, since nothing then shows the credential was not signed
/// in to another account in between. Two readings that both name no account
/// carry nothing to tell them apart and count as the same.
fn known_same_account(older: &AccountLimit, listed: &AccountLimit) -> bool {
    match (older.identity.is_some(), listed.identity.is_some()) {
        (true, false) | (false, true) => false,
        _ => kinship(older, listed) != Kinship::Peers,
    }
}

/// Folds `other` into `kept`.
///
/// Readings of one account: the machines join, the better reading wins,
/// and the most precise identity either knew stays, the weaker one kept as
/// an alias. Readings of two different accounts (peer identities, as when a
/// hub credential is signed in to another account in place): the better
/// reading is the account now, and it replaces the other whole, identity,
/// label, aliases and sightings included, so neither account's name or
/// allowance is shown under the other's.
fn absorb(kept: &mut AccountLimit, other: AccountLimit) {
    let kinship = kinship(&other, kept);
    if kinship == Kinship::Peers {
        if better(&other, kept) {
            *kept = other;
        }
        return;
    }
    if kinship == Kinship::Stronger {
        let weaker = kept.identity.take();
        kept.identity.clone_from(&other.identity);
        add_alias(kept, weaker);
    }
    for alias in other.aliases.iter().cloned().chain(other.identity.clone()) {
        add_alias(kept, Some(alias));
    }
    for machine in &other.machines {
        match kept
            .machines
            .iter_mut()
            .find(|seen| same_machine(seen, machine))
        {
            Some(seen) => seen.observed_at = seen.observed_at.max(machine.observed_at),
            None => kept.machines.push(machine.clone()),
        }
    }
    // This machine first, then in the order they were met.
    kept.machines.sort_by_key(|machine| !machine.local);
    if kept.label.is_none() {
        kept.label.clone_from(&other.label);
    }
    if better(&other, kept) {
        kept.state = other.state;
        kept.detail = other.detail;
        kept.detail_code = other.detail_code;
        kept.windows = other.windows;
        kept.plan = other.plan.or(kept.plan.take());
        kept.cooling_until = other.cooling_until;
        kept.reset_credits = other.reset_credits.or(kept.reset_credits);
        kept.checked_at = other.checked_at;
        // The reading shown says where and when it was made.
        kept.read_on = other.read_on;
        kept.stale = other.stale;
    } else if kept.plan.is_none() {
        kept.plan = other.plan;
    }
}

fn same_machine(a: &AccountLimitMachine, b: &AccountLimitMachine) -> bool {
    a.local == b.local && a.id == b.id
}

/// Whether `candidate` is a better reading than `current`: a usable one
/// over a failed one, then the one that describes the later moment.
fn better(candidate: &AccountLimit, current: &AccountLimit) -> bool {
    let rank = |account: &AccountLimit| -> (bool, Option<DateTime<Utc>>) {
        (
            matches!(
                account.state,
                AccountLimitState::Ok | AccountLimitState::NoPlanLimits
            ),
            reading_time(account),
        )
    };
    rank(candidate) > rank(current)
}

/// The moment a reading describes. A live read is as of `checked_at`; a
/// reading made only of passive windows (the headers of the proxy's last
/// upstream response) is as of its oldest observation, however recently it
/// was fetched, and one without an observation time ranks below any dated
/// reading.
fn reading_time(account: &AccountLimit) -> Option<DateTime<Utc>> {
    if account.windows.is_empty() || !account.windows.iter().all(|window| window.observed) {
        return Some(account.checked_at);
    }
    account
        .windows
        .iter()
        .map(|window| window.observed_at)
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .min()
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use rein_harness::account_limits::identity::{codex_identity, email_identity};
    use rein_protocol::{AccountLimitSourceKind, HarnessKind, LimitWindow};

    use super::*;

    fn at(minute: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 2, 12, 0, 0)
            .single()
            .expect("time")
            + chrono::Duration::minutes(minute)
    }

    fn address(user: &str) -> String {
        format!("{user}@{}", "example.test")
    }

    fn account(id: &str, identity: Option<String>, used: f64, minute: i64) -> AccountLimit {
        AccountLimit {
            id: id.into(),
            provider: "codex".into(),
            harness: Some(HarnessKind::Codex),
            identity,
            windows: vec![LimitWindow {
                id: "five_hour".into(),
                used_percent: Some(used),
                ..LimitWindow::default()
            }],
            checked_at: at(minute),
            ..AccountLimit::default()
        }
    }

    fn local(accounts: Vec<AccountLimit>) -> AccountLimitSource {
        AccountLimitSource {
            id: "local".into(),
            kind: AccountLimitSourceKind::Local,
            accounts,
            checked_at: at(0),
            ..AccountLimitSource::default()
        }
    }

    fn proxy(id: &str, hub: Option<&str>, accounts: Vec<AccountLimit>) -> AccountLimitSource {
        AccountLimitSource {
            id: id.into(),
            kind: AccountLimitSourceKind::Proxy,
            label: id.into(),
            hub: hub.map(str::to_owned),
            accounts,
            checked_at: at(0),
            ..AccountLimitSource::default()
        }
    }

    fn report(sources: Vec<AccountLimitSource>) -> AccountLimitsReport {
        AccountLimitsReport {
            sources,
            checked_at: at(0),
            remote_state: None,
            share_failed: false,
            config_revision: 0,
        }
    }

    fn snapshot(id: &str, sources: Vec<AccountLimitSource>) -> AccountLimitsMachineSnapshot {
        AccountLimitsMachineSnapshot {
            machine_id: id.into(),
            machine_name: id.into(),
            received_at: at(0),
            stale: false,
            report: report(sources),
        }
    }

    fn this() -> ThisMachine {
        ThisMachine {
            id: "m-this".into(),
            label: "this".into(),
        }
    }

    /// `(source id, account ids)` per source, in order.
    fn shape(report: &AccountLimitsReport) -> Vec<(String, Vec<String>)> {
        report
            .sources
            .iter()
            .map(|source| {
                let machine = source
                    .machine
                    .as_ref()
                    .map_or("this".to_owned(), |machine| machine.label.clone());
                (
                    format!("{machine}/{}", source.id),
                    source.accounts.iter().map(|a| a.id.clone()).collect(),
                )
            })
            .collect()
    }

    fn ids(pairs: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
        pairs
            .iter()
            .map(|(source, accounts)| {
                (
                    (*source).to_owned(),
                    accounts.iter().map(|a| (*a).to_owned()).collect(),
                )
            })
            .collect()
    }

    /// Reads a remote snapshot's report the way the daemon reads connect's
    /// reply: leniently.
    fn lenient(value: serde_json::Value) -> AccountLimitsReport {
        AccountLimitsReport::from_value_lenient(value)
            .expect("readable")
            .0
    }

    /// A newer machine's listing of a hub left a credential out because
    /// this build cannot read it: that listing is partial, so the credential
    /// an older listing of the same hub had is still shown, not taken as
    /// removed.
    #[test]
    fn a_listing_that_lost_unreadable_credentials_removes_nothing() {
        let older = snapshot(
            "orion",
            vec![proxy(
                "p",
                Some("hub-1"),
                vec![
                    account("c1", None, 10.0, 0),
                    account("c2", None, 20.0, 0),
                ],
            )],
        );
        let newer_report = lenient(serde_json::json!({"sources": [{
            "id": "p", "kind": "proxy", "label": "p", "hub": "hub-1",
            "checked_at": at(5),
            "accounts": [
                {"id": "c1", "provider": "codex", "checked_at": at(5),
                 "windows": [{"id": "five_hour", "used_percent": 11.0}]},
                {"id": "c2", "provider": "codex", "state": "paused", "checked_at": at(5)}
            ]
        }]}));
        assert!(newer_report.sources[0].partial);
        let newer = AccountLimitsMachineSnapshot {
            report: newer_report,
            ..snapshot("vega", Vec::new())
        };
        let merged = merge(&report(Vec::new()), &this(), &[older, newer], None);
        let accounts: Vec<_> = merged
            .sources
            .iter()
            .flat_map(|source| source.accounts.iter().map(|account| account.id.as_str()))
            .collect();
        assert!(accounts.contains(&"c2"), "c2 is not removed: {accounts:?}");
        assert!(accounts.contains(&"c1"));
    }

    /// One machine's newer reading of an account whose every window this
    /// build cannot read does not replace another machine's usable bars;
    /// a newer reading with some readable windows does.
    #[test]
    fn an_unreadable_reading_does_not_replace_usable_bars() {
        let one = codex_identity(&address("one"), None);
        let older = snapshot(
            "orion",
            vec![local(vec![account("codex", one.clone(), 10.0, 0)])],
        );
        let newer = |windows: serde_json::Value| AccountLimitsMachineSnapshot {
            report: lenient(serde_json::json!({"sources": [{
                "id": "local", "checked_at": at(5),
                "accounts": [{"id": "codex", "provider": "codex", "harness": "codex",
                    "identity": one, "checked_at": at(5), "windows": windows}]
            }]})),
            ..snapshot("vega", Vec::new())
        };
        let shown = |remote: AccountLimitsMachineSnapshot| {
            let merged = merge(&report(Vec::new()), &this(), &[older.clone(), remote], None);
            let accounts: Vec<_> = merged
                .sources
                .into_iter()
                .flat_map(|source| source.accounts)
                .collect();
            assert_eq!(accounts.len(), 1, "one account: {accounts:?}");
            accounts.into_iter().next().expect("one")
        };

        let all_unreadable = shown(newer(serde_json::json!([
            {"id": "five_hour", "kind": "session", "used_percent": "lots"}
        ])));
        assert_eq!(all_unreadable.state, AccountLimitState::Ok);
        assert_eq!(all_unreadable.windows[0].used_percent, Some(10.0));
        assert_eq!(
            all_unreadable.read_on.map(|on| on.label),
            Some("orion".to_owned())
        );

        let mixed = shown(newer(serde_json::json!([
            {"id": "five_hour", "kind": "session", "used_percent": "lots"},
            {"id": "seven_day", "kind": "a_new_kind", "used_percent": 30.0}
        ])));
        assert_eq!(mixed.state, AccountLimitState::Ok);
        assert_eq!(mixed.windows.len(), 1);
        assert_eq!(mixed.windows[0].used_percent, Some(30.0));
        assert_eq!(mixed.read_on.map(|on| on.label), Some("vega".to_owned()));
    }

    /// Another machine's stand-in arrives as an error row carrying its last
    /// good bars: this build shows those bars, marked stale, with the
    /// failure in `detail`. Without the bars (an older connect dropped the
    /// field) it stays an error row, never fresh bars.
    #[test]
    fn a_shared_stand_in_is_shown_stale() {
        let one = codex_identity(&address("one"), None);
        let mut row = account("codex", one, 40.0, 0);
        row.last_good_windows = std::mem::take(&mut row.windows);
        row.state = AccountLimitState::Error;
        row.detail = Some("the CLI did not report its limits".into());
        row.stale = true;
        let shown = |row: AccountLimit| {
            let remote = snapshot("orion", vec![local(vec![row])]);
            merge(&report(Vec::new()), &this(), &[remote], None).sources[0].accounts[0].clone()
        };

        let restored = shown(row.clone());
        assert_eq!(restored.state, AccountLimitState::Ok);
        assert!(restored.stale);
        assert_eq!(restored.windows[0].used_percent, Some(40.0));
        assert!(restored.last_good_windows.is_empty());
        assert_eq!(
            restored.detail.as_deref(),
            Some("the CLI did not report its limits")
        );

        let mut dropped = row;
        dropped.last_good_windows.clear();
        let error = shown(dropped);
        assert_eq!(error.state, AccountLimitState::Error);
        assert!(error.windows.is_empty());
    }

    #[test]
    fn merge_rules() {
        let one = codex_identity(&address("one"), None);
        let one_ws_a = codex_identity(&address("one"), Some("ws-a"));
        let one_ws_b = codex_identity(&address("one"), Some("ws-b"));
        let claude = email_identity("claude", &address("one"));
        struct Case {
            name: &'static str,
            local: Vec<AccountLimitSource>,
            remotes: Vec<AccountLimitsMachineSnapshot>,
            expect: Vec<(String, Vec<String>)>,
        }
        let cases = vec![
            Case {
                name: "one account on two machines is listed once, on this machine",
                local: vec![local(vec![account("codex", one.clone(), 10.0, 0)])],
                remotes: vec![snapshot(
                    "orion",
                    vec![local(vec![
                        account("codex", one.clone(), 20.0, 1),
                        account("claude_code", claude.clone(), 5.0, 1),
                    ])],
                )],
                expect: ids(&[
                    ("this/local", &["codex"]),
                    ("orion/local", &["claude_code"]),
                ]),
            },
            Case {
                name: "a source emptied by the merge is dropped",
                local: vec![local(vec![account("codex", one.clone(), 10.0, 0)])],
                remotes: vec![snapshot(
                    "orion",
                    vec![local(vec![account("codex", one.clone(), 20.0, 1)])],
                )],
                expect: ids(&[("this/local", &["codex"])]),
            },
            Case {
                name: "a local account also in a proxy is listed once, under local",
                local: vec![
                    local(vec![account("codex", one.clone(), 10.0, 0)]),
                    proxy("home", None, vec![account("7", one_ws_a.clone(), 10.0, 0)]),
                ],
                remotes: vec![],
                expect: ids(&[("this/local", &["codex"])]),
            },
            Case {
                name: "an email in two workspaces is not merged",
                local: vec![
                    local(vec![account("codex", one.clone(), 10.0, 0)]),
                    proxy(
                        "home",
                        None,
                        vec![
                            account("7", one_ws_a.clone(), 10.0, 0),
                            account("8", one_ws_b.clone(), 10.0, 0),
                        ],
                    ),
                ],
                remotes: vec![],
                expect: ids(&[("this/local", &["codex"]), ("this/home", &["7", "8"])]),
            },
            Case {
                name: "accounts without an identity are never merged",
                local: vec![local(vec![account("codex", None, 10.0, 0)])],
                remotes: vec![snapshot(
                    "orion",
                    vec![local(vec![account("codex", None, 20.0, 1)])],
                )],
                expect: ids(&[("this/local", &["codex"]), ("orion/local", &["codex"])]),
            },
            Case {
                name: "two machines' profiles on one remote proxy are one source",
                local: vec![proxy(
                    "home",
                    Some("hub-1"),
                    vec![account("1", None, 10.0, 0)],
                )],
                remotes: vec![snapshot(
                    "orion",
                    vec![proxy(
                        "office",
                        Some("hub-1"),
                        vec![account("1", None, 30.0, 2), account("2", None, 0.0, 2)],
                    )],
                )],
                expect: ids(&[("this/home", &["1", "2"])]),
            },
            Case {
                name: "loopback profiles stay apart on each machine",
                local: vec![proxy("home", None, vec![account("1", None, 10.0, 0)])],
                remotes: vec![snapshot(
                    "orion",
                    vec![proxy("home", None, vec![account("1", None, 30.0, 2)])],
                )],
                expect: ids(&[("this/home", &["1"]), ("orion/home", &["1"])]),
            },
            Case {
                name: "two credentials of one account in one source both stay",
                local: vec![proxy(
                    "home",
                    None,
                    vec![
                        account("1", claude.clone(), 10.0, 0),
                        account("2", claude.clone(), 0.0, 0),
                    ],
                )],
                remotes: vec![],
                expect: ids(&[("this/home", &["1", "2"])]),
            },
            Case {
                name: "an empty source that could not be read stays",
                local: vec![proxy("home", None, vec![])],
                remotes: vec![snapshot("orion", vec![proxy("lab", None, vec![])])],
                expect: ids(&[("this/home", &[]), ("orion/lab", &[])]),
            },
            Case {
                name: "this machine's own snapshot on connect is ignored",
                local: vec![local(vec![account("codex", one.clone(), 10.0, 0)])],
                remotes: vec![snapshot(
                    "m-this",
                    vec![local(vec![account("codex", None, 10.0, 0)])],
                )],
                expect: ids(&[("this/local", &["codex"])]),
            },
        ];
        for case in cases {
            let merged = merge(&report(case.local), &this(), &case.remotes, None);
            assert_eq!(shape(&merged), case.expect, "{}", case.name);
        }
    }

    #[test]
    fn a_merged_account_keeps_the_freshest_usable_reading_and_lists_where_it_was_seen() {
        let one = codex_identity(&address("one"), None);
        let mut failed = account("codex", one.clone(), 0.0, 5);
        failed.state = AccountLimitState::Error;
        failed.windows.clear();
        let local_report = report(vec![
            local(vec![account("codex", one.clone(), 10.0, 0)]),
            proxy("home", None, vec![account("7", one.clone(), 15.0, 1)]),
        ]);
        let remotes = vec![
            snapshot(
                "orion",
                vec![local(vec![account("codex", one.clone(), 20.0, 3)])],
            ),
            snapshot("atlas", vec![local(vec![failed])]),
        ];
        let merged = merge(
            &local_report,
            &this(),
            &remotes,
            Some(AccountLimitsRemoteState::Ok),
        );
        assert_eq!(merged.remote_state, Some(AccountLimitsRemoteState::Ok));
        assert_eq!(merged.sources.len(), 1);
        let kept = &merged.sources[0].accounts[0];
        // atlas is fresher but failed; orion's reading is the freshest usable.
        assert_eq!(kept.windows[0].used_percent, Some(20.0));
        assert_eq!(kept.checked_at, at(3));
        let machines: Vec<(&str, bool)> = kept
            .machines
            .iter()
            .map(|machine| (machine.label.as_str(), machine.local))
            .collect();
        assert_eq!(
            machines,
            [("this", true), ("orion", false), ("atlas", false)]
        );
        // Seen twice on this machine: the latest local reading's time stands.
        assert_eq!(kept.machines[0].observed_at, at(1));
        let also: Vec<(&str, &str)> = kept
            .also_in
            .iter()
            .map(|sighting| (sighting.machine.label.as_str(), sighting.source_id.as_str()))
            .collect();
        assert_eq!(
            also,
            [("this", "home"), ("orion", "local"), ("atlas", "local")]
        );
    }

    #[test]
    fn a_workspace_reading_lends_the_local_account_its_workspace() {
        let local_report = report(vec![
            local(vec![account(
                "codex",
                codex_identity(&address("one"), None),
                10.0,
                0,
            )]),
            proxy(
                "home",
                None,
                vec![account(
                    "7",
                    codex_identity(&address("one"), Some("ws-a")),
                    10.0,
                    0,
                )],
            ),
        ]);
        let merged = merge(&local_report, &this(), &[], None);
        assert_eq!(
            merged.sources[0].accounts[0].identity,
            codex_identity(&address("one"), Some("ws-a"))
        );
    }

    #[test]
    fn a_folded_hub_takes_the_reading_machine_and_marks_staleness() {
        let mut unreachable = proxy("home", Some("hub-1"), vec![]);
        unreachable.state = AccountLimitSourceState::Unreachable;
        let mut remote = snapshot(
            "orion",
            vec![proxy(
                "office",
                Some("hub-1"),
                vec![account("1", None, 30.0, 2)],
            )],
        );
        remote.stale = true;
        let merged = merge(
            &report(vec![unreachable.clone()]),
            &this(),
            &[remote.clone()],
            None,
        );
        assert_eq!(merged.sources.len(), 1);
        let source = &merged.sources[0];
        assert_eq!(source.id, "home");
        assert_eq!(source.state, AccountLimitSourceState::Ok);
        assert!(source.stale, "every reading came from orion's old snapshot");
        assert_eq!(source.checked_at, at(0));
        assert_eq!(source.accounts[0].machines[0].label, "orion");

        // This machine read the proxy itself: its source is fresh.
        let readable = proxy("home", Some("hub-1"), vec![account("1", None, 10.0, 0)]);
        let merged = merge(&report(vec![readable]), &this(), &[remote], None);
        assert!(!merged.sources[0].stale);
    }

    #[test]
    fn a_hub_credentials_status_comes_from_the_latest_listing_in_either_order() {
        let mut disabled = account("1", None, 0.0, 10);
        disabled.state = AccountLimitState::Disabled;
        disabled.windows.clear();
        let mut cooling = account("2", None, 40.0, 10);
        cooling.cooling_until = Some(at(30));
        let mut fresh = proxy("home", Some("hub-1"), vec![disabled, cooling]);
        fresh.checked_at = at(10);
        // An older reading: 1 usable, 2 without a cooldown, 3 since removed.
        let mut usable = account("1", None, 20.0, 5);
        usable.windows[0].observed = false;
        let mut old = proxy(
            "office",
            Some("hub-1"),
            vec![
                usable,
                account("2", None, 10.0, 5),
                account("3", None, 5.0, 5),
            ],
        );
        old.checked_at = at(5);
        let check = |merged: &AccountLimitsReport| {
            assert_eq!(merged.sources.len(), 1, "{merged:?}");
            let accounts = &merged.sources[0].accounts;
            let mut listed: Vec<&str> = accounts.iter().map(|a| a.id.as_str()).collect();
            listed.sort_unstable();
            assert_eq!(listed, ["1", "2"], "3 was removed from the hub");
            let one = accounts.iter().find(|a| a.id == "1").expect("1");
            assert_eq!(one.state, AccountLimitState::Disabled);
            assert!(
                one.windows.is_empty(),
                "no allowance under a disabled credential"
            );
            assert!(!one.stale);
            let two = accounts.iter().find(|a| a.id == "2").expect("2");
            assert_eq!(two.cooling_until, Some(at(30)));
            assert_eq!(two.windows[0].used_percent, Some(40.0));
        };
        // This machine read the hub just now; orion's snapshot is older.
        check(&merge(
            &report(vec![fresh.clone()]),
            &this(),
            &[snapshot("orion", vec![old.clone()])],
            None,
        ));
        // The other way round: this machine's reading is the older one.
        check(&merge(
            &report(vec![old]),
            &this(),
            &[snapshot("orion", vec![fresh])],
            None,
        ));
    }

    #[test]
    fn an_older_reading_without_an_account_never_lends_quota_across_a_new_sign_in() {
        let bob = email_identity("claude", &address("bob"));
        let reading = |identity: Option<String>, label: &str, used: f64, minute: i64| {
            let mut account = account("3", identity, used, minute);
            account.provider = "claude".into();
            account.label = Some(address(label));
            account
        };
        // Each case: the older reading, the latest listing's reading, and
        // what the row must show.
        let cases = [
            // An auth file with no account name was read; the credential
            // was then signed in to bob and his quota timed out.
            (reading(None, "unnamed", 20.0, 5), {
                let mut latest = reading(bob.clone(), "bob", 0.0, 10);
                latest.state = AccountLimitState::Error;
                latest.windows.clear();
                latest
            }),
            // The other way round: alice's old reading must not put her name
            // on the quota of whatever the credential holds now.
            (
                reading(
                    email_identity("claude", &address("alice")),
                    "alice",
                    20.0,
                    5,
                ),
                {
                    let mut latest = reading(None, "unnamed", 0.0, 10);
                    latest.state = AccountLimitState::Error;
                    latest.windows.clear();
                    latest
                },
            ),
        ];
        for (older, latest) in cases {
            let mut old = proxy("office", Some("hub-1"), vec![older.clone()]);
            old.checked_at = at(5);
            let mut new = proxy("home", Some("hub-1"), vec![latest.clone()]);
            new.checked_at = at(10);
            let mut theirs = new.clone();
            theirs.id = "lab".into();
            for (name, merged) in [
                (
                    "this machine's listing is the latest",
                    merge(
                        &report(vec![new.clone()]),
                        &this(),
                        &[snapshot("orion", vec![old.clone()])],
                        None,
                    ),
                ),
                (
                    "orion's listing is the latest",
                    merge(
                        &report(vec![old.clone()]),
                        &this(),
                        &[snapshot("orion", vec![theirs])],
                        None,
                    ),
                ),
            ] {
                let hub = merged
                    .sources
                    .iter()
                    .find(|source| source.hub.is_some())
                    .unwrap_or_else(|| panic!("{name}: the hub's row is listed: {merged:?}"));
                let row = &hub.accounts[0];
                assert_eq!(row.identity, latest.identity, "{name}");
                assert_eq!(row.label, latest.label, "{name}");
                assert_eq!(row.state, AccountLimitState::Error, "{name}");
                assert!(
                    row.windows.is_empty(),
                    "{name}: no allowance from the older reading"
                );
            }
        }
    }

    #[test]
    fn a_replaced_hub_credential_never_shows_the_previous_accounts_quota() {
        let alice = email_identity("claude", &address("alice"));
        let bob = email_identity("claude", &address("bob"));
        let named = |identity: &Option<String>, label: &str, used: f64, minute: i64| {
            let mut account = account("3", identity.clone(), used, minute);
            account.provider = "claude".into();
            account.label = Some(address(label));
            account
        };
        // An older snapshot read the credential on alice, with her quota.
        let mut old = proxy(
            "office",
            Some("hub-1"),
            vec![named(&alice, "alice", 20.0, 5)],
        );
        old.checked_at = at(5);
        // The latest listing names bob; his quota request timed out.
        let mut timed_out = named(&bob, "bob", 0.0, 10);
        timed_out.state = AccountLimitState::Error;
        timed_out.detail = Some("the proxy's quota request did not answer in time".into());
        timed_out.windows.clear();
        let mut failed = proxy("home", Some("hub-1"), vec![timed_out]);
        failed.checked_at = at(10);
        // The latest listing names bob and the credential is disabled.
        let mut off = named(&bob, "bob", 0.0, 10);
        off.state = AccountLimitState::Disabled;
        off.windows.clear();
        let mut disabled = proxy("home", Some("hub-1"), vec![off]);
        disabled.checked_at = at(10);
        // This machine is signed in to alice locally.
        let mut alice_here = named(&alice, "alice", 30.0, 10);
        alice_here.id = "claude_code".into();
        for (latest, state) in [
            (failed, AccountLimitState::Error),
            (disabled, AccountLimitState::Disabled),
        ] {
            let check = |merged: &AccountLimitsReport, name: &str| {
                let hub = merged
                    .sources
                    .iter()
                    .find(|source| source.hub.is_some())
                    .unwrap_or_else(|| panic!("{name}: the hub's row is listed: {merged:?}"));
                let row = &hub.accounts[0];
                assert_eq!(row.identity, bob, "{name}");
                assert_eq!(row.label, Some(address("bob")), "{name}");
                assert_eq!(row.state, state, "{name}");
                assert!(row.windows.is_empty(), "{name}: no allowance of alice's");
                assert!(
                    !row.aliases
                        .iter()
                        .any(|alias| Some(alias) == alice.as_ref())
                );
                assert!(!row.stale, "{name}");
                // Alice's local sign-in keeps its own row and reading.
                let local = &merged.sources[0].accounts[0];
                assert_eq!(local.identity, alice, "{name}");
                assert_eq!(local.windows[0].used_percent, Some(30.0), "{name}");
            };
            // This machine made the latest listing; orion's is older.
            check(
                &merge(
                    &report(vec![local(vec![alice_here.clone()]), latest.clone()]),
                    &this(),
                    &[snapshot("orion", vec![old.clone()])],
                    None,
                ),
                "this machine's listing is the latest",
            );
            // The other way round: orion's snapshot has the latest listing.
            let mut theirs = latest.clone();
            theirs.id = "lab".into();
            check(
                &merge(
                    &report(vec![local(vec![alice_here.clone()]), old.clone()]),
                    &this(),
                    &[snapshot("orion", vec![theirs])],
                    None,
                ),
                "orion's listing is the latest",
            );
        }
        // An older reading of the same account still lends its quota, as
        // before, marked with where and when it was read.
        let mut bob_old = old.clone();
        bob_old.accounts = vec![named(&bob, "bob", 20.0, 5)];
        let mut timed_out = named(&bob, "bob", 0.0, 10);
        timed_out.state = AccountLimitState::Error;
        timed_out.windows.clear();
        let mut failed = proxy("home", Some("hub-1"), vec![timed_out]);
        failed.checked_at = at(10);
        let mut stale = snapshot("orion", vec![bob_old]);
        stale.stale = true;
        let merged = merge(&report(vec![failed]), &this(), &[stale], None);
        let row = &merged.sources[0].accounts[0];
        assert_eq!(row.identity, bob);
        assert_eq!(row.windows[0].used_percent, Some(20.0));
        assert!(row.stale);
    }

    #[test]
    fn a_hub_whose_latest_listing_is_empty_stays_listed_without_old_credentials() {
        let mut fresh = proxy("home", Some("hub-1"), vec![]);
        fresh.checked_at = at(10);
        let mut old = proxy("office", Some("hub-1"), vec![account("1", None, 5.0, 5)]);
        old.checked_at = at(5);
        let merged = merge(
            &report(vec![fresh]),
            &this(),
            &[snapshot("orion", vec![old])],
            None,
        );
        assert_eq!(shape(&merged), ids(&[("this/home", &[])]));
        // A failed listing confirms nothing: the older one still stands.
        let mut failed = proxy("home", Some("hub-1"), vec![]);
        failed.state = AccountLimitSourceState::Unreachable;
        failed.checked_at = at(10);
        let mut old = proxy("office", Some("hub-1"), vec![account("1", None, 5.0, 5)]);
        old.checked_at = at(5);
        let merged = merge(
            &report(vec![failed]),
            &this(),
            &[snapshot("orion", vec![old])],
            None,
        );
        assert_eq!(shape(&merged), ids(&[("this/home", &["1"])]));
    }

    #[test]
    fn a_local_antigravity_sign_in_and_its_proxy_credential_are_listed_once() {
        use rein_harness::account_limits::identity::google_account_identity;
        // Local: the CLI token has an email (the label); proxy: the listing
        // has none. Both are named by the Google account.
        let google = Some(google_account_identity("1234567890"));
        let mut here = account("antigravity", google.clone(), 10.0, 0);
        here.provider = "antigravity".into();
        here.label = Some(address("ag"));
        let mut proxied = account("9", google, 20.0, 1);
        proxied.provider = "antigravity".into();
        let merged = merge(
            &report(vec![local(vec![here]), proxy("home", None, vec![proxied])]),
            &this(),
            &[],
            None,
        );
        assert_eq!(shape(&merged), ids(&[("this/local", &["antigravity"])]));
        assert_eq!(merged.sources[0].accounts[0].also_in.len(), 1);
    }

    fn antigravity(id: &str, identity: Option<String>, used: f64, minute: i64) -> AccountLimit {
        let mut account = account(id, identity, used, minute);
        account.provider = "antigravity".into();
        account.harness = Some(HarnessKind::Antigravity);
        account
    }

    #[test]
    fn a_shared_hub_keeps_the_google_account_one_reader_learned() {
        use rein_harness::account_limits::identity::google_account_identity;
        let google = Some(google_account_identity("1234567890"));
        let email = email_identity("antigravity", &address("ag"));
        // This machine's read of the hub could not ask userinfo: the listing
        // names no email, so the credential has no identity at all. Orion's
        // read of the same hub learned the Google account.
        let here = proxy("home", Some("hub-1"), vec![antigravity("9", None, 10.0, 0)]);
        let mut theirs = antigravity("9", google.clone(), 20.0, 1);
        theirs.aliases = email.clone().into_iter().collect();
        let local_sign_in = antigravity("antigravity", google.clone(), 30.0, 2);
        let merged = merge(
            &report(vec![local(vec![local_sign_in]), here]),
            &this(),
            &[snapshot(
                "orion",
                vec![proxy("office", Some("hub-1"), vec![theirs.clone()])],
            )],
            None,
        );
        // Folded by credential, the hub's account keeps orion's Google
        // account and so pools with the local sign-in.
        assert_eq!(
            shape(&merged),
            ids(&[("this/local", &["antigravity"])]),
            "{merged:?}"
        );

        // The first reader only knew the email; the Google account wins.
        let here = proxy(
            "home",
            Some("hub-1"),
            vec![antigravity("9", email.clone(), 10.0, 0)],
        );
        let merged = merge(
            &report(vec![here]),
            &this(),
            &[snapshot(
                "orion",
                vec![proxy("office", Some("hub-1"), vec![theirs])],
            )],
            None,
        );
        let kept = &merged.sources[0].accounts[0];
        assert_eq!(kept.identity, google);
        assert_eq!(kept.aliases, email.into_iter().collect::<Vec<_>>());
    }

    #[test]
    fn identity_on_one_hub_credential_follows_the_winning_reading() {
        use rein_harness::account_limits::identity::google_account_identity;
        let g1 = Some(google_account_identity("1"));
        let g2 = Some(google_account_identity("2"));
        let e1 = email_identity("antigravity", &address("one"));
        let e2 = email_identity("antigravity", &address("two"));
        let bare = codex_identity(&address("one"), None);
        let ws_a = codex_identity(&address("one"), Some("ws-a"));
        let ws_b = codex_identity(&address("one"), Some("ws-b"));
        // A reading of hub credential "9": identity, aliases, label, the
        // used share that marks whose windows these are, and its minute.
        let reading = |identity: &Option<String>,
                       aliases: &Option<String>,
                       label: &str,
                       used: f64,
                       minute: i64| {
            let mut account = antigravity("9", identity.clone(), used, minute);
            account.aliases = aliases.clone().into_iter().collect();
            account.label = Some(address(label));
            account
        };
        struct Case {
            name: &'static str,
            here: AccountLimit,
            there: AccountLimit,
            identity: Option<String>,
            aliases: Vec<Option<String>>,
            label: &'static str,
            used: f64,
        }
        let cases = vec![
            Case {
                name: "two Google accounts, the other machine's newer: the credential was replaced",
                here: reading(&g1, &e1, "one", 10.0, 0),
                there: reading(&g2, &e2, "two", 70.0, 5),
                identity: g2.clone(),
                aliases: vec![e2.clone()],
                label: "two",
                used: 70.0,
            },
            Case {
                name: "two Google accounts, this machine's newer: the other is not aliased",
                here: reading(&g1, &e1, "one", 10.0, 5),
                there: reading(&g2, &e2, "two", 70.0, 0),
                identity: g1.clone(),
                aliases: vec![e1.clone()],
                label: "one",
                used: 10.0,
            },
            Case {
                name: "two workspaces of one email are two accounts",
                here: reading(&ws_a, &None, "one", 10.0, 0),
                there: reading(&ws_b, &None, "one", 70.0, 5),
                identity: ws_b.clone(),
                aliases: vec![],
                label: "one",
                used: 70.0,
            },
            Case {
                name: "an email key and its Google account are one account",
                here: reading(&e1, &None, "one", 10.0, 5),
                there: reading(&g1, &e1, "one", 70.0, 0),
                identity: g1.clone(),
                aliases: vec![e1.clone()],
                label: "one",
                used: 10.0,
            },
            Case {
                name: "a bare email and its workspace are one account",
                here: reading(&bare, &None, "one", 10.0, 0),
                there: reading(&ws_a, &None, "one", 70.0, 5),
                identity: ws_a.clone(),
                aliases: vec![bare.clone()],
                label: "one",
                used: 70.0,
            },
            Case {
                name: "a reading without identity takes the other's",
                here: reading(&None, &None, "one", 10.0, 5),
                there: reading(&g1, &e1, "one", 70.0, 0),
                identity: g1.clone(),
                aliases: vec![e1.clone()],
                label: "one",
                used: 10.0,
            },
        ];
        for case in cases {
            let merged = merge(
                &report(vec![proxy("home", Some("hub-1"), vec![case.here])]),
                &this(),
                &[snapshot(
                    "orion",
                    vec![proxy("office", Some("hub-1"), vec![case.there])],
                )],
                None,
            );
            assert_eq!(merged.sources.len(), 1, "{}", case.name);
            let kept = &merged.sources[0].accounts;
            assert_eq!(kept.len(), 1, "{}", case.name);
            let kept = &kept[0];
            assert_eq!(kept.identity, case.identity, "{}", case.name);
            let aliases: Vec<String> = case.aliases.into_iter().flatten().collect();
            assert_eq!(kept.aliases, aliases, "{}", case.name);
            assert_eq!(kept.label, Some(address(case.label)), "{}", case.name);
            assert_eq!(
                kept.windows[0].used_percent,
                Some(case.used),
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn a_replaced_hub_credential_pools_only_with_the_account_it_holds_now() {
        use rein_harness::account_limits::identity::google_account_identity;
        let g1 = Some(google_account_identity("1"));
        let g2 = Some(google_account_identity("2"));
        let e1 = email_identity("antigravity", &address("one"));
        let e2 = email_identity("antigravity", &address("two"));
        // Orion's old snapshot still has the credential on G1; this
        // machine's read finds it on G2 now. This machine is signed in to
        // G1 locally.
        let mut old = antigravity("9", g1.clone(), 10.0, 0);
        old.aliases = e1.clone().into_iter().collect();
        let mut now = antigravity("9", g2.clone(), 70.0, 5);
        now.aliases = e2.clone().into_iter().collect();
        let mut local_g1 = antigravity("antigravity", g1.clone(), 30.0, 5);
        local_g1.aliases = e1.clone().into_iter().collect();
        let merged = merge(
            &report(vec![
                local(vec![local_g1]),
                proxy("home", Some("hub-1"), vec![now.clone()]),
            ]),
            &this(),
            &[snapshot(
                "orion",
                vec![proxy("office", Some("hub-1"), vec![old.clone()])],
            )],
            None,
        );
        // Two accounts, two rows: the local G1 sign-in is not folded into
        // the credential that now holds G2.
        assert_eq!(
            shape(&merged),
            ids(&[("this/local", &["antigravity"]), ("this/home", &["9"])]),
            "{merged:?}"
        );
        assert_eq!(merged.sources[0].accounts[0].identity, g1);
        assert_eq!(
            merged.sources[0].accounts[0].windows[0].used_percent,
            Some(30.0)
        );
        let hub = &merged.sources[1].accounts[0];
        assert_eq!(hub.identity, g2);
        assert_eq!(hub.windows[0].used_percent, Some(70.0));
        assert!(!hub.aliases.iter().any(|alias| Some(alias) == g1.as_ref()));

        // A local sign-in to G2 is the hub's account now and pools with it.
        let mut local_g2 = antigravity("antigravity", g2.clone(), 30.0, 5);
        local_g2.aliases = e2.into_iter().collect();
        let merged = merge(
            &report(vec![
                local(vec![local_g2]),
                proxy("home", Some("hub-1"), vec![now]),
            ]),
            &this(),
            &[snapshot(
                "orion",
                vec![proxy("office", Some("hub-1"), vec![old])],
            )],
            None,
        );
        assert_eq!(shape(&merged), ids(&[("this/local", &["antigravity"])]));
    }

    #[test]
    fn an_expired_sign_in_known_only_by_email_pools_with_the_one_google_account_that_claims_it() {
        use rein_harness::account_limits::identity::google_account_identity;
        let email = email_identity("antigravity", &address("ag"));
        let mut expired = antigravity("antigravity", email.clone(), 0.0, 0);
        expired.state = AccountLimitState::Error;
        expired.windows.clear();
        let mut proxied = antigravity("9", Some(google_account_identity("1")), 20.0, 1);
        proxied.aliases = email.clone().into_iter().collect();
        let merged = merge(
            &report(vec![
                local(vec![expired.clone()]),
                proxy("home", None, vec![proxied.clone()]),
            ]),
            &this(),
            &[],
            None,
        );
        assert_eq!(shape(&merged), ids(&[("this/local", &["antigravity"])]));
        let kept = &merged.sources[0].accounts[0];
        assert_eq!(
            kept.state,
            AccountLimitState::Ok,
            "the proxy's reading is shown"
        );
        assert_eq!(kept.identity, Some(google_account_identity("1")));

        // Two Google accounts claim the email: neither takes the sign-in.
        let mut other = antigravity("10", Some(google_account_identity("2")), 20.0, 1);
        other.aliases = email.into_iter().collect();
        let merged = merge(
            &report(vec![
                local(vec![expired]),
                proxy("home", None, vec![proxied, other]),
            ]),
            &this(),
            &[],
            None,
        );
        assert_eq!(
            shape(&merged),
            ids(&[
                ("this/local", &["antigravity"]),
                ("this/home", &["9", "10"])
            ])
        );
    }

    #[test]
    fn a_folded_reading_says_which_machine_made_it_and_when() {
        // Orion read the hub two minutes ago and failed; atlas's snapshot,
        // twenty minutes old and stale, has the only usable reading.
        let mut failed = account("1", None, 0.0, -2);
        failed.state = AccountLimitState::Error;
        failed.windows.clear();
        let mut atlas = snapshot(
            "atlas",
            vec![proxy(
                "lab",
                Some("hub-1"),
                vec![account("1", None, 30.0, -20)],
            )],
        );
        atlas.stale = true;
        let remotes = [
            snapshot(
                "orion",
                vec![proxy("office", Some("hub-1"), vec![failed.clone()])],
            ),
            atlas,
        ];
        let merged = merge(&report(vec![]), &this(), &remotes, None);
        let kept = &merged.sources[0].accounts[0];
        assert_eq!(kept.windows[0].used_percent, Some(30.0));
        let read_on = kept.read_on.as_ref().expect("provenance");
        assert_eq!(
            (read_on.label.as_str(), read_on.observed_at),
            ("atlas", at(-20))
        );
        assert!(kept.stale, "the reading shown is atlas's old one");

        // A fresh failure folded in later does not hide that.
        let mut fresh_failure = failed;
        fresh_failure.checked_at = at(0);
        let mut more = remotes.to_vec();
        more.push(snapshot(
            "vega",
            vec![proxy("x", Some("hub-1"), vec![fresh_failure])],
        ));
        let merged = merge(&report(vec![]), &this(), &more, None);
        let kept = &merged.sources[0].accounts[0];
        assert!(kept.stale);
        assert_eq!(
            kept.read_on.as_ref().map(|m| m.label.as_str()),
            Some("atlas")
        );

        // A local reading is this machine's, as of its read.
        let merged = merge(
            &report(vec![local(vec![account("codex", None, 1.0, 3)])]),
            &this(),
            &[],
            None,
        );
        let read_on = merged.sources[0].accounts[0]
            .read_on
            .as_ref()
            .expect("provenance");
        assert!(read_on.local);
        assert_eq!(read_on.observed_at, at(3));
    }

    #[test]
    fn an_old_passive_reading_never_replaces_a_newer_live_one() {
        let one = codex_identity(&address("one"), None);
        let live = account("codex", one.clone(), 10.0, 0);
        // Fetched later, but the windows are yesterday's headers.
        let mut passive = account("7", one.clone(), 90.0, 2);
        passive.windows[0].observed = true;
        passive.windows[0].observed_at = Some(at(-24 * 60));
        let merged = merge(
            &report(vec![local(vec![live.clone()])]),
            &this(),
            &[snapshot(
                "orion",
                vec![proxy("lab", None, vec![passive.clone()])],
            )],
            None,
        );
        let kept = &merged.sources[0].accounts[0];
        assert_eq!(kept.windows[0].used_percent, Some(10.0));
        assert!(!kept.windows[0].observed);

        // A passive reading without its observation time ranks lowest too.
        passive.windows[0].observed_at = None;
        let merged = merge(
            &report(vec![local(vec![live.clone()])]),
            &this(),
            &[snapshot(
                "orion",
                vec![proxy("lab", None, vec![passive.clone()])],
            )],
            None,
        );
        assert_eq!(
            merged.sources[0].accounts[0].windows[0].used_percent,
            Some(10.0)
        );

        // Observed after the live read, it is the newer reading and keeps its
        // provenance.
        passive.windows[0].observed_at = Some(at(1));
        let merged = merge(
            &report(vec![local(vec![live])]),
            &this(),
            &[snapshot("orion", vec![proxy("lab", None, vec![passive])])],
            None,
        );
        let kept = &merged.sources[0].accounts[0];
        assert_eq!(kept.windows[0].used_percent, Some(90.0));
        assert!(kept.windows[0].observed);
    }

    #[test]
    fn remote_sources_name_their_machine_and_staleness() {
        let mut remote = snapshot("orion", vec![local(vec![account("codex", None, 1.0, 0)])]);
        remote.stale = true;
        let merged = merge(&report(vec![]), &ThisMachine::default(), &[remote], None);
        let source = &merged.sources[0];
        assert!(source.stale);
        let machine = source.machine.as_ref().expect("machine");
        assert_eq!((machine.id.as_str(), machine.local), ("orion", false));
    }
}
