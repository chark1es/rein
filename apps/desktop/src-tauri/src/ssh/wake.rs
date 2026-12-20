//! Noticing that this computer woke from sleep, so every SSH forward that is
//! up gets checked at once (`Forward::reconnect`), not only when the view
//! asks: the view offers Reconnect only while a forward waits, and a tunnel
//! whose `ssh` survived the sleep can look up with nothing behind it.
//!
//! The signal is the wall clock jumping: a thread pauses for [`TICK`] at a
//! time, and when the wall clock says far more than that passed, the computer
//! was suspended in between. Linux, macOS and Windows all stop running
//! threads while suspended and move the wall clock on when they resume, so
//! one watcher, with no system API, works on every desktop rein runs on, and
//! fires within one tick of the resume. A wall clock set forward by hand or
//! by time sync reads as a wake too; that costs one health check per forward
//! and keeps every forward that still answers.

use std::time::{Duration, SystemTime};

/// How long the watcher pauses between looks at the clock.
pub const TICK: Duration = Duration::from_secs(5);

/// How much longer than a tick the wall clock must have moved to count as a
/// sleep: well past any scheduling delay on a busy computer, and well short
/// of a sleep long enough to break a tunnel.
pub const SLACK: Duration = Duration::from_secs(10);

/// Whether a pause of `tick` that took `wall` by the wall clock had a sleep
/// in it. A clock that went back (`None`) is no sleep.
pub fn slept(tick: Duration, wall: Option<Duration>) -> bool {
    wall.is_some_and(|wall| wall > tick.saturating_add(SLACK))
}

/// Watches for sleeps until `pause` says to stop: `pause` waits a tick and
/// returns whether to stop, `now` reads the wall clock, and `woke` runs once
/// per sleep found.
pub fn watch(
    tick: Duration,
    mut now: impl FnMut() -> SystemTime,
    mut pause: impl FnMut(Duration) -> bool,
    mut woke: impl FnMut(),
) {
    let mut last = now();
    loop {
        if pause(tick) {
            return;
        }
        let current = now();
        if slept(tick, current.duration_since(last).ok()) {
            woke();
        }
        last = current;
    }
}

/// Starts the watcher for the life of the app; `woke` runs after each sleep.
pub fn spawn(woke: impl FnMut() + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("rein-ssh-wake".to_owned())
        .spawn(move || {
            watch(
                TICK,
                SystemTime::now,
                |tick| {
                    std::thread::sleep(tick);
                    false
                },
                woke,
            );
        })
        .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_jump_in_the_wall_clock_is_a_sleep_and_a_late_tick_is_not() {
        let tick = Duration::from_secs(5);
        assert!(!slept(tick, Some(Duration::from_secs(5))));
        // A busy computer runs the tick late.
        assert!(!slept(tick, Some(Duration::from_secs(12))));
        assert!(slept(tick, Some(Duration::from_secs(16))));
        assert!(slept(tick, Some(Duration::from_secs(3600))));
        // The clock was set back.
        assert!(!slept(tick, None));
    }

    /// Runs [`watch`] over wall-clock readings `at` (seconds), one per
    /// tick; returns after which readings `woke` ran.
    fn wakes(at: &[u64]) -> Vec<usize> {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let reading = Cell::new(0);
        let woken = std::cell::RefCell::new(Vec::new());
        watch(
            TICK,
            || {
                let index = reading.get();
                reading.set(index + 1);
                start + Duration::from_secs(at[index])
            },
            |_| reading.get() >= at.len(),
            || woken.borrow_mut().push(reading.get() - 1),
        );
        woken.into_inner()
    }

    #[test]
    fn the_watcher_fires_once_per_sleep() {
        // Ticks of 5 s, an hour asleep after the third, a clock set back
        // after the fifth, then a short nap.
        assert_eq!(wakes(&[0, 5, 10, 3610, 3615, 3000, 3005, 3030]), [3, 7]);
        assert!(wakes(&[0, 5, 10, 15]).is_empty());
    }
}
