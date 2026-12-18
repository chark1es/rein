//! When to reload the main window's page after its process died (ADR-220,
//! `renderer`). Std only, so it is tested without a webview.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How long after a death the page is reloaded.
pub const RELOAD_DELAY: Duration = Duration::from_secs(1);

/// The window [`RELOADS_PER_WINDOW`] counts reloads in.
pub const RELOAD_WINDOW: Duration = Duration::from_secs(60);

/// Reloads allowed in any [`RELOAD_WINDOW`] before the next one waits.
pub const RELOADS_PER_WINDOW: usize = 3;

/// What to do about one death of the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recovery {
    /// When to reload the page.
    pub reload_at: Instant,
    /// Whether the page crashed so often that the reload waits: show the
    /// recovering page until then.
    pub show_recovering: bool,
}

/// When to reload the main page after its process died.
#[derive(Debug, Default)]
pub struct ReloadPolicy {
    /// When each recent reload was scheduled for, oldest first.
    recent: VecDeque<Instant>,
    /// A reload is scheduled and has not run yet.
    pending: bool,
}

impl ReloadPolicy {
    /// The page's process died at `now`. `None` when a reload is already
    /// scheduled: that one brings the page back.
    pub fn on_death(&mut self, now: Instant) -> Option<Recovery> {
        if self.pending {
            return None;
        }
        while self
            .recent
            .front()
            .is_some_and(|oldest| now.saturating_duration_since(*oldest) >= RELOAD_WINDOW)
        {
            self.recent.pop_front();
        }
        let mut reload_at = now + RELOAD_DELAY;
        let mut show_recovering = false;
        if self.recent.len() >= RELOADS_PER_WINDOW {
            let oldest_counted = self.recent[self.recent.len() - RELOADS_PER_WINDOW];
            let free_at = oldest_counted + RELOAD_WINDOW;
            if free_at > reload_at {
                reload_at = free_at;
                show_recovering = true;
            }
        }
        self.recent.push_back(reload_at);
        self.pending = true;
        Some(Recovery {
            reload_at,
            show_recovering,
        })
    }

    /// The scheduled reload ran.
    pub fn reloaded(&mut self) {
        self.pending = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_death_reloads_after_a_short_delay() {
        let now = Instant::now();
        let mut policy = ReloadPolicy::default();
        assert_eq!(
            policy.on_death(now),
            Some(Recovery {
                reload_at: now + RELOAD_DELAY,
                show_recovering: false,
            })
        );
    }

    #[test]
    fn a_second_death_before_the_reload_schedules_nothing_more() {
        let now = Instant::now();
        let mut policy = ReloadPolicy::default();
        assert!(policy.on_death(now).is_some());
        assert_eq!(policy.on_death(now + Duration::from_millis(10)), None);
        policy.reloaded();
        assert!(policy.on_death(now + Duration::from_secs(2)).is_some());
    }

    #[test]
    fn a_page_that_keeps_crashing_waits_for_the_window_and_is_never_left_dead() {
        // t3code #37240's repro: four crashes in a row.
        let start = Instant::now();
        let mut policy = ReloadPolicy::default();
        let mut now = start;
        let mut last = None;
        for _ in 0..RELOADS_PER_WINDOW {
            let recovery = policy.on_death(now).expect("a reload");
            assert!(!recovery.show_recovering);
            policy.reloaded();
            now = recovery.reload_at + Duration::from_millis(100);
            last = Some(recovery.reload_at);
        }
        let fourth = policy.on_death(now).expect("still reloaded, later");
        assert!(fourth.show_recovering, "a quiet page while it waits");
        assert_eq!(fourth.reload_at, start + RELOAD_DELAY + RELOAD_WINDOW);
        assert!(fourth.reload_at > last.unwrap());
        policy.reloaded();
        // Long after, the old crashes no longer count.
        let later = start + RELOAD_WINDOW * 5;
        let recovery = policy.on_death(later).unwrap();
        assert_eq!(recovery.reload_at, later + RELOAD_DELAY);
        assert!(!recovery.show_recovering);
    }
}
