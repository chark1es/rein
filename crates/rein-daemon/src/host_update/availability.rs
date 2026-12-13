//! The newest release a standalone `reind` would install, cached (ADR-138).
//!
//! Every `Hello` reports it in [`rein_protocol::SelfUpdate::available_version`],
//! so a phone whose own build lags behind still sees that a machine can
//! update. The answer comes from the same release feed as the update itself
//! ([`super::standalone::Releases::latest`]) and is kept, so a connection
//! never waits for the feed and connections never add requests to it:
//!
//! - one check shortly after startup ([`STARTUP_DELAY`]), because a restart
//!   is when the running version changes;
//! - then on demand: a `Hello` that finds the answer older than
//!   [`FRESH_FOR`] (six hours, the order of a release cadence and of the
//!   desktop app's four-hour check) starts one check in the background and
//!   reports what is known now; the next probe sees the new answer. A machine
//!   nobody looks at never asks again;
//! - a failed check keeps the last answer and is retried after
//!   [`RETRY_AFTER`], so an offline machine asks at most twice an hour;
//! - a preparation's own check of the feed refreshes it too.
//!
//! Only a release this machine can install counts: one whose metadata lists
//! this target's archive, `SHA256SUMS` and its signature
//! ([`Releases::installable`], the same check a preparation makes). A tag
//! still uploading, or one with no build for this platform, is not offered.
//!
//! When the answer changes, [`ReleaseCheck::watch`]'s listener hears it, so
//! connected clients learn of a release found after they connected.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use tokio::time::Instant;

use super::AvailableListener;
use super::standalone::Releases;
use crate::update::{self, ReleaseInfo};

/// How long a successful answer is kept.
pub const FRESH_FOR: Duration = Duration::from_secs(6 * 60 * 60);

/// How long after a failed check the next one may start.
pub const RETRY_AFTER: Duration = Duration::from_secs(30 * 60);

/// How long after startup the first check runs, so it never competes with
/// the daemon coming up.
pub const STARTUP_DELAY: Duration = Duration::from_secs(30);

#[derive(Default)]
struct State {
    /// The newest version the feed published, as last read.
    latest: Option<String>,
    /// When the last check ended, and whether it failed.
    checked: Option<(Instant, bool)>,
    /// A check runs now.
    in_flight: bool,
}

/// The cached answer of one machine's release feed.
pub struct ReleaseCheck {
    releases: Arc<dyn Releases>,
    running: String,
    state: Mutex<State>,
    /// Told the newer release whenever it changes.
    listener: OnceLock<AvailableListener>,
}

impl ReleaseCheck {
    /// A check of `releases` for a daemon running `running`.
    pub fn new(releases: Arc<dyn Releases>, running: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            releases,
            running: running.into(),
            state: Mutex::new(State::default()),
            listener: OnceLock::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The newer release known now, if any. Never waits for the feed.
    pub fn known(&self) -> Option<String> {
        Self::newer(&self.lock(), &self.running)
    }

    fn newer(state: &State, running: &str) -> Option<String> {
        state
            .latest
            .clone()
            .filter(|latest| update::is_newer(latest, running))
    }

    /// Tells `listener` the newer release each time it changes. The first
    /// listener stays; a service sets one.
    pub fn watch(&self, listener: AvailableListener) {
        let _ = self.listener.set(listener);
    }

    /// Stores what the feed said, and tells the listener when that changed
    /// what this machine offers. A release this machine cannot install
    /// counts as none.
    /// `ends_check` when this is the end of the check `in_flight` marks.
    fn settle(&self, outcome: Option<&ReleaseInfo>, failed: bool, ends_check: bool) {
        let usable = outcome.and_then(|release| match self.releases.installable(release) {
            Ok(()) => Some(release.version.clone()),
            Err(error) => {
                tracing::debug!(
                    version = %release.version,
                    error = %format!("{error:#}"),
                    "the newest release cannot be installed here"
                );
                None
            }
        });
        let (before, after) = {
            let mut state = self.lock();
            let before = Self::newer(&state, &self.running);
            if ends_check {
                state.in_flight = false;
            }
            if !failed {
                state.latest = usable;
            }
            state.checked = Some((Instant::now(), failed));
            (before, Self::newer(&state, &self.running))
        };
        if before != after
            && let Some(listener) = self.listener.get()
        {
            listener(after);
        }
    }

    /// Whether a check should start now.
    fn due(state: &State, now: Instant) -> bool {
        if state.in_flight {
            return false;
        }
        match state.checked {
            None => true,
            Some((at, failed)) => {
                now.saturating_duration_since(at) >= if failed { RETRY_AFTER } else { FRESH_FOR }
            }
        }
    }

    /// [`Self::known`], and one check in the background when the answer is
    /// stale. Outside a Tokio runtime nothing is started.
    pub fn available(self: &Arc<Self>) -> Option<String> {
        let start = {
            let mut state = self.lock();
            let due = Self::due(&state, Instant::now());
            let runtime = tokio::runtime::Handle::try_current().ok();
            match runtime {
                Some(runtime) if due => {
                    state.in_flight = true;
                    Some(runtime)
                }
                _ => None,
            }
        };
        if let Some(runtime) = start {
            let check = Arc::clone(self);
            runtime.spawn(async move { check.run().await });
        }
        self.known()
    }

    /// Checks now unless a check runs or the answer is fresh. Returns
    /// whether a check ran.
    pub async fn refresh(&self) -> bool {
        {
            let mut state = self.lock();
            if !Self::due(&state, Instant::now()) {
                return false;
            }
            state.in_flight = true;
        }
        self.run().await;
        true
    }

    /// Runs one check; the caller set `in_flight`.
    async fn run(&self) {
        match self.releases.latest().await {
            Ok(release) => self.settle(Some(&release), false, true),
            Err(error) => {
                tracing::debug!(error = %format!("{error:#}"), "release check failed");
                self.settle(None, true, true);
            }
        }
    }

    /// What a preparation just read from the feed. A check running meanwhile
    /// still clears its own flag when it ends.
    pub fn record(&self, release: &ReleaseInfo) {
        self.settle(Some(release), false, false);
    }

    /// The first check, [`STARTUP_DELAY`] after startup.
    pub fn spawn_startup(self: &Arc<Self>) {
        let check = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(STARTUP_DELAY).await;
            check.refresh().await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::ReleaseInfo;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Feed {
        version: Mutex<Option<String>>,
        calls: AtomicUsize,
        /// The release lists this target's archive and signed checksums.
        complete: Mutex<bool>,
    }

    impl Feed {
        fn new(version: Option<&str>) -> Arc<Self> {
            Arc::new(Self {
                version: Mutex::new(version.map(str::to_owned)),
                calls: AtomicUsize::new(0),
                complete: Mutex::new(true),
            })
        }

        fn incomplete(&self) {
            *self.complete.lock().unwrap() = false;
        }

        fn set(&self, version: Option<&str>) {
            *self.version.lock().unwrap() = version.map(str::to_owned);
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl Releases for Feed {
        async fn latest(&self) -> anyhow::Result<ReleaseInfo> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let version = self.version.lock().unwrap().clone();
            match version {
                Some(version) => Ok(ReleaseInfo {
                    version,
                    assets: Default::default(),
                }),
                None => Err(anyhow::anyhow!("offline")),
            }
        }

        fn installable(&self, release: &ReleaseInfo) -> anyhow::Result<()> {
            if *self.complete.lock().unwrap() {
                Ok(())
            } else {
                anyhow::bail!("release {} has no SHA256SUMS.sig", release.version)
            }
        }

        async fn binary(&self, _release: &ReleaseInfo) -> anyhow::Result<Vec<u8>> {
            unreachable!("the check never downloads")
        }
    }

    fn release(version: &str) -> ReleaseInfo {
        ReleaseInfo {
            version: version.to_owned(),
            assets: Default::default(),
        }
    }

    /// A listener that keeps what it heard.
    fn heard() -> (AvailableListener, Arc<Mutex<Vec<Option<String>>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&log);
        let listener: AvailableListener = Arc::new(move |version| {
            sink.lock().unwrap().push(version);
        });
        (listener, log)
    }

    /// Lets spawned checks finish.
    async fn settle() {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_hello_reports_what_is_known_and_checks_in_the_background() {
        let feed = Feed::new(Some("2.6.0"));
        let check = ReleaseCheck::new(feed.clone(), "2.5.0");
        // The first hello never waits for the feed.
        assert_eq!(check.available(), None);
        settle().await;
        assert_eq!(feed.calls(), 1);
        // The next one reads the cached answer without asking again.
        assert_eq!(check.available().as_deref(), Some("2.6.0"));
        assert_eq!(check.available().as_deref(), Some("2.6.0"));
        settle().await;
        assert_eq!(feed.calls(), 1, "connections add no requests");
    }

    #[tokio::test(start_paused = true)]
    async fn the_answer_is_kept_for_six_hours() {
        let feed = Feed::new(Some("2.6.0"));
        let check = ReleaseCheck::new(feed.clone(), "2.5.0");
        assert!(check.refresh().await);
        feed.set(Some("2.7.0"));
        tokio::time::advance(FRESH_FOR - Duration::from_secs(1)).await;
        assert_eq!(check.available().as_deref(), Some("2.6.0"));
        settle().await;
        assert_eq!(feed.calls(), 1);
        tokio::time::advance(Duration::from_secs(1)).await;
        // Stale: this hello still says the old answer, the next the new one.
        assert_eq!(check.available().as_deref(), Some("2.6.0"));
        settle().await;
        assert_eq!(feed.calls(), 2);
        assert_eq!(check.available().as_deref(), Some("2.7.0"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_check_keeps_the_last_answer_and_retries_later() {
        let feed = Feed::new(Some("2.6.0"));
        let check = ReleaseCheck::new(feed.clone(), "2.5.0");
        check.refresh().await;
        feed.set(None);
        tokio::time::advance(FRESH_FOR).await;
        assert!(check.refresh().await);
        assert_eq!(
            check.known().as_deref(),
            Some("2.6.0"),
            "kept through a failure"
        );
        // Not again before the retry time.
        tokio::time::advance(RETRY_AFTER - Duration::from_secs(1)).await;
        assert!(!check.refresh().await);
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(check.refresh().await);
        assert_eq!(feed.calls(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_newer_release_is_reported() {
        let feed = Feed::new(Some("2.5.0"));
        let check = ReleaseCheck::new(feed.clone(), "2.5.0");
        check.refresh().await;
        assert_eq!(check.known(), None, "the running version is not an update");
        let older = ReleaseCheck::new(Feed::new(Some("2.4.0")), "2.5.0");
        older.refresh().await;
        assert_eq!(older.known(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_preparation_refreshes_the_answer() {
        let feed = Feed::new(Some("2.6.0"));
        let check = ReleaseCheck::new(feed.clone(), "2.5.0");
        check.record(&release("2.6.1"));
        assert_eq!(check.available().as_deref(), Some("2.6.1"));
        settle().await;
        assert_eq!(feed.calls(), 0, "the preparation's read counts as a check");
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_check_runs_after_startup() {
        let feed = Feed::new(Some("2.6.0"));
        let check = ReleaseCheck::new(feed.clone(), "2.5.0");
        check.spawn_startup();
        settle().await;
        assert_eq!(feed.calls(), 0);
        tokio::time::advance(STARTUP_DELAY).await;
        settle().await;
        assert_eq!(feed.calls(), 1);
        assert_eq!(check.known().as_deref(), Some("2.6.0"));
    }

    #[test]
    fn outside_a_runtime_nothing_starts() {
        let feed = Feed::new(Some("2.6.0"));
        let check = ReleaseCheck::new(feed.clone(), "2.5.0");
        assert_eq!(check.available(), None);
        assert_eq!(feed.calls(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_release_without_this_targets_signed_build_is_not_offered() {
        let feed = Feed::new(Some("2.6.0"));
        feed.incomplete();
        let check = ReleaseCheck::new(feed.clone(), "2.5.0");
        assert!(check.refresh().await);
        assert_eq!(check.known(), None, "a tag still uploading is no update");
        // A preparation that reads the same release finds the same.
        check.record(&release("2.6.0"));
        assert_eq!(check.known(), None);
        // Once the assets are up, the next check offers it.
        *feed.complete.lock().unwrap() = true;
        tokio::time::advance(FRESH_FOR).await;
        assert!(check.refresh().await);
        assert_eq!(check.known().as_deref(), Some("2.6.0"));
    }

    #[tokio::test(start_paused = true)]
    async fn the_listener_hears_each_change_and_only_changes() {
        let feed = Feed::new(Some("2.6.0"));
        let check = ReleaseCheck::new(feed.clone(), "2.5.0");
        let (listener, log) = heard();
        check.watch(listener);
        check.refresh().await;
        assert_eq!(*log.lock().unwrap(), vec![Some("2.6.0".to_owned())]);
        // The same answer again says nothing.
        check.record(&release("2.6.0"));
        assert_eq!(log.lock().unwrap().len(), 1);
        // A failure keeps the answer, so nothing changes.
        feed.set(None);
        tokio::time::advance(FRESH_FOR).await;
        check.refresh().await;
        assert_eq!(log.lock().unwrap().len(), 1);
        // A newer one, then one this machine cannot install.
        check.record(&release("2.7.0"));
        feed.incomplete();
        check.record(&release("2.8.0"));
        assert_eq!(
            *log.lock().unwrap(),
            vec![Some("2.6.0".to_owned()), Some("2.7.0".to_owned()), None]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_check_found_after_a_hello_is_announced() {
        let feed = Feed::new(Some("2.6.0"));
        let check = ReleaseCheck::new(feed.clone(), "2.5.0");
        let (listener, log) = heard();
        check.watch(listener);
        // The hello reports nothing yet and starts the check.
        assert_eq!(check.available(), None);
        settle().await;
        assert_eq!(*log.lock().unwrap(), vec![Some("2.6.0".to_owned())]);
    }
}
