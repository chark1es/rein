//! Which interface bundle a launch uses, and how a bad one is rolled back
//! (ADR-120).
//!
//! The state is a small JSON file in app data, replaced atomically. Its rules
//! follow expo-updates and CodePush:
//!
//! - a downloaded bundle is staged as `pending` and promoted on the next cold
//!   start (or by "Restart to update");
//! - a promoted bundle starts unconfirmed and is confirmed once the interface
//!   has drawn its first screen (`ota_mark_healthy`);
//! - a launch that finds the active bundle still unconfirmed after its page
//!   was served means the last launch died before that point. It counts
//!   against the bundle only when that start died in the foreground (a crash
//!   or hang there) or had spent at least [`STRIKE_AFTER_FOREGROUND_MS`] in
//!   the foreground first: long enough for a good bundle to confirm. A glance
//!   of a few seconds that the system later ends in the background (iOS
//!   jetsam, often hours later) says nothing about the bundle. The first time
//!   is one strike: the phone goes back to the previous confirmed bundle (or
//!   the built-in one) for that launch and stages the bundle again, to be
//!   tried once more after [`RETRY_COOLDOWN_MS`]. Plenty that is not the
//!   bundle's fault ends a start early (iOS or Android reclaiming memory, the
//!   person swiping the app away during a slow start), so one is not enough
//!   to give up on a good update. A second strike blocks it for good. A launch
//!   that never served the page says nothing about the bundle and is no
//!   strike; nor is a lost folder, which is only rolled back;
//! - a new store build has a new fingerprint, so everything from the old one
//!   is dropped; and a built-in bundle newer than a downloaded one wins.
//!
//! Everything here is pure: the caller says which bundle folders exist and
//! applies the returned plan to disk.

use serde::{Deserialize, Serialize};

use super::manifest::BundleRef;

/// The state file's layout version.
const STATE_VERSION: u32 = 1;
/// How many blocked ids are remembered; ids only grow, so old ones can go.
const MAX_BLOCKED: usize = 32;
/// How long a bundle with one strike waits before it is tried again on a
/// launch (or an automatic apply). Long enough that a phone short of memory
/// has settled, short enough that a good update still arrives the same day.
pub const RETRY_COOLDOWN_MS: u64 = 10 * 60 * 1000;
/// How long a served, unconfirmed start must have been in the foreground
/// before its end in the background counts as a strike. The interface
/// confirms once the thread view has loaded and then 5 s passed with no
/// render error (`phoneOtaReady` in `App.tsx`); this leaves room for the load.
pub const STRIKE_AFTER_FOREGROUND_MS: u64 = 10_000;

/// A bundle whose page was served once without the start being confirmed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Strike {
    pub id: String,
    /// When the strike was recorded, in Unix milliseconds.
    pub at_ms: u64,
}

/// A downloaded bundle the state refers to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bundle {
    pub id: String,
    pub created_at: u64,
    pub ui_version: String,
}

impl Bundle {
    pub fn order(&self) -> BundleRef {
        BundleRef {
            id: self.id.clone(),
            created_at: self.created_at,
        }
    }
}

/// What is on disk in `ota/state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OtaState {
    pub version: u32,
    /// The native fingerprint these bundles belong to.
    pub fingerprint: String,
    /// The downloaded bundle launches use; `None` is the built-in one.
    pub active: Option<Bundle>,
    /// Whether `active` has drawn its first screen since it was promoted.
    pub active_confirmed: bool,
    /// The last confirmed downloaded bundle before `active`, kept to fall
    /// back to.
    pub previous: Option<Bundle>,
    /// Downloaded and checked, waiting for the next start.
    pub pending: Option<Bundle>,
    /// Ids that failed to start here; never taken again.
    pub blocked: Vec<String>,
    /// When the last check finished, in Unix milliseconds.
    pub last_check_ms: Option<u64>,
    /// Why the last check or launch did not go as planned.
    pub last_error: Option<String>,
    /// Whether this process served `active`'s page (`index.html`) while it
    /// was unconfirmed. A start that ends before that never ran the bundle.
    #[serde(default)]
    pub active_served: bool,
    /// The bundle with one strike, if any: one more served start that never
    /// confirms blocks it.
    #[serde(default)]
    pub strike: Option<Strike>,
    /// Foreground time of the served, unconfirmed start, in milliseconds,
    /// added up each time the app left the foreground.
    #[serde(default)]
    pub served_foreground_ms: u64,
    /// Whether the served, unconfirmed start was last seen in the
    /// foreground. A start that dies with this set died in front of the
    /// person: a real crash or a watchdog kill. Killing a hung app goes
    /// through the app switcher, which leaves the foreground first, so a
    /// killed hang strikes only through the 10 s foreground rule.
    #[serde(default)]
    pub served_in_front: bool,
}

impl OtaState {
    pub fn new(fingerprint: &str) -> Self {
        Self {
            version: STATE_VERSION,
            fingerprint: fingerprint.to_owned(),
            active: None,
            active_confirmed: false,
            previous: None,
            pending: None,
            blocked: Vec::new(),
            last_check_ms: None,
            last_error: None,
            active_served: false,
            strike: None,
            served_foreground_ms: 0,
            served_in_front: false,
        }
    }

    /// Forgets how the last served start went.
    fn reset_served(&mut self) {
        self.active_served = false;
        self.served_foreground_ms = 0;
        self.served_in_front = false;
    }

    /// Whether a served start that never confirmed was the bundle's doing:
    /// it died in the foreground, or was in the foreground long enough to
    /// confirm.
    fn served_start_counts(&self) -> bool {
        self.active_served
            && (self.served_in_front || self.served_foreground_ms >= STRIKE_AFTER_FOREGROUND_MS)
    }

    /// Whether the served start's foreground time is still being watched.
    pub fn watching_served(&self) -> bool {
        self.active_served && !self.active_confirmed
    }

    /// The app left the foreground after `foreground_ms` there. Returns true
    /// when that changed the state, which the caller then saves.
    pub fn note_left_foreground(&mut self, foreground_ms: u64) -> bool {
        if !self.watching_served() {
            return false;
        }
        self.served_foreground_ms = self.served_foreground_ms.saturating_add(foreground_ms);
        self.served_in_front = false;
        true
    }

    /// The app came back to the foreground. Returns true when that changed
    /// the state.
    pub fn note_back_in_front(&mut self) -> bool {
        if !self.watching_served() || self.served_in_front {
            return false;
        }
        self.served_in_front = true;
        true
    }

    /// Whether `id` already has a strike.
    fn struck(&self, id: &str) -> bool {
        self.strike.as_ref().is_some_and(|strike| strike.id == id)
    }

    /// Whether the staged bundle has a strike and its cooldown has not run
    /// out, so an automatic promotion leaves it staged. A clock set back
    /// before the strike does not hold it up.
    pub fn retry_waits(&self, now_ms: u64) -> bool {
        let Some(pending) = &self.pending else {
            return false;
        };
        self.strike.as_ref().is_some_and(|strike| {
            strike.id == pending.id
                && now_ms >= strike.at_ms
                && now_ms - strike.at_ms < RETRY_COOLDOWN_MS
        })
    }

    /// Reads a state file; anything unreadable starts over.
    pub fn from_json(bytes: &[u8], fingerprint: &str) -> Self {
        match serde_json::from_slice::<OtaState>(bytes) {
            Ok(state) if state.version == STATE_VERSION => state,
            _ => Self::new(fingerprint),
        }
    }

    /// Remembers `id` as one that must never be started again.
    pub fn block(&mut self, id: &str) {
        if !self.blocked.iter().any(|blocked| blocked == id) {
            self.blocked.push(id.to_owned());
        }
        if self.blocked.len() > MAX_BLOCKED {
            let excess = self.blocked.len() - MAX_BLOCKED;
            self.blocked.drain(..excess);
        }
    }

    /// The newest bundle this phone has, built-in, active or staged; a
    /// published bundle must be newer than this to be downloaded.
    pub fn newest(&self, embedded: &BundleRef) -> BundleRef {
        [self.active.as_ref(), self.pending.as_ref()]
            .into_iter()
            .flatten()
            .map(Bundle::order)
            .fold(embedded.clone(), |newest, candidate| {
                if candidate.is_newer_than(&newest) {
                    candidate
                } else {
                    newest
                }
            })
    }

    /// Ids whose folders must be kept.
    pub fn kept_ids(&self) -> Vec<&str> {
        [&self.active, &self.previous, &self.pending]
            .into_iter()
            .flatten()
            .map(|bundle| bundle.id.as_str())
            .collect()
    }

    /// Promotes `pending` to `active` (cold start or "Restart to update").
    /// Returns false when nothing could be promoted.
    pub fn promote_pending(&mut self, embedded: &BundleRef, exists: &dyn Fn(&str) -> bool) -> bool {
        let Some(pending) = self.pending.take() else {
            return false;
        };
        let usable = !self.blocked.contains(&pending.id)
            && exists(&pending.id)
            && pending.order().is_newer_than(embedded)
            && self
                .active
                .as_ref()
                .is_none_or(|active| pending.order().is_newer_than(&active.order()));
        if !usable {
            return false;
        }
        // Only a confirmed bundle is worth falling back to; an unconfirmed
        // one was never seen to work.
        if let Some(active) = self.active.take()
            && self.active_confirmed
        {
            self.previous = Some(active);
        }
        self.active = Some(pending);
        self.active_confirmed = false;
        self.reset_served();
        true
    }

    /// Records that this process served the active bundle's page while it
    /// was unconfirmed. Returns true when that changed the state.
    pub fn note_served(&mut self, serving: &Source) -> bool {
        match (serving, &self.active) {
            (Source::Ota(serving), Some(active))
                if serving.id == active.id && !self.active_confirmed && !self.active_served =>
            {
                self.active_served = true;
                // The page is served to a WebView on screen.
                self.served_in_front = true;
                self.served_foreground_ms = 0;
                true
            }
            _ => false,
        }
    }
}

/// What a launch serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Embedded,
    Ota(Bundle),
}

/// The outcome of [`plan_launch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub source: Source,
    pub state: OtaState,
    /// A bundle that was rolled back on this launch.
    pub rolled_back: Option<String>,
}

/// Decides what this cold start serves.
///
/// `exists(id)` says whether `bundles/<id>/index.html` is on disk; `now_ms`
/// is the wall clock in Unix milliseconds.
pub fn plan_launch(
    stored: Option<OtaState>,
    fingerprint: &str,
    embedded: &BundleRef,
    exists: &dyn Fn(&str) -> bool,
    now_ms: u64,
) -> Launch {
    // A store update changed the native side: older bundles are not for it.
    let mut state = match stored {
        Some(state) if state.fingerprint == fingerprint => state,
        _ => OtaState::new(fingerprint),
    };
    let mut rolled_back = None;

    // 1. The last launch served `active`'s page and never confirmed: it
    //    crashed, hung, or was ended before it could. Only a bundle still on
    //    disk is evidence of that; a lost folder is handled in step 3, which
    //    rolls back without blocking, so the same id can be downloaded again.
    //    A launch that ended before the page was served never ran it, and one
    //    that was only glanced at and then ended in the background says
    //    nothing either, so the bundle simply stays on probation.
    if let Some(active) = state.active.clone()
        && !state.active_confirmed
        && state.served_start_counts()
        && exists(&active.id)
    {
        rolled_back = Some(active.id.clone());
        if state.struck(&active.id) {
            // The second strike.
            state.block(&active.id);
            state.strike = None;
            state.last_error = Some(format!(
                "interface update {} did not start, so the previous interface is back",
                active.id
            ));
        } else {
            // The first: back to what worked for now, and one more try later.
            state.strike = Some(Strike {
                id: active.id.clone(),
                at_ms: now_ms,
            });
            state.last_error = Some(format!(
                "interface update {} did not finish starting, so the previous interface is back for now; it will be tried once more",
                active.id
            ));
            if state
                .pending
                .as_ref()
                .is_none_or(|pending| !pending.order().is_newer_than(&active.order()))
            {
                state.pending = Some(active);
            }
        }
        state.active = state.previous.take();
        // `previous` is only ever a confirmed bundle.
        state.active_confirmed = state.active.is_some();
    }
    // Whatever this launch serves, it has not served it yet.
    state.reset_served();

    // 2. Take a staged bundle, unless it is one with a strike still cooling
    //    down.
    if !state.retry_waits(now_ms) {
        state.promote_pending(embedded, exists);
    }

    // 3. A missing folder, or a built-in bundle at least as new, falls back.
    let unusable = |bundle: &Bundle| !exists(&bundle.id) || !bundle.order().is_newer_than(embedded);
    if state.previous.as_ref().is_some_and(unusable) {
        state.previous = None;
    }
    if state.active.as_ref().is_some_and(unusable) {
        state.active = state.previous.take();
        state.active_confirmed = state.active.is_some();
    }
    if state.active.is_none() {
        state.active_confirmed = false;
    }
    // A strike on a bundle no longer kept means nothing.
    if state
        .strike
        .as_ref()
        .is_some_and(|strike| !state.kept_ids().contains(&strike.id.as_str()))
    {
        state.strike = None;
    }

    let source = match &state.active {
        Some(bundle) => Source::Ota(bundle.clone()),
        None => Source::Embedded,
    };
    Launch {
        source,
        state,
        rolled_back,
    }
}

/// Records that the bundle being served drew its first screen.
pub fn mark_healthy(state: &mut OtaState, serving: &Source) -> bool {
    match (serving, &state.active) {
        (Source::Ota(serving), Some(active)) if serving.id == active.id => {
            let changed = !state.active_confirmed;
            state.active_confirmed = true;
            if state.struck(&serving.id) {
                state.strike = None;
            }
            changed
        }
        _ => false,
    }
}

/// Folder names under `bundles/` that no state field refers to.
pub fn garbage<'a>(state: &OtaState, on_disk: &'a [String]) -> Vec<&'a str> {
    let kept = state.kept_ids();
    on_disk
        .iter()
        .map(String::as_str)
        .filter(|name| !kept.contains(name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FP: &str = "fingerprint-a";
    /// A wall clock reading for launches, in Unix milliseconds.
    const NOW: u64 = 1_800_000_000_000;

    fn bundle(id: &str) -> Bundle {
        let order = BundleRef::parse(id).expect("id");
        Bundle {
            id: id.to_owned(),
            created_at: order.created_at,
            ui_version: "2.3.0".into(),
        }
    }

    fn embedded() -> BundleRef {
        BundleRef::parse("100-embedded").expect("id")
    }

    fn all_exist(_: &str) -> bool {
        true
    }

    #[test]
    fn a_fresh_phone_serves_the_built_in_bundle() {
        let launch = plan_launch(None, FP, &embedded(), &all_exist, NOW);
        assert_eq!(launch.source, Source::Embedded);
        assert_eq!(launch.state, OtaState::new(FP));
        assert_eq!(launch.rolled_back, None);
    }

    #[test]
    fn a_staged_bundle_is_promoted_unconfirmed_on_the_next_start() {
        let mut state = OtaState::new(FP);
        state.pending = Some(bundle("200-a"));
        let launch = plan_launch(Some(state), FP, &embedded(), &all_exist, NOW);
        assert_eq!(launch.source, Source::Ota(bundle("200-a")));
        assert_eq!(launch.state.active, Some(bundle("200-a")));
        assert!(!launch.state.active_confirmed);
        assert_eq!(launch.state.pending, None);
        assert_eq!(launch.state.previous, None);
    }

    #[test]
    fn a_confirmed_bundle_keeps_launching_and_becomes_previous_on_the_next_update() {
        let mut state = OtaState::new(FP);
        state.pending = Some(bundle("200-a"));
        let mut launch = plan_launch(Some(state), FP, &embedded(), &all_exist, NOW);
        assert!(mark_healthy(&mut launch.state, &launch.source));
        assert!(!mark_healthy(&mut launch.state, &launch.source), "once");

        let again = plan_launch(Some(launch.state.clone()), FP, &embedded(), &all_exist, NOW);
        assert_eq!(again.source, Source::Ota(bundle("200-a")));
        assert!(again.state.active_confirmed);

        let mut state = again.state;
        state.pending = Some(bundle("300-b"));
        let next = plan_launch(Some(state), FP, &embedded(), &all_exist, NOW);
        assert_eq!(next.source, Source::Ota(bundle("300-b")));
        assert_eq!(next.state.previous, Some(bundle("200-a")));
    }

    /// 200-a was confirmed; 300-b was promoted, its page was served, and
    /// the app died in the foreground before the start was confirmed.
    fn served_but_unconfirmed() -> OtaState {
        let mut state = OtaState::new(FP);
        state.previous = Some(bundle("200-a"));
        state.active = Some(bundle("300-b"));
        state.active_confirmed = false;
        state.active_served = true;
        state.served_in_front = true;
        state
    }

    /// 300-b was promoted and its page served, unconfirmed.
    fn served_now() -> OtaState {
        let mut state = OtaState::new(FP);
        state.previous = Some(bundle("200-a"));
        state.pending = Some(bundle("300-b"));
        let mut launch = plan_launch(Some(state), FP, &embedded(), &all_exist, NOW);
        assert!(launch.state.note_served(&launch.source));
        launch.state
    }

    #[test]
    fn a_short_glance_then_an_end_in_the_background_is_no_strike() {
        let mut state = served_now();
        assert!(state.served_in_front);
        // Read for 2 s, then left; iOS ends the suspended process later.
        assert!(state.note_left_foreground(2_000));
        let launch = plan_launch(Some(state), FP, &embedded(), &all_exist, NOW + 1);
        assert_eq!(
            launch.source,
            Source::Ota(bundle("300-b")),
            "still on probation"
        );
        assert!(!launch.state.active_confirmed);
        assert_eq!(launch.state.strike, None);
        assert_eq!(launch.rolled_back, None);
        assert_eq!(launch.state.served_foreground_ms, 0);
        assert!(!launch.state.served_in_front);
    }

    #[test]
    fn a_start_long_enough_in_front_to_confirm_strikes_when_it_ends_in_the_background() {
        let mut state = served_now();
        // Two looks that together reach the window: a white screen the
        // person looked at, left and came back to.
        assert!(state.note_left_foreground(STRIKE_AFTER_FOREGROUND_MS - 1_000));
        assert!(state.note_back_in_front());
        assert!(!state.note_back_in_front(), "once");
        assert!(state.note_left_foreground(1_000));
        assert_eq!(state.served_foreground_ms, STRIKE_AFTER_FOREGROUND_MS);
        let launch = plan_launch(Some(state), FP, &embedded(), &all_exist, NOW + 1);
        assert_eq!(launch.source, Source::Ota(bundle("200-a")));
        assert_eq!(launch.rolled_back.as_deref(), Some("300-b"));
        assert_eq!(
            launch.state.strike.map(|strike| strike.id).as_deref(),
            Some("300-b")
        );
    }

    #[test]
    fn a_start_that_dies_in_front_strikes_however_short() {
        let mut state = served_now();
        // A crash a second in: the app never left the foreground.
        assert!(state.note_left_foreground(5_000));
        assert!(state.note_back_in_front());
        let launch = plan_launch(Some(state), FP, &embedded(), &all_exist, NOW + 1);
        assert_eq!(launch.source, Source::Ota(bundle("200-a")));
        assert_eq!(
            launch.state.strike.map(|strike| strike.id).as_deref(),
            Some("300-b")
        );
    }

    #[test]
    fn foreground_time_is_only_watched_for_a_served_unconfirmed_start() {
        // Nothing served yet.
        let mut state = OtaState::new(FP);
        state.active = Some(bundle("300-b"));
        assert!(!state.note_left_foreground(60_000));
        assert!(!state.note_back_in_front());
        assert_eq!(state.served_foreground_ms, 0);
        // Served and confirmed.
        let mut state = served_now();
        let source = Source::Ota(bundle("300-b"));
        assert!(mark_healthy(&mut state, &source));
        assert!(!state.note_left_foreground(60_000));
        assert!(!state.note_back_in_front());
        // A promotion starts the count over.
        let mut state = served_now();
        state.note_left_foreground(60_000);
        state.pending = Some(bundle("400-c"));
        assert!(state.promote_pending(&embedded(), &all_exist));
        assert_eq!(state.served_foreground_ms, 0);
        assert!(!state.served_in_front);
        assert!(!state.active_served);
    }

    #[test]
    fn one_start_that_never_confirmed_falls_back_without_blocking() {
        let launch = plan_launch(
            Some(served_but_unconfirmed()),
            FP,
            &embedded(),
            &all_exist,
            NOW,
        );
        assert_eq!(launch.source, Source::Ota(bundle("200-a")));
        assert!(launch.state.active_confirmed, "previous was confirmed");
        assert!(
            launch.state.blocked.is_empty(),
            "{:?}",
            launch.state.blocked
        );
        assert_eq!(launch.rolled_back.as_deref(), Some("300-b"));
        assert!(launch.state.last_error.is_some());
        // Staged again for one more try, with its strike.
        assert_eq!(launch.state.pending, Some(bundle("300-b")));
        assert_eq!(
            launch.state.strike,
            Some(Strike {
                id: "300-b".into(),
                at_ms: NOW
            })
        );
        assert!(!launch.state.active_served);
        assert_eq!(
            launch.state.newest(&embedded()).id,
            "300-b",
            "not downloaded again"
        );
    }

    #[test]
    fn a_struck_bundle_waits_out_its_cooldown_then_is_tried_once_more() {
        let first = plan_launch(
            Some(served_but_unconfirmed()),
            FP,
            &embedded(),
            &all_exist,
            NOW,
        );

        // Started again soon: still the confirmed bundle, still staged.
        let soon = plan_launch(Some(first.state), FP, &embedded(), &all_exist, NOW + 60_000);
        assert_eq!(soon.source, Source::Ota(bundle("200-a")));
        assert_eq!(soon.state.pending, Some(bundle("300-b")));
        assert_eq!(soon.rolled_back, None);

        // After the cooldown it is promoted again, on probation.
        let later = plan_launch(
            Some(soon.state),
            FP,
            &embedded(),
            &all_exist,
            NOW + RETRY_COOLDOWN_MS,
        );
        assert_eq!(later.source, Source::Ota(bundle("300-b")));
        assert!(!later.state.active_confirmed);
        assert_eq!(later.state.previous, Some(bundle("200-a")));
        assert!(later.state.strike.is_some(), "the strike stays with it");
    }

    #[test]
    fn a_second_served_start_that_never_confirms_blocks_the_bundle() {
        let first = plan_launch(
            Some(served_but_unconfirmed()),
            FP,
            &embedded(),
            &all_exist,
            NOW,
        );
        let retry_at = NOW + RETRY_COOLDOWN_MS;
        let mut retry = plan_launch(Some(first.state), FP, &embedded(), &all_exist, retry_at);
        assert_eq!(retry.source, Source::Ota(bundle("300-b")));
        assert!(retry.state.note_served(&retry.source));
        assert!(!retry.state.note_served(&retry.source), "once");

        let launch = plan_launch(Some(retry.state), FP, &embedded(), &all_exist, retry_at + 1);
        assert_eq!(launch.source, Source::Ota(bundle("200-a")));
        assert_eq!(launch.state.blocked, vec!["300-b".to_string()]);
        assert_eq!(launch.state.pending, None);
        assert_eq!(launch.state.strike, None);
        assert_eq!(launch.rolled_back.as_deref(), Some("300-b"));

        // Staging the blocked id again never promotes it.
        let mut state = launch.state;
        state.pending = Some(bundle("300-b"));
        let again = plan_launch(Some(state), FP, &embedded(), &all_exist, retry_at + 2);
        assert_eq!(again.source, Source::Ota(bundle("200-a")));
        assert_eq!(again.state.pending, None);
    }

    #[test]
    fn a_start_that_ended_before_serving_the_page_is_no_strike() {
        let mut state = served_but_unconfirmed();
        state.active_served = false;
        let launch = plan_launch(Some(state), FP, &embedded(), &all_exist, NOW);
        assert_eq!(launch.source, Source::Ota(bundle("300-b")));
        assert!(!launch.state.active_confirmed);
        assert_eq!(launch.state.previous, Some(bundle("200-a")));
        assert_eq!(launch.state.strike, None);
        assert_eq!(launch.rolled_back, None);
    }

    #[test]
    fn confirming_a_retried_bundle_clears_its_strike() {
        let first = plan_launch(
            Some(served_but_unconfirmed()),
            FP,
            &embedded(),
            &all_exist,
            NOW,
        );
        let mut retry = plan_launch(
            Some(first.state),
            FP,
            &embedded(),
            &all_exist,
            NOW + RETRY_COOLDOWN_MS,
        );
        assert!(retry.state.note_served(&retry.source));
        assert!(mark_healthy(&mut retry.state, &retry.source));
        assert_eq!(retry.state.strike, None);
        assert!(
            !retry.state.note_served(&retry.source),
            "a confirmed bundle is not on probation"
        );
        let next = plan_launch(
            Some(retry.state),
            FP,
            &embedded(),
            &all_exist,
            NOW + RETRY_COOLDOWN_MS + 1,
        );
        assert_eq!(next.source, Source::Ota(bundle("300-b")));
        assert!(next.state.active_confirmed);
    }

    #[test]
    fn a_newer_staged_bundle_replaces_a_struck_one() {
        let mut state = served_but_unconfirmed();
        state.pending = Some(bundle("400-c"));
        let launch = plan_launch(Some(state), FP, &embedded(), &all_exist, NOW);
        // 400-c has no strike, so it is taken at once; 300-b is dropped.
        assert_eq!(launch.source, Source::Ota(bundle("400-c")));
        assert_eq!(launch.state.strike, None);
        assert!(!launch.state.kept_ids().contains(&"300-b"));
    }

    #[test]
    fn a_clock_set_back_does_not_hold_a_retry() {
        let first = plan_launch(
            Some(served_but_unconfirmed()),
            FP,
            &embedded(),
            &all_exist,
            NOW,
        );
        assert!(first.state.retry_waits(NOW + 1));
        assert!(!first.state.retry_waits(NOW - 1));
        assert!(!first.state.retry_waits(NOW + RETRY_COOLDOWN_MS));
    }

    #[test]
    fn two_strikes_with_nothing_confirmed_fall_back_to_the_built_in_bundle() {
        let mut state = OtaState::new(FP);
        state.active = Some(bundle("200-a"));
        state.active_served = true;
        state.served_in_front = true;
        let first = plan_launch(Some(state), FP, &embedded(), &all_exist, NOW);
        assert_eq!(first.source, Source::Embedded);
        assert_eq!(first.state.active, None);
        assert!(!first.state.active_confirmed);
        assert!(first.state.blocked.is_empty());

        let mut retry = plan_launch(
            Some(first.state),
            FP,
            &embedded(),
            &all_exist,
            NOW + RETRY_COOLDOWN_MS,
        );
        assert_eq!(retry.source, Source::Ota(bundle("200-a")));
        retry.state.note_served(&retry.source);
        let launch = plan_launch(
            Some(retry.state),
            FP,
            &embedded(),
            &all_exist,
            NOW + RETRY_COOLDOWN_MS + 1,
        );
        assert_eq!(launch.source, Source::Embedded);
        assert_eq!(launch.state.blocked, vec!["200-a".to_string()]);
    }

    #[test]
    fn a_state_file_from_before_strikes_reads() {
        let mut old = serde_json::to_value(OtaState::new(FP)).expect("json");
        let object = old.as_object_mut().expect("object");
        object.remove("activeServed");
        object.remove("strike");
        object.remove("servedForegroundMs");
        object.remove("servedInFront");
        let bytes = serde_json::to_vec(&old).expect("bytes");
        assert_eq!(OtaState::from_json(&bytes, FP), OtaState::new(FP));
    }

    #[test]
    fn a_new_store_build_drops_everything_from_the_old_fingerprint() {
        let mut state = OtaState::new("fingerprint-old");
        state.active = Some(bundle("200-a"));
        state.active_confirmed = true;
        state.blocked = vec!["150-x".into()];
        let launch = plan_launch(Some(state), FP, &embedded(), &all_exist, NOW);
        assert_eq!(launch.source, Source::Embedded);
        assert_eq!(launch.state, OtaState::new(FP));
        let on_disk = vec!["200-a".to_string()];
        assert_eq!(garbage(&launch.state, &on_disk), vec!["200-a"]);
    }

    #[test]
    fn a_built_in_bundle_at_least_as_new_wins() {
        let newer_embedded = BundleRef::parse("250-embedded").expect("id");
        let mut state = OtaState::new(FP);
        state.active = Some(bundle("200-a"));
        state.active_confirmed = true;
        state.pending = Some(bundle("220-b"));
        let launch = plan_launch(Some(state), FP, &newer_embedded, &all_exist, NOW);
        assert_eq!(launch.source, Source::Embedded);
        assert_eq!(launch.state.active, None);
        assert_eq!(launch.state.pending, None);
        assert!(launch.state.kept_ids().is_empty());
    }

    #[test]
    fn a_missing_folder_falls_back_instead_of_serving_nothing() {
        let mut state = OtaState::new(FP);
        state.previous = Some(bundle("200-a"));
        state.active = Some(bundle("300-b"));
        state.active_confirmed = true;
        let only_a = |id: &str| id == "200-a";
        let launch = plan_launch(Some(state.clone()), FP, &embedded(), &only_a, NOW);
        assert_eq!(launch.source, Source::Ota(bundle("200-a")));
        assert!(launch.state.active_confirmed);
        assert!(launch.state.blocked.is_empty());

        // A lost folder says nothing about whether the bundle works, even
        // before it was confirmed: roll back, but never block, so the same
        // id can be downloaded again.
        state.active_confirmed = false;
        state.active_served = true;
        let launch = plan_launch(Some(state), FP, &embedded(), &only_a, NOW);
        assert_eq!(launch.source, Source::Ota(bundle("200-a")));
        assert!(launch.state.active_confirmed);
        assert!(
            launch.state.blocked.is_empty(),
            "{:?}",
            launch.state.blocked
        );
        assert_eq!(launch.rolled_back, None);
        assert_eq!(launch.state.newest(&embedded()).id, "200-a");
    }

    #[test]
    fn garbage_keeps_active_previous_and_pending_only() {
        let mut state = OtaState::new(FP);
        state.previous = Some(bundle("200-a"));
        state.active = Some(bundle("300-b"));
        state.pending = Some(bundle("400-c"));
        let on_disk: Vec<String> = ["100-old", "200-a", "300-b", "400-c", "350-dropped"]
            .into_iter()
            .map(String::from)
            .collect();
        let mut gone = garbage(&state, &on_disk);
        gone.sort_unstable();
        assert_eq!(gone, vec!["100-old", "350-dropped"]);
    }

    #[test]
    fn the_newest_counts_built_in_active_and_staged() {
        let mut state = OtaState::new(FP);
        assert_eq!(state.newest(&embedded()), embedded());
        state.active = Some(bundle("200-a"));
        assert_eq!(state.newest(&embedded()).id, "200-a");
        state.pending = Some(bundle("300-b"));
        assert_eq!(state.newest(&embedded()).id, "300-b");
    }

    #[test]
    fn an_unreadable_state_file_starts_over() {
        assert_eq!(OtaState::from_json(b"{not json", FP), OtaState::new(FP));
        let mut future = serde_json::to_value(OtaState::new(FP)).expect("json");
        future["version"] = serde_json::json!(99);
        let bytes = serde_json::to_vec(&future).expect("bytes");
        assert_eq!(OtaState::from_json(&bytes, FP), OtaState::new(FP));
    }

    #[test]
    fn blocked_ids_are_bounded() {
        let mut state = OtaState::new(FP);
        for n in 0..(MAX_BLOCKED + 5) {
            state.block(&format!("{n}-x"));
        }
        state.block("0-x");
        assert_eq!(state.blocked.len(), MAX_BLOCKED);
        assert_eq!(state.blocked.last().map(String::as_str), Some("0-x"));
    }

    #[test]
    fn apply_now_promotes_and_keeps_the_confirmed_bundle_as_previous() {
        let mut state = OtaState::new(FP);
        state.active = Some(bundle("200-a"));
        state.active_confirmed = true;
        state.pending = Some(bundle("300-b"));
        assert!(state.promote_pending(&embedded(), &all_exist));
        assert_eq!(state.active, Some(bundle("300-b")));
        assert_eq!(state.previous, Some(bundle("200-a")));
        assert!(!state.active_confirmed);
        assert!(
            !state.promote_pending(&embedded(), &all_exist),
            "nothing left"
        );
    }
}
