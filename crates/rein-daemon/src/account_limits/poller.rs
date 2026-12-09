//! When the daemon reads every account in the background (ADR-065).
//!
//! Like T3 Code's provider-status refresh: the first read comes shortly
//! after start, then one every [`AccountLimitsInterval`] (default five
//! minutes, or never). A read answers when, if ever, the sources that failed
//! in a way a retry may fix should be read again; the loop re-reads just
//! those then, as long as that comes before the next full read. The service
//! backs each failing source off (from [`RETRY_DELAY`], doubling), and never
//! asks again for a failure only the person can fix. The next full read is
//! always the last one plus the interval set *now*: a change re-plans it at
//! once, or as soon as a read that was running when it came finishes, so
//! shortening it can read at once while lengthening it never reads early.

use std::future::Future;
use std::time::Duration;

use rein_protocol::AccountLimitsInterval;
use tokio::sync::watch;
use tokio::time::Instant;

/// How long after start the first background read waits, so startup work
/// (and a daemon test that never asks) does not spawn CLIs.
pub const FIRST_POLL_DELAY: Duration = Duration::from_secs(15);

/// When a source that failed for the first time is read again; each
/// further failure in a row doubles it, up to [`MAX_RETRY_DELAY`].
pub const RETRY_DELAY: Duration = Duration::from_secs(30);

/// The longest a failing source waits for its next retry.
pub const MAX_RETRY_DELAY: Duration = Duration::from_secs(60 * 60);

/// Which read the loop asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Poll {
    /// Every source.
    Full,
    /// Only the sources that failed in the last full read.
    RetryFailed,
}

/// Runs the background reads until `interval`'s sender is dropped.
///
/// `poll` performs one read and answers how long until the failed sources
/// are due for a retry, or `None` when nothing is to be retried.
///
/// `clients` counts the connected clients. With none, nothing reads: the
/// CLIs a read starts cost the machine, and nobody would see the answer
/// (ADR-125). A client connecting resumes the schedule where it stood, so
/// the first one after a quiet spell longer than the interval reads at once.
pub async fn run<F, Fut>(
    mut interval: watch::Receiver<AccountLimitsInterval>,
    mut clients: watch::Receiver<usize>,
    first_delay: Duration,
    mut poll: F,
) where
    F: FnMut(Poll) -> Fut,
    Fut: Future<Output = Option<Duration>>,
{
    let mut next = Instant::now() + first_delay;
    let mut retry_at: Option<Instant> = None;
    let mut last_poll: Option<Instant> = None;
    loop {
        let Some(period) = interval.borrow_and_update().period() else {
            retry_at = None;
            if interval.changed().await.is_err() {
                return;
            }
            continue;
        };
        if *clients.borrow_and_update() == 0 {
            tokio::select! {
                changed = clients.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                changed = interval.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
            }
            continue;
        }
        // Re-planned from the setting as it is now, including a change made
        // while the last read was running (`changed` is not watched then).
        if let Some(last) = last_poll {
            next = last + period;
        }
        let (due, kind) = match retry_at {
            Some(retry) if retry < next => (retry, Poll::RetryFailed),
            _ => (next, Poll::Full),
        };
        tokio::select! {
            () = tokio::time::sleep_until(due) => {
                let retry = poll(kind).await;
                let now = Instant::now();
                if kind == Poll::Full {
                    last_poll = Some(now);
                }
                retry_at = retry.map(|after| now + after);
            }
            changed = interval.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            changed = clients.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// When each read happened (seconds since start) and what it was.
    type Log = Arc<Mutex<Vec<(u64, Poll)>>>;

    /// Starts the loop with `failing` deciding each read's outcome; returns
    /// the interval sender and the log of `(seconds since start, kind)`.
    fn start(
        failing: impl Fn(usize) -> Option<Duration> + Send + 'static,
    ) -> (watch::Sender<AccountLimitsInterval>, Log) {
        let (sender, receiver) = watch::channel(AccountLimitsInterval::FiveMinutes);
        let log = Arc::new(Mutex::new(Vec::new()));
        let started = Instant::now();
        let record = Arc::clone(&log);
        tokio::spawn(run(receiver, one_client(), FIRST_POLL_DELAY, move |kind| {
            let mut log = record.lock().expect("log");
            let index = log.len();
            log.push((started.elapsed().as_secs(), kind));
            let failed = failing(index);
            async move { failed }
        }));
        (sender, log)
    }

    /// One client connected for the whole test.
    fn one_client() -> watch::Receiver<usize> {
        let (sender, receiver) = watch::channel(1);
        std::mem::forget(sender);
        receiver
    }

    fn taken(log: &Log) -> Vec<(u64, Poll)> {
        log.lock().expect("log").clone()
    }

    async fn wait(seconds: u64) {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn reads_shortly_after_start_then_every_interval() {
        let (_sender, log) = start(|_| None);
        wait(14).await;
        assert!(taken(&log).is_empty());
        wait(2 + 600).await;
        assert_eq!(
            taken(&log),
            [(15, Poll::Full), (315, Poll::Full), (615, Poll::Full)]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn failed_sources_are_retried_when_the_service_asks() {
        // The first full read fails (retry in 30 s), its retry fails again
        // (backed off to 60 s), the second retry fails with a retry due only
        // after the next full read, which then comes first.
        let delays = [Some(30), Some(60), Some(400), None];
        let (_sender, log) = start(move |index| {
            delays
                .get(index)
                .copied()
                .flatten()
                .map(Duration::from_secs)
        });
        wait(15 + 300 + 1).await;
        assert_eq!(
            taken(&log),
            [
                (15, Poll::Full),
                (45, Poll::RetryFailed),
                (105, Poll::RetryFailed),
                (315, Poll::Full)
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_only_the_person_can_fix_is_not_retried() {
        let (_sender, log) = start(|_| None);
        wait(15 + 300 + 1).await;
        assert_eq!(taken(&log), [(15, Poll::Full), (315, Poll::Full)]);
    }

    #[tokio::test(start_paused = true)]
    async fn off_stops_reading_and_a_new_interval_replans_from_the_last_read() {
        let (sender, log) = start(|_| None);
        wait(16).await;
        sender.send(AccountLimitsInterval::Off).expect("send");
        wait(3600).await;
        assert_eq!(taken(&log), [(15, Poll::Full)]);
        // Back on at one minute: the last read is long past, so read now,
        // then every minute.
        sender.send(AccountLimitsInterval::OneMinute).expect("send");
        wait(61).await;
        assert_eq!(
            taken(&log),
            [(15, Poll::Full), (3616, Poll::Full), (3676, Poll::Full)]
        );
        // Fifteen minutes from the last read, not from the change.
        wait(30).await;
        sender
            .send(AccountLimitsInterval::FifteenMinutes)
            .expect("send");
        wait(900).await;
        let log = taken(&log);
        assert_eq!(log.last(), Some(&(3676 + 900, Poll::Full)));
        assert_eq!(log.len(), 4);
    }

    /// Starts the loop with every read taking `hold`; returns the interval
    /// sender and the log of when each read started.
    fn start_slow(
        first: AccountLimitsInterval,
        hold: Duration,
    ) -> (watch::Sender<AccountLimitsInterval>, Log) {
        let (sender, receiver) = watch::channel(first);
        let log = Arc::new(Mutex::new(Vec::new()));
        let started = Instant::now();
        let record = Arc::clone(&log);
        tokio::spawn(run(receiver, one_client(), FIRST_POLL_DELAY, move |kind| {
            record
                .lock()
                .expect("log")
                .push((started.elapsed().as_secs(), kind));
            async move {
                tokio::time::sleep(hold).await;
                None
            }
        }));
        (sender, log)
    }

    #[tokio::test(start_paused = true)]
    async fn an_interval_changed_during_a_read_replans_from_that_read() {
        // Five minutes, shortened to one while the first read (15 s → 45 s)
        // is still running: the next read is a minute after it ended.
        let (sender, log) = start_slow(AccountLimitsInterval::FiveMinutes, Duration::from_secs(30));
        wait(20).await;
        assert_eq!(taken(&log), [(15, Poll::Full)]);
        sender.send(AccountLimitsInterval::OneMinute).expect("send");
        wait(25 + 60 + 1).await;
        assert_eq!(taken(&log), [(15, Poll::Full), (105, Poll::Full)]);

        // Lengthened to fifteen minutes during the read at 105 s (ends at
        // 135 s): nothing a minute later, the next one fifteen after it.
        wait(10).await;
        sender
            .send(AccountLimitsInterval::FifteenMinutes)
            .expect("send");
        wait(900).await;
        assert_eq!(taken(&log).len(), 2, "never early: {:?}", taken(&log));
        wait(30).await;
        assert_eq!(taken(&log).last(), Some(&(135 + 900, Poll::Full)));
    }

    /// With no client connected nothing reads (no CLI is started); the
    /// first client after a long quiet spell gets a read at once, then the
    /// interval resumes, and it stops again when the last one leaves.
    #[tokio::test(start_paused = true)]
    async fn nothing_reads_without_a_client_and_a_client_gets_a_fresh_read() {
        let (_interval, receiver) = watch::channel(AccountLimitsInterval::FiveMinutes);
        let (clients, watching) = watch::channel(0usize);
        let log: Log = Arc::new(Mutex::new(Vec::new()));
        let started = Instant::now();
        let record = Arc::clone(&log);
        tokio::spawn(run(receiver, watching, FIRST_POLL_DELAY, move |kind| {
            record
                .lock()
                .expect("log")
                .push((started.elapsed().as_secs(), kind));
            async { None }
        }));
        wait(3600).await;
        assert!(
            taken(&log).is_empty(),
            "no client, no reads: {:?}",
            taken(&log)
        );

        clients.send_replace(1);
        wait(1).await;
        assert_eq!(taken(&log), [(3600, Poll::Full)], "a fresh read on connect");
        wait(300).await;
        assert_eq!(taken(&log).len(), 2, "then every interval");

        // A second client while the last read is recent: no extra read.
        clients.send_replace(2);
        wait(1).await;
        assert_eq!(taken(&log).len(), 2);

        clients.send_replace(0);
        wait(3600).await;
        assert_eq!(taken(&log).len(), 2, "the last client left: no more reads");
    }

    #[tokio::test(start_paused = true)]
    async fn the_loop_ends_with_its_service() {
        let (sender, log) = start(|_| None);
        drop(sender);
        wait(3600).await;
        assert!(taken(&log).is_empty());
    }
}
