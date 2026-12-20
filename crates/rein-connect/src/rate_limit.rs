//! In-process rate limiting for the control plane.
//!
//! Limits are intentionally per-process. A deployment that runs several relay
//! replicas should apply the same limits at the edge; the self-hosted default
//! is one process (ADR-018). The limiter is a fixed window rather than a token
//! bucket because the API only needs "how many in the last minute/hour" and a
//! fixed window is cheap and easy to reason about.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::error::{AppError, Result};

#[derive(Debug)]
struct Bucket {
    window_start: Instant,
    /// The bucket's own window, so a sweep never expires an hourly counter
    /// with a minute window.
    window: Duration,
    count: u32,
}

/// The shortest gap between two sweeps of expired buckets.
pub const SWEEP_EVERY: Duration = Duration::from_secs(10);
/// The most counters held at once. Past it, a key the limiter has not seen
/// is refused until a sweep frees room: forgetting live counters to make
/// room would reset someone's limit.
pub const MAX_BUCKETS: usize = 200_000;

#[derive(Debug)]
struct Buckets {
    map: HashMap<String, Bucket>,
    last_sweep: Instant,
    /// Sweeps run so far, for tests.
    sweeps: u64,
}

/// Counters keyed by `bucket:key`.
#[derive(Debug)]
pub struct RateLimiter {
    buckets: Mutex<Buckets>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self {
            buckets: Mutex::new(Buckets {
                map: HashMap::new(),
                last_sweep: Instant::now(),
                sweeps: 0,
            }),
        }
    }
}

impl RateLimiter {
    /// Builds an empty limiter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Charges one request against `bucket` for `key`.
    ///
    /// A `limit` of zero disables the check. On success returns the number of
    /// requests remaining in the window.
    pub fn check(&self, bucket: &str, key: &str, limit: u32, window: Duration) -> Result<u32> {
        self.check_at(bucket, key, limit, window, Instant::now())
    }

    /// Like [`RateLimiter::check`], but a refusal says exactly how long until
    /// the window has room again, for a caller that waits instead of
    /// answering 429.
    pub fn try_check(
        &self,
        bucket: &str,
        key: &str,
        limit: u32,
        window: Duration,
    ) -> std::result::Result<u32, Duration> {
        self.try_check_at(bucket, key, limit, window, Instant::now())
    }

    fn check_at(
        &self,
        bucket: &str,
        key: &str,
        limit: u32,
        window: Duration,
        now: Instant,
    ) -> Result<u32> {
        self.try_check_at(bucket, key, limit, window, now)
            .map_err(|retry| AppError::rate_limited(retry.as_secs().max(1)))
    }

    /// [`RateLimiter::try_check`] at a given time. The relay's activity cap
    /// passes tokio's clock, so a test with paused time moves its window.
    pub(crate) fn try_check_at(
        &self,
        bucket: &str,
        key: &str,
        limit: u32,
        window: Duration,
        now: Instant,
    ) -> std::result::Result<u32, Duration> {
        if limit == 0 {
            return Ok(u32::MAX);
        }
        let composite = format!("{bucket}:{key}");
        let mut buckets = self.buckets.lock().expect("rate limiter poisoned");

        // Expired counters are swept on a timer, each by its own window, so
        // a long-lived process does not grow when clients rotate addresses
        // and a busy one does not walk the whole map per request (ADR-127).
        // Only the timer sweeps: a full map refuses new keys below, so it
        // stays bounded without a scan per request.
        if now.saturating_duration_since(buckets.last_sweep) >= SWEEP_EVERY {
            buckets.last_sweep = now;
            buckets.sweeps += 1;
            buckets.map.retain(|_, bucket| {
                now.saturating_duration_since(bucket.window_start) < bucket.window
            });
        }
        if !buckets.map.contains_key(&composite) && buckets.map.len() >= MAX_BUCKETS {
            tracing::warn!(bucket, "rate limiter is full; refusing a new key");
            return Err(SWEEP_EVERY);
        }

        let entry = buckets.map.entry(composite).or_insert(Bucket {
            window_start: now,
            window,
            count: 0,
        });
        entry.window = window;
        if now.saturating_duration_since(entry.window_start) >= window {
            entry.window_start = now;
            entry.count = 0;
        }
        if entry.count >= limit {
            let elapsed = now.saturating_duration_since(entry.window_start);
            return Err(window.saturating_sub(elapsed).max(Duration::from_millis(1)));
        }
        entry.count += 1;
        Ok(limit.saturating_sub(entry.count))
    }

    /// Counters held, for tests.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.buckets.lock().unwrap().map.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_requests_within_a_window() {
        let limiter = RateLimiter::new();
        assert!(
            limiter
                .check("b", "1.2.3.4", 2, Duration::from_secs(60))
                .is_ok()
        );
        assert!(
            limiter
                .check("b", "1.2.3.4", 2, Duration::from_secs(60))
                .is_ok()
        );
        let error = limiter
            .check("b", "1.2.3.4", 2, Duration::from_secs(60))
            .unwrap_err();
        assert_eq!(error.status().as_u16(), 429);
        // A different key has its own counter.
        assert!(
            limiter
                .check("b", "5.6.7.8", 2, Duration::from_secs(60))
                .is_ok()
        );
    }

    #[test]
    fn a_refusal_says_how_long_until_the_window_has_room() {
        let limiter = RateLimiter::new();
        let minute = Duration::from_secs(60);
        let start = Instant::now();
        assert_eq!(limiter.try_check_at("a", "m", 1, minute, start), Ok(0));
        let later = start + Duration::from_millis(45_500);
        assert_eq!(
            limiter.try_check_at("a", "m", 1, minute, later),
            Err(Duration::from_millis(14_500))
        );
        // The HTTP form rounds the same wait to whole seconds.
        let error = limiter.check_at("a", "m", 1, minute, later).unwrap_err();
        assert_eq!(error.status().as_u16(), 429);
        assert_eq!(
            limiter.try_check_at("a", "m", 1, minute, start + minute),
            Ok(0)
        );
    }

    #[test]
    fn zero_disables_the_limit() {
        let limiter = RateLimiter::new();
        for _ in 0..100 {
            assert!(limiter.check("b", "k", 0, Duration::from_secs(60)).is_ok());
        }
    }

    #[test]
    fn a_sweep_never_resets_an_hourly_counter_with_a_minute_window() {
        let limiter = RateLimiter::new();
        let hour = Duration::from_secs(3600);
        let minute = Duration::from_secs(60);
        let start = Instant::now();
        limiter.check_at("pair", "a", 2, hour, start).unwrap();
        limiter.check_at("pair", "a", 2, hour, start).unwrap();
        // Enough addresses to make the old per-request prune run too.
        for index in 0..20_000 {
            limiter
                .check_at("auth", &format!("k{index}"), 10, minute, start)
                .unwrap();
        }
        // Five minutes later a minute-window request triggers a sweep.
        let later = start + Duration::from_secs(300);
        limiter.check_at("auth", "b", 10, minute, later).unwrap();
        assert!(
            limiter.check_at("pair", "a", 2, hour, later).is_err(),
            "the hourly limit must survive the sweep"
        );
    }

    #[test]
    fn expired_counters_are_swept_on_a_timer() {
        let limiter = RateLimiter::new();
        let minute = Duration::from_secs(60);
        let start = Instant::now();
        for index in 0..1_000 {
            limiter
                .check_at(
                    "auth",
                    &format!("10.0.{}.{}", index / 256, index % 256),
                    5,
                    minute,
                    start,
                )
                .unwrap();
        }
        assert_eq!(limiter.len(), 1_000);
        let later = start + minute + SWEEP_EVERY;
        limiter.check_at("auth", "fresh", 5, minute, later).unwrap();
        assert_eq!(limiter.len(), 1);
    }

    #[test]
    fn a_full_limiter_refuses_new_keys_but_keeps_counting_known_ones() {
        let limiter = RateLimiter::new();
        let minute = Duration::from_secs(60);
        let now = Instant::now();
        {
            let mut buckets = limiter.buckets.lock().unwrap();
            for index in 0..MAX_BUCKETS {
                buckets.map.insert(
                    format!("auth:{index}"),
                    Bucket {
                        window_start: now,
                        window: minute,
                        count: 1,
                    },
                );
            }
        }
        assert!(limiter.check_at("auth", "new", 5, minute, now).is_err());
        assert!(limiter.check_at("auth", "7", 5, minute, now).is_ok());
        assert_eq!(limiter.len(), MAX_BUCKETS);
    }

    #[test]
    fn a_full_limiter_is_not_swept_per_request() {
        let limiter = RateLimiter::new();
        let minute = Duration::from_secs(60);
        let now = Instant::now();
        {
            let mut buckets = limiter.buckets.lock().unwrap();
            for index in 0..MAX_BUCKETS {
                buckets.map.insert(
                    format!("auth:{index}"),
                    Bucket {
                        window_start: now,
                        window: minute,
                        count: 1,
                    },
                );
            }
            buckets.last_sweep = now;
        }
        for index in 0..100 {
            let _ = limiter.check_at("auth", &format!("new-{index}"), 5, minute, now);
        }
        assert_eq!(limiter.buckets.lock().unwrap().sweeps, 0);
        // The timer still sweeps once its gap has passed.
        let _ = limiter.check_at("auth", "later", 5, minute, now + SWEEP_EVERY);
        assert_eq!(limiter.buckets.lock().unwrap().sweeps, 1);
    }
}
