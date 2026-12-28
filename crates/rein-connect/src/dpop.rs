//! DPoP-style proof of possession for rein session tokens.
//!
//! A bearer token alone is useless: every authenticated request must carry an
//! Ed25519 signature over the method, path and a recent timestamp, made with
//! the device's private key. The relay only stores the public key, so a stolen
//! token cannot be replayed from another machine (ADR-010, ADR-011).
//!
//! This is a deliberately small profile of DPoP. There is no server-issued
//! nonce and no `htm`/`htu` JWT: the proof is a header triple plus a signature,
//! because the relay already terminates TLS and only needs sender binding.

use std::collections::HashMap;
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use ed25519_dalek::{Signature, VerifyingKey};

use crate::crypto::b64_decode;
use crate::error::{AppError, Result};

/// Domain separation for proof signatures. Signature input: keeps its
/// pre-rename value for good (ADR-066).
const PROOF_DOMAIN: &str = rein_protocol::legacy::LEGACY_DPOP_DOMAIN;

/// The exact string a device signs.
///
/// `nonce` is a random per-request value. Ed25519 signatures are deterministic,
/// so without it two identical requests in the same second would produce the
/// same signature and the relay's replay cache would reject the second one.
pub fn canonical_proof(method: &str, path: &str, timestamp: i64, nonce: &str) -> String {
    format!(
        "{PROOF_DOMAIN}\n{}\n{}\n{timestamp}\n{nonce}",
        method.to_ascii_uppercase(),
        path
    )
}

/// One DPoP proof to verify.
#[derive(Clone, Copy, Debug)]
pub struct Proof<'a> {
    /// Device public key, base64url (unpadded).
    pub public_key: &'a str,
    /// HTTP method.
    pub method: &'a str,
    /// Request path without the query string.
    pub path: &'a str,
    /// Unix timestamp in seconds.
    pub timestamp: i64,
    /// Random per-request nonce.
    pub nonce: &'a str,
    /// Ed25519 signature, base64url (unpadded).
    pub signature: &'a str,
}

/// Verifies a proof with the device's stored public key.
///
/// `public_key` is base64url (unpadded); `signature` is the base64url Ed25519
/// signature over [`canonical_proof`].
pub fn verify_proof(proof: &Proof<'_>, now: DateTime<Utc>, max_skew_secs: i64) -> Result<()> {
    let Proof {
        public_key,
        method,
        path,
        timestamp,
        nonce,
        signature,
    } = *proof;
    if nonce.is_empty() || nonce.len() > 128 {
        return Err(AppError::unauthorized(
            "proof_invalid",
            "proof nonce must be 1-128 characters",
        ));
    }
    if (now.timestamp() - timestamp).abs() > max_skew_secs.max(1) {
        // How far off the device's clock is, so a person reading a log or
        // an error can fix it. A daemon re-signs with the `Date` header of
        // this answer; the hint is for people.
        let off = timestamp - now.timestamp();
        let direction = if off < 0 { "behind" } else { "ahead of" };
        return Err(AppError::new(
            axum::http::StatusCode::UNAUTHORIZED,
            "proof_stale",
            "proof timestamp is outside the allowed window",
            Some(format!(
                "This device's clock is {} s {direction} the relay's. Set it to the correct time.",
                off.unsigned_abs()
            )),
        ));
    }
    let key_bytes = b64_decode(public_key).ok_or_else(|| {
        AppError::unauthorized("invalid_device_key", "device public key is not base64")
    })?;
    let key_bytes: [u8; 32] = key_bytes
        .as_slice()
        .try_into()
        .map_err(|_| AppError::unauthorized("invalid_device_key", "device key must be 32 bytes"))?;
    let verifying = VerifyingKey::from_bytes(&key_bytes).map_err(|_| {
        AppError::unauthorized("invalid_device_key", "device public key is not Ed25519")
    })?;
    let signature_bytes = b64_decode(signature)
        .ok_or_else(|| AppError::unauthorized("invalid_proof", "proof is not base64"))?;
    let signature_bytes: [u8; 64] = signature_bytes
        .as_slice()
        .try_into()
        .map_err(|_| AppError::unauthorized("invalid_proof", "proof must be 64 bytes"))?;

    let message = canonical_proof(method, path, timestamp, nonce);
    verifying
        .verify_strict(message.as_bytes(), &Signature::from_bytes(&signature_bytes))
        .map_err(|_| AppError::unauthorized("invalid_proof", "proof signature is invalid"))
}

/// In-memory replay cache for proof signatures.
///
/// The timestamp window already bounds replay to a minute; this closes it to
/// one use per signature per process. A multi-instance deployment needs a
/// shared cache for that strict guarantee, which is documented rather than
/// silently assumed.
///
/// Proofs are remembered per device (ADR-218). A proof only verifies with its
/// own device's key, so a replay can only ever be presented for that device,
/// and one device's proofs never take room from another's: each device holds
/// at most [`REPLAY_PARTITION_CAP`] proofs, and one that sends more is refused
/// on its own (one cache for the whole relay let a single signed-in device
/// fill it and have every request relay-wide refused as a replay). Past
/// [`REPLAY_CACHE_CAP`] proofs in all, only devices holding fewer than
/// [`REPLAY_FAIR_SHARE`] are let in, from a reserve of
/// [`REPLAY_QUIET_RESERVE`]; at [`REPLAY_CACHE_HARD_CAP`] every new proof is
/// refused. The cache therefore never holds more than
/// [`REPLAY_CACHE_HARD_CAP`] proofs, about 140 MB at roughly 120 bytes each
/// (a 64-byte signature, its key and the map's own overhead), plus one
/// device id per partition, and a partition only exists while it holds a
/// proof.
///
/// A proof is remembered for as long as its timestamp would still be accepted,
/// and no longer: every second more takes room from devices that have done
/// nothing wrong. A signed-in computer sends about 16 proofs in five minutes, so
/// remembering each for five minutes filled the cache at some 18,000 computers
/// and then refused everyone.
///
/// Expired entries are swept at most once every [`REPLAY_SWEEP_SECS`], not on
/// every request: a busy relay used to walk the whole map per request once it
/// held a few thousand proofs (ADR-127). A full partition or cache refuses a
/// proof rather than forgetting one, because forgetting one would let it be
/// replayed.
#[derive(Debug)]
pub struct ReplayCache {
    inner: Mutex<ReplayState>,
    /// How long after its timestamp a proof is remembered, in seconds.
    ttl: i64,
}

impl Default for ReplayCache {
    fn default() -> Self {
        Self::for_skew(DEFAULT_SKEW_SECS)
    }
}

#[derive(Debug, Default)]
struct ReplayState {
    /// Proofs by device, then by signature, with the timestamp they carried.
    partitions: HashMap<String, HashMap<String, i64>>,
    /// Proofs held across every partition.
    total: usize,
    last_sweep: i64,
    /// Sweeps run so far, for tests.
    sweeps: u64,
}

/// The clock skew a relay accepts by default (`dpop_max_skew_secs`).
pub const DEFAULT_SKEW_SECS: i64 = 60;
/// How much longer than the accepted skew a proof is remembered: the check and
/// the cache read the clock one after the other.
pub const REPLAY_MARGIN_SECS: i64 = 10;
/// How long after its timestamp a proof is remembered at the default skew.
pub const REPLAY_TTL_SECS: i64 = DEFAULT_SKEW_SECS + REPLAY_MARGIN_SECS;
/// The shortest gap between two sweeps of expired proofs.
pub const REPLAY_SWEEP_SECS: i64 = 10;
/// Past this many proofs across every device, only quiet devices are let in.
pub const REPLAY_CACHE_CAP: usize = 1_048_576;
/// Room past [`REPLAY_CACHE_CAP`] kept for devices holding fewer than
/// [`REPLAY_FAIR_SHARE`] proofs.
pub const REPLAY_QUIET_RESERVE: usize = 131_072;
/// The most proofs held at once, ever (about 140 MB).
pub const REPLAY_CACHE_HARD_CAP: usize = REPLAY_CACHE_CAP + REPLAY_QUIET_RESERVE;
/// The most proofs one device may have remembered at once: over 13 signed
/// requests a second, every second, for the whole TTL.
pub const REPLAY_PARTITION_CAP: usize = 1_024;
/// Once the whole cache is full, a device holding fewer proofs than this is
/// still let in.
pub const REPLAY_FAIR_SHARE: usize = 64;

impl ReplayCache {
    /// A cache for a relay that accepts proofs up to `max_skew_secs` old.
    pub fn for_skew(max_skew_secs: i64) -> Self {
        Self {
            inner: Mutex::default(),
            // `verify_proof` treats a skew below a second as one.
            ttl: max_skew_secs.max(1).saturating_add(REPLAY_MARGIN_SECS),
        }
    }

    /// Records a proof made by `device` and returns `true` the first time it
    /// is seen.
    pub fn first_use(&self, device: &str, proof: &str, timestamp: i64, now: i64) -> bool {
        let mut state = self.inner.lock().expect("replay cache poisoned");
        // Only the timer sweeps: a full cache refuses new proofs below, so it
        // stays bounded without a scan per request.
        if now - state.last_sweep >= REPLAY_SWEEP_SECS {
            state.last_sweep = now;
            state.sweeps += 1;
            let mut total = 0;
            state.partitions.retain(|_, seen| {
                seen.retain(|_, seen_at| seen_at.saturating_add(self.ttl) >= now);
                total += seen.len();
                !seen.is_empty()
            });
            state.total = total;
        }
        let held = state.partitions.get(device).map_or(0, HashMap::len);
        if state
            .partitions
            .get(device)
            .is_some_and(|seen| seen.contains_key(proof))
        {
            return false;
        }
        if held >= REPLAY_PARTITION_CAP {
            tracing::warn!(
                "a device sent more signed requests than the replay cache holds for it; refusing a proof"
            );
            return false;
        }
        if state.total >= REPLAY_CACHE_HARD_CAP {
            tracing::warn!("proof replay cache is full; refusing a proof");
            return false;
        }
        if state.total >= REPLAY_CACHE_CAP && held >= REPLAY_FAIR_SHARE {
            tracing::warn!("proof replay cache is nearly full; refusing a busy device's proof");
            return false;
        }
        state
            .partitions
            .entry(device.to_string())
            .or_default()
            .insert(proof.to_string(), timestamp);
        state.total += 1;
        true
    }

    /// Number of cached proofs.
    pub fn len(&self) -> usize {
        self.inner.lock().expect("replay cache poisoned").total
    }

    /// Whether the cache holds no proofs.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signer as _, SigningKey};

    use super::*;
    use crate::crypto::b64;

    fn proof_for(seed: [u8; 32], method: &str, path: &str, ts: i64) -> (String, String) {
        let signing = SigningKey::from_bytes(&seed);
        let message = canonical_proof(method, path, ts, "nonce-1");
        let signature = signing.sign(message.as_bytes());
        (
            b64(signing.verifying_key().as_bytes()),
            b64(&signature.to_bytes()),
        )
    }

    fn check(
        key: &str,
        method: &str,
        path: &str,
        ts: i64,
        nonce: &str,
        signature: &str,
    ) -> Result<()> {
        verify_proof(
            &Proof {
                public_key: key,
                method,
                path,
                timestamp: ts,
                nonce,
                signature,
            },
            Utc::now(),
            60,
        )
    }

    #[test]
    fn a_valid_proof_passes() {
        let ts = Utc::now().timestamp();
        let (key, proof) = proof_for([4u8; 32], "GET", "/v1/me", ts);
        check(&key, "GET", "/v1/me", ts, "nonce-1", &proof).unwrap();
    }

    #[test]
    fn method_path_timestamp_nonce_and_key_are_all_bound() {
        let ts = Utc::now().timestamp();
        let (key, proof) = proof_for([4u8; 32], "GET", "/v1/me", ts);
        assert_eq!(
            check(&key, "POST", "/v1/me", ts, "nonce-1", &proof)
                .unwrap_err()
                .body()
                .code,
            "invalid_proof"
        );
        assert_eq!(
            check(&key, "GET", "/v1/devices", ts, "nonce-1", &proof)
                .unwrap_err()
                .body()
                .code,
            "invalid_proof"
        );
        assert_eq!(
            check(&key, "GET", "/v1/me", ts + 1, "nonce-1", &proof)
                .unwrap_err()
                .body()
                .code,
            "invalid_proof"
        );
        assert_eq!(
            check(&key, "GET", "/v1/me", ts, "nonce-2", &proof)
                .unwrap_err()
                .body()
                .code,
            "invalid_proof"
        );
        let (other_key, _) = proof_for([5u8; 32], "GET", "/v1/me", ts);
        assert_eq!(
            check(&other_key, "GET", "/v1/me", ts, "nonce-1", &proof)
                .unwrap_err()
                .body()
                .code,
            "invalid_proof"
        );
    }

    #[test]
    fn stale_proofs_are_rejected() {
        let ts = Utc::now().timestamp() - 120;
        let (key, proof) = proof_for([4u8; 32], "GET", "/v1/me", ts);
        assert_eq!(
            check(&key, "GET", "/v1/me", ts, "nonce-1", &proof)
                .unwrap_err()
                .body()
                .code,
            "proof_stale"
        );
    }

    #[test]
    fn a_stale_proof_says_how_far_off_the_clock_is() {
        // A computer whose clock drifted (a WSL clock after the Windows host
        // slept) learns how far off its clock is, in words a person can act
        // on, not only that it was refused.
        let now = Utc::now();
        let ts = now.timestamp() - 600;
        let (key, proof) = proof_for([4u8; 32], "GET", "/v1/me", ts);
        let error = verify_proof(
            &Proof {
                public_key: &key,
                method: "GET",
                path: "/v1/me",
                timestamp: ts,
                nonce: "nonce-1",
                signature: &proof,
            },
            now,
            60,
        )
        .unwrap_err();
        let hint = error.body().hint.expect("a hint");
        assert_eq!(
            hint,
            "This device's clock is 600 s behind the relay's. Set it to the correct time."
        );
    }

    #[test]
    fn replay_cache_accepts_a_proof_once() {
        let cache = ReplayCache::default();
        let now = Utc::now().timestamp();
        assert!(cache.first_use("d", "sig", now, now));
        assert!(!cache.first_use("d", "sig", now, now));
        assert!(cache.first_use("d", "other", now, now));
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn expired_proofs_are_swept_on_a_timer_not_per_request() {
        let cache = ReplayCache::default();
        let start = 1_000_000;
        for index in 0..5_000 {
            let device = format!("d{}", index % 8);
            assert!(cache.first_use(&device, &format!("old-{index}"), start, start));
        }
        // Well past the TTL, but within one sweep gap of the last sweep:
        // nothing is walked yet...
        let later = start + REPLAY_TTL_SECS + 1;
        {
            let mut state = cache.inner.lock().unwrap();
            state.last_sweep = later;
        }
        assert!(cache.first_use("d0", "fresh-1", later, later));
        assert_eq!(cache.len(), 5_001);
        // ...and the next request after the gap drops every expired proof,
        // and every partition left empty.
        let swept = later + REPLAY_SWEEP_SECS;
        assert!(cache.first_use("d0", "fresh-2", swept, swept));
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.inner.lock().unwrap().partitions.len(), 1);
        // A replay is still caught after a sweep.
        assert!(!cache.first_use("d0", "fresh-1", swept, swept));
    }

    #[test]
    fn one_device_flooding_its_proofs_never_refuses_another_device() {
        // A signed-in device sending signed requests as fast as it can (from
        // many addresses) fills only its own partition.
        let cache = ReplayCache::default();
        let now = 1_000_000;
        for index in 0..REPLAY_PARTITION_CAP {
            assert!(cache.first_use("flood", &format!("p-{index}"), now, now));
        }
        assert!(!cache.first_use("flood", "one-more", now, now));
        assert!(cache.first_use("quiet", "p-0", now, now));
        // Once the flood's proofs expire it has room again.
        let later = now + REPLAY_TTL_SECS + REPLAY_SWEEP_SECS;
        assert!(cache.first_use("flood", "one-more", later, later));
    }

    #[test]
    fn a_full_cache_refuses_busy_devices_rather_than_forgets_and_lets_quiet_ones_in() {
        let cache = ReplayCache::default();
        let now = 1_000_000;
        {
            let mut state = cache.inner.lock().unwrap();
            for device in 0..REPLAY_CACHE_CAP / REPLAY_FAIR_SHARE {
                let seen = state
                    .partitions
                    .entry(format!("busy-{device}"))
                    .or_default();
                for index in 0..REPLAY_FAIR_SHARE {
                    seen.insert(format!("live-{index}"), now);
                }
            }
            state.total = REPLAY_CACHE_CAP;
            state.last_sweep = now;
        }
        assert!(!cache.first_use("busy-0", "one-more", now, now));
        assert_eq!(cache.len(), REPLAY_CACHE_CAP);
        assert!(cache.first_use("quiet", "first", now, now));
        // Once those proofs expire there is room again.
        let later = now + REPLAY_TTL_SECS + 1;
        assert!(cache.first_use("busy-0", "one-more", later, later));
        assert_eq!(cache.len(), 1);
    }

    /// Whatever the skew, a proof is remembered until its timestamp is refused.
    #[test]
    fn a_proof_is_remembered_for_as_long_as_it_would_be_accepted() {
        for skew in [0, 1, 60, 600] {
            let cache = ReplayCache::for_skew(skew);
            // Signed by a clock as far ahead as the relay lets it be.
            let signed = 1_000_000 + skew.max(1);
            assert!(cache.first_use("d", "sig", signed, 1_000_000));
            // Swept on every turn, up to the last second it is accepted.
            let last = signed + skew.max(1);
            cache.inner.lock().unwrap().last_sweep = 0;
            assert!(!cache.first_use("d", "sig", signed, last), "skew {skew}");
        }
    }

    /// A hundred thousand signed-in computers at rest: about 16 requests each in
    /// five minutes. None of them is refused.
    #[test]
    fn a_hundred_thousand_idle_computers_fit() {
        let cache = ReplayCache::default();
        let (computers, start, minutes) = (100_000, 1_000_000, 3);
        for second in 0..minutes * 60 {
            let now = start + second;
            for index in 0..computers * 16 / 300 {
                let device = (second * 5_333 + index) % computers;
                assert!(
                    cache.first_use(&device.to_string(), &format!("{second}-{index}"), now, now),
                    "refused after {second} s with {} held",
                    cache.len()
                );
            }
        }
        assert!(cache.len() < REPLAY_CACHE_CAP / 2, "{}", cache.len());
    }

    #[test]
    fn the_cache_never_holds_more_than_its_hard_cap() {
        let cache = ReplayCache::default();
        let now = 1_000_000;
        {
            let mut state = cache.inner.lock().unwrap();
            state.total = REPLAY_CACHE_HARD_CAP - 1;
            state.last_sweep = now;
        }
        // A quiet device takes the reserve's last place...
        assert!(cache.first_use("quiet-1", "p", now, now));
        assert_eq!(cache.len(), REPLAY_CACHE_HARD_CAP);
        // ...and then no device gets one, however quiet.
        assert!(!cache.first_use("quiet-2", "p", now, now));
        assert_eq!(cache.len(), REPLAY_CACHE_HARD_CAP);
    }

    #[test]
    fn a_full_partition_is_not_swept_per_request() {
        let cache = ReplayCache::default();
        let now = 1_000_000;
        {
            let mut state = cache.inner.lock().unwrap();
            let seen = state.partitions.entry("flood".into()).or_default();
            for index in 0..REPLAY_PARTITION_CAP {
                seen.insert(format!("live-{index}"), now);
            }
            state.total = REPLAY_PARTITION_CAP;
            state.last_sweep = now;
        }
        for index in 0..100 {
            assert!(!cache.first_use("flood", &format!("new-{index}"), now, now));
        }
        assert_eq!(cache.inner.lock().unwrap().sweeps, 0);
        assert!(!cache.first_use("flood", "timer", now, now + REPLAY_SWEEP_SECS));
        assert_eq!(cache.inner.lock().unwrap().sweeps, 1);
    }
}
